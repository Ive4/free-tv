use axum::{
    body::{to_bytes, Body},
    extract::{Request, State},
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::any,
    Router,
};
use hghub_hpp::{ipc, PluginManager, Result};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::sync::{Barrier, Notify};

struct TestDav {
    file: Mutex<Option<(usize, Vec<u8>)>>,
    readers: AtomicUsize,
    read_together: Barrier,
    conflicts: AtomicUsize,
    hold_write: AtomicBool,
    wrote: Notify,
    release: Notify,
    omit_etag: AtomicBool,
}

fn etag(revision: usize) -> String {
    format!("\"{revision}\"")
}

async fn webdav(State(state): State<Arc<TestDav>>, req: Request) -> Response {
    if req.method().as_str() == "PROPFIND" {
        return StatusCode::MULTI_STATUS.into_response();
    }
    match req.method().clone() {
        Method::GET => {
            let file = state.file.lock().unwrap().clone();
            if state.readers.fetch_add(1, Ordering::SeqCst) < 2 {
                state.read_together.wait().await;
            }
            let Some((revision, data)) = file else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let mut response = data.into_response();
            if !state.omit_etag.load(Ordering::SeqCst) {
                response
                    .headers_mut()
                    .insert(header::ETAG, etag(revision).parse().unwrap());
            }
            response
        }
        Method::PUT => {
            let (parts, body) = req.into_parts();
            let data = to_bytes(body, 1024 * 1024).await.unwrap();
            {
                let mut file = state.file.lock().unwrap();
                let valid = match file.as_ref() {
                    Some((revision, _)) => parts
                        .headers
                        .get(header::IF_MATCH)
                        .is_some_and(|value| value.as_bytes() == etag(*revision).as_bytes()),
                    None => parts
                        .headers
                        .get(header::IF_NONE_MATCH)
                        .is_some_and(|value| value == "*"),
                };
                if !valid {
                    state.conflicts.fetch_add(1, Ordering::SeqCst);
                    return StatusCode::PRECONDITION_FAILED.into_response();
                }
                *file = Some((file.as_ref().map_or(1, |entry| entry.0 + 1), data.to_vec()));
            }
            if state.hold_write.swap(false, Ordering::SeqCst) {
                state.wrote.notify_one();
                state.release.notified().await;
            }
            StatusCode::CREATED.into_response()
        }
        _ => Response::builder().status(405).body(Body::empty()).unwrap(),
    }
}

async fn server() -> (String, Arc<TestDav>, tokio::task::JoinHandle<()>) {
    let state = Arc::new(TestDav {
        file: Mutex::new(None),
        readers: AtomicUsize::new(2),
        read_together: Barrier::new(2),
        conflicts: AtomicUsize::new(0),
        hold_write: AtomicBool::new(false),
        wrote: Notify::new(),
        release: Notify::new(),
        omit_etag: AtomicBool::new(false),
    });
    let router = Router::new()
        .route("/dav/library-v1.sync", any(webdav))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/dav/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, state, task)
}

async fn dispatch(manager: &Arc<PluginManager>, action: &str, params: Value) -> Result<Value> {
    ipc::dispatch(manager, action.into(), params).await
}

async fn host() -> (TempDir, Arc<PluginManager>) {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    dispatch(
        &manager,
        "library.put",
        json!({"pluginId":"fixture.library","item":{"id":"show","title":"测试作品"}}),
    )
    .await
    .unwrap();
    (dir, manager)
}

async fn progress(manager: &Arc<PluginManager>, position: f64) {
    dispatch(manager, "library.progress.set", json!({
        "pluginId":"fixture.library","mediaId":"show","playlistId":"main","episodeId":"ep","positionSec":position
    })).await.unwrap();
}

async fn position(manager: &Arc<PluginManager>) -> Option<f64> {
    dispatch(
        manager,
        "library.progress.get",
        json!({
            "pluginId":"fixture.library","mediaId":"show","playlistId":"main","episodeId":"ep"
        }),
    )
    .await
    .unwrap()["positionSec"]
        .as_f64()
}

async fn run(manager: &Arc<PluginManager>, url: &str, password: &str) -> Result<Value> {
    dispatch(
        manager,
        "library.sync.run",
        json!({
            "direction":"merge","connection":{"url":url},"backupPassword":password
        }),
    )
    .await
}

#[tokio::test]
async fn concurrent_restart_at_zero_survives() {
    let (url, webdav, task) = server().await;
    let (_phone_dir, phone) = host().await;
    let (_tv_dir, tv) = host().await;
    let password = "library fixture";
    progress(&phone, 40.0).await;
    run(&phone, &url, password).await.unwrap();
    run(&tv, &url, password).await.unwrap();
    progress(&phone, 70.0).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    progress(&tv, 0.0).await;
    webdav.readers.store(0, Ordering::SeqCst);
    let (a, b) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(run(&phone, &url, password), run(&tv, &url, password))
    })
    .await
    .unwrap();
    a.unwrap();
    b.unwrap();
    assert!(webdav.conflicts.load(Ordering::SeqCst) > 0);
    run(&phone, &url, password).await.unwrap();
    run(&tv, &url, password).await.unwrap();
    assert_eq!(
        (position(&phone).await, position(&tv).await),
        (Some(0.0), Some(0.0))
    );

    let error = run(&tv, &url, "wrong password").await.unwrap_err();
    assert_eq!(error.code, "WEBDAV_BACKUP_PASSWORD");
    assert_eq!(position(&tv).await, Some(0.0));
    webdav.omit_etag.store(true, Ordering::SeqCst);
    progress(&tv, 12.0).await;
    assert_eq!(
        run(&tv, &url, password).await.unwrap_err().code,
        "WEBDAV_ETAG"
    );
    assert_eq!(position(&tv).await, Some(12.0));
    task.abort();
}

#[tokio::test]
async fn write_back_preserves_local_change_during_sync() {
    let (url, webdav, task) = server().await;
    let (_phone_dir, phone) = host().await;
    let (_tv_dir, tv) = host().await;
    let password = "library fixture";
    progress(&phone, 70.0).await;
    webdav.hold_write.store(true, Ordering::SeqCst);
    let write = tokio::spawn({
        let (phone, url) = (phone.clone(), url.clone());
        async move { run(&phone, &url, password).await }
    });
    tokio::time::timeout(Duration::from_secs(10), webdav.wrote.notified())
        .await
        .unwrap();
    progress(&phone, 95.0).await;
    webdav.release.notify_one();
    write.await.unwrap().unwrap();
    assert_eq!(position(&phone).await, Some(95.0));
    run(&phone, &url, password).await.unwrap();
    run(&tv, &url, password).await.unwrap();
    assert_eq!(position(&tv).await, Some(95.0));

    dispatch(
        &tv,
        "library.history.remove",
        json!({"items":[{"pluginId":"fixture.library","mediaId":"show"}]}),
    )
    .await
    .unwrap();
    run(&tv, &url, password).await.unwrap();
    run(&phone, &url, password).await.unwrap();
    assert_eq!((position(&phone).await, position(&tv).await), (None, None));
    task.abort();
}

#[tokio::test]
async fn independent_flags_and_deletions_converge() {
    let (url, _, task) = server().await;
    let (_phone_dir, phone) = host().await;
    let (_tv_dir, tv) = host().await;
    let (_third_dir, third) = host().await;
    let password = "library fixture";
    let item = json!({"id":"show","title":"测试作品"});
    dispatch(
        &phone,
        "library.put",
        json!({"pluginId":"fixture.library","item":item,"favorite":true}),
    )
    .await
    .unwrap();
    progress(&phone, 40.0).await;
    run(&phone, &url, password).await.unwrap();
    run(&tv, &url, password).await.unwrap();
    run(&third, &url, password).await.unwrap();

    dispatch(
        &phone,
        "library.put",
        json!({"pluginId":"fixture.library","item":item,"favorite":false}),
    )
    .await
    .unwrap();
    progress(&phone, 95.0).await;
    let track = |episodes: Value, enable| {
        json!({
            "pluginId":"fixture.library","item":item,"playlistId":"main","enable":enable,"episodes":episodes
        })
    };
    dispatch(
        &tv,
        "library.tracking.sync",
        track(json!([{"id":"ep","index":1,"label":"第一集"}]), true),
    )
    .await
    .unwrap();
    run(&phone, &url, password).await.unwrap();
    run(&tv, &url, password).await.unwrap();
    run(&third, &url, password).await.unwrap();
    for device in [&phone, &tv, &third] {
        run(device, &url, password).await.unwrap();
        let state = dispatch(
            device,
            "library.get",
            json!({"pluginId":"fixture.library","mediaId":"show"}),
        )
        .await
        .unwrap();
        assert_eq!(state["favorite"], false);
        assert_eq!(state["tracking"], true);
        assert_eq!(state["lastProgress"]["positionSec"], 95.0);
    }

    let episodes =
        json!([{"id":"ep","index":1,"label":"第一集"}, {"id":"second","index":2,"label":"第二集"}]);
    dispatch(&tv, "library.tracking.sync", track(episodes, false))
        .await
        .unwrap();
    run(&tv, &url, password).await.unwrap();
    run(&phone, &url, password).await.unwrap();
    let key = json!({"pluginId":"fixture.library","mediaId":"show"});
    let updated = dispatch(&phone, "library.get", key.clone()).await.unwrap();
    assert_eq!(updated["trackingUpdate"]["label"], "第二集");
    dispatch(
        &third,
        "library.progress.set",
        json!({
            "pluginId":"fixture.library","mediaId":"show","playlistId":"main","episodeId":"second",
            "positionSec":100.0,"completed":true,
        }),
    )
    .await
    .unwrap();
    run(&third, &url, password).await.unwrap();
    run(&tv, &url, password).await.unwrap();
    let read = dispatch(&tv, "library.get", key.clone()).await.unwrap();
    assert!(read["trackingUpdate"].is_null());

    dispatch(
        &tv,
        "library.put",
        json!({"pluginId":"fixture.library","item":item,"tracking":false}),
    )
    .await
    .unwrap();
    dispatch(
        &phone,
        "library.put",
        json!({"pluginId":"fixture.library","item":item,"favorite":true}),
    )
    .await
    .unwrap();
    run(&phone, &url, password).await.unwrap();
    run(&tv, &url, password).await.unwrap();
    run(&third, &url, password).await.unwrap();
    for device in [&phone, &tv, &third] {
        run(device, &url, password).await.unwrap();
        let state = dispatch(device, "library.get", key.clone()).await.unwrap();
        assert_eq!(state["favorite"], true);
        assert_eq!(state["tracking"], false);
        assert_eq!(state["lastProgress"]["positionSec"], 100.0);
    }
    task.abort();
}
