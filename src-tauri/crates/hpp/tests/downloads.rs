use axum::{
    extract::{Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use hghub_hpp::{ipc, PluginManager, Result};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::sync::Notify;

const SIZE: usize = 768 * 1024;

struct Media {
    bytes: Vec<u8>,
    offsets: Mutex<Vec<usize>>,
    block_at: AtomicUsize,
    release: Notify,
}

async fn upstream(State(state): State<Arc<Media>>, request: Request) -> Response {
    let range = request
        .headers()
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok());
    let (status, start, end) = if let Some(range) = range {
        let (start, end) = range
            .strip_prefix("bytes=")
            .unwrap()
            .split_once('-')
            .unwrap();
        let start: usize = start.parse().unwrap();
        let end: usize = end.parse().unwrap_or(SIZE - 1).min(SIZE - 1);
        (StatusCode::PARTIAL_CONTENT, start, end)
    } else {
        (StatusCode::OK, 0, SIZE - 1)
    };
    if start >= SIZE || end < start {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    }
    state.offsets.lock().unwrap().push(start);
    while start >= state.block_at.load(Ordering::SeqCst) {
        state.release.notified().await;
    }
    let mut response = (
        status,
        [
            (header::CONTENT_TYPE, "video/mp4"),
            (header::ETAG, "\"stable-v1\""),
        ],
        state.bytes[start..=end].to_vec(),
    )
        .into_response();
    if status == StatusCode::PARTIAL_CONTENT {
        response.headers_mut().insert(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{SIZE}").parse().unwrap(),
        );
    }
    response
}

async fn host(root: &std::path::Path) -> Arc<PluginManager> {
    Arc::new(PluginManager::with_mode(root.into(), Some(false)).unwrap())
}

async fn dispatch(host: &Arc<PluginManager>, action: &str, params: Value) -> Result<Value> {
    ipc::dispatch(host, action.into(), params).await
}

async fn prepare(host: &Arc<PluginManager>, url: &str, episode: &str) -> Value {
    let source = r#"
        export const meta={id:"fixture.download",name:"下载夹具",version:"1.0.0",protocol:1,allowInsecureHttp:true};
        export default ()=>({media:{
          getDetail({id}){return {id,title:id,playlists:[{id:"main",episodes:[]}]};},
          resolvePlayback(){return {streams:[{url:"__URL__",format:"progressive"}]};}
        }});
    "#.replace("__URL__", url);
    host.import_code(source, None, false).await.unwrap();
    dispatch(host, "media.prepare", json!({
        "id":"fixture.download","requestId":uuid::Uuid::new_v4().to_string(),
        "args":{"mediaId":"show","episodeId":episode,"playlistId":"main","reason":"play","codecs":[]}
    })).await.unwrap()
}

async fn wait_item(host: &Arc<PluginManager>, state: impl Fn(&Value) -> bool) -> Value {
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let jobs = dispatch(host, "download.list", json!({})).await.unwrap();
            if let Some(item) = jobs.as_array().unwrap().iter().find(|item| state(item)) {
                return item.clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("download state never arrived")
}

#[tokio::test]
async fn download_queue_restarts_without_duplicate_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let source = Arc::new(Media {
        bytes: (0..SIZE).map(|i| (i % 251) as u8).collect(),
        offsets: Mutex::new(Vec::new()),
        block_at: AtomicUsize::new(256 * 1024),
        release: Notify::new(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/clip.mp4", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/clip.mp4", get(upstream))
        .with_state(source.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let before = host(dir.path()).await;
    let media = prepare(&before, &url, "first").await;
    let add = json!({"sessionId":media["sessionId"],"version":media["version"],"title":"下载夹具"});
    let (first, repeated) = tokio::join!(
        dispatch(&before, "download.add", add.clone()),
        dispatch(&before, "download.add", add),
    );
    let id = first.unwrap()["id"].clone();
    assert_eq!(repeated.unwrap()["id"], id);
    assert_eq!(
        dispatch(&before, "download.list", json!({}))
            .await
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let partial = wait_item(&before, |item| item["bytes"].as_u64().unwrap_or(0) > 0).await;
    assert_eq!(partial["bytes"], 256 * 1024);
    assert!(dispatch(&before, "download.open", json!({"id":id}))
        .await
        .is_err());
    dispatch(&before, "download.pause", json!({"id":id}))
        .await
        .unwrap();
    drop(before);

    // A stopped process leaves its last running state and committed checkpoint on disk.
    let index_path = dir.path().join("downloads/index.json");
    let mut index: Value = serde_json::from_slice(&std::fs::read(&index_path).unwrap()).unwrap();
    index["items"][id.as_str().unwrap()]["state"] = json!("running");
    std::fs::write(index_path, serde_json::to_vec(&index).unwrap()).unwrap();
    let after = host(dir.path()).await;
    let recovered = dispatch(&after, "download.list", json!({})).await.unwrap();
    assert_eq!(recovered[0]["state"], "paused");
    assert_eq!(recovered[0]["bytes"], partial["bytes"]);
    source.offsets.lock().unwrap().clear();
    source.block_at.store(usize::MAX, Ordering::SeqCst);
    source.release.notify_waiters();
    dispatch(&after, "download.resume", json!({"id":id}))
        .await
        .unwrap();
    wait_item(&after, |item| item["state"] == "complete").await;
    assert_eq!(
        source.offsets.lock().unwrap().first().copied(),
        Some(256 * 1024)
    );

    let media = prepare(&after, &url, "second").await;
    source.block_at.store(0, Ordering::SeqCst);
    let other = dispatch(
        &after,
        "download.add",
        json!({"sessionId":media["sessionId"],"version":media["version"]}),
    )
    .await
    .unwrap();
    wait_item(&after, |item| {
        item["id"] == other["id"] && item["state"] == "running"
    })
    .await;
    dispatch(&after, "download.remove", json!({"id":other["id"]}))
        .await
        .unwrap();
    assert!(!dir
        .path()
        .join("downloads")
        .join(other["id"].as_str().unwrap())
        .exists());
    source.release.notify_waiters();
    server.abort();

    let offline = dispatch(&after, "download.open", json!({"id":id}))
        .await
        .unwrap();
    let bytes = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(offline["url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), source.bytes.as_slice());
}

#[tokio::test]
async fn download_restarts_after_entity_change() {
    verify_entity_change("\"new\"").await;
}

#[tokio::test]
async fn same_etag_cannot_join_bytes_from_different_urls() {
    verify_entity_change("\"old\"").await;
}

async fn verify_entity_change(new_tag: &'static str) {
    const LENGTH: usize = 64 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let router = Router::new()
            .route(
                "/old.mp4",
                get(|request: Request| async move {
                    if request.headers()["range"]
                        .to_str()
                        .unwrap()
                        .starts_with("bytes=0-")
                    {
                        (
                            StatusCode::PARTIAL_CONTENT,
                            [
                                ("content-range", "bytes 0-32767/65536"),
                                ("etag", "\"old\""),
                            ],
                            vec![1u8; LENGTH / 2],
                        )
                            .into_response()
                    } else {
                        StatusCode::FORBIDDEN.into_response()
                    }
                }),
            )
            .route(
                "/new.mp4",
                get(move |request: Request| async move {
                    let range = request.headers()["range"]
                        .to_str()
                        .unwrap()
                        .strip_prefix("bytes=")
                        .unwrap();
                    let offset: usize = range.split_once('-').unwrap().0.parse().unwrap();
                    let content_range = format!("bytes {offset}-65535/65536");
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [("content-range", content_range), ("etag", new_tag.to_owned())],
                        vec![2u8; LENGTH - offset],
                    )
                        .into_response()
                }),
            );
        axum::serve(listener, router).await.unwrap();
    });
    let host = host(dir.path()).await;
    let source = r#"
        export const meta={id:"fixture.changed",name:"实体变化",version:"1.0.0",protocol:1,allowInsecureHttp:true};
        export default ()=>({media:{
          getDetail({id}){return {id,title:id,playlists:[{id:"main",episodes:[]}]};},
          resolvePlayback({reason}){return {streams:[{url:"__BASE__/"+(reason==="refresh"?"new.mp4":"old.mp4"),format:"progressive"}]};}
        }});
    "#.replace("__BASE__", &base);
    host.import_code(source, None, false).await.unwrap();
    let media = dispatch(&host, "media.prepare", json!({
        "id":"fixture.changed","requestId":"entity","args":{"mediaId":"show","episodeId":"ep","reason":"play"}
    })).await.unwrap();
    let task = dispatch(
        &host,
        "download.add",
        json!({"sessionId":media["sessionId"],"version":0}),
    )
    .await
    .unwrap();
    let state = wait_item(&host, |item| {
        item["state"] == "complete" || item["state"] == "failed"
    })
    .await;
    assert_eq!(state["state"], "complete", "{state}");
    server.abort();
    let saved = dispatch(&host, "download.open", json!({"id":task["id"]}))
        .await
        .unwrap();
    let bytes = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(saved["url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), vec![2u8; LENGTH]);
}

#[tokio::test]
async fn offline_package_requires_every_resource() {
    let dir = tempfile::tempdir().unwrap();
    let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn({
        let ready = ready.clone();
        async move {
            let router = Router::new()
                .route("/single.m3u8", get(|| async {
                    "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:1,\npart.m4s\n#EXT-X-ENDLIST\n"
                }))
                .route("/single.mpd", get(|| async {
                    r#"<MPD type="static" mediaPresentationDuration="PT1S"><Period>
                      <AdaptationSet mimeType="video/mp4"><Representation id="main" bandwidth="1000">
                      <SegmentTemplate timescale="1" duration="1" startNumber="1" initialization="init.mp4" media="part-$Number$.m4s"/>
                      </Representation></AdaptationSet></Period></MPD>"#
                }))
                .route("/init.mp4", get(|| async { ([("content-type", "video/mp4")], vec![3u8; 128]) }))
                .route("/caption.vtt", get(|| async { ([("content-type", "text/vtt")], "WEBVTT\n\n00:00.000 --> 00:01.000\nOffline\n") }))
                .route("/selected.vtt", get(|| async { ([("content-type", "text/vtt")], "WEBVTT\n\n00:00.000 --> 00:01.000\nSelected\n") }))
                .route("/selected.wav", get(|| async { ([("content-type", "audio/wav")], vec![5u8; 64]) }))
                .route("/default.wav", get(|| async { ([("content-type", "audio/wav")], vec![6u8; 64]) }))
                .route("/part.m4s", get(segment))
                .route("/part-1.m4s", get(segment))
                .with_state(ready);
            axum::serve(listener, router).await.unwrap();
        }
    });
    let host = host(dir.path()).await;
    let source = r#"
        export const meta={id:"fixture.archived",name:"离线清单",version:"1.0.0",protocol:1,allowInsecureHttp:true};
        export default ()=>({media:{
          getDetail({id}){return {id,title:id,playlists:[{id:"main",episodes:[]}]};},
          resolvePlayback({episodeId}){return {streams:[{url:"__BASE__/single."+(episodeId==="hls"?"m3u8":"mpd"),format:episodeId}],
            subtitles:[{url:"__BASE__/caption.vtt",format:"vtt",default:true},{url:"__BASE__/selected.vtt",format:"vtt",label:"Selected"}],
            audioTracks:[{id:"default",url:"__BASE__/default.wav",format:"progressive",default:true},
                         {id:"selected",url:"__BASE__/selected.wav",format:"progressive",label:"Selected"}]};}
        }});
    "#.replace("__BASE__", &base);
    host.import_code(source, None, false).await.unwrap();
    let mut ids = Vec::new();
    for format in ["hls", "dash"] {
        ready.store(false, Ordering::SeqCst);
        let media = dispatch(
            &host,
            "media.prepare",
            json!({
                "id":"fixture.archived","requestId":format,
                "args":{"mediaId":"show","episodeId":format,"reason":"play"}
            }),
        )
        .await
        .unwrap();
        let task = dispatch(
            &host,
            "download.add",
            json!({"sessionId":media["sessionId"],"version":0,"trackSelection":{
                "subtitle":media["playback"]["subtitles"][1]["id"],"audio":media["playback"]["audioTracks"][1]["id"]
            }}),
        )
        .await
        .unwrap();
        let id = task["id"].clone();
        wait_item(&host, |item| item["id"] == id && item["state"] == "failed").await;
        assert!(dispatch(&host, "download.open", json!({"id":id}))
            .await
            .is_err());
        ready.store(true, Ordering::SeqCst);
        dispatch(&host, "download.resume", json!({"id":id}))
            .await
            .unwrap();
        wait_item(&host, |item| {
            item["id"] == id && item["state"] == "complete"
        })
        .await;
        ids.push((format, id));
    }
    server.abort();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (format, id) in ids {
        let saved = dispatch(&host, "download.open", json!({"id":id}))
            .await
            .unwrap();
        assert_eq!(saved["format"], format);
        let root = url::Url::parse(saved["url"].as_str().unwrap()).unwrap();
        let manifest = client
            .get(root.clone())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(!manifest.contains(&base));
        if format == "hls" {
            assert!(manifest.contains("#EXT-X-ENDLIST"));
        } else {
            assert!(manifest.contains("SegmentList"));
        }
        let subtitle = &saved["playback"]["subtitles"][0];
        let audio = &saved["playback"]["audioTracks"][0];
        assert_eq!(subtitle["default"], true);
        assert_eq!(audio["default"], true);
        assert_eq!(audio["id"], "fixture.archived:selected");
        assert!(client.get(subtitle["url"].as_str().unwrap()).send().await.unwrap().text().await.unwrap().contains("Selected"));
        assert_eq!(client.get(audio["url"].as_str().unwrap()).send().await.unwrap().bytes().await.unwrap().as_ref(), &[5; 64]);
        for (slot, byte) in [(1, 3), (2, 4)] {
            let part = client
                .get(root.join(&slot.to_string()).unwrap())
                .header("range", "bytes=8-15")
                .send()
                .await
                .unwrap();
            assert_eq!(part.status(), reqwest::StatusCode::PARTIAL_CONTENT);
            assert_eq!(part.bytes().await.unwrap().as_ref(), &[byte; 8]);
        }
    }
}

#[tokio::test]
async fn saves_a_selected_local_file_after_the_player_releases_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("picked.mp4");
    let bytes = vec![7u8; SIZE];
    std::fs::write(&path, &bytes).unwrap();
    let host = host(dir.path()).await;
    let selection = host
        .open_picked_media(
            std::fs::File::open(&path).unwrap(),
            "picked.mp4".into(),
            "local-download",
        )
        .await
        .unwrap();
    let job = dispatch(
        &host,
        "download.add",
        json!({"sessionId":selection.session_id,"version":0}),
    )
    .await
    .unwrap();
    host.sessions.release(&selection.session_id);
    let finished = wait_item(&host, |item| {
        item["state"] == "complete" || item["state"] == "failed"
    })
    .await;
    assert_eq!(finished["state"], "complete", "{finished}");
    std::fs::remove_file(path).unwrap();
    let saved = dispatch(&host, "download.open", json!({"id":job["id"]}))
        .await
        .unwrap();
    let copied = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(saved["url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(copied.as_ref(), bytes.as_slice());
}

async fn segment(State(ready): State<Arc<std::sync::atomic::AtomicBool>>) -> Response {
    if ready.load(Ordering::SeqCst) {
        ([("content-type", "video/mp4")], vec![4u8; 128]).into_response()
    } else {
        StatusCode::SERVICE_UNAVAILABLE.into_response()
    }
}

#[tokio::test]
async fn progressive_stream_while_downloading_fetches_once() {
    use std::collections::HashMap;
    let dir = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..SIZE).map(|i| (i * 13 % 251) as u8).collect();
    let hits = Arc::new(Mutex::new(HashMap::<usize, usize>::new()));
    let block_at = Arc::new(AtomicUsize::new(256 * 1024));
    let release = Arc::new(Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/once.mp4", listener.local_addr().unwrap());
    let router = {
        let bytes = bytes.clone();
        let hits = hits.clone();
        let block_at = block_at.clone();
        let release = release.clone();
        Router::new().route(
            "/once.mp4",
            get(move |request: Request| {
                let bytes = bytes.clone();
                let hits = hits.clone();
                let block_at = block_at.clone();
                let release = release.clone();
                async move {
                    let (start, end) = if let Some(range) = request
                        .headers()
                        .get(header::RANGE)
                        .and_then(|v| v.to_str().ok())
                    {
                        let (s, e) = range
                            .strip_prefix("bytes=")
                            .unwrap()
                            .split_once('-')
                            .unwrap();
                        let s: usize = s.parse().unwrap();
                        let e: usize = if e.is_empty() {
                            SIZE - 1
                        } else {
                            e.parse::<usize>().unwrap().min(SIZE - 1)
                        };
                        (s, e)
                    } else {
                        (0, SIZE - 1)
                    };
                    *hits.lock().unwrap().entry(start).or_insert(0) += 1;
                    while start >= block_at.load(Ordering::SeqCst) {
                        release.notified().await;
                    }
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [
                            (header::CONTENT_TYPE, "video/mp4".to_owned()),
                            (header::ETAG, "\"once-v1\"".to_owned()),
                            (header::CONTENT_RANGE, format!("bytes {start}-{end}/{SIZE}")),
                        ],
                        bytes[start..=end].to_vec(),
                    )
                }
            }),
        )
    };
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let host = host(dir.path()).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // Path 1: player buffers first 256 KiB before clicking download -> download must NOT re-fetch 0.
    let media = prepare(&host, &url, "ep-seed").await;
    let first_chunk = client
        .get(media["url"].as_str().unwrap())
        .header("range", "bytes=0-262143")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(first_chunk.as_ref(), &bytes[..262144]);
    block_at.store(usize::MAX, Ordering::SeqCst);
    let task = dispatch(
        &host,
        "download.add",
        json!({"sessionId":media["sessionId"],"version":media["version"],"title":"单次拉取测试"}),
    )
    .await
    .unwrap();
    wait_item(&host, |item| item["id"] == task["id"] && item["state"] == "complete").await;
    assert_eq!(hits.lock().unwrap().get(&0).copied(), Some(1));
    assert_eq!(hits.lock().unwrap().get(&262144).copied(), Some(1));
    let offline = dispatch(&host, "download.open", json!({"id":task["id"]}))
        .await
        .unwrap();
    let full = client
        .get(offline["url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(full.as_ref(), bytes.as_slice());

    // Path 2: download started first, then stream-while-downloading with an out-of-order seek.
    hits.lock().unwrap().clear();
    block_at.store(256 * 1024, Ordering::SeqCst);
    let media2 = prepare(&host, &url, "ep-stream").await;
    // Also test a distinct source by removing the first job.
    dispatch(&host, "download.remove", json!({"id":task["id"]}))
        .await
        .unwrap();
    let task2 = dispatch(
        &host,
        "download.add",
        json!({"sessionId":media2["sessionId"],"version":media2["version"],"title":"边下边播"}),
    )
    .await
    .unwrap();
    wait_item(&host, |item| item["id"] == task2["id"] && item["bytes"].as_u64().unwrap_or(0) >= 262144).await;
    let stream_media = dispatch(&host, "download.open", json!({"id":task2["id"],"stream":true}))
        .await
        .unwrap();
    assert_eq!(stream_media["playback"]["local"]["streaming"], true);
    let head = client
        .get(stream_media["url"].as_str().unwrap())
        .header("range", "bytes=0-262143")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(head.as_ref(), &bytes[..262144]);
    assert_eq!(hits.lock().unwrap().get(&0).copied(), Some(1));

    block_at.store(usize::MAX, Ordering::SeqCst);
    release.notify_waiters();
    let seeked = client
        .get(stream_media["url"].as_str().unwrap())
        .header("range", "bytes=524288-786431")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(seeked.as_ref(), &bytes[524288..786432]);
    wait_item(&host, |item| item["id"] == task2["id"] && item["state"] == "complete").await;
    for (&offset, &count) in hits.lock().unwrap().iter() {
        assert_eq!(count, 1, "offset {offset} fetched {count} times");
    }
    server.abort();
}

#[tokio::test]
async fn hls_stream_while_downloading_fetches_each_segment_once() {
    use std::collections::HashMap;
    let dir = tempfile::tempdir().unwrap();
    let seg_hits = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
    let gate_seg1 = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let release = Arc::new(Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = {
        let seg_hits = seg_hits.clone();
        let gate_seg1 = gate_seg1.clone();
        let release = release.clone();
        Router::new()
            .route(
                "/list.m3u8",
                get(|| async {
                    "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nseg0.ts\n#EXTINF:1,\nseg1.ts\n#EXTINF:1,\nseg2.ts\n#EXTINF:1,\nseg3.ts\n#EXT-X-ENDLIST\n"
                }),
            )
            .route(
                "/:name",
                get(move |axum::extract::Path(name): axum::extract::Path<String>| {
                    let seg_hits = seg_hits.clone();
                    let gate_seg1 = gate_seg1.clone();
                    let release = release.clone();
                    async move {
                        *seg_hits.lock().unwrap().entry(name.clone()).or_insert(0) += 1;
                        if name == "seg1.ts" {
                            while gate_seg1.load(Ordering::SeqCst) {
                                release.notified().await;
                            }
                        }
                        let fill = match name.as_str() {
                            "seg0.ts" => 10u8,
                            "seg1.ts" => 11u8,
                            "seg2.ts" => 12u8,
                            "seg3.ts" => 13u8,
                            _ => return StatusCode::NOT_FOUND.into_response(),
                        };
                        ([("content-type", "video/mp2t")], vec![fill; 256]).into_response()
                    }
                }),
            )
    };
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let host = host(dir.path()).await;
    let source = r#"
        export const meta={id:"fixture.hls-once",name:"HLS单次",version:"1.0.0",protocol:1,allowInsecureHttp:true};
        export default ()=>({media:{
          getDetail({id}){return {id,title:id,playlists:[{id:"main",episodes:[]}]};},
          resolvePlayback(){return {streams:[{url:"__BASE__/list.m3u8",format:"hls"}]};}
        }});
    "#.replace("__BASE__", &base);
    host.import_code(source, None, false).await.unwrap();
    let media = dispatch(&host, "media.prepare", json!({
        "id":"fixture.hls-once","requestId":"hls-once","args":{"mediaId":"m","episodeId":"e","reason":"play"}
    })).await.unwrap();
    let task = dispatch(
        &host,
        "download.add",
        json!({"sessionId":media["sessionId"],"version":0,"title":"HLS边下边播"}),
    )
    .await
    .unwrap();
    let stream_media = dispatch(&host, "download.open", json!({"id":task["id"],"stream":true}))
        .await
        .unwrap();
    let root = url::Url::parse(stream_media["url"].as_str().unwrap()).unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let seg3 = client.get(root.join("4").unwrap()).send().await.unwrap().error_for_status().unwrap().bytes().await.unwrap();
    assert_eq!(seg3.as_ref(), vec![13u8; 256].as_slice());
    let seg0 = client.get(root.join("1").unwrap()).send().await.unwrap().error_for_status().unwrap().bytes().await.unwrap();
    assert_eq!(seg0.as_ref(), vec![10u8; 256].as_slice());
    // Pause and resume must keep already-downloaded segments (seg0, seg3) without re-fetching.
    dispatch(&host, "download.pause", json!({"id":task["id"]})).await.unwrap();
    gate_seg1.store(false, Ordering::SeqCst);
    release.notify_waiters();
    dispatch(&host, "download.resume", json!({"id":task["id"]})).await.unwrap();
    let done = wait_item(&host, |item| item["id"] == task["id"] && item["state"] == "complete").await;
    assert_eq!(done["completedSegments"], 4);
    assert_eq!(done["totalSegments"], 4);
    for seg in ["seg0.ts", "seg2.ts", "seg3.ts"] {
        assert_eq!(seg_hits.lock().unwrap().get(seg).copied(), Some(1), "{seg} fetched != 1");
    }
    // seg1.ts was blocked in-flight when paused, so resume re-fetches only the incomplete segment.
    let seg1_hits = seg_hits.lock().unwrap().get("seg1.ts").copied().unwrap_or(0);
    assert!((1..=2).contains(&seg1_hits), "seg1.ts fetched {seg1_hits} times");
    server.abort();
}

#[tokio::test]
async fn export_downloaded_progressive_and_hls_files() {
    use aes::cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit};
    let dir = tempfile::tempdir().unwrap();
    let key = [0x42u8; 16];
    let plain0 = b"plaintext-segment-zero-123456".to_vec();
    let plain1 = b"plaintext-segment-one-abcdefg".to_vec();
    let enc = |data: &[u8], seq: u64| {
        let mut iv = [0u8; 16];
        iv[8..16].copy_from_slice(&seq.to_be_bytes());
        let pad_len = 16 - (data.len() % 16);
        let mut buf = data.to_vec();
        buf.resize(data.len() + pad_len, pad_len as u8);
        let cipher = aes::Aes128::new(&key.into());
        let mut prev = iv;
        for chunk in buf.chunks_exact_mut(16) {
            for (b, p) in chunk.iter_mut().zip(prev.iter()) {
                *b ^= p;
            }
            cipher.encrypt_block(GenericArray::from_mut_slice(chunk));
            prev.copy_from_slice(chunk);
        }
        buf
    };
    let enc0 = enc(&plain0, 1);
    let enc1 = enc(&plain1, 2);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/key.bin", get(move || async move { ([("content-type", "application/octet-stream")], key.to_vec()) }))
        .route("/enc.m3u8", get(|| async {
            "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-MEDIA-SEQUENCE:1\n#EXT-X-TARGETDURATION:2\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:1,\n0.ts\n#EXTINF:1,\n1.ts\n#EXT-X-ENDLIST\n"
        }))
        .route("/0.ts", get(move || async move { ([("content-type", "video/mp2t")], enc0.clone()) }))
        .route("/1.ts", get(move || async move { ([("content-type", "video/mp2t")], enc1.clone()) }))
        .route("/fmp4.m3u8", get(|| async {
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:2\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:1,\npart.m4s\n#EXT-X-ENDLIST\n"
        }))
        .route("/init.mp4", get(|| async { ([("content-type", "video/mp4")], b"INIT".to_vec()) }))
        .route("/part.m4s", get(|| async { ([("content-type", "video/iso.segment")], b"MOOF".to_vec()) }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let host = host(dir.path()).await;
    let source = r#"
        export const meta={id:"fixture.export",name:"导出夹具",version:"1.0.0",protocol:1,allowInsecureHttp:true};
        export default ()=>({media:{
          getDetail({id}){return {id,title:id,playlists:[{id:"main",episodes:[]}]};},
          resolvePlayback({episodeId}){return {streams:[{url:"__BASE__/"+episodeId+".m3u8",format:"hls"}]};}
        }});
    "#.replace("__BASE__", &base);
    host.import_code(source, None, false).await.unwrap();

    let enc_media = dispatch(&host, "media.prepare", json!({
        "id":"fixture.export","requestId":"exp1","args":{"mediaId":"s","episodeId":"enc","reason":"play"}
    })).await.unwrap();
    let enc_task = dispatch(&host, "download.add", json!({"sessionId":enc_media["sessionId"],"version":0,"title":"加密视频"})).await.unwrap();
    wait_item(&host, |item| item["id"] == enc_task["id"] && item["state"] == "complete").await;
    let spec = host.download_export_spec(enc_task["id"].as_str().unwrap()).unwrap();
    assert_eq!(spec.extension, "ts");
    let mut out = Vec::new();
    host.export_download_to_writer(enc_task["id"].as_str().unwrap(), &mut out).unwrap();
    assert_eq!(out, [plain0.as_slice(), plain1.as_slice()].concat());

    let fmp4_media = dispatch(&host, "media.prepare", json!({
        "id":"fixture.export","requestId":"exp2","args":{"mediaId":"s","episodeId":"fmp4","reason":"play"}
    })).await.unwrap();
    let fmp4_task = dispatch(&host, "download.add", json!({"sessionId":fmp4_media["sessionId"],"version":0,"title":"FMP4视频"})).await.unwrap();
    wait_item(&host, |item| item["id"] == fmp4_task["id"] && item["state"] == "complete").await;
    let spec = host.download_export_spec(fmp4_task["id"].as_str().unwrap()).unwrap();
    assert_eq!(spec.extension, "mp4");
    let mut out2 = Vec::new();
    host.export_download_to_writer(fmp4_task["id"].as_str().unwrap(), &mut out2).unwrap();
    assert_eq!(out2, b"INITMOOF");
    server.abort();
}

#[tokio::test]
async fn download_add_episode_queues_lazily() {
    let dir = tempfile::tempdir().unwrap();
    let active = Arc::new(AtomicUsize::new(0));
    let max_active = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = {
        let active = active.clone();
        let max_active = max_active.clone();
        Router::new().route(
            "/:ep",
            get(move || {
                let active = active.clone();
                let max_active = max_active.clone();
                async move {
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    ([("content-type", "video/mp4"), ("etag", "\"ep\"")], vec![9u8; 1024])
                }
            }),
        )
    };
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let host = host(dir.path()).await;
    let source = r#"
        export const meta={id:"fixture.batch",name:"批量",version:"1.0.0",protocol:1,allowInsecureHttp:true};
        export default ()=>({media:{
          getDetail({id}){return {id,title:id,playlists:[{id:"main",episodes:[]}]};},
          resolvePlayback({episodeId}){return {streams:[{url:"__BASE__/"+episodeId,format:"progressive"}]};}
        }});
    "#.replace("__BASE__", &base);
    host.import_code(source, None, false).await.unwrap();
    let mut ids = Vec::new();
    for ep in ["ep1", "ep2", "ep3"] {
        let added = dispatch(&host, "download.add_episode", json!({
            "pluginId":"fixture.batch","mediaId":"show","playlistId":"main","episodeId":ep,"title":"剧集","episodeLabel":ep
        })).await.unwrap();
        ids.push(added["id"].clone());
    }
    for id in ids {
        wait_item(&host, |item| item["id"] == id && item["state"] == "complete").await;
    }
    assert_eq!(max_active.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn remove_streaming_download_releases_session_and_deletes_dir() {
    let dir = tempfile::tempdir().unwrap();
    let source = Arc::new(Media {
        bytes: vec![5u8; SIZE],
        offsets: Mutex::new(Vec::new()),
        block_at: AtomicUsize::new(256 * 1024),
        release: Notify::new(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/rm.mp4", listener.local_addr().unwrap());
    let router = Router::new().route("/rm.mp4", get(upstream)).with_state(source.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let host = host(dir.path()).await;
    let media = prepare(&host, &url, "ep-rm").await;
    let task = dispatch(&host, "download.add", json!({"sessionId":media["sessionId"],"version":0,"title":"删除边下边播"})).await.unwrap();
    wait_item(&host, |item| item["id"] == task["id"] && item["bytes"].as_u64().unwrap_or(0) >= 262144).await;
    let stream_media = dispatch(&host, "download.open", json!({"id":task["id"],"stream":true})).await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let first = client.get(stream_media["url"].as_str().unwrap()).header("range", "bytes=0-1023").send().await.unwrap();
    assert_eq!(first.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    drop(first);
    dispatch(&host, "download.remove", json!({"id":task["id"]})).await.unwrap();
    assert!(!dir.path().join("downloads").join(task["id"].as_str().unwrap()).exists());
    let after = client.get(stream_media["url"].as_str().unwrap()).send().await.unwrap();
    assert_eq!(after.status(), reqwest::StatusCode::NOT_FOUND);
    source.release.notify_waiters();
    server.abort();
}

#[tokio::test]
async fn progressive_download_uses_parallel_range_workers() {
    use std::collections::HashSet;
    const FILE_SIZE: usize = 6 * 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..FILE_SIZE).map(|i| ((i * 37 + 11) % 251) as u8).collect();
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let offsets = Arc::new(Mutex::new(Vec::<usize>::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/parallel.mp4", listener.local_addr().unwrap());
    let router = {
        let bytes = bytes.clone();
        let active = active.clone();
        let peak = peak.clone();
        let offsets = offsets.clone();
        Router::new().route(
            "/parallel.mp4",
            get(move |request: Request| {
                let bytes = bytes.clone();
                let active = active.clone();
                let peak = peak.clone();
                let offsets = offsets.clone();
                async move {
                    let (start, end) = if let Some(range) = request
                        .headers()
                        .get(header::RANGE)
                        .and_then(|v| v.to_str().ok())
                    {
                        let (s, e) = range
                            .strip_prefix("bytes=")
                            .unwrap()
                            .split_once('-')
                            .unwrap();
                        let s: usize = s.parse().unwrap();
                        let e: usize = e.parse().unwrap_or(FILE_SIZE - 1).min(FILE_SIZE - 1);
                        (s, e)
                    } else {
                        (0, FILE_SIZE - 1)
                    };
                    offsets.lock().unwrap().push(start);
                    let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(cur, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [
                            (header::CONTENT_TYPE, "video/mp4".to_owned()),
                            (header::ETAG, "\"parallel-v1\"".to_owned()),
                            (header::CONTENT_RANGE, format!("bytes {start}-{end}/{FILE_SIZE}")),
                        ],
                        bytes[start..=end].to_vec(),
                    )
                }
            }),
        )
    };
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let host = host(dir.path()).await;
    let media = prepare(&host, &url, "ep-parallel").await;
    let task = dispatch(
        &host,
        "download.add",
        json!({"sessionId":media["sessionId"],"version":media["version"],"title":"并发范围测试"}),
    )
    .await
    .unwrap();
    wait_item(&host, |item| item["id"] == task["id"] && item["state"] == "complete").await;
    server.abort();

    assert!(
        peak.load(Ordering::SeqCst) >= 3,
        "expected peak concurrent Range requests >= 3, got {}",
        peak.load(Ordering::SeqCst)
    );
    let recorded = offsets.lock().unwrap().clone();
    let unique: HashSet<usize> = recorded.iter().copied().collect();
    assert_eq!(recorded.len(), unique.len(), "duplicate byte offsets requested: {recorded:?}");

    let offline = dispatch(&host, "download.open", json!({"id":task["id"]}))
        .await
        .unwrap();
    let downloaded = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(offline["url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(downloaded.as_ref(), bytes.as_slice());
}

#[tokio::test]
async fn progressive_download_rescues_stalled_chunk() {
    const FILE_SIZE: usize = 4 * 1024 * 1024;
    const STALL_START: usize = 256 * 1024 + 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let bytes: Vec<u8> = (0..FILE_SIZE).map(|i| ((i * 29 + 7) % 251) as u8).collect();
    let stall_attempts = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/stall.mp4", listener.local_addr().unwrap());
    let router = {
        let bytes = bytes.clone();
        let stall_attempts = stall_attempts.clone();
        Router::new().route(
            "/stall.mp4",
            get(move |request: Request| {
                let bytes = bytes.clone();
                let stall_attempts = stall_attempts.clone();
                async move {
                    let (start, end) = if let Some(range) = request
                        .headers()
                        .get(header::RANGE)
                        .and_then(|v| v.to_str().ok())
                    {
                        let (s, e) = range
                            .strip_prefix("bytes=")
                            .unwrap()
                            .split_once('-')
                            .unwrap();
                        let s: usize = s.parse().unwrap();
                        let e: usize = e.parse().unwrap_or(FILE_SIZE - 1).min(FILE_SIZE - 1);
                        (s, e)
                    } else {
                        (0, FILE_SIZE - 1)
                    };
                    if start == STALL_START && stall_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                        let body = axum::body::Body::from_stream(
                            futures_util::stream::pending::<std::result::Result<axum::body::Bytes, std::io::Error>>(),
                        );
                        return (
                            StatusCode::PARTIAL_CONTENT,
                            [
                                (header::CONTENT_TYPE, "video/mp4".to_owned()),
                                (header::ETAG, "\"stall-v1\"".to_owned()),
                                (header::CONTENT_RANGE, format!("bytes {start}-{end}/{FILE_SIZE}")),
                                (header::CONTENT_LENGTH, (end - start + 1).to_string()),
                            ],
                            body,
                        )
                            .into_response();
                    }
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [
                            (header::CONTENT_TYPE, "video/mp4".to_owned()),
                            (header::ETAG, "\"stall-v1\"".to_owned()),
                            (header::CONTENT_RANGE, format!("bytes {start}-{end}/{FILE_SIZE}")),
                        ],
                        bytes[start..=end].to_vec(),
                    )
                        .into_response()
                }
            }),
        )
    };
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let host = host(dir.path()).await;
    let media = prepare(&host, &url, "ep-stall").await;
    let task = dispatch(
        &host,
        "download.add",
        json!({"sessionId":media["sessionId"],"version":media["version"],"title":"卡顿救援测试"}),
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let jobs = dispatch(&host, "download.list", json!({})).await.unwrap();
            if jobs
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == task["id"] && item["state"] == "complete")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("stalled chunk was not rescued in time");
    server.abort();

    assert!(
        stall_attempts.load(Ordering::SeqCst) >= 2,
        "expected rescue attempt on stalled chunk, got {} attempt(s)",
        stall_attempts.load(Ordering::SeqCst)
    );
    let offline = dispatch(&host, "download.open", json!({"id":task["id"]}))
        .await
        .unwrap();
    let downloaded = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(offline["url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(downloaded.as_ref(), bytes.as_slice());
}
