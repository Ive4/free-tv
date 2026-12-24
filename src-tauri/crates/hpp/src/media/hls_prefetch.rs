//! Sliding-window concurrent prefetch, SingleFlight, and hedged rescue for VOD HLS, HLS ByteRange, and DASH.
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

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct SegmentKey {
    pub(super) resource_idx: usize,
    pub(super) resolved_url: Option<String>,
    pub(super) range: Option<(u64, u64)>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct HlsSegmentEntry {
    pub(super) key: SegmentKey,
    pub(super) key_dep: Option<SegmentKey>,
    pub(super) map_dep: Option<SegmentKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PrefetchTrackKind {
    Hls,
    HlsByterange,
    Dash,
}

#[derive(Clone)]
struct FetchedSegment {
    status: StatusCode,
    headers: HeaderMap,
    data: Bytes,
    total: u64,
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
    group_id: usize,
    tx: watch::Sender<Option<Result<FetchOutcome>>>,
    cancel: CancellationToken,
    is_foreground: bool,
}

struct TrackState {
    group_id: usize,
    kind: PrefetchTrackKind,
    entries: Vec<HlsSegmentEntry>,
    index_by_key: HashMap<SegmentKey, usize>,
    special_keys: HashSet<SegmentKey>,
    last_pos: Option<usize>,
}

#[derive(Default)]
struct State {
    tracks: HashMap<usize, TrackState>,
    key_to_track: HashMap<SegmentKey, usize>,
    in_flight: HashMap<SegmentKey, InFlightSeg>,
    active_kind: Option<PrefetchTrackKind>,
    avg_segment_ms: Option<f64>,
    pause_cancel: Option<CancellationToken>,
    paused: bool,
    active_lookahead: usize,
}

#[derive(Default)]
pub(super) struct HlsPrefetcher {
    state: Mutex<State>,
}

pub(super) fn parse_exact_range(headers: &HeaderMap) -> Option<(u64, u64)> {
    let raw = headers.get("range")?.to_str().ok()?.trim();
    let spec = raw.strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start, end) = spec.split_once('-')?;
    if start.is_empty() || end.is_empty() {
        return None;
    }
    let start = start.parse::<u64>().ok()?;
    let end = end.parse::<u64>().ok()?;
    (start <= end).then_some((start, end))
}

impl HlsPrefetcher {
    pub(super) fn register_track(
        &self,
        track_id: usize,
        group_id: usize,
        kind: PrefetchTrackKind,
        entries: Vec<HlsSegmentEntry>,
    ) {
        if entries.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if state.tracks.get(&track_id).is_some_and(|existing| {
            existing.group_id == group_id && existing.kind == kind && existing.entries == entries
        }) {
            return;
        }
        state.key_to_track.retain(|_, owner| *owner != track_id);
        let mut index_by_key = HashMap::new();
        let mut special_keys = HashSet::new();
        for (pos, entry) in entries.iter().enumerate() {
            index_by_key.entry(entry.key.clone()).or_insert(pos);
            state.key_to_track.insert(entry.key.clone(), track_id);
            if let Some(key) = &entry.key_dep {
                special_keys.insert(key.clone());
                state.key_to_track.entry(key.clone()).or_insert(track_id);
            }
            if let Some(map) = &entry.map_dep {
                special_keys.insert(map.clone());
                state.key_to_track.entry(map.clone()).or_insert(track_id);
            }
        }
        state.tracks.insert(
            track_id,
            TrackState {
                group_id,
                kind,
                entries,
                index_by_key,
                special_keys,
                last_pos: None,
            },
        );
    }

    pub(super) fn status_snapshot(&self) -> (Option<PrefetchTrackKind>, usize) {
        let state = self.state.lock().unwrap();
        let kind = state
            .active_kind
            .or_else(|| state.tracks.values().next().map(|t| t.kind));
        (kind, state.in_flight.len())
    }

    fn is_special(&self, key: &SegmentKey) -> bool {
        let state = self.state.lock().unwrap();
        let Some(&track_id) = state.key_to_track.get(key) else {
            return false;
        };
        state
            .tracks
            .get(&track_id)
            .is_some_and(|t| !t.index_by_key.contains_key(key) && t.special_keys.contains(key))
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

    fn update_position_and_preempt(&self, key: &SegmentKey) -> Option<(usize, usize)> {
        let mut state = self.state.lock().unwrap();
        let track_id = *state.key_to_track.get(key)?;
        let (group_id, kind, pos, should_preempt, keep) = {
            let track = state.tracks.get_mut(&track_id)?;
            let pos = track.index_by_key.get(key).copied()?;
            let switched_or_seeked = match track.last_pos {
                None => true,
                Some(last) => pos < last || pos > last.saturating_add(HLS_LOOKAHEAD),
            };
            let keep = if switched_or_seeked {
                let end = pos
                    .saturating_add(HLS_LOOKAHEAD)
                    .min(track.entries.len().saturating_sub(1));
                let mut keep = HashSet::new();
                for entry in &track.entries[pos..=end] {
                    keep.insert(entry.key.clone());
                    if let Some(k) = &entry.key_dep {
                        keep.insert(k.clone());
                    }
                    if let Some(m) = &entry.map_dep {
                        keep.insert(m.clone());
                    }
                }
                keep
            } else {
                HashSet::new()
            };
            track.last_pos = Some(pos);
            (track.group_id, track.kind, pos, switched_or_seeked, keep)
        };
        state.active_kind = Some(kind);
        if should_preempt {
            state.in_flight.retain(|flight_key, seg| {
                if seg.is_foreground || seg.group_id != group_id || keep.contains(flight_key) {
                    true
                } else {
                    seg.cancel.cancel();
                    false
                }
            });
        }
        Some((track_id, pos))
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
        key: &SegmentKey,
        route_key: Option<String>,
        strict: bool,
    ) {
        if !manager.stream_acceleration_enabled() {
            return;
        }
        let Some((track_id, pos)) = self.update_position_and_preempt(key) else {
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
            track_id,
            pos,
            (route_key, strict),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_lookahead_workers(
        self: &Arc<Self>,
        weak_manager: Weak<PluginManager>,
        weak_session: Weak<Session>,
        session_id: String,
        session_cancel: CancellationToken,
        track_id: usize,
        pos: usize,
        policy: (String, bool),
    ) {
        let Some(manager) = weak_manager.upgrade() else {
            return;
        };
        if !manager.stream_acceleration_enabled() {
            return;
        }
        drop(manager);
        let Some(session) = weak_session.upgrade() else {
            return;
        };
        if session_cancel.is_cancelled() {
            return;
        }
        let (group_id, candidates) = {
            let state = self.state.lock().unwrap();
            if state.paused || state.active_lookahead >= HLS_PREFETCH_CONCURRENCY {
                return;
            }
            let Some(track) = state.tracks.get(&track_id) else {
                return;
            };
            let start = pos.saturating_add(1);
            if start >= track.entries.len() {
                return;
            }
            let end = pos
                .saturating_add(HLS_LOOKAHEAD)
                .min(track.entries.len() - 1);
            let mut candidates = VecDeque::new();
            let mut seen = HashSet::new();
            // Queue required key/map dependencies before segments.
            for entry in &track.entries[start..=end] {
                for special in [entry.key_dep.as_ref(), entry.map_dep.as_ref()]
                    .into_iter()
                    .flatten()
                {
                    if seen.insert(special.clone()) && !state.in_flight.contains_key(special) {
                        candidates.push_back(special.clone());
                    }
                }
            }
            for entry in &track.entries[start..=end] {
                if seen.insert(entry.key.clone()) && !state.in_flight.contains_key(&entry.key) {
                    candidates.push_back(entry.key.clone());
                }
            }
            (track.group_id, candidates)
        };
        if candidates.is_empty() {
            return;
        }
        let filtered: Vec<SegmentKey> = {
            let resources = session.resources.lock().unwrap();
            candidates
                .into_iter()
                .filter(|key| {
                    let request_url = key
                        .resolved_url
                        .as_deref()
                        .or_else(|| resources.get(key.resource_idx).map(|r| r.url.as_str()));
                    request_url.is_some_and(|url| {
                        !preload::has_cached_resource(
                            &session,
                            key.resource_idx,
                            url,
                            key.range,
                            &policy,
                        )
                    })
                })
                .collect()
        };
        drop(session);
        if filtered.is_empty() {
            return;
        }
        let mut spawned = Vec::new();
        {
            let mut state = self.state.lock().unwrap();
            if state.paused || state.active_lookahead >= HLS_PREFETCH_CONCURRENCY {
                return;
            }
            let pause_cancel = state
                .pause_cancel
                .get_or_insert_with(|| session_cancel.child_token())
                .clone();
            for target_key in filtered {
                if state.active_lookahead >= HLS_PREFETCH_CONCURRENCY {
                    break;
                }
                if state.in_flight.contains_key(&target_key) {
                    continue;
                }
                let (tx, _rx) = watch::channel(None);
                let cancel = pause_cancel.child_token();
                state.in_flight.insert(
                    target_key.clone(),
                    InFlightSeg {
                        group_id,
                        tx: tx.clone(),
                        cancel: cancel.clone(),
                        is_foreground: false,
                    },
                );
                state.active_lookahead += 1;
                spawned.push((target_key, tx, cancel));
            }
        }
        for (target_key, tx, cancel) in spawned {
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
                        &target_key,
                        &cancel,
                        &session_cancel,
                        Some(policy.0.as_str()),
                    )
                    .await;
                    let mut state = prefetcher.state.lock().unwrap();
                    if state
                        .in_flight
                        .get(&target_key)
                        .is_some_and(|seg| seg.tx.same_channel(&tx))
                    {
                        state.in_flight.remove(&target_key);
                    }
                    let _ = tx.send(Some(result));
                } else {
                    let mut state = prefetcher.state.lock().unwrap();
                    if state
                        .in_flight
                        .get(&target_key)
                        .is_some_and(|seg| seg.tx.same_channel(&tx))
                    {
                        state.in_flight.remove(&target_key);
                    }
                }
                let next_pos = {
                    let mut state = prefetcher.state.lock().unwrap();
                    state.active_lookahead = state.active_lookahead.saturating_sub(1);
                    (!state.paused && !session_cancel.is_cancelled())
                        .then(|| state.tracks.get(&track_id).and_then(|t| t.last_pos))
                        .flatten()
                };
                if let Some(pos) = next_pos {
                    prefetcher.spawn_lookahead_workers(
                        weak_manager,
                        weak_session,
                        session_id,
                        session_cancel,
                        track_id,
                        pos,
                        policy,
                    );
                }
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fetch_or_join(
        self: &Arc<Self>,
        manager: &Arc<PluginManager>,
        session: &Arc<Session>,
        session_id: &str,
        key: &SegmentKey,
        resource: &Resource,
        route_key: Option<String>,
        strict: bool,
    ) -> Result<Option<Response<Body>>> {
        let mut rx_to_wait = None;
        let mut already_cached = false;
        let request_url = key.resolved_url.as_deref().unwrap_or(&resource.url);
        let own_flight = {
            let mut state = self.state.lock().unwrap();
            let group_id = state
                .key_to_track
                .get(key)
                .and_then(|tid| state.tracks.get(tid))
                .map_or(0, |t| t.group_id);
            if let Some(existing) = state.in_flight.get_mut(key) {
                existing.is_foreground = true;
                rx_to_wait = Some(existing.tx.subscribe());
                None
            } else if route_key.as_ref().is_some_and(|rk| {
                preload::has_cached_resource(
                    session,
                    key.resource_idx,
                    request_url,
                    key.range,
                    &(rk.clone(), strict),
                )
            }) {
                // Close TOCTOU window where background worker stored into session.cache
                // and dropped its in_flight entry between preload::cached and fetch_or_join.
                already_cached = true;
                None
            } else {
                let (tx, _rx) = watch::channel(None);
                let cancel = session.cancel.child_token();
                state.in_flight.insert(
                    key.clone(),
                    InFlightSeg {
                        group_id,
                        tx: tx.clone(),
                        cancel: cancel.clone(),
                        is_foreground: true,
                    },
                );
                Some((group_id, tx, cancel))
            }
        };

        // Trigger lookahead immediately while foreground seg is running or joining.
        self.schedule_lookahead(
            manager,
            session,
            session_id,
            key,
            route_key.clone(),
            strict,
        );

        if already_cached {
            let route = session.providers[&resource.provider].0.proxy_route();
            route.prefer_proxy(resource.proxy_hint);
            let mut incoming = HeaderMap::new();
            if let Some((start, end)) = key.range {
                incoming.insert("range", format!("bytes={start}-{end}").parse().unwrap());
            }
            return preload::cached(
                manager,
                session,
                session_id,
                key.resource_idx,
                resource,
                &route,
                &Method::GET,
                &incoming,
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
                        let group_id = state
                            .key_to_track
                            .get(key)
                            .and_then(|tid| state.tracks.get(tid))
                            .map_or(0, |t| t.group_id);
                        let (tx, _rx) = watch::channel(None);
                        let cancel = session.cancel.child_token();
                        state.in_flight.insert(
                            key.clone(),
                            InFlightSeg {
                                group_id,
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
                        key,
                        &cancel,
                        &session.cancel,
                        route_key.as_deref(),
                    )
                    .await;
                    {
                        let mut state = self.state.lock().unwrap();
                        if state
                            .in_flight
                            .get(key)
                            .is_some_and(|seg| seg.tx.same_channel(&tx))
                        {
                            state.in_flight.remove(key);
                        }
                    }
                    let _ = tx.send(Some(res.clone()));
                    res?
                }
            }
        } else {
            let (_group_id, tx, cancel) = own_flight.unwrap();
            let res = fetch_single(
                self,
                &Arc::downgrade(manager),
                &Arc::downgrade(session),
                session_id,
                key,
                &cancel,
                &session.cancel,
                route_key.as_deref(),
            )
            .await;
            {
                let mut state = self.state.lock().unwrap();
                if state
                    .in_flight
                    .get(key)
                    .is_some_and(|seg| seg.tx.same_channel(&tx))
                {
                    state.in_flight.remove(key);
                }
            }
            let _ = tx.send(Some(res.clone()));
            res?
        };
        match outcome {
            FetchOutcome::Oversize => Ok(None),
            FetchOutcome::Fetched(seg) => Ok(Some(segment_response(seg))),
        }
    }
}

pub(super) fn match_managed(
    manager: &PluginManager,
    session: &Session,
    resource: &Resource,
    method: &Method,
    incoming: &HeaderMap,
    resource_index: usize,
    resolved_url: Option<&str>,
) -> Option<SegmentKey> {
    if !manager.stream_acceleration_enabled()
        || !session.is_vod()
        || *method != Method::GET
        || !matches!(resource.kind.as_str(), "segment" | "key" | "map")
        || incoming
            .get("cache-control")
            .is_some_and(|v| v == "no-cache")
        || incoming.contains_key("if-range")
        || !resource
            .transforms
            .get(&resource.kind)
            .is_none_or(Value::is_null)
    {
        return None;
    }
    let range = if incoming.contains_key("range") {
        Some(parse_exact_range(incoming)?)
    } else {
        None
    };
    let key = SegmentKey {
        resource_idx: resource_index,
        resolved_url: resolved_url.map(str::to_owned),
        range,
    };
    session.hls_prefetch.match_key(&key).then_some(key)
}

impl HlsPrefetcher {
    pub(super) fn match_key(&self, key: &SegmentKey) -> bool {
        self.state.lock().unwrap().key_to_track.contains_key(key)
    }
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

#[allow(clippy::too_many_arguments)]
async fn fetch_attempt(
    weak_session: &Weak<Session>,
    resource: &Resource,
    range: Option<(u64, u64)>,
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
    if let Some((start, end)) = range {
        headers.insert("range", format!("bytes={start}-{end}").parse().unwrap());
    }
    let mut retried_single = false;
    let (mut upstream, status, egress, final_url, resp_headers, is_striped, total) = loop {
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
        let parsed_cr = resp_headers
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(preload::content_range);
        let range_mismatch = range.is_some_and(|(req_s, req_e)| {
            status == StatusCode::PARTIAL_CONTENT
                && parsed_cr.is_none_or(|(s, e, _)| s != req_s || e != req_e)
        });
        {
            let Some(session) = weak_session.upgrade() else {
                return Err(PluginError::cancelled());
            };
            if !(is_striped && session.multi_node_allowed()) {
                check_session_egress(
                    &session,
                    resource,
                    &route,
                    &final_url,
                    status,
                    egress.as_ref(),
                )?;
            }
            if is_striped
                && !retried_single
                && (matches!(status.as_u16(), 401 | 403 | 410 | 412 | 416) || range_mismatch)
            {
                session.disable_multi_node();
                retried_single = true;
                continue;
            }
            if is_striped && status.is_success() && !range_mismatch {
                session.record_striped_egress(egress.as_ref());
            }
        }
        let total = parsed_cr.map_or(0, |(_, _, t)| t);
        if range.is_some() && status == StatusCode::OK {
            return Ok(FetchOutcome::Oversize);
        }
        if range_mismatch {
            return Ok(FetchOutcome::Oversize);
        }
        break (
            upstream,
            status,
            egress,
            final_url,
            resp_headers,
            is_striped,
            total,
        );
    };
    if let Some((start, end)) = range {
        let expected = end.saturating_sub(start).saturating_add(1);
        if expected > MAX_SEGMENT_BYTES as u64 {
            return Ok(FetchOutcome::Oversize);
        }
        expected_len.store(expected, Ordering::Release);
    } else if let Some(cl) = resp_headers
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
            total,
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
    if let Some((start, end)) = range {
        let expected = end.saturating_sub(start).saturating_add(1);
        if data.len() as u64 != expected {
            return Ok(FetchOutcome::Oversize);
        }
    }
    let total = if total > 0 { total } else { data.len() as u64 };
    Ok(FetchOutcome::Fetched(FetchedSegment {
        status,
        headers: resp_headers,
        data: Bytes::from(data),
        total,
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
    key: &SegmentKey,
    cancel: &CancellationToken,
    session_cancel: &CancellationToken,
    canonical_route_key: Option<&str>,
) -> Result<FetchOutcome> {
    let (mut resource, network, revision) = {
        let Some(session) = weak_session.upgrade() else {
            return Err(PluginError::cancelled());
        };
        let Some(resource) = session
            .resources
            .lock()
            .unwrap()
            .get(key.resource_idx)
            .cloned()
        else {
            return Err(PluginError::cancelled());
        };
        let Some((network, revision)) = session.providers.get(&resource.provider).cloned() else {
            return Err(PluginError::cancelled());
        };
        (resource, network, revision)
    };
    if let Some(resolved_url) = &key.resolved_url {
        resource.url = resolved_url.clone();
    }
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

    let is_plain_segment = resource.kind == "segment" && !prefetcher.is_special(key);
    let mut primary = Box::pin(fetch_attempt(
        weak_session,
        &resource,
        key.range,
        &network,
        &primary_cancel,
        progress.clone(),
        last_byte_at.clone(),
        expected_len.clone(),
        is_plain_segment,
    ));
    let mut backup: Option<
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<FetchOutcome>> + Send>>,
    > = None;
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
                            key.range,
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
            if let (Some(manager), Some(session)) = (weak_manager.upgrade(), weak_session.upgrade())
            {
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
                        key.resource_idx,
                        &resource,
                        route_key,
                        key.range,
                        seg.total,
                        &seg.headers,
                        seg.data.clone(),
                        seg.final_url.as_str().to_owned(),
                    );
                }
                if key.range.is_none() && key.resolved_url.is_none() {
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
    if !cache_control_ok || seg.headers.contains_key("set-cookie") || seg.data.len() > MAX_RESOURCE
    {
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
