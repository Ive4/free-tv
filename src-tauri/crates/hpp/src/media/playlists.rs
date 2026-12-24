use super::*;
use crate::disk_cache::Metadata;
use url::Url;

const CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Cache(Mutex<State>);

#[derive(Default)]
struct State {
    entries: HashMap<String, Saved>,
    generation: u64,
    seq: u64,
}

#[derive(Clone)]
struct Saved {
    bytes: Arc<[u8]>,
    meta: Metadata,
    stable: bool,
    public: bool,
    via_proxy: bool,
    used: u64,
}

impl Cache {
    pub(super) fn generation(&self) -> u64 {
        self.0.lock().unwrap().generation
    }
    pub(super) fn remove_provider(&self, id: &str) {
        let prefix = format!("{id}:");
        let mut state = self.0.lock().unwrap();
        state.generation = state.generation.wrapping_add(1);
        state.entries.retain(|key, _| !key.starts_with(&prefix));
    }

    pub(super) fn bytes(&self, clear: bool) -> usize {
        let mut state = self.0.lock().unwrap();
        if clear {
            state.generation = state.generation.wrapping_add(1);
            state.entries.clear();
        }
        state
            .entries
            .iter()
            .map(|(key, entry)| key.len() + entry.bytes.len())
            .sum()
    }

    fn get(&self, key: &str) -> (u64, Option<Saved>) {
        let mut state = self.0.lock().unwrap();
        let seq = if state.entries.contains_key(key) {
            state.seq = state.seq.wrapping_add(1);
            Some(state.seq)
        } else {
            None
        };
        let entry = state.entries.get_mut(key).map(|entry| {
            entry.used = seq.unwrap();
            entry.clone()
        });
        (state.generation, entry)
    }

    fn replace(&self, key: String, generation: u64, entry: Option<Saved>) {
        let mut state = self.0.lock().unwrap();
        if state.generation != generation {
            return;
        }
        state.entries.remove(&key);
        let Some(mut entry) = entry else { return };
        let size = key.len() + entry.bytes.len();
        if size > CACHE_BYTES {
            return;
        }
        state.seq = state.seq.wrapping_add(1);
        entry.used = state.seq;
        let entries = &mut state.entries;
        let mut used = entries
            .iter()
            .map(|(key, entry)| key.len() + entry.bytes.len())
            .sum::<usize>();
        while !entries.is_empty() && used + size > CACHE_BYTES {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone())
                .unwrap();
            used -= oldest.len() + entries.remove(&oldest).unwrap().bytes.len();
        }
        entries.insert(key, entry);
    }
}

pub(super) async fn proxy(
    manager: &PluginManager,
    session: &Session,
    id: &str,
    resource_index: usize,
    resource: &mut Resource,
    route: &crate::proxy::Route,
    incoming: &HeaderMap,
) -> Result<Option<Response<Body>>> {
    let (network, revision) = &session.providers[&resource.provider];
    let headers = network::headers(&resource.headers)?;
    let Some(target) = network.cache_target(&resource.url, &headers) else {
        return Ok(None);
    };
    let Some(scope) = manager.disk_media_scope(&resource.provider, revision).await else {
        return Ok(None);
    };
    route.prefer_proxy(resource.proxy_hint);
    let make_key = |route_key: &str| {
        format!(
            "{}:{}",
            resource.provider,
            json!([
                target.as_str(),
                resource.headers,
                scope,
                network.strict(),
                route_key
            ])
        )
    };
    let pre_route_key = network.cache_route_key(route, &target).await;
    let cache = &manager.sessions.playlists;
    let (generation, old) = match pre_route_key.as_deref() {
        Some(rk) => cache.get(&make_key(rk)),
        None => (cache.generation(), None),
    };
    let force = session.version > 1
        || incoming
            .get("cache-control")
            .is_some_and(|value| value == "no-cache");
    if let Some(entry) = old
        .as_ref()
        .filter(|old| old.stable && old.meta.fresh() && !force)
    {
        if session.cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        resource.proxy_hint = Some(entry.via_proxy).or(resource.proxy_hint);
        let parsed_text = parse(&entry.bytes)?;
        let static_playlist = !parsed_text.contains("#EXTINF:") || is_ended(parsed_text);
        let data = rewrite(
            manager,
            session,
            id,
            resource_index,
            resource,
            parsed_text,
            &target,
            entry.public,
        )?;
        if static_playlist {
            if let Some(rk) = pre_route_key.as_deref() {
                super::preload::record_playlist(
                    manager,
                    session,
                    id,
                    resource_index,
                    resource,
                    rk,
                    &data,
                );
            }
        }
        let mut response = playlist_response(data, incoming)?;
        if let Some(rk) = pre_route_key {
            response.extensions_mut().insert(network::Egress {
                path: Some(rk),
                via_proxy: entry.via_proxy,
            });
        }
        return Ok(Some(response));
    }
    let mut request_headers = headers;
    request_headers.insert("cache-control", "no-cache".parse().unwrap());
    let validator = old.as_ref().and_then(|old| old.meta.validator());
    let upstream_url = resource.url.clone();
    let send_upstream = |validator| {
        let request_headers = request_headers.clone();
        let upstream_url = upstream_url.clone();
        async move {
            tokio::time::timeout(
                Duration::from_secs(20),
                network.request_with_validator(
                    route,
                    &upstream_url,
                    Method::GET,
                    request_headers,
                    None,
                    true,
                    true,
                    network::Queue::Media,
                    &session.cancel,
                    validator,
                ),
            )
            .await
            .map_err(|_| PluginError::timeout())?
        }
    };
    let mut upstream = send_upstream(validator).await?;
    let mut egress = upstream.extensions().get::<network::Egress>().cloned();
    super::check_session_egress(
        session,
        resource,
        route,
        upstream.url(),
        upstream.status(),
        egress.as_ref(),
    )?;
    let same_egress = pre_route_key.is_some()
        && egress.as_ref().and_then(|e| e.path.as_deref()) == pre_route_key.as_deref();
    let eligible_304 = Network::cacheable_response(&upstream, &target)
        && !upstream.headers().contains_key("set-cookie");
    if upstream.status() == StatusCode::NOT_MODIFIED && !(eligible_304 && same_egress) {
        upstream = send_upstream(None).await?;
        egress = upstream.extensions().get::<network::Egress>().cloned();
        super::check_session_egress(
            session,
            resource,
            route,
            upstream.url(),
            upstream.status(),
            egress.as_ref(),
        )?;
    }
    let eligible = Network::cacheable_response(&upstream, &target)
        && !upstream.headers().contains_key("set-cookie");
    let status = upstream.status();
    let final_url = upstream.url().clone();
    let actual_key = egress.as_ref().and_then(|e| e.path.as_deref());
    let same_egress = pre_route_key.is_some() && actual_key == pre_route_key.as_deref();
    let (bytes, previous) = if status == StatusCode::NOT_MODIFIED && eligible && same_egress {
        let Some(old) = old else {
            return Err(PluginError::new(
                "UPSTREAM_ERROR",
                "HLS 清单响应缺少可复用的版本",
            ));
        };
        (old.bytes, Some(old.meta))
    } else if status.is_success() {
        let data = super::read_upstream(&mut upstream, &session.cancel, MAX_RESOURCE).await?;
        (Arc::<[u8]>::from(data), None)
    } else {
        if !status.is_server_error() {
            if let Some(rk) = actual_key {
                cache.replace(make_key(rk), generation, None);
            }
        }
        return Ok(Some(
            Response::builder()
                .status(status)
                .body(Body::empty())
                .unwrap(),
        ));
    };
    resource.proxy_hint = egress.as_ref().map(|e| e.via_proxy).or(resource.proxy_hint);
    let text = parse(&bytes)?;
    let stable = is_ended(text);
    let ttl = if stable { u64::MAX } else { 0 };
    let meta = eligible
        .then(|| {
            Metadata::with_ttl(
                upstream.headers(),
                previous.as_ref(),
                ttl,
                ttl,
                false,
            )
        })
        .flatten();
    let public = eligible
        && upstream
            .headers()
            .get_all("cache-control")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(','))
            .all(|directive| {
                let name = directive.split('=').next().unwrap_or("").trim();
                !name.eq_ignore_ascii_case("private") && !name.eq_ignore_ascii_case("no-store")
            });
    let static_playlist = stable || !text.contains("#EXTINF:");
    let data = rewrite(
        manager,
        session,
        id,
        resource_index,
        resource,
        text,
        &final_url,
        public,
    )?;
    if session.cancel.is_cancelled() {
        return Err(PluginError::cancelled());
    }
    if let Some(rk) = actual_key {
        if static_playlist {
            super::preload::record_playlist(
                manager,
                session,
                id,
                resource_index,
                resource,
                rk,
                &data,
            );
        }
        cache.replace(
            make_key(rk),
            generation,
            meta.map(|meta| Saved {
                bytes,
                meta,
                stable,
                public,
                via_proxy: egress.as_ref().is_some_and(|e| e.via_proxy),
                used: 0,
            }),
        );
    }
    let mut response = playlist_response(data, incoming)?;
    if let Some(egress) = egress {
        response.extensions_mut().insert(egress);
    }
    Ok(Some(response))
}

fn playlist_response(data: Vec<u8>, incoming: &HeaderMap) -> Result<Response<Body>> {
    let mut response =
        bounded_response(data, "application/vnd.apple.mpegurl", Method::GET, incoming)?;
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    Ok(response)
}

pub(crate) fn parse(bytes: &[u8]) -> Result<&str> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| PluginError::new("UPSTREAM_CHANGED", "HLS 清单不是 UTF-8"))?;
    if !text.trim_start_matches('\u{feff}').starts_with("#EXTM3U") {
        return Err(PluginError::new("UPSTREAM_CHANGED", "响应不是 HLS 清单"));
    }
    Ok(text)
}

fn is_ended(text: &str) -> bool {
    text.lines().any(|line| line.trim() == "#EXT-X-ENDLIST")
}

pub(super) fn rewrite(
    manager: &PluginManager,
    session: &Session,
    id: &str,
    playlist_index: usize,
    resource: &Resource,
    text: &str,
    final_url: &Url,
    public: bool,
) -> Result<Vec<u8>> {
    let transforms = resource
        .transforms
        .as_object()
        .is_some_and(|value| !value.is_empty());
    let byterange = text.contains("BYTERANGE");
    if transforms && byterange {
        return Err(PluginError::new(
            "UNSUPPORTED",
            "当前版本不支持带字节变换的 HLS BYTERANGE",
        ));
    }
    let network = &session.providers[&resource.provider].0;
    let base = manager.sessions.base.get().unwrap();
    let cache_segments = public
        && !transforms
        && !byterange
        && is_ended(text)
        && !text.contains("#EXT-X-KEY")
        && session
            .refresh_input
            .as_ref()
            .is_some_and(|input| input.method == "media.resolvePlayback");
    let rewritten = rewrite_hls(text, |raw, kind| {
        let url = final_url
            .join(raw)
            .map_err(|_| PluginError::invalid("HLS 子资源 URL 无效"))?;
        network.target(url.as_str())?;
        let index = session.register(Resource {
            url: url.to_string(),
            kind: kind.into(),
            public_lineage: public,
            disk_cache: (cache_segments && kind == "segment").then_some(CacheKind::Video),
            ..resource.clone()
        })?;
        Ok(format!("{base}/hpp/{id}/{index}?v={}", session.version))
    })?;
    if !is_ended(text) {
        if text.contains("#EXTINF:") {
            session.set_accel_note(Some("直播或动态清单未启用预取".into()));
        }
    } else if transforms {
        session.set_accel_note(Some("当前资源启用字节变换，未启用预取".into()));
    } else if session.is_vod() {
        let (entries, has_byterange) = collect_hls_entries(&rewritten);
        if !entries.is_empty() {
            let kind = if has_byterange {
                super::hls_prefetch::PrefetchTrackKind::HlsByterange
            } else {
                super::hls_prefetch::PrefetchTrackKind::Hls
            };
            session
                .hls_prefetch
                .register_track(playlist_index, playlist_index, kind, entries);
        }
    }
    Ok(rewritten.into_bytes())
}

fn parse_hls_byterange(raw: &str, default_offset: Option<u64>) -> Option<(u64, u64)> {
    let raw = raw.trim().trim_matches('"');
    let (len_str, offset_str) = match raw.split_once('@') {
        Some((l, o)) => (l, Some(o)),
        None => (raw, None),
    };
    let len = len_str.parse::<u64>().ok().filter(|&n| n > 0)?;
    let offset = match offset_str {
        Some(o) => o.parse::<u64>().ok()?,
        None => default_offset?,
    };
    let end = offset.checked_add(len - 1)?;
    Some((offset, end))
}

fn collect_hls_entries(rewritten: &str) -> (Vec<super::hls_prefetch::HlsSegmentEntry>, bool) {
    let parse_idx = |raw: &str| {
        raw.trim()
            .split('?')
            .next()?
            .rsplit('/')
            .next()?
            .parse::<usize>()
            .ok()
    };
    let uri = regex::Regex::new(r#"URI="([^"]*)""#).unwrap();
    let byterange_re = regex::Regex::new(r#"BYTERANGE="([^"]*)""#).unwrap();
    let attr = |line: &str| uri.captures(line).and_then(|c| parse_idx(&c[1]));
    let mut entries = Vec::new();
    let mut has_byterange = false;
    let (mut key_dep, mut map_dep) = (None, None);
    let mut pending_byterange: Option<&str> = None;
    let mut last_byterange_res: Option<(usize, u64)> = None;
    let mut next_playlist = false;
    for line in rewritten.lines().map(str::trim) {
        if line.starts_with("#EXT-X-KEY:") {
            key_dep = if line.contains("METHOD=NONE") {
                None
            } else {
                attr(line).map(|resource_idx| super::hls_prefetch::SegmentKey {
                    resource_idx,
                    resolved_url: None,
                    range: None,
                })
            };
        } else if line.starts_with("#EXT-X-MAP:") {
            map_dep = if let Some(resource_idx) = attr(line) {
                let raw_br = byterange_re.captures(line).map(|c| c.get(1).unwrap().as_str());
                let range = if let Some(raw) = raw_br {
                    has_byterange = true;
                    match parse_hls_byterange(raw, Some(0)) {
                        Some(parsed) => Some(parsed),
                        None => {
                            map_dep = None;
                            continue;
                        }
                    }
                } else {
                    None
                };
                Some(super::hls_prefetch::SegmentKey {
                    resource_idx,
                    resolved_url: None,
                    range,
                })
            } else {
                None
            };
        } else if let Some(raw) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            pending_byterange = Some(raw.trim());
        } else if line.starts_with("#EXT-X-STREAM-INF:") {
            next_playlist = true;
        } else if !line.starts_with('#') && !line.is_empty() {
            if next_playlist {
                next_playlist = false;
                pending_byterange = None;
                continue;
            }
            if let Some(resource_idx) = parse_idx(line) {
                let range = if let Some(raw) = pending_byterange.take() {
                    has_byterange = true;
                    let default_offset = last_byterange_res
                        .filter(|&(prev_idx, _)| prev_idx == resource_idx)
                        .map(|(_, prev_end)| prev_end);
                    let Some(parsed) = parse_hls_byterange(raw, default_offset) else {
                        last_byterange_res = None;
                        continue;
                    };
                    last_byterange_res = Some((resource_idx, parsed.1.saturating_add(1)));
                    Some(parsed)
                } else {
                    last_byterange_res = None;
                    None
                };
                entries.push(super::hls_prefetch::HlsSegmentEntry {
                    key: super::hls_prefetch::SegmentKey {
                        resource_idx,
                        resolved_url: None,
                        range,
                    },
                    key_dep: key_dep.clone(),
                    map_dep: map_dep.clone(),
                });
            } else {
                pending_byterange = None;
            }
        }
    }
    (entries, has_byterange)
}
