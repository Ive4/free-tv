use super::*;
use crate::disk_cache::Metadata;
use std::time::Instant;
use url::Url;

const CACHE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Cache(Mutex<State>);

#[derive(Default)]
struct State {
    entries: HashMap<String, Saved>,
    generation: u64,
}

#[derive(Clone)]
struct Saved {
    bytes: Arc<[u8]>,
    meta: Metadata,
    stable: bool,
    public: bool,
    used: Instant,
}

impl Cache {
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
        let entry = state.entries.get_mut(key).map(|entry| {
            entry.used = Instant::now();
            entry.clone()
        });
        (state.generation, entry)
    }

    fn replace(&self, key: String, generation: u64, entry: Option<Saved>) {
        let mut state = self.0.lock().unwrap();
        if state.generation != generation {
            return;
        }
        let entries = &mut state.entries;
        entries.remove(&key);
        let Some(entry) = entry else { return };
        let size = key.len() + entry.bytes.len();
        if size > CACHE_BYTES {
            return;
        }
        let mut used = entries
            .iter()
            .map(|(key, entry)| key.len() + entry.bytes.len())
            .sum::<usize>();
        while !entries.is_empty() && (used + size > CACHE_BYTES || entries.len() >= 128) {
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
    resource: &Resource,
    route: &crate::proxy::Route,
    incoming: &HeaderMap,
) -> Result<Option<Response<Body>>> {
    let (network, revision) = &session.providers[&resource.provider];
    let mut headers = network::headers(&resource.headers)?;
    let Some(target) = network.cache_target(&resource.url, &headers) else {
        return Ok(None);
    };
    let Some(scope) = manager.disk_media_scope(&resource.provider, revision).await else {
        return Ok(None);
    };
    let key = format!(
        "{}:{}",
        resource.provider,
        json!([
            target.as_str(),
            resource.headers,
            scope,
            network.strict(),
            route.cache_key()
        ])
    );
    let cache = &manager.sessions.playlists;
    let (generation, old) = cache.get(&key);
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
        let data = rewrite(
            manager,
            session,
            id,
            resource,
            parse(&entry.bytes)?,
            &target,
            entry.public,
        )?;
        return playlist_response(data, incoming).map(Some);
    }
    headers.insert("cache-control", "no-cache".parse().unwrap());
    let validator = old.as_ref().and_then(|old| old.meta.validator());
    let mut upstream = tokio::time::timeout(
        Duration::from_secs(20),
        network.request_with_validator(
            route,
            &resource.url,
            Method::GET,
            headers,
            None,
            true,
            true,
            network::Queue::Media,
            &session.cancel,
            validator,
        ),
    )
    .await
    .map_err(|_| PluginError::timeout())??;
    let eligible = Network::cacheable_response(&upstream, &target)
        && !upstream.headers().contains_key("set-cookie");
    let status = upstream.status();
    let final_url = upstream.url().clone();
    let (bytes, previous) = if status == StatusCode::NOT_MODIFIED && eligible {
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
            cache.replace(key, generation, None);
        }
        return Ok(Some(
            Response::builder()
                .status(status)
                .body(Body::empty())
                .unwrap(),
        ));
    };
    let text = parse(&bytes)?;
    let stable = is_ended(text);
    let meta = eligible
        .then(|| {
            Metadata::with_ttl(
                upstream.headers(),
                previous.as_ref(),
                0,
                if stable { 86_400_000 } else { 0 },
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
    let data = rewrite(manager, session, id, resource, text, &final_url, public)?;
    if session.cancel.is_cancelled() {
        return Err(PluginError::cancelled());
    }
    cache.replace(
        key,
        generation,
        meta.map(|meta| Saved {
            bytes,
            meta,
            stable,
            public,
            used: Instant::now(),
        }),
    );
    playlist_response(data, incoming).map(Some)
}

fn playlist_response(data: Vec<u8>, incoming: &HeaderMap) -> Result<Response<Body>> {
    let mut response =
        bounded_response(data, "application/vnd.apple.mpegurl", Method::GET, incoming)?;
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    Ok(response)
}

pub(super) fn parse(bytes: &[u8]) -> Result<&str> {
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
    rewrite_hls(text, |raw, kind| {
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
    })
    .map(String::into_bytes)
}
