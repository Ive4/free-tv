use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
    Router,
};
use hghub_hpp::{ipc::dispatch, PluginManager};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[tokio::test]
async fn cache_limits_save_independently_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::open(dir.path().into()).unwrap());
    let get = || ("cache.state".to_owned(), json!({}));
    let (action, params) = get();
    let state = dispatch(&manager, action, params).await.unwrap();
    let mobile = cfg!(any(
        target_os = "android",
        target_os = "ios",
        target_env = "ohos"
    ));
    let (images, video) = if mobile { (480, 512) } else { (992, 3072) };
    assert_eq!(state["images"]["limitMb"], images);
    assert_eq!(state["video"]["limitMb"], video);
    let state = dispatch(
        &manager,
        "cache.set".into(),
        json!({"kind":"video","limitMb":0}),
    )
    .await
    .unwrap();
    assert_eq!(state["video"]["limitMb"], 0);
    assert_eq!(state["images"]["limitMb"], images);
    assert!(dispatch(
        &manager,
        "cache.set".into(),
        json!({"kind":"images","limitMb":-1})
    )
    .await
    .is_err());
    assert!(dispatch(
        &manager,
        "cache.set".into(),
        json!({"kind":"plugins","limitMb":2})
    )
    .await
    .is_err());
    drop(manager);
    let manager = Arc::new(PluginManager::open(dir.path().into()).unwrap());
    let (action, params) = get();
    let state = dispatch(&manager, action, params).await.unwrap();
    assert_eq!(state["video"]["limitMb"], 0);
    assert!(state["plugins"].get("limitMb").is_none());
}

#[derive(Default)]
struct Upstream {
    hits: HashMap<String, usize>,
    validated: HashMap<String, usize>,
    version: usize,
    ranges: Vec<String>,
}

const PLUGIN: &str = r#"
export const meta = { id: "fixture.disk-cache", name: "Cache fixture", version: "1.0.0", protocol: 1, allowInsecureHttp: true };
export default () => ({ media: {
  getDetail() { return { id: "one", title: "one", episodeCount: 12, totalEpisodes: 24, playlists: [{ id: "main", episodes: [{id:"ep1",index:1}] }] }; },
  resolvePlayback() { return { streams: [] }; }
} });
"#;

async fn upstream() -> (String, Arc<Mutex<Upstream>>, tokio::task::JoinHandle<()>) {
    let state = Arc::new(Mutex::new(Upstream::default()));
    let router = Router::new()
        .route(
            "/:name",
            get(
                |State(state): State<Arc<Mutex<Upstream>>>,
                 Path(name): Path<String>,
                 headers: HeaderMap| async move {
                    let mut state = state.lock().unwrap();
                    *state.hits.entry(name.clone()).or_default() += 1;
                    let etag = format!("\"v{}\"", state.version);
                    if headers.contains_key("if-none-match") {
                        *state.validated.entry(name.clone()).or_default() += 1;
                    }
                    if name == "prefix.mp4" {
                        let version = state.version;
                        let bytes = vec![b'a' + version as u8; 2 * 1024 * 1024 + 16];
                        let total = bytes.len();
                        let mut response = axum::http::Response::builder()
                            .header("cache-control", "max-age=60")
                            .header("content-type", "video/mp4")
                            .header("etag", &etag);
                        if let Some(range) =
                            headers.get("range").and_then(|value| value.to_str().ok())
                        {
                            state.ranges.push(range.into());
                            if headers
                                .get("if-range")
                                .is_none_or(|value| value == etag.as_str())
                            {
                                let (start, end) = range
                                    .strip_prefix("bytes=")
                                    .unwrap()
                                    .split_once('-')
                                    .unwrap();
                                let start: usize = start.parse().unwrap();
                                let end = end.parse::<usize>().unwrap_or(total - 1).min(total - 1);
                                response = response.status(206).header(
                                    "content-range",
                                    format!("bytes {start}-{end}/{total}"),
                                );
                                return response
                                    .body(axum::body::Body::from(bytes[start..=end].to_vec()))
                                    .unwrap();
                            }
                        }
                        return response.body(axum::body::Body::from(bytes)).unwrap();
                    }
                    let (cache_control, mime, body) = match name.as_str() {
                        "poster.png" => (
                            "public, max-age=60",
                            "image/png",
                            format!("poster {}", state.version),
                        ),
                        "changing.png" => {
                            ("no-cache", "image/png", format!("poster {}", state.version))
                        }
                        "private.png" => (
                            "no-store",
                            "image/png",
                            format!("private {}", state.version),
                        ),
                        "vod.m3u8" => (
                            "no-cache",
                            "application/vnd.apple.mpegurl",
                            "#EXTM3U\n#EXTINF:4,\nchunk.ts\n#EXT-X-ENDLIST\n".into(),
                        ),
                        "no-store.m3u8" => (
                            "no-cache",
                            "application/vnd.apple.mpegurl",
                            "#EXTM3U\n#EXTINF:4,\nno-store.ts\n#EXT-X-ENDLIST\n".into(),
                        ),
                        "live.m3u8" => (
                            "no-cache",
                            "application/vnd.apple.mpegurl",
                            "#EXTM3U\n#EXTINF:4,\nlive.ts\n".into(),
                        ),
                        "chunk.ts" => ("max-age=60", "video/mp2t", "segment bytes".into()),
                        "no-store.ts" => (
                            "no-store, max-age=60",
                            "video/mp2t",
                            "segment bytes".into(),
                        ),
                        "live.ts" => {
                            ("public, max-age=60", "video/mp2t", "segment bytes".into())
                        }
                        "captions.srt" => (
                            "no-cache",
                            "text/plain",
                            "1\n00:00:00,000 --> 00:00:03,000\nSubtitle\n".into(),
                        ),
                        "count.json" => (
                            "public, max-age=60",
                            "application/json",
                            json!({ "count": 12 + state.version }).to_string(),
                        ),
                        _ => (
                            "no-cache",
                            "text/javascript",
                            PLUGIN.replace("1.0.0", &format!("1.0.{}", state.version)),
                        ),
                    };
                    let common = [
                        ("cache-control", cache_control.to_owned()),
                        ("etag", etag.clone()),
                        ("content-type", mime.to_owned()),
                    ];
                    if headers
                        .get("if-none-match")
                        .is_some_and(|value| value == etag.as_str())
                    {
                        return (StatusCode::NOT_MODIFIED, common, String::new()).into_response();
                    }
                    (StatusCode::OK, common, body).into_response()
                },
            ),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, state, server)
}

#[tokio::test]
async fn series_details_keep_episode_counts_across_restarts_and_can_be_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let open = || Arc::new(PluginManager::open(dir.path().into()).unwrap());
    let manager = open();
    manager
        .import_code(PLUGIN.into(), None, false)
        .await
        .unwrap();
    let params =
        || json!({"id":"fixture.disk-cache","method":"media.getDetail","args":{"id":"one"}});
    let mut request = params();
    request["requestId"] = json!(uuid::Uuid::new_v4().to_string());
    request["saveSnapshot"] = json!(true);
    dispatch(&manager, "call".into(), request).await.unwrap();
    drop(manager);
    let manager = open();
    let saved = dispatch(&manager, "content.snapshot".into(), params())
        .await
        .unwrap();
    assert_eq!(saved["episodeCount"], 12);
    assert_eq!(saved["totalEpisodes"], 24);
    assert_eq!(saved["playlists"][0]["episodes"][0]["id"], "ep1");
    dispatch(&manager, "cache.clear".into(), json!({"kind":"content"}))
        .await
        .unwrap();
    assert_eq!(
        dispatch(&manager, "content.snapshot".into(), params())
            .await
            .unwrap(),
        Value::Null
    );
}

#[tokio::test]
async fn homepage_catalog_snapshot_survives_a_restart_and_a_different_category() {
    let dir = tempfile::tempdir().unwrap();
    let open = || Arc::new(PluginManager::open(dir.path().into()).unwrap());
    let manager = open();
    let code = PLUGIN.replace("({ media:", r#"({ catalog: {
      getCategories() { return [{ id: "new", label: "New" }]; },
      list({ categoryId }) { return { items: [{ id: categoryId, title: categoryId, entryEpisodeId: "ep1" }] }; }
    }, media:"#);
    manager.import_code(code, None, false).await.unwrap();
    let read = |category, scope| json!({
        "id":"fixture.disk-cache", "method":"catalog.list", "args":{"categoryId":category,"limit":20},
        "requestId":uuid::Uuid::new_v4().to_string(), "saveSnapshot":scope
    });
    dispatch(&manager, "call".into(), read("previous", json!("home"))).await.unwrap();
    drop(manager);
    let manager = open();
    assert_eq!(manager.list().await[0].status, "unloaded");
    let preview = || json!({"id":"fixture.disk-cache","method":"catalog.list","args":"home"});
    let saved = dispatch(&manager, "content.snapshot".into(), preview()).await.unwrap();
    assert_eq!(saved["items"][0], json!({"id":"previous","title":"previous"}));

    dispatch(&manager, "call".into(), read("new", json!("home"))).await.unwrap();
    dispatch(&manager, "call".into(), read("browsed", json!(true))).await.unwrap();
    let saved = dispatch(&manager, "content.snapshot".into(), preview()).await.unwrap();
    assert_eq!(saved["items"][0]["title"], "new");
    dispatch(&manager, "cache.clear".into(), json!({"kind":"content"})).await.unwrap();
    assert_eq!(dispatch(&manager, "content.snapshot".into(), preview()).await.unwrap(), Value::Null);
}

#[tokio::test]
async fn refreshed_details_replace_a_snapshot_and_no_store_data_stays_in_memory() {
    let (base, state, server) = upstream().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let code = PLUGIN.replace("getDetail()", "async getDetail({id})")
        .replace("export default ()", "export default (hg)")
        .replace("getDetail({id}) { return", &format!(
            "getDetail({{id}}) {{ const response = await hg.http.fetch({{url:'{base}/' + (id==='private'?'private.png':'count.json')}}); return"
        )).replace("episodeCount: 12", "episodeCount: id==='private'?9:JSON.parse(response.data).count");
    manager.import_code(code, None, false).await.unwrap();
    let get =
        |id: &str| json!({"id":"fixture.disk-cache","method":"media.getDetail","args":{"id":id}});
    for (id, version, fresh) in [("one", 0, false), ("one", 1, true), ("private", 1, false)] {
        state.lock().unwrap().version = version;
        let mut request = get(id);
        request["requestId"] = json!(uuid::Uuid::new_v4().to_string());
        request["saveSnapshot"] = json!(true);
        request["refreshHttp"] = json!(fresh);
        dispatch(&manager, "call".into(), request).await.unwrap();
    }
    let snapshot = dispatch(&manager, "content.snapshot".into(), get("one"))
        .await
        .unwrap();
    assert_eq!(snapshot["episodeCount"], 13);
    assert_eq!(state.lock().unwrap().validated["count.json"], 1);
    assert_eq!(
        dispatch(&manager, "content.snapshot".into(), get("private"))
            .await
            .unwrap(),
        Value::Null
    );
    server.abort();
}

#[tokio::test]
async fn artwork_parameters_are_keyed_and_signed_urls_stay_session_local() {
    let (base, state, server) = upstream().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    manager
        .import_code(PLUGIN.into(), None, false)
        .await
        .unwrap();
    let client = reqwest::Client::new();
    for _ in 0..2 {
        let images = [
            "?w=200&format=webp",
            "?w=400&format=webp",
            "?w=200&signature=one",
        ]
        .map(|query| format!("{base}/poster.png{query}"));
        let listing = dispatch(
            &manager,
            "assets.prepare".into(),
            json!({"id":"fixture.disk-cache","assets":images,"cacheArtwork":true}),
        )
        .await
        .unwrap();
        for url in listing["urls"].as_array().unwrap() {
            assert_eq!(
                client
                    .get(url.as_str().unwrap())
                    .send()
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap(),
                "poster 0"
            );
        }
        manager
            .sessions
            .release(listing["sessionId"].as_str().unwrap());
    }
    assert_eq!(state.lock().unwrap().hits["poster.png"], 4);
    server.abort();
}

#[tokio::test]
async fn replay_reuses_mp4_prefix_and_converted_subtitle_without_mixing_versions() {
    let (base, state, server) = upstream().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let plugin = PLUGIN.replace("resolvePlayback() { return { streams: [] }; }", &format!(
        "resolvePlayback() {{ return {{streams:[{{url:'{base}/prefix.mp4',format:'progressive'}}],subtitles:[{{url:'{base}/captions.srt',format:'srt'}}]}}; }}"
    ));
    manager.import_code(plugin, None, false).await.unwrap();
    let client = reqwest::Client::new();
    for version in [0, 0, 1] {
        state.lock().unwrap().version = version;
        let prepared = manager
            .prepare_media(
                "fixture.disk-cache",
                json!({"mediaId":"one","episodeId":"ep1"}),
                0,
                None,
                uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
        let bytes = client
            .get(&prepared.url)
            .header("range", "bytes=0-")
            .send()
            .await
            .unwrap();
        assert_eq!(bytes.status(), 206);
        let bytes = bytes.bytes().await.unwrap();
        assert_eq!(bytes.len(), 2 * 1024 * 1024 + 16);
        assert!(bytes.iter().all(|&byte| byte == b'a' + version as u8));
        let cache = dispatch(&manager, "cache.state".into(), json!({}))
            .await
            .unwrap();
        assert!(
            cache["video"]["usedBytes"].as_u64().unwrap() >= 2 * 1024 * 1024,
            "MP4 prefix missing from disk cache: {cache}"
        );
        let subtitle = client
            .get(prepared.playback["subtitles"][0]["url"].as_str().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(
            subtitle.headers()["content-type"],
            "text/vtt; charset=utf-8"
        );
        assert!(subtitle.text().await.unwrap().starts_with("WEBVTT"));
        manager.sessions.release(&prepared.session_id);
    }
    let state = state.lock().unwrap();
    assert_eq!(
        state.ranges,
        [
            "bytes=0-",
            "bytes=2097152-2097167",
            "bytes=2097152-2097167",
            "bytes=0-"
        ]
    );
    assert_eq!(state.validated["captions.srt"], 2);
    server.abort();
}

#[tokio::test]
async fn clear_cache_preserves_download_and_active_session() {
    let (base, _, server) = upstream().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let plugin = PLUGIN.replace("resolvePlayback() { return { streams: [] }; }", &format!(
        "resolvePlayback() {{ return {{streams:[{{url:'{base}/prefix.mp4',format:'progressive'}}],subtitles:[{{url:'{base}/captions.srt',format:'srt'}}]}}; }}"
    ));
    manager.import_code(plugin, None, false).await.unwrap();
    let prepared = manager.prepare_media(
        "fixture.disk-cache", json!({"mediaId":"one","episodeId":"ep1","reason":"play"}),
        0, None, uuid::Uuid::new_v4().to_string(),
    ).await.unwrap();
    let job = dispatch(&manager, "download.add".into(), json!({
        "sessionId":prepared.session_id,"version":prepared.version,"title":"离线夹具"
    })).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let downloads = dispatch(&manager, "download.list".into(), json!({})).await.unwrap();
            assert_ne!(downloads[0]["state"], "failed", "{downloads}");
            if downloads[0]["state"] == "complete" { break; }
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        }
    }).await.unwrap();
    let client = reqwest::Client::new();
    let subtitle_url = prepared.playback["subtitles"][0]["url"].as_str().unwrap();
    let subtitle = client.get(subtitle_url).send().await.unwrap().text().await.unwrap();
    let active = client.get(&prepared.url).header("range", "bytes=0-").send().await.unwrap();
    assert_eq!(active.status(), 206);
    let before = dispatch(&manager, "cache.state".into(), json!({})).await.unwrap();
    assert!(before["subtitles"]["usedBytes"].as_u64().is_some_and(|size| size > 0));
    assert!(before["downloads"]["usedBytes"].as_u64().is_some_and(|size| size >= 2 * 1024 * 1024));
    let cleared = dispatch(&manager, "cache.clear".into(), json!({"kind":"subtitles"})).await.unwrap();
    assert_eq!(cleared["subtitles"]["usedBytes"], 0);
    let cleared = dispatch(&manager, "cache.clear".into(), json!({"kind":"video"})).await.unwrap();
    assert_eq!(cleared["video"]["usedBytes"], 0);
    assert_eq!(cleared["downloads"], before["downloads"]);
    let bytes = active.bytes().await.unwrap();
    assert_eq!(bytes.len(), 2 * 1024 * 1024 + 16);
    assert_eq!(client.get(subtitle_url).send().await.unwrap().text().await.unwrap(), subtitle);
    server.abort();
    let offline = dispatch(&manager, "download.open".into(), json!({"id":job["id"]})).await.unwrap();
    assert_eq!(client.get(offline["url"].as_str().unwrap()).send().await.unwrap().bytes().await.unwrap(), bytes);
}

#[tokio::test]
async fn existing_subtitle_files_are_counted_after_upgrade() {
    let root = tempfile::tempdir().unwrap();
    let video = root.path().join(".cache/video");
    std::fs::create_dir_all(&video).unwrap();
    let name = format!("{}-{}", "a".repeat(64), "b".repeat(64));
    let bytes = b"{\"headers\":{\"content-type\":\"text/vtt; charset=utf-8\"},\"fresh_until\":0}\nWEBVTT\n";
    std::fs::write(video.join(&name), bytes).unwrap();
    for _ in 0..2 {
        let manager = Arc::new(PluginManager::open(root.path().into()).unwrap());
        let state = dispatch(&manager, "cache.state".into(), json!({})).await.unwrap();
        assert_eq!(state["video"]["usedBytes"], 0);
        assert_eq!(state["subtitles"]["usedBytes"], bytes.len());
    }
    assert_eq!(std::fs::read(root.path().join(".cache/subtitles").join(name)).unwrap(), bytes);
}

async fn read_images(manager: &Arc<PluginManager>, base: &str) -> Vec<String> {
    let images: Vec<_> = ["poster.png", "changing.png", "private.png"]
        .into_iter()
        .map(|name| format!("{base}/{name}"))
        .collect();
    let assets = dispatch(
        manager,
        "assets.prepare".into(),
        json!({"id":"fixture.disk-cache","assets":images,"cacheArtwork":true}),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let mut bodies = Vec::new();
    for url in assets["urls"].as_array().unwrap() {
        bodies.push(
            client
                .get(url.as_str().unwrap())
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .text()
                .await
                .unwrap(),
        );
    }
    manager
        .sessions
        .release(assets["sessionId"].as_str().unwrap());
    bodies
}

#[tokio::test]
async fn poster_cache_survives_restart_and_revalidates_changed_content() {
    let (base, state, server) = upstream().await;
    let dir = tempfile::tempdir().unwrap();
    let open = || Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let manager = open();
    manager
        .import_code(PLUGIN.into(), None, false)
        .await
        .unwrap();
    assert_eq!(
        read_images(&manager, &base).await,
        ["poster 0", "poster 0", "private 0"]
    );
    drop(manager);
    let manager = open();
    assert_eq!(
        read_images(&manager, &base).await,
        ["poster 0", "poster 0", "private 0"]
    );
    state.lock().unwrap().version = 1;
    assert_eq!(
        read_images(&manager, &base).await,
        ["poster 0", "poster 1", "private 1"]
    );
    {
        let stats = state.lock().unwrap();
        assert_eq!(stats.hits["poster.png"], 1);
        assert_eq!(stats.validated["changing.png"], 2);
        assert_eq!(stats.hits["private.png"], 3);
    }
    let clear = dispatch(&manager, "cache.clear".into(), json!({"kind":"images"}))
        .await
        .unwrap();
    assert_eq!(clear["images"]["usedBytes"], 0);
    assert_eq!(read_images(&manager, &base).await[0], "poster 1");
    server.abort();
}

#[tokio::test]
async fn plugin_update_check_uses_cached_bytes_after_304() {
    let (base, state, server) = upstream().await;
    let dir = tempfile::tempdir().unwrap();
    let open = || Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let params = || json!({"kind":"auto","locations":[format!("{base}/plugin.js")],"requestId":uuid::Uuid::new_v4().to_string()});
    let first = dispatch(&open(), "distribution.preview".into(), params())
        .await
        .unwrap();
    assert_eq!(first["items"][0]["version"], "1.0.0");
    let cache_file = std::fs::read_dir(dir.path().join(".cache/plugins"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let saved = std::fs::read(cache_file.path()).unwrap();
    let delimiter = saved.iter().position(|byte| *byte == b'\n').unwrap();
    assert!(saved[delimiter + 1..].starts_with(&[0x1f, 0x8b]));
    let second = dispatch(&open(), "distribution.preview".into(), params())
        .await
        .unwrap();
    assert_eq!(second["items"][0]["version"], "1.0.0");
    state.lock().unwrap().version = 1;
    let changed = dispatch(&open(), "distribution.preview".into(), params())
        .await
        .unwrap();
    assert_eq!(changed["items"][0]["version"], "1.0.1");
    assert_eq!(state.lock().unwrap().validated["plugin.js"], 2);
    let manager = open();
    let state = dispatch(&manager, "cache.clear".into(), json!({"kind":"plugins"}))
        .await
        .unwrap();
    assert_eq!(state["plugins"]["usedBytes"], 0);
    assert!(std::fs::read_dir(dir.path().join(".cache/plugins"))
        .unwrap()
        .next()
        .is_none());
    server.abort();
}

#[tokio::test]
async fn hls_keeps_raw_playlist_validators_separate_from_video_data() {
    let (base, state, server) = upstream().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let plugin = PLUGIN.replace("resolvePlayback() { return { streams: [] }; }", &format!(
        "resolvePlayback({{mediaId}}) {{ return {{streams:[{{url:'{base}/'+mediaId+'.m3u8',format:'hls'}}]}}; }}"
    ));
    manager.import_code(plugin, None, false).await.unwrap();
    let client = reqwest::Client::new();
    for id in ["live", "live", "no-store", "no-store", "vod", "vod"] {
        let playback = manager
            .prepare_media(
                "fixture.disk-cache",
                json!({"mediaId":id,"episodeId":"one"}),
                0,
                None,
                uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
        let playlist = client
            .get(&playback.url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        let segment = playlist
            .lines()
            .find(|line| line.starts_with("http://"))
            .unwrap();
        assert!(segment.contains(&playback.session_id));
        let bytes = client
            .get(segment)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(bytes, "segment bytes");
        let cache = dispatch(&manager, "cache.state".into(), json!({}))
            .await
            .unwrap();
        let used = cache["video"]["usedBytes"].as_u64().unwrap();
        if id == "vod" {
            assert!(
                used >= bytes.len() as u64,
                "HLS segment missing from disk cache: {cache}"
            );
        } else {
            assert_eq!(used, 0, "{id} segment was written to disk");
        }
        manager.sessions.release(&playback.session_id);
    }
    let state = state.lock().unwrap();
    assert_eq!(state.validated["vod.m3u8"], 1);
    assert_eq!(state.validated["live.m3u8"], 1);
    assert_eq!(state.hits["chunk.ts"], 1);
    assert_eq!(state.hits["live.ts"], 2);
    assert_eq!(state.hits["no-store.ts"], 2);
    server.abort();
}

#[tokio::test]
async fn search_and_detail_snapshots_report_freshness_and_isolate_private_sources() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().fallback(|uri: axum::http::Uri| async move {
                match uri.path() {
                    "/public.json" => (
                        StatusCode::OK,
                        [("cache-control", "public, max-age=60")],
                        r#"{"title":"公开搜索结果"}"#,
                    )
                        .into_response(),
                    "/private.json" => (
                        StatusCode::OK,
                        [("cache-control", "no-store")],
                        r#"{"title":"隐私搜索结果"}"#,
                    )
                        .into_response(),
                    _ => StatusCode::NOT_FOUND.into_response(),
                }
            }),
        )
        .await
        .unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let open = || Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let manager = open();
    let public_code = format!(
        r#"
        export const meta = {{id:'fixture.snap-public',name:'Snap',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
        export default hg => ({{
            search: {{
                async search({{query, cursor}}) {{
                    const r = await hg.http.fetch({{url: `{base}/${{query==='private'?'private.json':'public.json'}}`}});
                    const data = JSON.parse(r.data);
                    return {{items:[{{id: cursor || 'item-1', title: data.title}}], next: cursor ? null : 'page2'}};
                }},
                trending() {{ return ['热门一', '热门二']; }},
                getFilters() {{ return [{{id:'year', label:'年份', options:[{{id:'2026', label:'2026'}}]}}]; }}
            }},
            media: {{
                getDetail({{id}}) {{ return {{id, title:'详情页 '+id, playlists:[{{id:'main', episodes:[{{id:'ep1', index:1}}]}}]}}; }},
                resolvePlayback() {{ return {{streams:[]}}; }}
            }}
        }});
        "#
    );
    let auth_code = r#"
        export const meta = {id:'fixture.snap-auth',name:'AuthSnap',version:'1.0.0',protocol:1};
        export default () => ({
            auth: { getMethods() { return []; }, submit() { return {}; }, getProfile() { return null; }, logout() {} },
            search: { search() { return {items:[{id:'a1',title:'私有'}]}; } },
            media: { getDetail({id}) { return {id,title:'私有详情',playlists:[{id:'main',episodes:[{id:'ep1',index:1}]}]}; }, resolvePlayback() { return {streams:[]}; } }
        });
    "#;
    manager.import_code(public_code, None, false).await.unwrap();
    manager.import_code(auth_code.into(), None, false).await.unwrap();

    for (id, method, args) in [
        ("fixture.snap-public", "media.getDetail", json!({"id":"m1"})),
        ("fixture.snap-public", "search.search", json!({"query":"public","filters":{},"limit":40})),
        ("fixture.snap-public", "search.search", json!({"query":"public","filters":{},"cursor":"page2","limit":40})),
        ("fixture.snap-public", "search.search", json!({"query":"private","filters":{},"limit":40})),
        ("fixture.snap-public", "search.trending", json!({})),
        ("fixture.snap-public", "search.getFilters", json!({})),
        ("fixture.snap-auth", "search.search", json!({"query":"auth","filters":{},"limit":40})),
        ("fixture.snap-auth", "media.getDetail", json!({"id":"m1"})),
    ] {
        dispatch(
            &manager,
            "call".into(),
            json!({"id":id,"method":method,"args":args,"requestId":uuid::Uuid::new_v4().to_string(),"saveSnapshot":true}),
        )
        .await
        .unwrap();
    }

    drop(manager);
    let manager = open();

    let detail = dispatch(&manager, "content.snapshot".into(), json!({"id":"fixture.snap-public","method":"media.getDetail","args":{"id":"m1"},"withMeta":true})).await.unwrap();
    assert_eq!(detail["fresh"], true);
    assert_eq!(detail["value"]["title"], "详情页 m1");

    let search = dispatch(&manager, "content.snapshot".into(), json!({"id":"fixture.snap-public","method":"search.search","args":{"query":"public","filters":{},"limit":40},"withMeta":true})).await.unwrap();
    assert_eq!(search["fresh"], true);
    assert_eq!(search["value"]["items"][0]["title"], "公开搜索结果");

    let trending = dispatch(&manager, "content.snapshot".into(), json!({"id":"fixture.snap-public","method":"search.trending","args":{},"withMeta":true})).await.unwrap();
    assert_eq!(trending["fresh"], true);
    assert_eq!(trending["value"], json!(["热门一", "热门二"]));

    let filters = dispatch(&manager, "content.snapshot".into(), json!({"id":"fixture.snap-public","method":"search.getFilters","args":{},"withMeta":true})).await.unwrap();
    assert_eq!(filters["fresh"], true);
    assert_eq!(filters["value"][0]["id"], "year");

    // Paginated search, no-store upstream response, and auth.* plugin must not produce disk snapshots.
    assert_eq!(dispatch(&manager, "content.snapshot".into(), json!({"id":"fixture.snap-public","method":"search.search","args":{"query":"public","filters":{},"cursor":"page2","limit":40},"withMeta":true})).await.unwrap(), Value::Null);
    assert_eq!(dispatch(&manager, "content.snapshot".into(), json!({"id":"fixture.snap-public","method":"search.search","args":{"query":"private","filters":{},"limit":40},"withMeta":true})).await.unwrap(), Value::Null);
    assert_eq!(dispatch(&manager, "content.snapshot".into(), json!({"id":"fixture.snap-auth","method":"search.search","args":{"query":"auth","filters":{},"limit":40},"withMeta":true})).await.unwrap(), Value::Null);
    assert_eq!(dispatch(&manager, "content.snapshot".into(), json!({"id":"fixture.snap-auth","method":"media.getDetail","args":{"id":"m1"},"withMeta":true})).await.unwrap(), Value::Null);

    dispatch(&manager, "cache.clear".into(), json!({"kind":"content"})).await.unwrap();
    assert_eq!(dispatch(&manager, "content.snapshot".into(), json!({"id":"fixture.snap-public","method":"media.getDetail","args":{"id":"m1"},"withMeta":true})).await.unwrap(), Value::Null);
    assert_eq!(dispatch(&manager, "content.snapshot".into(), json!({"id":"fixture.snap-public","method":"search.search","args":{"query":"public","filters":{},"limit":40},"withMeta":true})).await.unwrap(), Value::Null);
    server.abort();
}

#[tokio::test]
async fn headerless_vod_media_and_legacy_zero_ttl_snapshots_reuse_cache() {
    let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let hit_map = hits.clone();
    let router = Router::new().fallback(move |uri: axum::http::Uri| {
        let hit_map = hit_map.clone();
        async move {
            let path = uri.path().trim_start_matches('/').to_owned();
            *hit_map.lock().unwrap().entry(path.clone()).or_default() += 1;
            match path.as_str() {
                "headerless.m3u8" => (
                    StatusCode::OK,
                    [("content-type", "application/vnd.apple.mpegurl")],
                    "#EXTM3U\n#EXTINF:4,\nheaderless.ts\n#EXT-X-ENDLIST\n",
                )
                    .into_response(),
                "headerless.ts" => (
                    StatusCode::OK,
                    [("content-type", "video/mp2t")],
                    "headerless-seg",
                )
                    .into_response(),
                "headerless.srt" => (
                    StatusCode::OK,
                    [("content-type", "text/plain")],
                    "1\n00:00:00,000 --> 00:00:03,000\nSub\n",
                )
                    .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let open = || Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let mut manager = Some(open());
    let plugin = PLUGIN.replace(
        "resolvePlayback() { return { streams: [] }; }",
        &format!(
            "resolvePlayback() {{ return {{streams:[{{url:'{base}/headerless.m3u8',format:'hls'}}],subtitles:[{{url:'{base}/headerless.srt',format:'srt'}}]}}; }}"
        ),
    );
    manager
        .as_ref()
        .unwrap()
        .import_code(plugin, None, false)
        .await
        .unwrap();
    let client = reqwest::Client::new();

    for round in 0..3 {
        let mgr = if round == 2 {
            manager = None;
            open()
        } else {
            manager.as_ref().unwrap().clone()
        };
        let playback = mgr
            .prepare_media(
                "fixture.disk-cache",
                json!({"mediaId":"one","episodeId":"ep1","reason":"play"}),
                0,
                None,
                uuid::Uuid::new_v4().to_string(),
            )
            .await
            .unwrap();
        let playlist = client
            .get(&playback.url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        let seg = playlist
            .lines()
            .find(|line| line.starts_with("http://"))
            .unwrap();
        assert_eq!(
            client.get(seg).send().await.unwrap().text().await.unwrap(),
            "headerless-seg"
        );
        let sub_url = playback.playback["subtitles"][0]["url"].as_str().unwrap();
        assert!(client
            .get(sub_url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap()
            .starts_with("WEBVTT"));
        mgr.sessions.release(&playback.session_id);
        if round == 2 {
            let counts = hits.lock().unwrap();
            assert_eq!(counts["headerless.m3u8"], 2);
            assert_eq!(counts["headerless.ts"], 1);
            assert_eq!(counts["headerless.srt"], 1);

            // Rewriting an existing snapshot file's fresh_until to 0 still reports fresh: true.
            let mut detail_req = json!({"id":"fixture.disk-cache","method":"media.getDetail","args":{"id":"one"}});
            detail_req["requestId"] = json!(uuid::Uuid::new_v4().to_string());
            detail_req["saveSnapshot"] = json!(true);
            dispatch(&mgr, "call".into(), detail_req).await.unwrap();
            drop(mgr);

            for file in std::fs::read_dir(dir.path().join(".cache/content")).unwrap() {
                let path = file.unwrap().path();
                let raw = std::fs::read(&path).unwrap();
                let split = raw.iter().position(|b| *b == b'\n').unwrap();
                let mut meta: Value = serde_json::from_slice(&raw[..split]).unwrap();
                meta["fresh_until"] = json!(0);
                let mut updated = serde_json::to_vec(&meta).unwrap();
                updated.push(b'\n');
                updated.extend_from_slice(&raw[split + 1..]);
                std::fs::write(&path, updated).unwrap();
            }
            let reopened = open();
            let snap = dispatch(
                &reopened,
                "content.snapshot".into(),
                json!({"id":"fixture.disk-cache","method":"media.getDetail","args":{"id":"one"},"withMeta":true}),
            )
            .await
            .unwrap();
            assert_eq!(snap["fresh"], true);
            assert_eq!(snap["value"]["title"], "one");
            break;
        }
    }
    server.abort();
}

#[tokio::test]
async fn redirected_public_artwork_is_cached_while_signed_and_tainted_redirects_skip_cache() {
    use axum::body::Body;
    let hits = Arc::new(Mutex::new(std::collections::HashMap::<String, usize>::new()));
    let hits_state = hits.clone();
    let router = Router::new().route(
        "/:name",
        get(move |Path(name): Path<String>| {
            let hits = hits_state.clone();
            async move {
                *hits.lock().unwrap().entry(name.clone()).or_default() += 1;
                match name.as_str() {
                    "redir-ok" => axum::http::Response::builder()
                        .status(StatusCode::FOUND)
                        .header("location", "/final-ok.png")
                        .body(Body::empty())
                        .unwrap(),
                    "redir-signed" => axum::http::Response::builder()
                        .status(StatusCode::FOUND)
                        .header("location", "/final-signed.png?signature=secret")
                        .body(Body::empty())
                        .unwrap(),
                    "redir-tainted" => axum::http::Response::builder()
                        .status(StatusCode::FOUND)
                        .header("cache-control", "no-store")
                        .header("location", "/final-tainted.png")
                        .body(Body::empty())
                        .unwrap(),
                    _ => axum::http::Response::builder()
                        .status(StatusCode::OK)
                        .header("cache-control", "public, max-age=60")
                        .header("content-type", "image/png")
                        .body(Body::from(b"\x89PNG\r\n\x1a\nredir-img".as_slice()))
                        .unwrap(),
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    manager.import_code(PLUGIN.into(), None, false).await.unwrap();

    let fetch_all = |mgr: Arc<PluginManager>| {
        let base = base.clone();
        async move {
            let urls: Vec<_> = ["redir-ok", "redir-signed", "redir-tainted"]
                .into_iter()
                .map(|p| format!("{base}/{p}"))
                .collect();
            let assets = dispatch(
                &mgr,
                "assets.prepare".into(),
                json!({"id":"fixture.disk-cache","assets":urls,"cacheArtwork":true}),
            )
            .await
            .unwrap();
            let client = reqwest::Client::new();
            for url in assets["urls"].as_array().unwrap() {
                client
                    .get(url.as_str().unwrap())
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .bytes()
                    .await
                    .unwrap();
            }
            mgr.sessions.release(assets["sessionId"].as_str().unwrap());
        }
    };
    fetch_all(manager.clone()).await;
    fetch_all(manager.clone()).await;

    let counts = hits.lock().unwrap();
    assert_eq!(counts["final-ok.png"], 1);
    assert_eq!(counts["final-signed.png"], 2);
    assert_eq!(counts["final-tainted.png"], 2);
    server.abort();
}

#[tokio::test]
async fn passive_set_cookie_on_public_plugin_still_allows_snapshots_and_artwork_cache() {
    use axum::{body::Body, routing::post};
    let hits = Arc::new(Mutex::new(std::collections::HashMap::<String, usize>::new()));
    let hits_for_get = hits.clone();
    let hits_for_post = hits.clone();
    let router = Router::new()
        .route(
            "/api.json",
            post(move || {
                let hits = hits_for_post.clone();
                async move {
                    *hits.lock().unwrap().entry("api.json".into()).or_default() += 1;
                    axum::http::Response::builder()
                        .status(StatusCode::OK)
                        .header("set-cookie", "PHPSESSID=passive123; Path=/")
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"title":"被动Cookie公开片源"}"#))
                        .unwrap()
                }
            }),
        )
        .route(
            "/passive.png",
            get(move || {
                let hits = hits_for_get.clone();
                async move {
                    *hits.lock().unwrap().entry("passive.png".into()).or_default() += 1;
                    axum::http::Response::builder()
                        .status(StatusCode::OK)
                        .header("set-cookie", "PHPSESSID=img456; Path=/")
                        .header("cache-control", "public, max-age=60")
                        .header("content-type", "image/png")
                        .body(Body::from(b"\x89PNG\r\n\x1a\npassive-img".as_slice()))
                        .unwrap()
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let open = || Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let manager = open();
    let code = format!(
        r#"export const meta = {{id:'fixture.passive',name:'Passive',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
        export default hg => ({{
          media: {{
            async getDetail({{id}}) {{
              if (id === 'explicit') {{
                await hg.cookies.set({{url:'{base}/',cookie:{{name:'sid',value:'secret',path:'/'}}}});
              }}
              const r = await hg.http.fetch({{url:'{base}/api.json',method:'POST',headers:{{'X-Requested-With':'XMLHttpRequest'}},body:'{{}}'}});
              return {{
                id: '{base}/detail.php?id=' + id,
                title: JSON.parse(r.data).title,
                cover: {{ url: '{base}/passive.png', headers: {{ referer: '{base}/' }} }},
                playlists: [{{id:'main',episodes:[{{id:'ep1',index:1}}]}}]
              }};
            }},
            resolvePlayback() {{ return {{streams:[]}}; }}
          }}
        }});"#
    );
    manager.import_code(code, None, false).await.unwrap();

    // First call receives passive Set-Cookie, uses POST + harmless header + query URL ID + object ImageRef.
    dispatch(
        &manager,
        "call".into(),
        json!({"id":"fixture.passive","method":"media.getDetail","args":{"id":"42"},"requestId":"r1","saveSnapshot":true}),
    )
    .await
    .unwrap();
    // Second call sends the passive PHPSESSID cookie back; image must still hit disk cache.
    let fetch_img = |mgr: Arc<PluginManager>| {
        let base = base.clone();
        async move {
            let assets = dispatch(
                &mgr,
                "assets.prepare".into(),
                json!({"id":"fixture.passive","assets":[{"url":format!("{base}/passive.png"),"headers":{"referer":format!("{base}/")}}],"cacheArtwork":true}),
            )
            .await
            .unwrap();
            reqwest::Client::new()
                .get(assets["urls"][0].as_str().unwrap())
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .bytes()
                .await
                .unwrap();
            mgr.sessions.release(assets["sessionId"].as_str().unwrap());
        }
    };
    fetch_img(manager.clone()).await;
    fetch_img(manager.clone()).await;
    assert_eq!(hits.lock().unwrap()["passive.png"], 1);

    // Snapshot survived restart with query ID and object cover referer intact.
    drop(manager);
    let reopened = open();
    let snap = dispatch(
        &reopened,
        "content.snapshot".into(),
        json!({"id":"fixture.passive","method":"media.getDetail","args":{"id":"42"}}),
    )
    .await
    .unwrap();
    assert_eq!(snap["title"], "被动Cookie公开片源");
    assert_eq!(snap["id"], format!("{base}/detail.php?id=42"));
    assert_eq!(snap["cover"]["url"], format!("{base}/passive.png"));
    assert_eq!(snap["cover"]["headers"]["referer"], format!("{base}/"));

    // Explicit hg.cookies.set disables content snapshots.
    dispatch(
        &reopened,
        "call".into(),
        json!({"id":"fixture.passive","method":"media.getDetail","args":{"id":"explicit"},"requestId":"r2","saveSnapshot":true}),
    )
    .await
    .unwrap();
    let blocked = dispatch(
        &reopened,
        "content.snapshot".into(),
        json!({"id":"fixture.passive","method":"media.getDetail","args":{"id":"explicit"}}),
    )
    .await
    .unwrap();
    assert_eq!(blocked, Value::Null);
    server.abort();
}

#[tokio::test]
async fn home_snapshot_also_populates_standard_category_list_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let open = || Arc::new(PluginManager::open(dir.path().into()).unwrap());
    let manager = open();
    let code = PLUGIN.replace(
        "({ media:",
        r#"({ catalog: {
      getCategories() { return [{ id: "featured", label: "Featured" }]; },
      list({ categoryId }) { return { items: [{ id: categoryId, title: categoryId }] }; }
    }, media:"#,
    );
    manager.import_code(code, None, false).await.unwrap();
    dispatch(
        &manager,
        "call".into(),
        json!({
            "id":"fixture.disk-cache",
            "method":"catalog.list",
            "args":{"categoryId":"featured","limit":20},
            "requestId":"home-dual",
            "saveSnapshot":"home"
        }),
    )
    .await
    .unwrap();

    drop(manager);
    let reopened = open();
    let home = dispatch(
        &reopened,
        "content.snapshot".into(),
        json!({"id":"fixture.disk-cache","method":"catalog.list","args":"home"}),
    )
    .await
    .unwrap();
    let standard = dispatch(
        &reopened,
        "content.snapshot".into(),
        json!({"id":"fixture.disk-cache","method":"catalog.list","args":{"categoryId":"featured","limit":20}}),
    )
    .await
    .unwrap();
    assert_eq!(home["items"][0]["id"], "featured");
    assert_eq!(standard["items"][0]["id"], "featured");
}
