//! Sliding-window concurrent prefetch, SingleFlight, and hedged rescue for VOD HLS.
use super::*;
use crate::disk_cache::{Entry, Metadata};
use axum::body::Bytes;
use std::{
    collections::{HashSet, VecDeque},
    sync::atomic::AtomicU64,
    time::Instant,
};
use tokio::sync::watch;

const HLS_PREFETCH_CONCURRENCY: usize = 4;
const HLS_LOOKAHEAD: usize = 6;
const MAX_SEGMENT_BYTES: usize = 12 * 1024 * 1024;
const HEDGE_STALL_TIMEOUT: Duration = Duration::from_millis(3500);
const HEDGE_MULTIPLIER: f64 = 2.5;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct HlsSegmentEntry {
    pub(super) resource_idx: usize,
    pub(super) key_idx: Option<usize>,
    pub(super) map_idx: Option<usize>,
}

#[derive(Clone)]
struct FetchedSegment {
    status: StatusCode,
    headers: HeaderMap,
    data: Bytes,
    final_url: url::Url,
    egress: Option<network::Egress>,
    striped: bool,
}

#[derive(Clone)]
enum FetchOutcome {
    Fetched(FetchedSegment),
    Oversize,
}

struct InFlightSeg {
    tx: watch::Sender<Option<Result<FetchOutcome>>>,
    cancel: CancellationToken,
    is_foreground: bool,
}

#[derive(Default)]
struct State {
    entries: Vec<HlsSegmentEntry>,
    index_by_resource: HashMap<usize, usize>,
    special_resources: HashSet<usize>,
    last_pos: Option<usize>,
    in_flight: HashMap<usize, InFlightSeg>,
    avg_segment_ms: Option<f64>,
    pause_cancel: Option<CancellationToken>,
    paused: bool,
    active_lookahead: usize,
}

#[derive(Default)]
pub(super) struct HlsPrefetcher {
    state: Mutex<State>,
}

impl HlsPrefetcher {
    pub(super) fn register_playlist(&self, entries: Vec<HlsSegmentEntry>) {
        if entries.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if state.entries == entries {
            return;
        }
        state.index_by_resource.clear();
        state.special_resources.clear();
        for (pos, entry) in entries.iter().enumerate() {
            state
                .index_by_resource
                .entry(entry.resource_idx)
                .or_insert(pos);
            if let Some(key) = entry.key_idx {
                state.special_resources.insert(key);
            }
            if let Some(map) = entry.map_idx {
                state.special_resources.insert(map);
            }
        }
        state.entries = entries;
    }

    pub(super) fn contains(&self, resource_index: usize) -> bool {
        let state = self.state.lock().unwrap();
        state.index_by_resource.contains_key(&resource_index)
            || state.special_resources.contains(&resource_index)
    }

    fn is_special(&self, resource_index: usize) -> bool {
        self.state
            .lock()
            .unwrap()
            .special_resources
            .contains(&resource_index)
    }

    pub(super) fn pause(&self) {
        let mut state = self.state.lock().unwrap();
        state.paused = true;
        if let Some(token) = state.pause_cancel.take() {
            token.cancel();
        }
        state.in_flight.retain(|_, seg| {
            if seg.is_foreground {
                true
            } else {
                seg.cancel.cancel();
                false
            }
        });
    }

    pub(super) fn resume(&self) {
        self.state.lock().unwrap().paused = false;
    }

    fn update_position_and_preempt(&self, resource_index: usize) -> Option<usize> {
        let mut state = self.state.lock().unwrap();
        let pos = state.index_by_resource.get(&resource_index).copied()?;
        if let Some(last) = state.last_pos {
            if pos < last || pos > last.saturating_add(HLS_LOOKAHEAD) {
                let end = (pos.saturating_add(HLS_LOOKAHEAD)).min(state.entries.len().saturating_sub(1));
                let mut keep = HashSet::new();
                for entry in &state.entries[pos..=end] {
                    keep.insert(entry.resource_idx);
                    if let Some(k) = entry.key_idx {
                        keep.insert(k);
                    }
                    if let Some(m) = entry.map_idx {
                        keep.insert(m);
                    }
                }
                state.in_flight.retain(|idx, seg| {
                    if seg.is_foreground || keep.contains(idx) {
                        true
                    } else {
                        seg.cancel.cancel();
                        false
                    }
                });
            }
        }
        state.last_pos = Some(pos);
        Some(pos)
    }

    fn hedge_delay(&self) -> Duration {
        let avg_ms = self.state.lock().unwrap().avg_segment_ms;
        match avg_ms {
            Some(ms) => Duration::from_secs_f64((ms * HEDGE_MULTIPLIER / 1000.0).max(3.5)),
            None => HEDGE_STALL_TIMEOUT,
        }
    }

    fn record_latency(&self, elapsed: Duration) {
        let ms = elapsed.as_secs_f64() * 1000.0;
        let mut state = self.state.lock().unwrap();
        state.avg_segment_ms = Some(match state.avg_segment_ms {
            Some(prev) => prev * 0.7 + ms * 0.3,
            None => ms,
        });
    }

    pub(super) fn schedule_lookahead(
        self: &Arc<Self>,
        manager: &Arc<PluginManager>,
        session: &Arc<Session>,
        session_id: &str,
        resource_index: usize,
        route_key: Option<String>,
        strict: bool,
    ) {
        let Some(pos) = self.update_position_and_preempt(resource_index) else {
            return;
        };
        let Some(route_key) = route_key else {
            return;
        };
        self.spawn_lookahead_workers(
            Arc::downgrade(manager),
            Arc::downgrade(session),
            session_id.to_owned(),
            session.cancel.clone(),
            pos,
            (route_key, strict),
        );
    }

    fn spawn_lookahead_workers(
        self: &Arc<Self>,
        weak_manager: Weak<PluginManager>,
        weak_session: Weak<Session>,
        session_id: String,
        session_cancel: CancellationToken,
        pos: usize,
        policy: (String, bool),
    ) {
        let Some(session) = weak_session.upgrade() else {
            return;
        };
        if session_cancel.is_cancelled() {
            return;
        }
        let mut spawned = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            if state.paused || state.active_lookahead >= HLS_PREFETCH_CONCURRENCY {
                return;
            }
            let start = pos.saturating_add(1);
            if start >= state.entries.len() {
                return;
            }
            let end = pos.saturating_add(HLS_LOOKAHEAD).min(state.entries.len() - 1);
            let mut candidates = VecDeque::new();
            let mut seen = HashSet::new();
            // Queue required key/map dependencies before segments.
            for entry in &state.entries[start..=end] {
                for special in [entry.key_idx, entry.map_idx].into_iter().flatten() {
                    if seen.insert(special) {
                        candidates.push_back(special);
                    }
                }
            }
            for entry in &state.entries[start..=end] {
                if seen.insert(entry.resource_idx) {
                    candidates.push_back(entry.resource_idx);
                }
            }
            let pause_cancel = state
                .pause_cancel
                .get_or_insert_with(|| session_cancel.child_token())
                .clone();
            while state.active_lookahead < HLS_PREFETCH_CONCURRENCY {
                let Some(target_idx) = candidates.pop_front() else {
                    break;
                };
                if state.in_flight.contains_key(&target_idx)
                    || preload::has_cached_resource(&session, target_idx, &policy)
                {
                    continue;
                }
                let (tx, _rx) = watch::channel(None);
                let cancel = pause_cancel.child_token();
                state.in_flight.insert(
                    target_idx,
                    InFlightSeg {
                        tx: tx.clone(),
                        cancel: cancel.clone(),
                        is_foreground: false,
                    },
                );
                state.active_lookahead += 1;
                spawned.push((target_idx, tx, cancel));
            }
        }
        drop(session);
        for (target_idx, tx, cancel) in spawned {
            let prefetcher = self.clone();
            let weak_manager = weak_manager.clone();
            let weak_session = weak_session.clone();
            let session_id = session_id.clone();
            let session_cancel = session_cancel.clone();
            let policy = policy.clone();
            tokio::spawn(async move {
                let permit = tokio::select! {
                    _ = cancel.cancelled() => None,
                    _ = session_cancel.cancelled() => None,
                    p = STREAM_PREFETCH_TRANSFERS.clone().acquire_owned() => p.ok(),
                };
                if let Some(_permit) = permit {
                    let result = fetch_single(
                        &prefetcher,
                        &weak_manager,
                        &weak_session,
                        &session_id,
                        target_idx,
                        &cancel,
                        &session_cancel,
                        Some(policy.0.as_str()),
                    )
                    .await;
                    let mut state = prefetcher.state.lock().unwrap();
                    if state
                        .in_flight
                        .get(&target_idx)
                        .is_some_and(|seg| seg.tx.same_channel(&tx))
                    {
                        state.in_flight.remove(&target_idx);
                    }
                    let _ = tx.send(Some(result));
                } else {
                    let mut state = prefetcher.state.lock().unwrap();
                    if state
                        .in_flight
                        .get(&target_idx)
                        .is_some_and(|seg| seg.tx.same_channel(&tx))
                    {
                        state.in_flight.remove(&target_idx);
                    }
                }
                let next_pos = {
                    let mut state = prefetcher.state.lock().unwrap();
                    state.active_lookahead = state.active_lookahead.saturating_sub(1);
                    (!state.paused && !session_cancel.is_cancelled())
                        .then_some(state.last_pos)
                        .flatten()
                };
                if let Some(pos) = next_pos {
                    prefetcher.spawn_lookahead_workers(
                        weak_manager,
                        weak_session,
                        session_id,
                        session_cancel,
                        pos,
                        policy,
                    );
                }
            });
        }
    }

    pub(super) async fn fetch_or_join(
        self: &Arc<Self>,
        manager: &Arc<PluginManager>,
        session: &Arc<Session>,
        session_id: &str,
        resource_index: usize,
        resource: &Resource,
        route_key: Option<String>,
        strict: bool,
    ) -> Result<Option<Response<Body>>> {
        let mut rx_to_wait = None;
        let mut already_cached = false;
        let own_flight = {
            let mut state = self.state.lock().unwrap();
            if let Some(existing) = state.in_flight.get_mut(&resource_index) {
                existing.is_foreground = true;
                rx_to_wait = Some(existing.tx.subscribe());
                None
            } else if route_key.as_ref().is_some_and(|rk| {
                preload::has_cached_resource(session, resource_index, &(rk.clone(), strict))
            }) {
                // Close TOCTOU window where background worker stored into session.cache
                // and dropped its in_flight entry between preload::cached and fetch_or_join.
                already_cached = true;
                None
            } else {
                let (tx, _rx) = watch::channel(None);
                let cancel = session.cancel.child_token();
                state.in_flight.insert(
                    resource_index,
                    InFlightSeg {
                        tx: tx.clone(),
                        cancel: cancel.clone(),
                        is_foreground: true,
                    },
                );
                Some((tx, cancel))
            }
        };

        // Trigger lookahead immediately while foreground seg is running or joining.
        self.schedule_lookahead(
            manager,
            session,
            session_id,
            resource_index,
            route_key.clone(),
            strict,
        );

        if already_cached {
            let route = session.providers[&resource.provider].0.proxy_route();
            route.prefer_proxy(resource.proxy_hint);
            return preload::cached(
                manager,
                session,
                session_id,
                resource_index,
                resource,
                &route,
                &Method::GET,
                &HeaderMap::new(),
            )
            .await;
        }

        let outcome = if let Some(mut rx) = rx_to_wait {
            let joined = loop {
                if let Some(val) = rx.borrow().clone() {
                    break Some(val);
                }
                tokio::select! {
                    _ = session.cancel.cancelled() => return Err(PluginError::cancelled()),
                    changed = rx.changed() => {
                        if changed.is_err() {
                            break None;
                        }
                    }
                }
            };
            match joined {
                Some(Ok(out)) => out,
                Some(Err(err)) if err.code != "CANCELLED" || session.cancel.is_cancelled() => {
                    return Err(err);
                }
                _ => {
                    // Background lookahead was cancelled (e.g. pause); fetch directly in foreground.
                    let (tx, cancel) = {
                        let mut state = self.state.lock().unwrap();
                        let (tx, _rx) = watch::channel(None);
                        let cancel = session.cancel.child_token();
                        state.in_flight.insert(
                            resource_index,
                            InFlightSeg {
                                tx: tx.clone(),
                                cancel: cancel.clone(),
                                is_foreground: true,
                            },
                        );
                        (tx, cancel)
                    };
                    let res = fetch_single(
                        self,
                        &Arc::downgrade(manager),
                        &Arc::downgrade(session),
                        session_id,
                        resource_index,
                        &cancel,
                        &session.cancel,
                        route_key.as_deref(),
                    )
                    .await;
                    {
                        let mut state = self.state.lock().unwrap();
                        if state
                            .in_flight
                            .get(&resource_index)
                            .is_some_and(|seg| seg.tx.same_channel(&tx))
                        {
                            state.in_flight.remove(&resource_index);
                        }
                    }
                    let _ = tx.send(Some(res.clone()));
                    res?
                }
            }
        } else {
            let (tx, cancel) = own_flight.unwrap();
            let res = fetch_single(
                self,
                &Arc::downgrade(manager),
                &Arc::downgrade(session),
                session_id,
                resource_index,
                &cancel,
                &session.cancel,
                route_key.as_deref(),
            )
            .await;
            {
                let mut state = self.state.lock().unwrap();
                if state
                    .in_flight
                    .get(&resource_index)
                    .is_some_and(|seg| seg.tx.same_channel(&tx))
                {
                    state.in_flight.remove(&resource_index);
                }
            }
            let _ = tx.send(Some(res.clone()));
            res?
        };
        let _ = resource;
        match outcome {
            FetchOutcome::Oversize => Ok(None),
            FetchOutcome::Fetched(seg) => Ok(Some(segment_response(seg))),
        }
    }
}

pub(super) fn can_manage(
    session: &Session,
    resource: &Resource,
    method: &Method,
    incoming: &HeaderMap,
    resource_index: usize,
) -> bool {
    session.is_vod()
        && *method == Method::GET
        && matches!(resource.kind.as_str(), "segment" | "key" | "map")
        && !incoming.contains_key("range")
        && incoming
            .get("cache-control")
            .is_none_or(|v| v != "no-cache")
        && resource
            .transforms
            .get(&resource.kind)
            .is_none_or(Value::is_null)
        && session.hls_prefetch.contains(resource_index)
}

pub(super) async fn try_disk_cache_hit(
    manager: &Arc<PluginManager>,
    session: &Session,
    resource: &Resource,
    route: &crate::proxy::Route,
) -> Result<Option<Response<Body>>> {
    let Some(kind) = resource.disk_cache else {
        return Ok(None);
    };
    let (network, revision) = &session.providers[&resource.provider];
    let headers = network::headers(&resource.headers)?;
    let Some(target) = network.cache_target(&resource.url, &headers) else {
        return Ok(None);
    };
    let Some(scope) = manager.disk_media_scope(&resource.provider, revision).await else {
        return Ok(None);
    };
    if !manager.disk_cache.is_enabled(kind) {
        return Ok(None);
    }
    let Some(route_key) = network.cache_route_key(route, &target).await else {
        return Ok(None);
    };
    let identity = json!([
        target.as_str(),
        resource.headers,
        scope,
        network.strict(),
        route_key
    ]);
    let Some(mut ticket) = manager
        .disk_cache
        .start(kind, &resource.provider, identity, &session.cancel)
        .await?
    else {
        return Ok(None);
    };
    if let Some(entry) = ticket.entry.take().filter(|entry| entry.meta.fresh()) {
        let via_proxy = route_key != "direct";
        let size = entry.body.len();
        let mut response = Response::new(Body::from(entry.body));
        *response.headers_mut() = entry.meta.response_headers();
        response
            .headers_mut()
            .insert("cache-control", "no-store".parse().unwrap());
        response
            .headers_mut()
            .insert("content-length", size.to_string().parse().unwrap());
        response.extensions_mut().insert(network::Egress {
            path: Some(route_key),
            via_proxy,
        });
        return Ok(Some(response));
    }
    Ok(None)
}

fn segment_response(seg: FetchedSegment) -> Response<Body> {
    let mut out = Response::builder()
        .status(seg.status)
        .extension(seg.final_url);
    if let Some(egress) = seg.egress {
        out = out.extension(egress);
    }
    if seg.striped {
        out = out.extension(network::StripedEgress);
    }
    for name in [
        "content-type",
        "content-length",
        "content-range",
        "accept-ranges",
        "etag",
        "last-modified",
    ] {
        if let Some(value) = seg.headers.get(name) {
            out = out.header(name, value);
        }
    }
    out.body(Body::from(seg.data)).unwrap()
}

async fn fetch_attempt(
    weak_session: &Weak<Session>,
    resource: &Resource,
    network: &Network,
    cancel: &CancellationToken,
    progress: Arc<AtomicU64>,
    last_byte_at: Arc<Mutex<Instant>>,
    expected_len: Arc<AtomicU64>,
    is_plain_segment: bool,
) -> Result<FetchOutcome> {
    let route = network.proxy_route();
    route.prefer_proxy(resource.proxy_hint);
    let mut headers = network::headers(&resource.headers)?;
    if origin(&resource.url)? != resource.credential_origin {
        headers.remove("authorization");
        headers.remove("cookie");
    }
    let mut retried_single = false;
    let (mut upstream, status, egress, final_url, resp_headers, is_striped) = loop {
        let stripe_slot = if is_plain_segment && !retried_single {
            weak_session
                .upgrade()
                .and_then(|s| s.multi_node_allowed().then(|| s.next_stripe_slot()))
        } else {
            None
        };
        let upstream = tokio::time::timeout(
            Duration::from_secs(20),
            network.request_with_validator_and_stripe(
                &route,
                &resource.url,
                Method::GET,
                headers.clone(),
                None,
                true,
                true,
                network::Queue::Media,
                cancel,
                None,
                stripe_slot,
            ),
        )
        .await
        .map_err(|_| PluginError::timeout())??;
        let status = upstream.status();
        let egress = upstream.extensions().get::<network::Egress>().cloned();
        let is_striped = upstream.extensions().get::<network::StripedEgress>().is_some();
        let final_url = upstream.url().clone();
        let resp_headers = upstream.headers().clone();
        {
            let Some(session) = weak_session.upgrade() else {
                return Err(PluginError::cancelled());
            };
            if !(is_striped && session.multi_node_allowed()) {
                check_session_egress(&session, resource, &route, &final_url, status, egress.as_ref())?;
            }
            if is_striped && !retried_single && matches!(status.as_u16(), 401 | 403 | 410) {
                session.disable_multi_node();
                retried_single = true;
                continue;
            }
        }
        break (upstream, status, egress, final_url, resp_headers, is_striped);
    };
    if let Some(cl) = resp_headers
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
    {
        if cl > MAX_SEGMENT_BYTES as u64 {
            return Ok(FetchOutcome::Oversize);
        }
        expected_len.store(cl, Ordering::Release);
    }
    if !status.is_success() {
        return Ok(FetchOutcome::Fetched(FetchedSegment {
            status,
            headers: resp_headers,
            data: Bytes::new(),
            final_url,
            egress,
            striped: is_striped,
        }));
    }
    let mut data = Vec::new();
    while let Some(chunk) = next_upstream_chunk(&mut upstream, cancel, STREAM_CHUNK_TIMEOUT).await? {
        if chunk.is_empty() {
            continue;
        }
        if data.len() + chunk.len() > MAX_SEGMENT_BYTES {
            return Ok(FetchOutcome::Oversize);
        }
        data.extend_from_slice(&chunk);
        progress.store(data.len() as u64, Ordering::Release);
        *last_byte_at.lock().unwrap() = Instant::now();
    }
    Ok(FetchOutcome::Fetched(FetchedSegment {
        status,
        headers: resp_headers,
        data: Bytes::from(data),
        final_url,
        egress,
        striped: is_striped,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn fetch_single(
    prefetcher: &Arc<HlsPrefetcher>,
    weak_manager: &Weak<PluginManager>,
    weak_session: &Weak<Session>,
    session_id: &str,
    resource_index: usize,
    cancel: &CancellationToken,
    session_cancel: &CancellationToken,
    canonical_route_key: Option<&str>,
) -> Result<FetchOutcome> {
    let (resource, network, revision) = {
        let Some(session) = weak_session.upgrade() else {
            return Err(PluginError::cancelled());
        };
        let Some(resource) = session.resources.lock().unwrap().get(resource_index).cloned() else {
            return Err(PluginError::cancelled());
        };
        let Some((network, revision)) = session.providers.get(&resource.provider).cloned() else {
            return Err(PluginError::cancelled());
        };
        (resource, network, revision)
    };
    let host_key = url::Url::parse(&resource.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned));
    let hedge_delay = prefetcher.hedge_delay();
    let started = Instant::now();

    let primary_cancel = cancel.child_token();
    let backup_cancel = cancel.child_token();
    let progress = Arc::new(AtomicU64::new(0));
    let expected_len = Arc::new(AtomicU64::new(0));
    let last_byte_at = Arc::new(Mutex::new(Instant::now()));

    let is_plain_segment = resource.kind == "segment" && !prefetcher.is_special(resource_index);
    let mut primary = Box::pin(fetch_attempt(
        weak_session,
        &resource,
        &network,
        &primary_cancel,
        progress.clone(),
        last_byte_at.clone(),
        expected_len.clone(),
        is_plain_segment,
    ));
    let mut backup: Option<std::pin::Pin<Box<dyn std::future::Future<Output = Result<FetchOutcome>> + Send>>> = None;
    let mut primary_done = false;
    let mut primary_err: Option<PluginError> = None;
    let mut hedge_attempted = false;

    let outcome = loop {
        if let Some(ref mut backup_fut) = backup {
            if primary_done {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                    _ = session_cancel.cancelled() => return Err(PluginError::cancelled()),
                    res = backup_fut => {
                        match res {
                            Ok(out) => break out,
                            Err(err) => return Err(primary_err.unwrap_or(err)),
                        }
                    }
                }
            } else {
                tokio::select! {
                    _ = cancel.cancelled() => {
                        primary_cancel.cancel();
                        backup_cancel.cancel();
                        return Err(PluginError::cancelled());
                    }
                    _ = session_cancel.cancelled() => {
                        primary_cancel.cancel();
                        backup_cancel.cancel();
                        return Err(PluginError::cancelled());
                    }
                    res = &mut primary => {
                        match res {
                            Ok(FetchOutcome::Fetched(ref seg)) if seg.status.is_server_error() => {
                                primary_done = true;
                                primary_err = None;
                            }
                            Ok(out) => {
                                backup_cancel.cancel();
                                break out;
                            }
                            Err(err) => {
                                primary_done = true;
                                primary_err = Some(err);
                            }
                        }
                    }
                    res = backup_fut => {
                        match res {
                            Ok(FetchOutcome::Fetched(ref seg)) if seg.status.is_server_error() => {
                                backup = None;
                            }
                            Ok(out) => {
                                primary_cancel.cancel();
                                break out;
                            }
                            Err(_) => {
                                backup = None;
                            }
                        }
                    }
                }
            }
        } else {
            let sleep_dur = if !hedge_attempted {
                let stalled_for = last_byte_at.lock().unwrap().elapsed();
                hedge_delay.saturating_sub(stalled_for)
            } else {
                Duration::from_secs(60)
            };
            tokio::select! {
                _ = cancel.cancelled() => {
                    primary_cancel.cancel();
                    return Err(PluginError::cancelled());
                }
                _ = session_cancel.cancelled() => {
                    primary_cancel.cancel();
                    return Err(PluginError::cancelled());
                }
                res = &mut primary => break res?,
                _ = tokio::time::sleep(sleep_dur), if !hedge_attempted => {
                    let stalled = last_byte_at.lock().unwrap().elapsed() >= hedge_delay;
                    let total = expected_len.load(Ordering::Acquire);
                    let got = progress.load(Ordering::Acquire);
                    let low_progress = total == 0 || got * 2 < total || stalled;
                    let cooling = host_key.as_deref().is_some_and(|host| {
                        network
                            .cooldown
                            .lock()
                            .unwrap()
                            .get(host)
                            .is_some_and(|&until| until > Instant::now())
                    });
                    if stalled && low_progress && !cooling {
                        hedge_attempted = true;
                        let bp = Arc::new(AtomicU64::new(0));
                        let bel = Arc::new(AtomicU64::new(0));
                        let blb = Arc::new(Mutex::new(Instant::now()));
                        backup = Some(Box::pin(fetch_attempt(
                            weak_session,
                            &resource,
                            &network,
                            &backup_cancel,
                            bp,
                            blb,
                            bel,
                            is_plain_segment,
                        )));
                    } else if cooling {
                        hedge_attempted = true;
                    }
                }
            }
        }
    };

    if let FetchOutcome::Fetched(ref seg) = outcome {
        if seg.status.is_success() && !seg.data.is_empty() && !session_cancel.is_cancelled() {
            prefetcher.record_latency(started.elapsed());
            if let (Some(manager), Some(session)) = (weak_manager.upgrade(), weak_session.upgrade()) {
                let cache_route_key = if seg.striped {
                    session
                        .multi_node_allowed()
                        .then_some(canonical_route_key)
                        .flatten()
                } else {
                    seg.egress.as_ref().and_then(|e| e.path.as_deref())
                };
                if let Some(route_key) = cache_route_key {
                    preload::record_segment(
                        &manager,
                        &session,
                        session_id,
                        resource_index,
                        &resource,
                        route_key,
                        &seg.headers,
                        seg.data.clone(),
                        seg.final_url.as_str().to_owned(),
                    );
                }
                if let Some(kind) = resource.disk_cache {
                    if seg.status == StatusCode::OK && !seg.striped {
                        persist_segment_to_disk(
                            &manager,
                            &session,
                            &resource,
                            &network,
                            &revision,
                            kind,
                            seg,
                        )
                        .await;
                    }
                }
            }
        }
    }
    Ok(outcome)
}

async fn persist_segment_to_disk(
    manager: &Arc<PluginManager>,
    session: &Session,
    resource: &Resource,
    network: &Network,
    revision: &str,
    kind: CacheKind,
    seg: &FetchedSegment,
) {
    let Ok(headers) = network::headers(&resource.headers) else {
        return;
    };
    let Some(target) = network.cache_target(&resource.url, &headers) else {
        return;
    };
    if !manager.disk_cache.is_enabled(kind) {
        return;
    }
    let Some(scope) = manager.disk_media_scope(&resource.provider, revision).await else {
        return;
    };
    let Some(route_key) = seg.egress.as_ref().and_then(|e| e.path.as_deref()) else {
        return;
    };
    // Verify cache-control does not forbid disk storage.
    let cache_control_ok = seg
        .headers
        .get_all("cache-control")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .all(|d| {
            let name = d.split('=').next().unwrap_or("").trim();
            !name.eq_ignore_ascii_case("no-store") && !name.eq_ignore_ascii_case("private")
        });
    if !cache_control_ok || seg.headers.contains_key("set-cookie") || seg.data.len() > MAX_RESOURCE {
        return;
    }
    let meta = if target.query().is_some() {
        Metadata::with_ttl(&seg.headers, None, u64::MAX, u64::MAX, true)
    } else {
        Metadata::refreshed(&seg.headers, None, kind)
    };
    let Some(meta) = meta else {
        return;
    };
    let identity = json!([
        target.as_str(),
        resource.headers,
        scope,
        network.strict(),
        route_key
    ]);
    if let Ok(Some(ticket)) = manager
        .disk_cache
        .start(kind, &resource.provider, identity, &session.cancel)
        .await
    {
        ticket
            .finish(Some(Entry {
                meta,
                body: seg.data.to_vec(),
            }))
            .await;
    }
}
