use axum::{extract::State, routing::get, Router};
use hghub_hpp::PluginManager;
use serde_json::json;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

async fn fixture(
    State((hits, code)): State<(Arc<AtomicUsize>, Arc<String>)>,
    headers: axum::http::HeaderMap,
) -> String {
    hits.fetch_add(1, Ordering::SeqCst);
    code.replace(
        "REPLACE",
        &format!("http://{}/update.js", headers["host"].to_str().unwrap()),
    )
}

#[tokio::test]
async fn startup_check_queues_by_policy_defers_during_playback_and_installs_when_idle() {
    let hits = Arc::new(AtomicUsize::new(0));
    let code = Arc::new(r#"export const meta={id:'fixture.automatic',name:'自动更新虚构源',version:'1.1.0',protocol:1,allowInsecureHttp:true,updateUrl:'REPLACE'};
      export default ()=>({media:{getDetail({id}){return {id,title:id,playlists:[{id:'main',episodes:[]}]};},resolvePlayback(){return {streams:[{url:'http://media.example/video.mp4',format:'progressive'}]};}}});"#.to_string());
    let app = Router::new()
        .route("/update.js", get(fixture))
        .with_state((hits.clone(), code.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/update.js", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let root = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(root.path().into(), Some(false)).unwrap());
    let original = format!(
        r#"export const meta={{id:'fixture.automatic',name:'自动更新虚构源',version:'1.0.0',protocol:1,allowInsecureHttp:true,updateUrl:'{base}'}};
      export default ()=>({{media:{{getDetail({{id}}){{return {{id,title:id,playlists:[{{id:'main',episodes:[]}}]}};}},resolvePlayback(){{return {{streams:[{{url:'http://media.example/video.mp4',format:'progressive'}}]}};}}}}}});"#
    );
    assert_eq!(
        manager
            .import_code(original, None, false)
            .await
            .unwrap()
            .status,
        "ready"
    );
    manager
        .update_policy_set(hghub_hpp::manager::UpdatePolicy {
            check_on_startup: true,
            auto_install: true,
        })
        .unwrap();
    let active = manager
        .prepare_media(
            "fixture.automatic",
            json!({"mediaId":"one","episodeId":"real","reason":"play","codecs":["h264"]}),
            0,
            None,
            "playback".into(),
        )
        .await
        .unwrap();
    let state = manager.startup_updates("startup").await.unwrap();
    assert_eq!(manager.list().await[0].meta.version, "1.0.0");
    assert_eq!(
        state
            .items
            .iter()
            .find(|v| v.id == "fixture.automatic")
            .unwrap()
            .status,
        "deferred"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    manager.sessions.release(&active.session_id);
    let installed = manager
        .apply_pending_updates(None, "idle", true)
        .await
        .unwrap();
    assert!(installed.changed);
    assert_eq!(manager.list().await[0].meta.version, "1.1.0");
    assert_eq!(
        installed
            .items
            .iter()
            .find(|v| v.id == "fixture.automatic")
            .unwrap()
            .status,
        "installed"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "installation reuses already downloaded update bytes"
    );
    assert_eq!(
        manager
            .check_updates(vec!["fixture.automatic".into()], "manual-a")
            .await
            .unwrap()
            .statuses[0]
            .status,
        "current"
    );
    assert_eq!(
        manager
            .check_updates(vec!["fixture.automatic".into()], "manual-b")
            .await
            .unwrap()
            .statuses[0]
            .status,
        "current"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        3,
        "manual checks bypass the automatic 24-hour interval"
    );
    server.abort();
}

#[tokio::test]
async fn startup_policy_off_skips_network_and_automatic_install_off_keeps_updates_available() {
    let hits = Arc::new(AtomicUsize::new(0));
    let code = Arc::new("export const meta={id:'fixture.off',name:'关闭的虚构更新',version:'1.1.0',protocol:1,allowInsecureHttp:true,updateUrl:'REPLACE'};export default()=>({media:{getDetail(){return {id:'x',title:'x',playlists:[{id:'main',episodes:[]}]};},resolvePlayback(){return {streams:[{url:'http://media.example/a',format:'progressive'}]};}}});".into());
    let app = Router::new()
        .route("/update.js", get(fixture))
        .with_state((hits.clone(), code));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/update.js", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let original = format!("export const meta={{id:'fixture.off',name:'关闭的虚构更新',version:'1.0.0',protocol:1,allowInsecureHttp:true,updateUrl:'{base}'}};export default()=>({{media:{{getDetail(){{return {{id:'x',title:'x',playlists:[{{id:'main',episodes:[]}}]}};}},resolvePlayback(){{return {{streams:[{{url:'http://media.example/a',format:'progressive'}}]}};}}}}}});");
    manager.import_code(original, None, false).await.unwrap();
    let state = manager.startup_updates("disabled-startup").await.unwrap();
    assert!(state.items.is_empty());
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    manager
        .update_policy_set(hghub_hpp::manager::UpdatePolicy {
            check_on_startup: false,
            auto_install: false,
        })
        .unwrap();
    let check = manager
        .check_updates(vec!["fixture.off".into()], "manual")
        .await
        .unwrap();
    assert_eq!(check.statuses[0].status, "available");
    let state = manager
        .apply_pending_updates(None, "no-auto-install", true)
        .await
        .unwrap();
    assert!(!state.changed);
    assert_eq!(manager.list().await[0].meta.version, "1.0.0");
    assert_eq!(state.items[0].status, "available");
    server.abort();
}

#[tokio::test]
async fn check_updates_and_startup_updates_handle_over_500_plugins_with_deduped_manifest_fetch() {
    use hghub_hpp::ipc;
    use std::sync::Mutex;

    let count = 505usize;
    let sites: Vec<_> = (0..count)
        .map(|i| {
            json!({
                "key": format!("site-{i}"),
                "name": format!("测试源 {i}"),
                "type": 1,
                "api": format!("http://vod.example/api/{i}")
            })
        })
        .collect();
    let config = Arc::new(Mutex::new(json!({ "name": "大合集", "sites": sites })));
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/tvbox.json",
            get(
                |State((hits, config)): State<(Arc<AtomicUsize>, Arc<Mutex<serde_json::Value>>)>| async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    config.lock().unwrap().to_string()
                },
            ),
        )
        .with_state((hits.clone(), config.clone()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/tvbox.json", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let root = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(root.path().into(), Some(false)).unwrap());
    let preview = ipc::dispatch(
        &manager,
        "distribution.preview".into(),
        json!({ "kind": "tvbox", "locations": [url], "requestId": "preview-505" }),
    )
    .await
    .unwrap();
    let preview_items = preview["items"].as_array().unwrap();
    assert_eq!(preview_items.len(), count);
    let keys: Vec<_> = preview_items
        .iter()
        .map(|item| item["key"].as_str().unwrap().to_owned())
        .collect();
    ipc::dispatch(
        &manager,
        "distribution.apply".into(),
        json!({
            "token": preview["token"],
            "selected": keys,
            "installOnly": true,
            "concurrency": 32,
            "requestId": "apply-505"
        }),
    )
    .await
    .unwrap();
    let all_ids: Vec<_> = manager.list().await.into_iter().map(|p| p.meta.id).collect();
    assert_eq!(all_ids.len(), count);

    {
        let mut guard = config.lock().unwrap();
        let arr = guard["sites"].as_array_mut().unwrap();
        arr[0]["name"] = json!("测试源 0 新版");
        arr[count - 1]["name"] = json!("测试源 504 新版");
    }

    hits.store(0, Ordering::SeqCst);
    let check = manager
        .check_updates(all_ids, "over-500-manual")
        .await
        .unwrap();
    assert_eq!(check.statuses.len(), count);
    assert_eq!(
        check
            .statuses
            .iter()
            .filter(|s| s.status == "available")
            .count(),
        2
    );
    assert_eq!(
        check
            .statuses
            .iter()
            .filter(|s| s.status == "current")
            .count(),
        count - 2
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "manual check must fetch shared manifest only once"
    );

    manager
        .update_policy_set(hghub_hpp::manager::UpdatePolicy {
            check_on_startup: true,
            auto_install: false,
        })
        .unwrap();
    hits.store(0, Ordering::SeqCst);
    let state = manager.startup_updates("over-500-startup").await.unwrap();
    assert_eq!(
        state
            .checks
            .iter()
            .filter(|s| s.status == "available")
            .count(),
        2
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "startup check must fetch shared manifest only once"
    );
    server.abort();
}

#[tokio::test]
async fn background_install_defers_only_playing_plugin_and_updates_others_immediately() {
    let playing_code = Arc::new(r#"export const meta={id:'fixture.playing',name:'播放中插件',version:'1.1.0',protocol:1,allowInsecureHttp:true,updateUrl:'REPLACE'};
      export default ()=>({media:{getDetail({id}){return {id,title:id,playlists:[{id:'main',episodes:[]}]};},resolvePlayback(){return {streams:[{url:'http://media.example/video.mp4',format:'progressive'}]};}}});"#.to_string());
    let idle_code = Arc::new(r#"export const meta={id:'fixture.idle',name:'空闲插件',version:'1.1.0',protocol:1,allowInsecureHttp:true,updateUrl:'REPLACE'};
      export default ()=>({media:{getDetail({id}){return {id,title:id,playlists:[{id:'main',episodes:[]}]};},resolvePlayback(){return {streams:[{url:'http://media.example/video.mp4',format:'progressive'}]};}}});"#.to_string());
    let hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route(
            "/playing.js",
            get(
                |State((hits, code)): State<(Arc<AtomicUsize>, Arc<String>)>,
                 headers: axum::http::HeaderMap| async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    code.replace(
                        "REPLACE",
                        &format!("http://{}/playing.js", headers["host"].to_str().unwrap()),
                    )
                },
            ),
        )
        .with_state((hits.clone(), playing_code))
        .merge(
            Router::new()
                .route(
                    "/idle.js",
                    get(
                        |State(code): State<Arc<String>>,
                         headers: axum::http::HeaderMap| async move {
                            code.replace(
                                "REPLACE",
                                &format!("http://{}/idle.js", headers["host"].to_str().unwrap()),
                            )
                        },
                    ),
                )
                .with_state(idle_code),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let root = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(root.path().into(), Some(false)).unwrap());
    for (id, name, path) in [
        ("fixture.playing", "播放中插件", "/playing.js"),
        ("fixture.idle", "空闲插件", "/idle.js"),
    ] {
        let code = format!(
            r#"export const meta={{id:'{id}',name:'{name}',version:'1.0.0',protocol:1,allowInsecureHttp:true,updateUrl:'http://{addr}{path}'}};
          export default ()=>({{media:{{getDetail({{id}}){{return {{id,title:id,playlists:[{{id:'main',episodes:[]}}]}};}},resolvePlayback(){{return {{streams:[{{url:'http://media.example/video.mp4',format:'progressive'}}]}};}}}}}});"#
        );
        assert_eq!(
            manager.import_code(code, None, false).await.unwrap().status,
            "ready"
        );
    }

    let check = manager
        .check_updates(
            vec!["fixture.playing".into(), "fixture.idle".into()],
            "check-2",
        )
        .await
        .unwrap();
    assert_eq!(
        check
            .statuses
            .iter()
            .filter(|s| s.status == "available")
            .count(),
        2
    );

    let active = manager
        .prepare_media(
            "fixture.playing",
            json!({"mediaId":"one","episodeId":"real","reason":"play","codecs":["h264"]}),
            0,
            None,
            "play-1".into(),
        )
        .await
        .unwrap();
    assert!(manager.sessions.has_plugin_playback("fixture.playing"));

    let state = manager
        .apply_pending_updates_with_options(
            Some(vec!["fixture.playing".into(), "fixture.idle".into()]),
            "bg-defer",
            false,
            true,
        )
        .await
        .unwrap();
    assert!(state.changed);
    assert_eq!(
        state
            .items
            .iter()
            .find(|i| i.id == "fixture.idle")
            .unwrap()
            .status,
        "installed"
    );
    assert_eq!(
        state
            .items
            .iter()
            .find(|i| i.id == "fixture.playing")
            .unwrap()
            .status,
        "deferred"
    );
    let list = manager.list().await;
    assert_eq!(
        list.iter()
            .find(|p| p.meta.id == "fixture.idle")
            .unwrap()
            .meta
            .version,
        "1.1.0"
    );
    assert_eq!(
        list.iter()
            .find(|p| p.meta.id == "fixture.playing")
            .unwrap()
            .meta
            .version,
        "1.0.0"
    );
    assert!(manager.sessions.has_plugin_playback("fixture.playing"));

    manager.sessions.release(&active.session_id);
    let finished = manager
        .apply_pending_updates_with_options(
            Some(vec!["fixture.playing".into()]),
            "bg-finish",
            false,
            true,
        )
        .await
        .unwrap();
    assert!(finished.changed);
    assert_eq!(
        finished
            .items
            .iter()
            .find(|i| i.id == "fixture.playing")
            .unwrap()
            .status,
        "installed"
    );
    assert_eq!(
        manager
            .list()
            .await
            .iter()
            .find(|p| p.meta.id == "fixture.playing")
            .unwrap()
            .meta
            .version,
        "1.1.0"
    );
    server.abort();
}
