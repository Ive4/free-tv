//! Bounded, session-local media warmup. No second player and no playback events.
use super::*;
use axum::body::{to_bytes, Bytes};

const BUDGET: usize = 32 * 1024 * 1024;
const GLOBAL_RETAINED: usize = 128 * 1024 * 1024;
const ENTRY_LIMIT: usize = 12 * 1024 * 1024;
pub(super) const PREFIX: usize = 2 * 1024 * 1024;
static ENTRY_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_seq() -> u64 {
    ENTRY_SEQ.fetch_add(1, Ordering::AcqRel) + 1
}

#[derive(Clone)]
struct Entry {
    resource: usize,
    request_url: String,
    headers: HeaderMap,
    data: Bytes,
    start: u64,
    total: u64,
    used: u64,
    policy: (String, bool),
    request_range: Option<String>,
    sticky: bool,
    final_url: Option<String>,
}

pub(crate) struct ProgressiveSeed {
    pub(crate) start: u64,
    pub(crate) total: u64,
    pub(crate) data: Bytes,
    pub(crate) etag: String,
    pub(crate) final_url: String,
    pub(crate) content_type: Option<String>,
}
#[derive(Default)]
pub(super) struct Cache {
    entries: Mutex<Vec<Entry>>,
    pending: tokio::sync::Mutex<()>,
    pub(super) cancel: Mutex<Option<CancellationToken>>,
}
impl Cache {
    pub(super) fn cancel(&self) {
        if let Some(token) = self.cancel.lock().unwrap().take() {
            token.cancel();
        }
    }
}

pub(crate) fn content_range(value: &str) -> Option<(u64, u64, u64)> {
    let (range, total) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, end) = range.split_once('-')?;
    let (start, end, total) = (start.parse().ok()?, end.parse().ok()?, total.parse().ok()?);
    (start <= end && end < total).then_some((start, end, total))
}
fn requested(headers: &HeaderMap, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let Some(raw) = headers.get("range") else {
        return Some((0, total - 1));
    };
    let (start, end) = raw.to_str().ok()?.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let count: u64 = end.parse().ok()?;
        return (count > 0).then_some((total.saturating_sub(count), total - 1));
    }
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        total - 1
    } else {
        end.parse::<u64>().ok()?.min(total - 1)
    };
    (start <= end && start < total).then_some((start, end))
}
fn validator(headers: &HeaderMap) -> Option<&axum::http::HeaderValue> {
    headers
        .get("etag")
        .filter(|v| !v.as_bytes().starts_with(b"W/"))
        .or_else(|| headers.get("last-modified"))
}

#[derive(Clone)]
pub(super) struct CachedEntry {
    pub(super) headers: HeaderMap,
    pub(super) data: Bytes,
    pub(super) start: u64,
    pub(super) total: u64,
    pub(super) final_url: Option<String>,
}

pub(super) fn matching_media_entries(
    session: &Session,
    resource_index: usize,
    route_key: &str,
    strict: bool,
) -> Vec<CachedEntry> {
    let policy = (route_key.to_owned(), strict);
    let mut entries = session.cache.entries.lock().unwrap();
    entries.retain(|e| e.resource != resource_index || e.policy == policy);
    entries
        .iter()
        .filter(|e| e.resource == resource_index)
        .map(|e| CachedEntry {
            headers: e.headers.clone(),
            data: e.data.clone(),
            start: e.start,
            total: e.total,
            final_url: e.final_url.clone(),
        })
        .collect()
}

pub(super) fn has_cached_resource(
    session: &Session,
    resource_index: usize,
    request_url: &str,
    range: Option<(u64, u64)>,
    policy: &(String, bool),
) -> bool {
    let req_range = range.map(|(s, e)| format!("bytes={s}-{e}"));
    let expected_start = range.map_or(0, |(s, _)| s);
    session.cache.entries.lock().unwrap().iter().any(|e| {
        e.resource == resource_index
            && e.request_url == request_url
            && e.request_range == req_range
            && &e.policy == policy
            && e.start == expected_start
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn record_segment(
    manager: &PluginManager,
    session: &Session,
    id: &str,
    resource_index: usize,
    resource: &Resource,
    policy_route: &str,
    range: Option<(u64, u64)>,
    total: u64,
    headers: &HeaderMap,
    data: Bytes,
    final_url: String,
) {
    if !session.is_vod() || data.is_empty() || data.len() > ENTRY_LIMIT {
        return;
    }
    let network = &session.providers[&resource.provider].0;
    let start = range.map_or(0, |(s, _)| s);
    let total = if total == 0 {
        start + data.len() as u64
    } else {
        total
    };
    store(
        manager,
        session,
        id,
        Entry {
            resource: resource_index,
            request_url: resource.url.clone(),
            headers: headers.clone(),
            data,
            start,
            total,
            used: next_seq(),
            policy: (policy_route.to_owned(), network.strict()),
            request_range: range.map(|(s, e)| format!("bytes={s}-{e}")),
            sticky: matches!(resource.kind.as_str(), "key" | "map"),
            final_url: Some(final_url),
        },
    );
}

fn store(manager: &PluginManager, session: &Session, id: &str, entry: Entry) {
    let entry_len = entry.data.len();
    if entry_len == 0 || entry_len > ENTRY_LIMIT {
        return;
    }
    // Bound all retained warm data, including already adopted sessions.
    {
        let all = manager.sessions.sessions.lock().unwrap();
        let mut retained: usize = all
            .values()
            .map(|s| {
                s.cache
                    .entries
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|e| e.data.len())
                    .sum::<usize>()
            })
            .sum();
        if retained + entry_len > GLOBAL_RETAINED {
            let mut candidates: Vec<_> = all
                .iter()
                .filter(|(other_id, other)| {
                    other_id.as_str() != id && !other.cache.entries.lock().unwrap().is_empty()
                })
                .map(|(_, other)| {
                    (
                        other.playback.load(Ordering::Acquire)
                            || (other.background.load(Ordering::Acquire) & 1) == 1,
                        other.last_used.load(Ordering::Acquire),
                        other.clone(),
                    )
                })
                .collect();
            candidates.sort_unstable_by_key(|(active, last_used, _)| (*active, *last_used));
            for (_, _, other) in candidates {
                if retained + entry_len <= GLOBAL_RETAINED {
                    break;
                }
                let mut old = other.cache.entries.lock().unwrap();
                retained = retained.saturating_sub(old.iter().map(|e| e.data.len()).sum::<usize>());
                old.clear();
            }
        }
    }
    let mut entries = session.cache.entries.lock().unwrap();
    entries.retain(|e| {
        !(e.resource == entry.resource
            && e.request_url == entry.request_url
            && e.start == entry.start
            && e.request_range == entry.request_range)
    });
    let mut used: usize = entries.iter().map(|e| e.data.len()).sum();
    while used + entry_len > BUDGET && !entries.is_empty() {
        let victim = entries
            .iter()
            .enumerate()
            .filter(|(_, e)| !e.sticky)
            .min_by_key(|(_, e)| e.used)
            .map(|(idx, _)| idx)
            .or_else(|| {
                entries
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, e)| e.used)
                    .map(|(idx, _)| idx)
            });
        let Some(idx) = victim else { break };
        used = used.saturating_sub(entries.remove(idx).data.len());
    }
    if used + entry_len <= BUDGET {
        entries.push(entry);
    }
}

pub(super) fn record_playlist(
    manager: &PluginManager,
    session: &Session,
    id: &str,
    resource_index: usize,
    resource: &Resource,
    policy_route: &str,
    data: &[u8],
) {
    if !session.is_vod() || data.is_empty() || data.len() > 2 * 1024 * 1024 {
        return;
    }
    let network = &session.providers[&resource.provider].0;
    let mut headers = HeaderMap::new();
    headers.insert(
        "content-type",
        axum::http::HeaderValue::from_static("application/vnd.apple.mpegurl"),
    );
    store(
        manager,
        session,
        id,
        Entry {
            resource: resource_index,
            request_url: resource.url.clone(),
            headers,
            data: Bytes::copy_from_slice(data),
            start: 0,
            total: data.len() as u64,
            used: next_seq(),
            policy: (policy_route.to_owned(), network.strict()),
            request_range: None,
            sticky: true,
            final_url: None,
        },
    );
}

pub(super) fn capture_foreground(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    resource_index: usize,
    resource: &Resource,
    incoming: &HeaderMap,
    response: Response<Body>,
) -> Response<Body> {
    if !session.is_vod() || incoming.contains_key("if-range") || !response.status().is_success() {
        return response;
    }
    let Some(policy_route) = response
        .extensions()
        .get::<network::Egress>()
        .and_then(|egress| egress.path.clone())
    else {
        return response;
    };
    let status = response.status();
    let is_media = resource.kind == "media";
    let is_chunk = matches!(resource.kind.as_str(), "segment" | "key" | "map");
    if !is_media && !is_chunk {
        return response;
    }
    let saved_headers = response.headers().clone();
    let final_url = response
        .extensions()
        .get::<url::Url>()
        .map(|u| u.as_str().to_owned());
    let content_length = saved_headers
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let (start, total, limit, sticky, exact_len) = if is_media {
        if status != StatusCode::PARTIAL_CONTENT || validator(&saved_headers).is_none() {
            return response;
        }
        let Some((start, end, total)) = saved_headers
            .get("content-range")
            .and_then(|v| v.to_str().ok())
            .and_then(content_range)
        else {
            return response;
        };
        let span = end - start + 1;
        if content_length.is_some_and(|len| len != span) {
            return response;
        }
        let limit = span.min(PREFIX as u64) as usize;
        (start, total, limit, start == 0, None)
    } else {
        const CHUNK_LIMIT: usize = ENTRY_LIMIT;
        if status == StatusCode::PARTIAL_CONTENT {
            let Some((start, end, total)) = saved_headers
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(content_range)
            else {
                return response;
            };
            let span = end - start + 1;
            if span > CHUNK_LIMIT as u64 || content_length.is_some_and(|len| len != span) {
                return response;
            }
            (
                start,
                total,
                CHUNK_LIMIT,
                matches!(resource.kind.as_str(), "key" | "map"),
                Some(span as usize),
            )
        } else {
            if content_length.is_some_and(|len| len > CHUNK_LIMIT as u64) {
                return response;
            }
            (
                0,
                content_length.unwrap_or(0),
                CHUNK_LIMIT,
                matches!(resource.kind.as_str(), "key" | "map"),
                content_length.map(|len| len as usize),
            )
        }
    };
    let policy = (
        policy_route,
        session.providers[&resource.provider].0.strict(),
    );
    let request_range = if is_media {
        incoming
            .get("range")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    } else if status == StatusCode::PARTIAL_CONTENT {
        exact_len.map(|len| format!("bytes={start}-{}", start + len as u64 - 1))
    } else {
        None
    };
    let (parts, body) = response.into_parts();
    struct CaptureState {
        stream: axum::body::BodyDataStream,
        manager: Arc<PluginManager>,
        session: Arc<Session>,
        id: String,
        resource: usize,
        request_url: String,
        headers: HeaderMap,
        policy: (String, bool),
        request_range: Option<String>,
        start: u64,
        total: u64,
        limit: usize,
        sticky: bool,
        is_media: bool,
        exact_len: Option<usize>,
        final_url: Option<String>,
        buf: Vec<u8>,
        active: bool,
    }
    let state = CaptureState {
        stream: body.into_data_stream(),
        manager: manager.clone(),
        session: session.clone(),
        id: id.to_owned(),
        resource: resource_index,
        request_url: resource.url.clone(),
        headers: saved_headers,
        policy,
        request_range,
        start,
        total,
        limit,
        sticky,
        is_media,
        exact_len,
        final_url,
        buf: Vec::new(),
        active: true,
    };
    let wrapped = futures_util::stream::try_unfold(state, move |mut state| async move {
        let Some(next) = state.stream.next().await else {
            if state.active
                && !state.session.cancel.is_cancelled()
                && !state.buf.is_empty()
                && state.exact_len.is_none_or(|len| state.buf.len() == len)
                && (!state.is_media || state.buf.len() == state.limit)
            {
                let total = if state.total == 0 {
                    state.buf.len() as u64
                } else {
                    state.total
                };
                store(
                    &state.manager,
                    &state.session,
                    &state.id,
                    Entry {
                        resource: state.resource,
                        request_url: state.request_url.clone(),
                        headers: std::mem::take(&mut state.headers),
                        data: Bytes::from(std::mem::take(&mut state.buf)),
                        start: state.start,
                        total,
                        used: next_seq(),
                        policy: state.policy.clone(),
                        request_range: state.request_range.take(),
                        sticky: state.sticky,
                        final_url: state.final_url.take(),
                    },
                );
            }
            return Ok(None);
        };
        let chunk = match next {
            Ok(bytes) => bytes,
            Err(err) => {
                state.active = false;
                state.buf.clear();
                return Err(err);
            }
        };
        if state.active {
            if state.is_media {
                let need = state.limit.saturating_sub(state.buf.len());
                if need > 0 {
                    state.buf.extend_from_slice(&chunk[..chunk.len().min(need)]);
                }
                if state.buf.len() == state.limit {
                    state.active = false;
                    if !state.session.cancel.is_cancelled() && !state.buf.is_empty() {
                        store(
                            &state.manager,
                            &state.session,
                            &state.id,
                            Entry {
                                resource: state.resource,
                                request_url: state.request_url.clone(),
                                headers: std::mem::take(&mut state.headers),
                                data: Bytes::from(std::mem::take(&mut state.buf)),
                                start: state.start,
                                total: state.total,
                                used: next_seq(),
                                policy: state.policy.clone(),
                                request_range: state.request_range.take(),
                                sticky: state.sticky,
                                final_url: state.final_url.take(),
                            },
                        );
                    } else {
                        state.buf.clear();
                    }
                }
            } else if state.buf.len() + chunk.len() <= state.limit {
                state.buf.extend_from_slice(&chunk);
                if state.exact_len == Some(state.buf.len()) {
                    state.active = false;
                    if !state.session.cancel.is_cancelled() && !state.buf.is_empty() {
                        let data = Bytes::from(std::mem::take(&mut state.buf));
                        let total = if state.total == 0 {
                            data.len() as u64
                        } else {
                            state.total
                        };
                        store(
                            &state.manager,
                            &state.session,
                            &state.id,
                            Entry {
                                resource: state.resource,
                                request_url: state.request_url.clone(),
                                headers: std::mem::take(&mut state.headers),
                                data,
                                start: state.start,
                                total,
                                used: next_seq(),
                                policy: state.policy.clone(),
                                request_range: state.request_range.take(),
                                sticky: state.sticky,
                                final_url: state.final_url.take(),
                            },
                        );
                    } else {
                        state.buf.clear();
                    }
                }
            } else {
                state.active = false;
                state.buf.clear();
            }
        }
        Ok(Some((chunk, state)))
    });
    Response::from_parts(parts, Body::from_stream(wrapped))
}

pub(super) async fn cached(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    resource_index: usize,
    resource: &Resource,
    route: &crate::proxy::Route,
    method: &Method,
    incoming: &HeaderMap,
) -> Result<Option<Response<Body>>> {
    if (*method != Method::GET && *method != Method::HEAD)
        || incoming
            .get("cache-control")
            .is_some_and(|v| v == "no-cache")
    {
        return Ok(None);
    }
    let network = &session.providers[&resource.provider].0;
    let Ok(target) = network
        .target(&resource.url)
        .and_then(|url| network.rewrite_url(url))
    else {
        return Ok(None);
    };
    let Some(route_key) = network.cache_route_key(route, &target).await else {
        return Ok(None);
    };
    // The warmup and first foreground read share completed bytes. Cancellation
    // releases this lock; foreground never waits for another episode's warmup.
    let _pending = tokio::select! {
        _ = session.cancel.cancelled() => return Err(PluginError::cancelled()),
        lock = session.cache.pending.lock() => lock,
    };
    let policy = (route_key, network.strict());
    let entries = {
        let mut entries = session.cache.entries.lock().unwrap();
        entries.retain(|e| {
            e.resource != resource_index || e.request_url != resource.url || e.policy == policy
        });
        entries
            .iter()
            .filter(|entry| entry.resource == resource_index && entry.request_url == resource.url)
            .cloned()
            .collect::<Vec<_>>()
    };
    drop(_pending);
    for entry in entries {
        if let Some(response) = serve_cached_range(
            manager,
            session,
            id,
            resource,
            route,
            method,
            incoming,
            &entry.headers,
            entry.data.clone(),
            entry.start,
            entry.total,
        )
        .await?
        {
            let mut locked = session.cache.entries.lock().unwrap();
            if let Some(hit) = locked.iter_mut().find(|e| {
                e.resource == entry.resource
                    && e.request_url == entry.request_url
                    && e.start == entry.start
                    && e.request_range == entry.request_range
            }) {
                hit.used = next_seq();
            }
            return Ok(Some(response));
        }
    }
    Ok(None)
}

pub(super) async fn serve_cached_range(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    resource: &Resource,
    route: &crate::proxy::Route,
    method: &Method,
    incoming: &HeaderMap,
    saved_headers: &HeaderMap,
    data: Bytes,
    first_byte: u64,
    total: u64,
) -> Result<Option<Response<Body>>> {
    let Some((start, end)) = requested(incoming, total) else {
        return Ok(None);
    };
    if incoming
        .get("if-range")
        .is_some_and(|v| validator(saved_headers) != Some(v))
    {
        return Ok(None);
    }
    let cached_end = first_byte + data.len() as u64;
    if start < first_byte || start >= cached_end {
        return Ok(None);
    }
    let prefix_end = (end + 1).min(cached_end);
    let prefix = data.slice((start - first_byte) as usize..(prefix_end - first_byte) as usize);
    let body = if *method == Method::HEAD {
        Body::empty()
    } else if prefix_end > end {
        Body::from(prefix)
    } else {
        // Splice only a version-checked continuation, never join changed files.
        let Some(version) = validator(saved_headers) else {
            return Ok(None);
        };
        let mut headers = incoming.clone();
        headers.insert(
            "range",
            format!("bytes={prefix_end}-{end}").parse().unwrap(),
        );
        headers.insert("if-range", version.clone());
        let tail = proxy_upstream(
            manager,
            session,
            id,
            None,
            resource.clone(),
            route,
            Method::GET,
            headers,
            MAX_RESOURCE,
        )
        .await?;
        if tail.status() != StatusCode::PARTIAL_CONTENT
            || tail
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(content_range)
                != Some((prefix_end, end, total))
            || validator(tail.headers()) != Some(version)
        {
            return Ok(None);
        }
        Body::from_stream(
            futures_util::stream::once(async move { Ok::<_, axum::Error>(prefix) })
                .chain(tail.into_body().into_data_stream()),
        )
    };
    let partial = incoming.contains_key("range");
    let mut out = Response::builder().status(if partial { 206 } else { 200 });
    for name in ["content-type", "etag", "last-modified"] {
        if let Some(value) = saved_headers.get(name) {
            out = out.header(name, value);
        }
    }
    out = out
        .header("content-length", end - start + 1)
        .header("accept-ranges", "bytes");
    if partial {
        out = out.header("content-range", format!("bytes {start}-{end}/{}", total));
    }
    Ok(Some(out.body(body).unwrap()))
}

impl MediaSessions {
    pub(crate) fn progressive_seeds(&self, session_id: &str, version: u64) -> Vec<ProgressiveSeed> {
        let Some(session) = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .filter(|s| s.version == version && !s.cancel.is_cancelled())
            .cloned()
        else {
            return Vec::new();
        };
        let entries = session.cache.entries.lock().unwrap();
        let mut seeds: Vec<ProgressiveSeed> = entries
            .iter()
            .filter(|e| e.resource == 0 && e.total > 0 && !e.data.is_empty())
            .filter_map(|e| {
                let final_url = e.final_url.clone()?;
                let etag = e
                    .headers
                    .get("etag")
                    .and_then(|v| v.to_str().ok())
                    .filter(|tag| tag.len() >= 2 && tag.starts_with('"') && tag.ends_with('"'))?
                    .to_owned();
                let (range_start, _, range_total) = e
                    .headers
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .and_then(content_range)?;
                if range_start != e.start || range_total != e.total {
                    return None;
                }
                let content_type = e
                    .headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned);
                Some(ProgressiveSeed {
                    start: e.start,
                    total: e.total,
                    data: e.data.clone(),
                    etag,
                    final_url,
                    content_type,
                })
            })
            .collect();
        drop(entries);
        if let Some(buf) = session.progressive_buffers.lock().unwrap().get(&0).cloned() {
            for seed in buf.export_seeds() {
                seeds.retain(|existing| {
                    !(existing.start == seed.start
                        && existing.total == seed.total
                        && existing.data.len() <= seed.data.len())
                });
                seeds.insert(0, seed);
            }
        }
        seeds
    }

    pub(crate) fn segment_seeds(
        &self,
        session_id: &str,
        version: u64,
    ) -> (HashMap<String, (Bytes, String)>, Vec<String>) {
        let Some(session) = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .filter(|s| s.version == version && !s.cancel.is_cancelled())
            .cloned()
        else {
            return (HashMap::new(), Vec::new());
        };
        let resources = session.resources.lock().unwrap().clone();
        let preferred_variants = resources
            .iter()
            .skip(1)
            .filter(|r| r.kind == "playlist")
            .map(|r| r.url.clone())
            .collect();
        let entries = session.cache.entries.lock().unwrap();
        let mut seeds = HashMap::new();
        for entry in entries.iter() {
            if entry.start != 0
                || entry.request_range.is_some()
                || entry.total == 0
                || entry.data.len() as u64 != entry.total
            {
                continue;
            }
            let Some(resource) = resources.get(entry.resource) else {
                continue;
            };
            if entry.request_url != resource.url {
                continue;
            }
            if !matches!(resource.kind.as_str(), "segment" | "key" | "map") {
                continue;
            }
            let mime = entry
                .headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_owned();
            seeds.insert(resource.url.clone(), (entry.data.clone(), mime));
        }
        (seeds, preferred_variants)
    }
}

impl PluginManager {
    pub async fn preload_media(self: &Arc<Self>, id: &str, position: f64) -> Result<Value> {
        let session = self
            .sessions
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| PluginError::new("NOT_FOUND", "媒体会话已释放"))?;
        // One low-priority operation globally; never queue a stale episode.
        let Ok(_gate) = self.sessions.preload_gate.try_lock() else {
            return Ok(json!({"bytes":0}));
        };
        if session.playback.load(Ordering::Acquire) {
            return Ok(json!({"bytes":0}));
        }
        for (owner, (_, revision)) in &session.providers {
            if self.revision(owner).await? != *revision {
                return Err(PluginError::cancelled());
            }
        }
        if session.expires_at.is_some_and(|t| t <= now() + 5000) {
            return Err(PluginError::cancelled());
        }
        let cancel = session.cancel.child_token();
        let _transfer = {
            // Register under the same lock as foreground cancellation. A newly
            // arriving warmup cannot slip past a queued or streaming play request.
            let _sessions = self.sessions.sessions.lock().unwrap();
            if self.sessions.foreground.load(Ordering::Acquire) > 0 {
                return Ok(json!({"bytes":0}));
            }
            let Ok(permit) = MEDIA_TRANSFERS.clone().try_acquire_owned() else {
                return Ok(json!({"bytes":0}));
            };
            session.cache.cancel();
            *session.cache.cancel.lock().unwrap() = Some(cancel.clone());
            permit
        };
        let work = async {
            let root = session
                .resources
                .lock()
                .unwrap()
                .first()
                .cloned()
                .ok_or_else(PluginError::cancelled)?;
            if root.kind == "media" {
                self.warm_resource(
                    &session,
                    id,
                    0,
                    Some(format!("bytes=0-{}", PREFIX - 1)),
                    &cancel,
                )
                .await?;
                // MP4 metadata can live at the end of the file.
                self.warm_resource(&session, id, 0, Some("bytes=-524288".into()), &cancel)
                    .await?;
            } else if root.kind == "playlist" {
                let mut queue = std::collections::VecDeque::from([0usize]);
                let mut visited = std::collections::HashSet::new();
                while let Some(index) = queue.pop_front() {
                    if !visited.insert(index) || visited.len() > 5 {
                        continue;
                    }
                    let bytes = self
                        .warm_resource(&session, id, index, None, &cancel)
                        .await?;
                    let text = std::str::from_utf8(&bytes)
                        .map_err(|_| PluginError::invalid("HLS 清单编码无效"))?;
                    let (playlists, resources) = plan(text, position, false);
                    queue.extend(playlists);
                    for (index, range) in resources {
                        self.warm_resource(&session, id, index, range, &cancel)
                            .await?;
                    }
                }
            }
            Ok::<_, PluginError>(())
        };
        let result = tokio::select! {
            _ = cancel.cancelled() => Err(PluginError::cancelled()),
            value = tokio::time::timeout(Duration::from_secs(15), work) => value.unwrap_or_else(|_| Err(PluginError::timeout())),
        };
        cancel.cancel();
        result?;
        let bytes: usize = session
            .cache
            .entries
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.data.len())
            .sum();
        Ok(json!({"bytes":bytes}))
    }

    async fn warm_resource(
        self: &Arc<Self>,
        session: &Arc<Session>,
        id: &str,
        index: usize,
        range: Option<String>,
        cancel: &CancellationToken,
    ) -> Result<Bytes> {
        if cancel.is_cancelled() || session.playback.load(Ordering::Acquire) {
            return Err(PluginError::cancelled());
        }
        let _pending = tokio::select! { _ = cancel.cancelled() => return Err(PluginError::cancelled()), value = session.cache.pending.lock() => value };
        let r = session
            .resources
            .lock()
            .unwrap()
            .get(index)
            .cloned()
            .ok_or_else(PluginError::cancelled)?;
        let network = &session.providers[&r.provider].0;
        let route = network.proxy_route();
        route.prefer_proxy(r.proxy_hint);
        let target = network
            .target(&r.url)
            .and_then(|url| network.rewrite_url(url))?;
        let Some(route_key) = network.cache_route_key(&route, &target).await else {
            return Err(PluginError::cancelled());
        };
        let policy = (route_key.clone(), network.strict());
        if range.is_some() && r.transforms.get(&r.kind).is_some_and(|v| !v.is_null()) {
            return Err(PluginError::new(
                "UNSUPPORTED",
                "变换后的渐进流不支持有限预取",
            ));
        }
        let used = {
            let mut entries = session.cache.entries.lock().unwrap();
            entries.retain(|e| e.resource != index || e.policy == policy);
            if let Some(entry) = entries
                .iter_mut()
                .find(|e| e.resource == index && e.request_range == range)
            {
                entry.used = next_seq();
                return Ok(entry.data.clone());
            }
            entries.iter().map(|e| e.data.len()).sum::<usize>()
        };
        let limit = BUDGET.saturating_sub(used).min(MAX_RESOURCE);
        if limit == 0 {
            return Err(PluginError::cancelled());
        }
        let mut headers = HeaderMap::new();
        if let Some(range) = &range {
            headers.insert(
                "range",
                range
                    .parse()
                    .map_err(|_| PluginError::invalid("无效预取范围"))?,
            );
        }
        let response = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            value = proxy_upstream(self, session, id, Some(index), r.clone(), &route, Method::GET, headers, limit) => value?,
        };
        let status = response.status();
        if !status.is_success() {
            return Err(PluginError::new("UPSTREAM_ERROR", "预取资源不可用"));
        }
        // A server ignoring a progressive Range must never download the whole movie.
        if range.is_some() && status != StatusCode::PARTIAL_CONTENT {
            return Err(PluginError::new("UNSUPPORTED", "来源不支持有限预取"));
        }
        let actual_route = response
            .extensions()
            .get::<network::Egress>()
            .and_then(|egress| egress.path.as_deref())
            .map(str::to_owned);
        let final_url = response
            .extensions()
            .get::<url::Url>()
            .map(|u| u.as_str().to_owned());
        let headers = response.headers().clone();
        if headers
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok())
            .is_some_and(|n| n > limit)
        {
            return Err(PluginError::new("UNSUPPORTED", "预取资源超过预算"));
        }
        let data = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            bytes = to_bytes(response.into_body(), limit) => bytes.map_err(|_| PluginError::new("UPSTREAM_ERROR", "预取资源超过预算或读取失败"))?,
        };
        let (start, total) = if status == StatusCode::PARTIAL_CONTENT {
            let (start, end, total) = headers
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(content_range)
                .ok_or_else(|| PluginError::invalid("预取范围响应无效"))?;
            if end - start + 1 != data.len() as u64 {
                return Err(PluginError::invalid("预取范围长度无效"));
            }
            (start, total)
        } else {
            (0, data.len() as u64)
        };
        let dynamic = r.kind == "playlist"
            && std::str::from_utf8(&data)
                .is_ok_and(|text| text.contains("#EXTINF:") && !text.contains("#EXT-X-ENDLIST"));
        if !data.is_empty()
            && !dynamic
            && actual_route.as_deref() == Some(route_key.as_str())
        {
            store(
                self,
                session,
                id,
                Entry {
                    resource: index,
                    request_url: r.url.clone(),
                    headers,
                    data: data.clone(),
                    start,
                    total,
                    used: next_seq(),
                    policy,
                    request_range: range,
                    sticky: index == 0 || matches!(r.kind.as_str(), "key" | "map"),
                    final_url,
                },
            );
        }
        Ok(data)
    }
}

// Parse only rewritten local references; no upstream URL or credential crosses IPC.
// Unsupported byte-range playlists are left to normal playback rather than warmed incorrectly.
pub(super) fn plan(
    text: &str,
    position: f64,
    source_check: bool,
) -> (Vec<usize>, Vec<(usize, Option<String>)>) {
    let id = |raw: &str| {
        raw.trim()
            .split('?')
            .next()?
            .rsplit('/')
            .next()?
            .parse::<usize>()
            .ok()
    };
    let uri = regex::Regex::new(r#"URI="([^"]*)""#).unwrap();
    let attr = |line: &str| uri.captures(line).and_then(|c| id(&c[1]));
    let mut playlists = vec![];
    let mut audio = None;
    let mut variant = false;
    let mut resources = vec![];
    let (mut time, mut duration, mut count) = (0.0, 0.0, 0);
    let (mut key, mut map) = (None, None);
    let mut chosen_audio_group: Option<String> = None;
    let group = regex::Regex::new(r#"(?:AUDIO|GROUP-ID)="([^"]*)""#).unwrap();
    for line in text.lines().map(str::trim) {
        if line.starts_with("#EXT-X-STREAM-INF:") && playlists.is_empty() {
            variant = true;
            chosen_audio_group = group.captures(line).map(|c| c[1].to_string());
        } else if !line.starts_with('#') && !line.is_empty() && variant {
            if let Some(index) = id(line) {
                playlists.push(index);
            }
            variant = false;
        }
    }
    if !playlists.is_empty() {
        for line in text
            .lines()
            .map(str::trim)
            .filter(|l| l.starts_with("#EXT-X-MEDIA:") && l.contains("TYPE=AUDIO,"))
        {
            if group.captures(line).map(|c| c[1].to_string()) != chosen_audio_group {
                continue;
            }
            if audio.is_none() || line.contains("DEFAULT=YES") {
                audio = attr(line);
            }
            if line.contains("DEFAULT=YES") {
                break;
            }
        }
        if let Some(audio) = audio {
            playlists.push(audio);
        }
        return (playlists, resources);
    }
    if (!source_check && !text.contains("#EXT-X-ENDLIST")) || text.contains("BYTERANGE") {
        return (vec![], vec![]);
    }
    for line in text.lines().map(str::trim) {
        if line.starts_with("#EXT-X-KEY:") {
            key = attr(line);
        } else if line.starts_with("#EXT-X-MAP:") {
            map = attr(line);
        } else if let Some(value) = line.strip_prefix("#EXTINF:") {
            duration = value
                .split(',')
                .next()
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(0.0);
        } else if !line.starts_with('#') && !line.is_empty() {
            if time + duration > position.max(0.0) && count < if source_check { 1 } else { 2 } {
                for index in [key, map, id(line)].into_iter().flatten() {
                    if !resources.iter().any(|(old, _)| *old == index) {
                        resources.push((index, None));
                    }
                }
                count += 1;
            }
            time += duration;
        }
    }
    (vec![], resources)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn warm_plan_uses_resume_dependencies_and_selected_audio() {
        let (_, parts) = plan("#EXTM3U\n#EXT-X-KEY:URI=\"http://local/1\"\n#EXT-X-MAP:URI=\"http://local/2\"\n#EXTINF:10,\nhttp://local/3\n#EXTINF:10,\nhttp://local/4\n#EXT-X-ENDLIST", 12.0, false);
        assert_eq!(parts, vec![(1, None), (2, None), (4, None)]);
        let (lists, _) = plan("#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",DEFAULT=YES,URI=\"http://local/2\"\n#EXT-X-STREAM-INF:BANDWIDTH=10,AUDIO=\"a\"\nhttp://local/1\n#EXT-X-STREAM-INF:BANDWIDTH=20\nhttp://local/3", 0.0, false);
        assert_eq!(lists, vec![1, 2]);
        assert!(plan("#EXTM3U\n#EXTINF:10,\nhttp://local/1", 0.0, false)
            .1
            .is_empty());
    }
}
