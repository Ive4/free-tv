use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use hghub_hpp::{ipc::dispatch, PluginManager};
use serde_json::{json, Value};
use std::io::Read;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};

const SOURCE: &str = include_str!("fixtures/synthetic.js");
const FILE: &str = "/dav/hghub-plugin-config.json";

fn source(id: &str) -> String {
    SOURCE.replace("fixture.source", id).replace(
        "settings: [",
        r#"settings: [{key:"compact",type:"switch",label:"紧凑",default:false},
        {key:"shortcut",type:"switch",label:"快捷操作",default:false},
        {key:"limit",type:"number",label:"数量",default:1,min:1,max:5},
        {key:"quality",type:"select",label:"清晰度",default:"auto",options:[{value:"auto"},{value:"hd"}]},
        {key:"secret",type:"password",label:"密钥"},"#,
    )
}

type Remote = Arc<Mutex<Option<(Vec<u8>, u32)>>>;

fn uploaded_json(remote: &Remote) -> Vec<u8> {
    let bytes = remote.lock().unwrap().as_ref().unwrap().0.clone();
    let mut json = Vec::new();
    flate2::read::GzDecoder::new(bytes.as_slice())
        .read_to_end(&mut json)
        .expect("WebDAV uploads a gzip backup");
    json
}

async fn serve(State(remote): State<Remote>, request: Request) -> Response {
    let (head, body) = request.into_parts();
    if head.uri.path().starts_with("/source/") {
        let filename = head.uri.path().trim_start_matches("/source/");
        return match filename {
            "list.json" => json!({"name":"同步测试组","plugins":[
                {"id":"fixture.a","name":"A","version":"1.0.0","url":"a.js"},
                {"id":"fixture.b","name":"B","version":"1.0.0","url":"b.js"}
            ]})
            .to_string()
            .into_response(),
            "a.js" => source("fixture.a").into_response(),
            "b.js" => source("fixture.b").into_response(),
            "local.json" => json!({"name":"本机测试组","plugins":[
                {"id":"fixture.local","name":"Local","version":"1.0.0","url":"local.js"}
            ]})
            .to_string()
            .into_response(),
            "local.js" => source("fixture.local").into_response(),
            _ => StatusCode::NOT_FOUND.into_response(),
        };
    }
    if head
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        != Some("Basic ZGF2OmZpeHR1cmU=")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    match (head.method.as_str(), head.uri.path()) {
        ("PROPFIND", "/dav/") => StatusCode::MULTI_STATUS.into_response(),
        ("GET", FILE) => match &*remote.lock().unwrap() {
            Some((bytes, revision)) => {
                ([(header::ETAG, format!("\"{revision}\""))], bytes.clone()).into_response()
            }
            None => StatusCode::NOT_FOUND.into_response(),
        },
        ("PUT", FILE) => {
            let bytes = to_bytes(body, 1024 * 1024).await.unwrap().to_vec();
            let mut state = remote.lock().unwrap();
            let revision = match &*state {
                Some((_, revision)) => {
                    let expected = format!("\"{revision}\"");
                    if head
                        .headers
                        .get(header::IF_MATCH)
                        .and_then(|v| v.to_str().ok())
                        != Some(expected.as_str())
                    {
                        return StatusCode::PRECONDITION_FAILED.into_response();
                    }
                    revision + 1
                }
                None => {
                    assert_eq!(head.headers[header::IF_NONE_MATCH], "*");
                    1
                }
            };
            *state = Some((bytes, revision));
            StatusCode::CREATED.into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn command(manager: &Arc<PluginManager>, action: &str, params: Value) -> Value {
    dispatch(manager, action.into(), params).await.unwrap()
}

#[tokio::test]
async fn compressed_full_backup_restores_local_plugin_and_all_settings() {
    let remote = Remote::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(serve).with_state(remote.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let [local_dir, restored_dir] = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let local = Arc::new(PluginManager::with_mode(local_dir.path().into(), Some(false)).unwrap());
    let restored =
        Arc::new(PluginManager::with_mode(restored_dir.path().into(), Some(false)).unwrap());
    let id = "fixture.local-backup";
    let code = source(id).replace(
        "    media: {",
        r#"    endpoints: { list() { return [
      { id: "first", url: "https://first.example" },
      { id: "second", url: "https://second.example" }
    ]; } },
    media: {"#,
    );
    command(&local, "import", json!({"code":code})).await;
    local
        .settings_set(id, "label".into(), json!("custom fixture value"))
        .await
        .unwrap();
    local
        .settings_set(id, "secret".into(), json!("plugin-private-value"))
        .await
        .unwrap();
    local.endpoint_set(id, "second").await.unwrap();
    local.set_enabled(id, false).await.unwrap();
    let mut connection = json!({
        "url":format!("{base}/dav/"),"username":"dav","password":"fixture",
        "backupPassword":"separate backup passphrase","order":[id]
    });
    let draft = command(&local, "sync.upload.prepare", connection.clone()).await;
    command(&local, "sync.upload", json!({"token":draft["token"]})).await;
    let bytes = remote.lock().unwrap().as_ref().unwrap().0.clone();
    assert!(bytes.starts_with(b"HGHUBBK\x01"));
    assert!(!bytes
        .windows(b"plugin-private-value".len())
        .any(|word| word == b"plugin-private-value"));

    connection["order"] = json!([]);
    let mut wrong = connection.clone();
    wrong["backupPassword"] = json!("different passphrase");
    assert_eq!(
        dispatch(&restored, "sync.download".into(), wrong)
            .await
            .unwrap_err()
            .code,
        "WEBDAV_BACKUP_PASSWORD"
    );
    assert!(restored.list().await.is_empty());

    let draft = command(&restored, "sync.download", connection).await;
    let applied = command(
        &restored,
        "sync.apply",
        json!({"token":draft["token"],"order":[]}),
    )
    .await;
    assert_eq!(applied["installed"], json!([id]));
    assert_eq!(
        std::fs::read_to_string(restored_dir.path().join(id).join("plugin.js")).unwrap(),
        code
    );
    let settings = restored.settings_get(id).await.unwrap();
    assert_eq!(settings["label"], "custom fixture value");
    assert_eq!(settings["secret"], "plugin-private-value");
    let restored_plugins = restored.list().await;
    assert!(!restored_plugins[0].configured_enabled);
    assert_eq!(restored_plugins[0].endpoint["id"], "second");
    server.abort();
}

#[tokio::test]
async fn installs_missing_plugins_and_applies_preferences_after_confirmation() {
    let remote = Remote::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(serve).with_state(remote.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let [sender_dir, receiver_dir] = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let sender = Arc::new(PluginManager::with_mode(sender_dir.path().into(), Some(false)).unwrap());
    let receiver =
        Arc::new(PluginManager::with_mode(receiver_dir.path().into(), Some(false)).unwrap());
    let direct = format!("{base}/source/a.js");
    let list = format!("{base}/source/list.json");
    let draft = command(
        &sender,
        "distribution.preview",
        json!({
            "locations":[direct,list],"requestId":"restore-preview","kind":"hpp"
        }),
    )
    .await;
    let items = draft["items"].as_array().unwrap();
    command(&sender, "distribution.apply", json!({
        "token":draft["token"],"selected":[items[0]["key"],items[2]["key"]],"requestId":"restore-install"
    })).await;
    sender
        .settings_set("fixture.b", "limit".into(), json!(4))
        .await
        .unwrap();
    sender.set_enabled("fixture.b", false).await.unwrap();
    let mut connection = json!({
        "url":format!("{base}/dav/"),"username":"dav","password":"fixture","order":["fixture.b","fixture.a"]
    });
    let draft = command(&sender, "sync.upload.prepare", connection.clone()).await;
    command(&sender, "sync.upload", json!({"token":draft["token"]})).await;
    let exported: Value = serde_json::from_slice(&uploaded_json(&remote)).unwrap();
    assert_eq!(
        exported["plugins"]["fixture.a"]["source"],
        json!({"location":direct,"kind":"hpp"})
    );
    assert_eq!(
        exported["plugins"]["fixture.b"]["source"],
        json!({"location":list,"kind":"hpp"})
    );

    connection["order"] = json!([]);
    let draft = command(&receiver, "sync.download", connection.clone()).await;
    assert_eq!(draft["install"].as_array().unwrap().len(), 2);
    assert!(receiver.list().await.is_empty());
    let applied = command(
        &receiver,
        "sync.apply",
        json!({"token":draft["token"],"order":[]}),
    )
    .await;
    assert_eq!(applied["installed"], json!(["fixture.a", "fixture.b"]));
    assert_eq!(applied["order"], json!(["fixture.b", "fixture.a"]));
    assert_eq!(
        receiver.settings_get("fixture.b").await.unwrap()["limit"],
        4
    );
    let plugins = command(&receiver, "list", json!({})).await;
    assert_eq!(plugins[1]["configuredEnabled"], false);

    let legacy_dir = tempfile::tempdir().unwrap();
    let legacy_receiver =
        Arc::new(PluginManager::with_mode(legacy_dir.path().into(), Some(false)).unwrap());
    let mut legacy = exported;
    legacy["version"] = json!(1);
    for plugin in legacy["plugins"].as_object_mut().unwrap().values_mut() {
        plugin.as_object_mut().unwrap().remove("source");
    }
    legacy["subscriptions"] = json!([{"location":list,"kind":"hpp"}]);
    remote.lock().unwrap().as_mut().unwrap().0 = serde_json::to_vec(&legacy).unwrap();
    let draft = command(&legacy_receiver, "sync.download", connection).await;
    assert_eq!(draft["lookup"], true);
    let applied = command(
        &legacy_receiver,
        "sync.apply",
        json!({"token":draft["token"],"order":[]}),
    )
    .await;
    assert_eq!(applied["installed"], json!(["fixture.a", "fixture.b"]));
    server.abort();
}

#[tokio::test]
async fn webdav_previews_applies_and_keeps_private_and_unlisted_data_on_each_host() {
    let remote = Remote::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(serve).with_state(remote.clone());
    let handle = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let [sender, receiver] = dirs
        .each_ref()
        .map(|dir| Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap()));
    let mut connection =
        json!({"url":format!("{base}/dav/"),"username":"dav","password":"fixture"});
    command(&sender, "sync.test", connection.clone()).await;
    let subscription = format!("{base}/source/list.json");
    for manager in [&sender, &receiver] {
        let preview = command(
            manager,
            "distribution.preview",
            json!({"kind":"hpp","locations":[subscription],"requestId":"list"}),
        )
        .await;
        let items: Vec<_> = preview["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| {
                assert!(item["error"].is_null(), "{item}");
                item["key"].clone()
            })
            .collect();
        if Arc::ptr_eq(manager, &sender) {
            command(
                manager,
                "subscriptions.save",
                json!({"token":preview["token"],"location":subscription}),
            )
            .await;
        }
        command(
            manager,
            "distribution.apply",
            json!({"token":preview["token"],"selected":items,"requestId":"install"}),
        )
        .await;
    }
    let private_subscription = format!("{subscription}?key=private-subscription");
    let preview = command(
        &sender,
        "distribution.preview",
        json!({"kind":"hpp","locations":[private_subscription],"requestId":"private"}),
    )
    .await;
    command(
        &sender,
        "subscriptions.save",
        json!({"token":preview["token"],"location":private_subscription}),
    )
    .await;
    let local_files = tempfile::tempdir().unwrap();
    let private_list = local_files.path().join("private-local-path.json");
    std::fs::write(
        local_files.path().join("absent.js"),
        source("fixture.absent"),
    )
    .unwrap();
    std::fs::write(
        &private_list,
        json!({"name":"设备独有组","plugins":[
            {"id":"fixture.absent","name":"Absent","version":"1.0.0","url":"absent.js"}
        ]})
        .to_string(),
    )
    .unwrap();
    let local_subscription = format!("{base}/source/local.json");
    for (manager, location) in [
        (&sender, private_list.to_str().unwrap()),
        (&receiver, local_subscription.as_str()),
    ] {
        let preview = command(
            manager,
            "distribution.preview",
            json!({"kind":"hpp","locations":[location],"requestId":"extra-group"}),
        )
        .await;
        command(manager,"distribution.apply",json!({"token":preview["token"],"selected":[preview["items"][0]["key"]],"requestId":"extra-install"})).await;
    }
    sender.set_enabled("fixture.b", false).await.unwrap();
    for (manager, password, label) in [
        (&sender, "private-password", "private-text"),
        (&receiver, "local-password", "local-text"),
    ] {
        manager
            .settings_set("fixture.a", "secret".into(), json!(password))
            .await
            .unwrap();
        manager
            .settings_set("fixture.a", "label".into(), json!(label))
            .await
            .unwrap();
    }
    for (key, value) in [
        ("compact", json!(true)),
        ("limit", json!(4)),
        ("quality", json!("hd")),
        ("shortcut", json!(false)),
    ] {
        sender
            .settings_set("fixture.a", key.into(), value)
            .await
            .unwrap();
    }
    command(
        &sender,
        "groups.enable",
        json!({"id":"fixture.a","enabled":false}),
    )
    .await;
    for manager in [&sender, &receiver] {
        command(manager,"library.put",json!({"pluginId":"fixture.a","item":{"id":"private-library-item","title":"设备收藏"},"favorite":true})).await;
    }
    connection["order"] = json!(["fixture.b", "fixture.absent", "fixture.a"]);
    let upload = command(&sender, "sync.upload.prepare", connection.clone()).await;
    assert_eq!(upload["exists"], false);
    assert!(remote.lock().unwrap().is_none());
    command(&sender, "sync.upload", json!({"token":upload["token"]})).await;
    let bytes = uploaded_json(&remote);
    let exported = String::from_utf8(bytes.clone()).unwrap();
    for forbidden in [
        "private-password",
        "private-text",
        "private-subscription",
        "private-local-path",
        "private-library-item",
        "allowInsecureHttp",
        "storage",
        "username",
        "password",
    ] {
        assert!(!exported.contains(forbidden), "export contains {forbidden}");
    }
    let mut remote_json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        remote_json["plugins"]["fixture.a"]["settings"],
        json!({"compact":true,"limit":4,"quality":"hd","shortcut":false})
    );

    let upload = command(&sender, "sync.upload.prepare", connection.clone()).await;
    assert_eq!(upload["exists"], true);
    remote.lock().unwrap().as_mut().unwrap().1 += 1;
    let conflict = dispatch(
        &sender,
        "sync.upload".into(),
        json!({"token":upload["token"]}),
    )
    .await
    .unwrap_err();
    assert_eq!(conflict.code, "WEBDAV_CONFLICT");
    remote_json["plugins"]["fixture.a"]["settings"]["secret"] = json!("remote-password");
    remote_json["plugins"]["fixture.a"]["settings"]["label"] = json!("remote-text");
    remote.lock().unwrap().as_mut().unwrap().0 = serde_json::to_vec(&remote_json).unwrap();

    let local_order = json!(["fixture.a", "fixture.local", "fixture.b"]);
    connection["order"] = local_order.clone();
    let download = command(&receiver, "sync.download", connection.clone()).await;
    assert_eq!(download["enabled"][0]["id"], "fixture.b");
    assert_eq!(
        download["groups"],
        json!([{"name":"同步测试组","enabled":false}])
    );
    assert_eq!(download["settings"][0]["count"], 4);
    assert_eq!(download["subscriptions"], json!([subscription]));
    assert_eq!(download["missing"], json!(["fixture.absent"]));
    assert_eq!(download["orderChanged"], true);
    assert!(receiver.list().await.iter().all(|p| p.enabled));
    receiver
        .settings_set("fixture.a", "limit".into(), json!(3))
        .await
        .unwrap();
    assert!(dispatch(
        &receiver,
        "sync.apply".into(),
        json!({"token":download["token"], "order":local_order})
    )
    .await
    .is_err());
    assert!(receiver.update_state().subscriptions.is_empty());
    assert!(receiver.list().await.iter().all(|p| p.enabled));

    let download = command(&receiver, "sync.download", connection.clone()).await;
    let index = dirs[1].path().join("index.json");
    let saved_index = dirs[1].path().join("index.saved");
    std::fs::rename(&index, &saved_index).unwrap();
    std::fs::create_dir(&index).unwrap();
    assert!(dispatch(
        &receiver,
        "sync.apply".into(),
        json!({"token":download["token"],"order":local_order})
    )
    .await
    .is_err());
    assert!(receiver.update_state().subscriptions.is_empty());
    assert!(receiver.list().await.iter().all(|p| p.enabled));
    std::fs::remove_dir(&index).unwrap();
    std::fs::rename(&saved_index, &index).unwrap();

    let download = command(&receiver, "sync.download", connection.clone()).await;
    let applied = command(
        &receiver,
        "sync.apply",
        json!({"token":download["token"],"order":local_order}),
    )
    .await;
    let synced_order = json!(["fixture.b", "fixture.local", "fixture.a"]);
    assert_eq!(applied["order"], synced_order);
    drop(receiver);
    let receiver = Arc::new(PluginManager::with_mode(dirs[1].path().into(), Some(false)).unwrap());
    let plugins = command(&receiver, "list", json!({})).await;
    let plugins = plugins.as_array().unwrap();
    assert_eq!(plugins.len(), 3);
    assert_eq!(plugins[0]["enabled"], false);
    assert_eq!(plugins[0]["configuredEnabled"], true);
    assert_eq!(plugins[1]["configuredEnabled"], false);
    assert_eq!(plugins[2]["enabled"], true);
    assert_eq!(
        receiver.settings_get("fixture.a").await.unwrap(),
        json!({"compact":true,"limit":4,"quality":"hd","shortcut":false,"secret":"local-password","label":"local-text"})
    );
    assert_eq!(
        receiver.update_state().subscriptions[0].location,
        subscription
    );
    assert_eq!(
        command(
            &receiver,
            "library.get",
            json!({"pluginId":"fixture.a","mediaId":"private-library-item"})
        )
        .await["favorite"],
        true
    );

    connection["order"] = synced_order.clone();
    let repeated = command(&receiver, "sync.download", connection.clone()).await;
    for field in ["enabled", "groups", "settings", "subscriptions"] {
        assert_eq!(repeated[field], json!([]));
    }
    assert_eq!(repeated["orderChanged"], false);

    // An unqualified upload merges and keeps groups and plugins unique to either device.
    let draft = command(&receiver, "sync.upload.prepare", connection.clone()).await;
    assert_eq!(draft["addedGroups"], 1);
    assert_eq!(draft["keptGroups"], 1);
    command(&receiver, "sync.upload", json!({"token":draft["token"]})).await;
    let merged: Value = serde_json::from_slice(&uploaded_json(&remote)).unwrap();
    assert_eq!(merged["groups"].as_object().unwrap().len(), 3);
    assert!(merged["plugins"].get("fixture.absent").is_some());
    assert!(merged["plugins"].get("fixture.local").is_some());
    assert!(merged["plugins"]["fixture.a"]["settings"]
        .get("secret")
        .is_none());

    connection["mode"] = json!("overwrite");
    let draft = command(&receiver, "sync.upload.prepare", connection.clone()).await;
    command(&receiver, "sync.upload", json!({"token":draft["token"]})).await;
    let mut overwritten: Value = serde_json::from_slice(&uploaded_json(&remote)).unwrap();
    assert_eq!(overwritten["groups"].as_object().unwrap().len(), 2);
    assert!(overwritten["plugins"].get("fixture.absent").is_none());
    assert!(overwritten["plugins"]["fixture.a"]["settings"]
        .get("shortcut")
        .is_some());

    // Pull overwrite drops scoped omissions after preview, preserving local credentials and files.
    for location in [&local_subscription, &private_subscription] {
        let preview = command(
            &receiver,
            "distribution.preview",
            json!({"kind":"hpp","locations":[location],"requestId":"save-local"}),
        )
        .await;
        command(
            &receiver,
            "subscriptions.save",
            json!({"token":preview["token"],"location":location}),
        )
        .await;
    }
    overwritten["plugins"]["fixture.a"]["settings"]
        .as_object_mut()
        .unwrap()
        .remove("quality");
    remote.lock().unwrap().as_mut().unwrap().0 = serde_json::to_vec(&overwritten).unwrap();
    let preview = command(&receiver, "sync.download", connection.clone()).await;
    assert_eq!(preview["removedSubscriptions"], json!([local_subscription]));
    assert_eq!(preview["settings"][0]["count"], 1);
    let applied = command(
        &receiver,
        "sync.apply",
        json!({"token":preview["token"],"order":synced_order}),
    )
    .await;
    assert!(applied.get("order").is_none());
    let stored = receiver.settings_get("fixture.a").await.unwrap();
    assert_eq!(stored["quality"], "auto");
    assert_eq!(stored["secret"], "local-password");
    let subscriptions: Vec<_> = receiver
        .update_state()
        .subscriptions
        .into_iter()
        .map(|sub| sub.location)
        .collect();
    assert_eq!(subscriptions, vec![subscription, private_subscription]);
    assert_eq!(receiver.list().await.len(), 3);
    handle.abort();
}

#[tokio::test]
async fn collection_survives_v3_overwrite() {
    let remote = Remote::default();
    let collection_root = Arc::new(AtomicBool::new(false));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route(
            "/source/shared.json",
            axum::routing::get({
                let collection_root = collection_root.clone();
                move || {
                    let is_collection = collection_root.load(Ordering::Relaxed);
                    async move {
                        if is_collection {
                            json!({"format":"freetv-collection","version":1,"name":"Fixture collection",
                                   "sources":[{"type":"hpp","url":"list.json"}]})
                        } else {
                            json!({"plugins":[{"id":"fixture.a","name":"A","version":"1.0.0","url":"a.js"}]})
                        }
                        .to_string()
                    }
                }
            }),
        )
        .fallback(serve)
        .with_state(remote.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let [sender_dir, receiver_dir] = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let sender = Arc::new(PluginManager::with_mode(sender_dir.path().into(), Some(false)).unwrap());
    let receiver =
        Arc::new(PluginManager::with_mode(receiver_dir.path().into(), Some(false)).unwrap());
    let location = format!("{base}/source/shared.json");
    let mut connection = json!({
        "url":format!("{base}/dav/"),"username":"dav","password":"fixture",
        "backupPassword":"separate backup passphrase","order":[]
    });

    let preview = command(
        &sender,
        "distribution.preview",
        json!({
            "kind":"hpp","locations":[location],"requestId":"ordinary-preview"
        }),
    )
    .await;
    let state = command(
        &sender,
        "subscriptions.save",
        json!({
            "token":preview["token"],"location":location
        }),
    )
    .await;
    assert_eq!(state["subscriptions"][0]["kind"], "hpp");
    let upload = command(&sender, "sync.upload.prepare", connection.clone()).await;
    command(&sender, "sync.upload", json!({"token":upload["token"]})).await;
    assert!(remote
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .0
        .starts_with(b"HGHUBBK\x01"));

    let before_collection = command(&receiver, "sync.download", connection.clone()).await;
    assert_eq!(before_collection["subscriptions"], json!([location]));
    collection_root.store(true, Ordering::Relaxed);
    let preview = command(
        &receiver,
        "distribution.preview",
        json!({
            "kind":"auto","locations":[location],"requestId":"collection-preview"
        }),
    )
    .await;
    let state = command(
        &receiver,
        "subscriptions.save",
        json!({
            "token":preview["token"],"location":location
        }),
    )
    .await;
    let id = state["subscriptions"][0]["id"].clone();
    let local_root = format!("{location}?device=local");
    let preview = command(
        &receiver,
        "distribution.preview",
        json!({
            "kind":"auto","locations":[local_root],"requestId":"local-collection-preview"
        }),
    )
    .await;
    command(
        &receiver,
        "subscriptions.save",
        json!({
            "token":preview["token"],"location":local_root
        }),
    )
    .await;

    let stale = dispatch(
        &receiver,
        "sync.apply".into(),
        json!({
            "token":before_collection["token"],"order":[]
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(stale.code, "INVALID_ARGUMENT");
    assert!(stale.message.contains("本机插件配置已变化"));
    for mode in ["merge", "overwrite"] {
        connection["mode"] = json!(mode);
        let download = command(&receiver, "sync.download", connection.clone()).await;
        assert_eq!(download["subscriptions"], json!([]));
        assert_eq!(download["updatedSubscriptions"], json!([]));
        assert_eq!(download["removedSubscriptions"], json!([]));
        command(
            &receiver,
            "sync.apply",
            json!({"token":download["token"],"order":[]}),
        )
        .await;
        let state = command(&receiver, "updates.state", json!({})).await;
        let same_address_subscriptions: Vec<_> = state["subscriptions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|sub| sub["location"] == location)
            .collect();
        assert_eq!(same_address_subscriptions.len(), 1);
        assert_eq!(same_address_subscriptions[0]["kind"], "collection");
        assert_eq!(same_address_subscriptions[0]["id"], id);
        assert!(state["subscriptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|sub| { sub["location"] == local_root && sub["kind"] == "collection" }));
        let refreshed = command(
            &receiver,
            "subscriptions.refresh",
            json!({
                "id":id,"requestId":format!("refresh-{mode}")
            }),
        )
        .await;
        assert_eq!(refreshed["items"][0]["id"], "fixture.a");
        assert!(refreshed["items"][0]["error"].is_null());
    }
    server.abort();
}
