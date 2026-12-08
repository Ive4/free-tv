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
