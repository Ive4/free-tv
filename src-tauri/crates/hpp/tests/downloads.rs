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
