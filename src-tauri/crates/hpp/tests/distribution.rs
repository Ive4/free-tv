use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Response, Uri},
    routing::get,
    Router,
};
use hghub_hpp::{manager::ImportKind, PluginManager};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

const SOURCE: &str = include_str!("fixtures/synthetic.js");

#[tokio::test]
async fn automatic_read_previews_mixed_content_and_only_installs_after_confirmation() {
    use hghub_hpp::ipc::dispatch;
    let dir = tempfile::tempdir().unwrap();
    let opaque_plugin = "content://documents/download";
    let mislabeled_config = "content://documents/config.js";
    let unknown = "content://documents/html";
    let manager = Arc::new(PluginManager::open(dir.path().into()).unwrap()
        .with_document_reader(Arc::new(Documents(HashMap::from([
            (opaque_plugin.into(), SOURCE.as_bytes().to_vec()),
            (mislabeled_config.into(), json!({"sites":[{"key":"demo","name":"Box","type":1,"api":"https://fixture.example/api"}]}).to_string().into_bytes()),
            (unknown.into(), b"<html>download page</html>".to_vec()),
        ])))));
    let preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind":"auto","locations":[opaque_plugin,mislabeled_config,unknown],"requestId":"auto-mixed"
    })).await.unwrap();
    let rows = preview["items"].as_array().unwrap();
    assert_eq!(rows[0]["kind"], "hpp");
    assert_eq!(rows[1]["kind"], "tvbox");
    assert!(rows[2]["error"].is_object());
    assert!(manager.list().await.is_empty());
    let ambiguous = dispatch(&manager, "distribution.preview".into(), json!({
        "kind":"auto","content":"{\"sites\":[],\"plugins\":[]}","requestId":"auto-ambiguous"
    })).await.unwrap();
    assert!(ambiguous["items"][0]["error"]["message"].as_str().unwrap().contains("手动选择"));
    let paste = dispatch(&manager, "distribution.preview".into(), json!({
        "kind":"auto","content":SOURCE,"requestId":"auto-paste"
    })).await.unwrap();
    assert_eq!(paste["items"][0]["kind"], "hpp");
    assert!(manager.list().await.is_empty());
    let report = dispatch(&manager, "distribution.apply".into(), json!({
        "token":paste["token"],"selected":[paste["items"][0]["key"]],"requestId":"auto-install","installOnly":true
    })).await.unwrap();
    assert_eq!(report["items"][0]["plugin"]["meta"]["id"], "fixture.source");
    assert_eq!(report["items"][0]["plugin"]["enabled"], false);
    assert!(report["items"][0]["plugin"]["origin"].is_null());
}

struct Documents(HashMap<String, Vec<u8>>);
impl hghub_hpp::manager::DocumentReader for Documents {
    fn read(&self, location: &str, limit: usize) -> hghub_hpp::Result<Vec<u8>> {
        let data = self
            .0
            .get(location)
            .ok_or_else(|| hghub_hpp::PluginError::new("NOT_FOUND", "Document not found"))?;
        Ok(data.iter().take(limit + 1).copied().collect())
    }
}

#[tokio::test]
async fn opaque_document_import_preserves_origin_and_isolates_invalid_files() {
    let dir = tempfile::tempdir().unwrap();
    let uri = "content://documents/primary%3ADownload%2Fplugin.js";
    let large = "content://documents/oversize.js";
    let invalid = "content://documents/non-utf8.js";
    let list = "content://documents/list.json";
    let manager = PluginManager::open(dir.path().into()).unwrap()
        .with_document_reader(Arc::new(Documents(HashMap::from([
            (uri.into(), SOURCE.as_bytes().to_vec()),
            (large.into(), vec![b' '; 2 * 1024 * 1024 + 1]),
            (invalid.into(), vec![0xff]),
            (list.into(), json!({"plugins":[
                {"id":"fixture.remote","name":"Remote","version":"1.0.0","url":"https://plugins.example/demo.js"},
                {"id":"fixture.relative","name":"Relative","version":"1.0.0","url":"demo.js"}
            ]}).to_string().into_bytes()),
        ]))));
    let preview = manager
        .preview_import(
            ImportKind::Hpp,
            vec![uri.into(), large.into(), invalid.into()],
            "documents",
        )
        .await
        .unwrap();
    assert!(preview.items[0].error.is_none());
    assert!(preview.items[1]
        .error
        .as_ref()
        .unwrap()
        .message
        .contains("2 MiB"));
    assert!(preview.items[2]
        .error
        .as_ref()
        .unwrap()
        .message
        .contains("UTF-8"));
    let report = manager
        .apply_import(
            &preview.token,
            keys(&preview),
            false,
            true,
            "install-document",
        )
        .await
        .unwrap();
    let plugin = report.items[0].plugin.as_ref().unwrap();
    assert_eq!(plugin.source.as_deref(), Some(uri));
    assert_eq!(plugin.status, "disabled");
    let preview = manager
        .preview_import(ImportKind::Hpp, vec![list.into()], "document-list")
        .await
        .unwrap();
    assert_eq!(preview.items[0].source, "https://plugins.example/demo.js");
    assert!(preview.items[0].error.is_none());
    assert_eq!(preview.items[1].error.as_ref().unwrap().code, "UNSUPPORTED");
}
fn code(version: &str) -> String {
    SOURCE.replace("version: \"1.0.0\"", &format!("version: \"{version}\""))
}
fn keys(preview: &hghub_hpp::manager::ImportPreview) -> Vec<String> {
    preview
        .items
        .iter()
        .filter(|i| i.error.is_none())
        .map(|i| i.key.clone())
        .collect()
}

#[tokio::test]
async fn granted_directory_resolves_opaque_ids_and_only_reads_selected_plugins() {
    struct TreeDocuments {
        files: Documents,
        reads: Mutex<Vec<String>>,
        references: Mutex<Vec<String>>,
    }
    impl hghub_hpp::manager::DocumentReader for TreeDocuments {
        fn read(&self, location: &str, limit: usize) -> hghub_hpp::Result<Vec<u8>> {
            self.reads.lock().unwrap().push(location.into());
            self.files.read(location, limit)
        }
        fn resolve_relative(&self, base: &str, reference: &str) -> hghub_hpp::Result<String> {
            assert_eq!(base, "content://provider/tree/root/document/opaque-list");
            self.references.lock().unwrap().push(reference.into());
            match reference {
                "sources/one.js" => Ok("content://provider/tree/root/document/opaque-one".into()),
                "wrong.js" => Ok("content://provider/tree/root/document/opaque-wrong".into()),
                "unused.js" => Ok("content://provider/tree/root/document/opaque-unused".into()),
                "../outside.js" => Err(hghub_hpp::PluginError::invalid("列表条目越出了获授权目录")),
                _ => panic!("unexpected reference {reference}"),
            }
        }
    }
    let list = "content://provider/tree/root/document/opaque-list";
    let one = "content://provider/tree/root/document/opaque-one";
    let wrong = "content://provider/tree/root/document/opaque-wrong";
    let reader = Arc::new(TreeDocuments {
        files: Documents(HashMap::from([
            (list.into(), json!({"plugins":[
                {"id":"fixture.source","name":"One","version":"1.0.0","url":"sources/one.js"},
                {"id":"fixture.source","name":"Wrong","version":"1.0.0","url":"wrong.js"},
                {"id":"fixture.unused","name":"Unused","version":"1.0.0","url":"unused.js"},
                {"id":"fixture.outside","name":"Outside","version":"1.0.0","url":"../outside.js"},
                {"id":"fixture.remote","name":"Remote","version":"1.0.0","url":"https://plugins.example/demo.js"}
            ]}).to_string().into_bytes()),
            (one.into(), SOURCE.as_bytes().to_vec()),
            (wrong.into(), SOURCE.replace("fixture.source", "fixture.wrong").into_bytes()),
        ])),
        reads: Mutex::default(),
        references: Mutex::default(),
    });
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::open(dir.path().into())
        .unwrap()
        .with_document_reader(reader.clone());
    let preview = manager
        .preview_import(ImportKind::Hpp, vec![list.into()], "directory")
        .await
        .unwrap();
    assert_eq!(*reader.reads.lock().unwrap(), vec![list]);
    assert_eq!(reader.references.lock().unwrap().len(), 4);
    assert_eq!(preview.items[0].source, one);
    assert_eq!(
        preview.items[3].error.as_ref().unwrap().code,
        "INVALID_ARGUMENT"
    );
    assert_eq!(preview.items[4].source, "https://plugins.example/demo.js");
    assert!(preview.items[4].error.is_none());
    let report = manager
        .apply_import(
            &preview.token,
            preview.items[..2]
                .iter()
                .map(|item| item.key.clone())
                .collect(),
            false,
            true,
            "directory-install",
        )
        .await
        .unwrap();
    assert_eq!(
        report.items[0].plugin.as_ref().unwrap().source.as_deref(),
        Some(list)
    );
    assert_eq!(
        report.items[0]
            .plugin
            .as_ref()
            .unwrap()
            .origin
            .as_ref()
            .unwrap()
            .location,
        one
    );
    assert!(report.items[1]
        .error
        .as_ref()
        .unwrap()
        .message
        .contains("id 或 version"));
    assert_eq!(*reader.reads.lock().unwrap(), vec![list, one, wrong]);
    assert_eq!(manager.list().await.len(), 1);
}

#[tokio::test]
async fn cancelling_directory_preview_stops_before_resolving_next_entry() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    struct BlockingDocuments {
        started: tokio::sync::Notify,
        release: Mutex<mpsc::Receiver<()>>,
        calls: AtomicUsize,
    }
    impl hghub_hpp::manager::DocumentReader for BlockingDocuments {
        fn read(&self, _: &str, _: usize) -> hghub_hpp::Result<Vec<u8>> {
            Ok(json!({"plugins":[
                {"id":"fixture.one","name":"One","version":"1.0.0","url":"one.js"},
                {"id":"fixture.two","name":"Two","version":"1.0.0","url":"two.js"}
            ]})
            .to_string()
            .into_bytes())
        }
        fn resolve_relative(&self, _: &str, _: &str) -> hghub_hpp::Result<String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.started.notify_one();
            self.release.lock().unwrap().recv().unwrap();
            Ok("content://provider/one".into())
        }
    }
    let (release, receiver) = mpsc::channel();
    let reader = Arc::new(BlockingDocuments {
        started: Default::default(),
        release: Mutex::new(receiver),
        calls: AtomicUsize::new(0),
    });
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(
        PluginManager::open(dir.path().into())
            .unwrap()
            .with_document_reader(reader.clone()),
    );
    let pending = {
        let manager = manager.clone();
        tokio::spawn(async move {
            manager
                .preview_import(
                    ImportKind::Hpp,
                    vec!["content://provider/list".into()],
                    "cancel-directory",
                )
                .await
        })
    };
    reader.started.notified().await;
    manager.cancel("cancel-directory").await;
    let outcome = tokio::time::timeout(Duration::from_secs(2), pending).await;
    release.send(()).unwrap();
    assert_eq!(outcome.unwrap().unwrap().err().unwrap().code, "CANCELLED");
    assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn cancelling_local_manifest_preview_while_file_read_is_queued() {
    use std::task::Poll;
    use tokio::sync::oneshot;

    let dir = tempfile::tempdir().unwrap();
    let manifest = dir.path().join("manifest.json");
    std::fs::write(&manifest, r#"{"plugins":[]}"#).unwrap();
    let manager = PluginManager::open(dir.path().join("plugins")).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();

    runtime.block_on(async {
        let (worker_started, started) = oneshot::channel();
        let (release_worker, released) = oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || {
            worker_started.send(()).unwrap();
            let _ = released.blocking_recv();
        });
        started.await.unwrap();

        let request_id = "cancel-local-manifest";
        let preview = manager.preview_import(
            ImportKind::Hpp,
            vec![manifest.to_string_lossy().into_owned()],
            request_id,
        );
        tokio::pin!(preview);
        assert!(
            futures_util::poll!(preview.as_mut()).is_pending(),
            "Local file preview completed while the blocking worker was occupied"
        );
        manager.cancel(request_id).await;
        let result = futures_util::poll!(preview.as_mut());

        release_worker.send(()).unwrap();
        worker.await.unwrap();

        let Poll::Ready(Err(error)) = result else {
            panic!("Local file preview did not return immediately after cancellation");
        };
        assert_eq!(error.code, "CANCELLED");
    });
}

#[tokio::test]
async fn local_manifest_selection_identity_failures_install_only_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let manager = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    std::fs::write(files.path().join("one.js"), SOURCE).unwrap();
    std::fs::write(
        files.path().join("wrong.js"),
        SOURCE.replace("fixture.source", "fixture.wrong"),
    )
    .unwrap();
    std::fs::write(
        files.path().join("manifest.json"),
        json!({"name":"虚构插件集","plugins":[
            {"id":"fixture.source","name":"正确条目","description":"列表展示简介","version":"1.0.0","url":"one.js"},
            {"id":"fixture.source","name":"身份不一致","version":"1.0.0","url":"wrong.js"},
            {"id":"fixture.missing","name":"不勾选条目","version":"1.0.0","url":"missing.js"},
            {"id":"bad/id","name":"坏条目","version":"01.0.0","url":"bad.js"}
        ]})
        .to_string(),
    )
    .unwrap();
    let location = files
        .path()
        .join("manifest.json")
        .to_string_lossy()
        .into_owned();
    let preview = manager
        .preview_import(ImportKind::Hpp, vec![location.clone()], "local-preview")
        .await
        .unwrap();
    assert_eq!(preview.items.len(), 4);
    assert_eq!(preview.items[0].description, "列表展示简介");
    assert!(preview.items[3].error.is_some());
    assert!(manager.list().await.is_empty());
    let selected = preview.items[..2].iter().map(|i| i.key.clone()).collect();
    let report = manager
        .apply_import(&preview.token, selected, false, true, "local-import")
        .await
        .unwrap();
    assert_eq!(report.items.len(), 2);
    assert_eq!(report.items[0].plugin.as_ref().unwrap().status, "disabled");
    assert_eq!(
        report.items[0]
            .plugin
            .as_ref()
            .unwrap()
            .origin
            .as_ref()
            .unwrap()
            .manifest_name
            .as_deref(),
        Some("虚构插件集")
    );
    assert!(report.items[1]
        .error
        .as_ref()
        .unwrap()
        .message
        .contains("不一致"));
    assert_eq!(manager.list().await.len(), 1);
    drop(manager);
    let manager = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    assert_eq!(
        manager.list().await[0]
            .origin
            .as_ref()
            .unwrap()
            .manifest_name
            .as_deref(),
        Some("虚构插件集")
    );
    let initial = manager.set_enabled("fixture.source", true).await.unwrap();
    manager
        .settings_set("fixture.source", "label".into(), json!("保留用户设置"))
        .await
        .unwrap();
    manager
        .call(
            "fixture.source",
            "search.search",
            json!({"query":"bytes"}),
            "store".into(),
        )
        .await
        .unwrap();
    // Multiple broken overwrites must keep the last known usable version, even across a restart.
    for v in ["1.1.0", "1.2.0"] {
        let bad = format!("export const meta={{id:'fixture.source',name:'失败更新',version:'{v}',protocol:1}};export default ()=>{{throw new Error('broken factory')}};");
        assert_eq!(
            manager
                .import_code(bad, Some("failed.js".into()), false)
                .await
                .unwrap()
                .status,
            "failed"
        );
    }
    drop(manager);
    let manager = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    assert!(manager.list().await[0].can_restore);
    let restored = manager.restore_previous("fixture.source").await.unwrap();
    assert_eq!(
        restored.origin.as_ref().unwrap().manifest_name.as_deref(),
        Some("虚构插件集")
    );
    assert_eq!(restored.meta.version, initial.meta.version);
    assert_eq!(restored.status, "ready");
    assert_eq!(
        manager.settings_get("fixture.source").await.unwrap()["label"],
        "保留用户设置"
    );
    let detail = manager
        .call(
            "fixture.source",
            "media.getDetail",
            json!({"id":"one"}),
            "detail".into(),
        )
        .await
        .unwrap();
    assert_eq!(detail["title"], "保留用户设置");
    let p = manager
        .preview_import(
            ImportKind::Hpp,
            vec![files.path().join("one.js").to_string_lossy().into_owned()],
            "single",
        )
        .await
        .unwrap();
    manager
        .apply_import(&p.token, keys(&p), false, false, "same-version")
        .await
        .unwrap();
    assert_ne!(manager.list().await[0].revision, restored.revision);
    assert!(manager
        .apply_import(&p.token, keys(&p), false, false, "replayed")
        .await
        .is_err());
    assert!(manager.list().await[0]
        .origin
        .as_ref()
        .unwrap()
        .location
        .ends_with("one.js"));
}

#[derive(Default)]
struct Fixture {
    files: HashMap<String, String>,
    redirects: HashMap<String, String>,
    requests: Vec<(String, HeaderMap)>,
    gates: HashMap<String, Arc<tokio::sync::Notify>>,
}
type Shared = Arc<Mutex<Fixture>>;
async fn serve(State(state): State<Shared>, uri: Uri, headers: HeaderMap) -> Response<Body> {
    let path = uri.path().to_string();
    let (redirect, gate) = {
        let mut fixture = state.lock().unwrap();
        fixture.requests.push((path.clone(), headers));
        (fixture.redirects.get(&path).cloned(), fixture.gates.get(&path).cloned())
    };
    if let Some(redirect) = redirect {
        return Response::builder()
            .status(302)
            .header("location", redirect)
            .body(Body::empty())
            .unwrap();
    }
    if let Some(gate) = gate {
        gate.notified().await;
    }
    if path == "/download" {
        return Response::builder()
            .status(302)
            .header("location", "/set/list")
            .body(Body::empty())
            .unwrap();
    }
    if path == "/slow" || path == "/slow.js" {
        tokio::time::sleep(Duration::from_millis(600)).await;
    }
    let state = state.lock().unwrap();
    let content = state
        .files
        .get(uri.path_and_query().unwrap().as_str())
        .or_else(|| state.files.get(&path))
        .cloned();
    Response::builder()
        .status(if content.is_some() { 200 } else { 404 })
        .body(Body::from(content.unwrap_or_default()))
        .unwrap()
}
async fn server() -> (String, Shared, tokio::task::JoinHandle<()>) {
    let state: Shared = Default::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/*path", get(serve))
        .with_state(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (base, state, task)
}

fn collection(sources: serde_json::Value) -> String {
    json!({"format":"freetv-collection","version":1,"name":"Fixture collection","sources":sources}).to_string()
}

async fn collection_preview(
    manager: &Arc<PluginManager>, location: &str, request_id: &str,
) -> hghub_hpp::Result<serde_json::Value> {
    hghub_hpp::ipc::dispatch(manager, "distribution.preview".into(),
        json!({"kind":"auto","locations":[location],"requestId":request_id})).await
}

#[tokio::test]
async fn collection_preserves_origin_and_redirect_bases() {
    let (base, state, server) = server().await;
    let box_url = format!("{base}/box?list=one");
    let kazumi_url = format!("{base}/rule");
    let hpp = |id: &str| json!({"plugins":[
        {"id":id,"name":id,"version":"1.0.0","url":"plugin.js"}
    ]}).to_string();
    {
        let mut fixture = state.lock().unwrap();
        fixture.redirects.extend([("/start".into(), "/root/collection".into()),
            ("/root/list".into(), "/real/list".into()), ("/box".into(), "/upstream/box".into())]);
        fixture.files.extend([
            ("/root/collection".into(), collection(json!([
                {"type":"hpp","url":"list"},
                {"type":"tvbox","url":box_url},
                {"type":"kazumi","url":kazumi_url},
                {"type":"miru","url":"miru.json"},
                {"type":"hpp","url":"second.json"}
            ]))),
            ("/real/list".into(), hpp("fixture.source")),
            ("/real/plugin.js".into(), code("1.0.0")),
            ("/root/second.json".into(), hpp("fixture.second")),
            ("/upstream/box".into(), json!({"sites":[{"key":"demo","name":"Box","type":1,"api":"./vod"}]}).to_string()),
            ("/rule".into(), json!({"name":"Fixture rule","version":"1.0","baseURL":"https://example.com",
                "searchURL":"https://example.com/?q=@keyword","searchList":"//a",
                "searchName":".","searchResult":".","chapterResult":"//a"}).to_string()),
            ("/root/miru.json".into(), json!([{"package":"fixture.miru","name":"Fixture Miru",
                "type":"bangumi","version":"1.0.0","url":"miru.js"}]).to_string()),
        ]);
    }
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let preview = collection_preview(&manager, &format!("{base}/start"), "collection").await.unwrap();
    assert_eq!(preview["name"], "Fixture collection");
    assert_eq!(preview["groups"].as_array().unwrap().len(), 5);
    let rows = preview["items"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert!(rows.iter().all(|row| row["error"].is_null()), "{rows:?}");
    assert_eq!(preview["groups"][1]["location"], box_url);
    assert_eq!(preview["groups"][2]["name"], "Fixture rule");
    let box_only = manager.preview_import(ImportKind::TvBox, vec![box_url], "box-only").await.unwrap();
    let kazumi_only = manager.preview_import(ImportKind::Kazumi, vec![kazumi_url], "rule-only").await.unwrap();
    assert_eq!(rows[1]["id"], box_only.items[0].id);
    assert_eq!(rows[2]["id"], kazumi_only.items[0].id);
    let plain_preview = serde_json::to_value(box_only).unwrap();
    assert!(plain_preview.get("groups").is_none());
    assert!(plain_preview["items"][0].get("groupId").is_none());
    assert!(plain_preview["items"][0].get("matchesInstalledOrigin").is_none());
    assert!(state.lock().unwrap().requests.iter().all(|(path, _)| !path.ends_with(".js")));
    let installed = manager.apply_import(preview["token"].as_str().unwrap(),
        vec![rows[0]["key"].as_str().unwrap().into()], false, false, "install").await.unwrap();
    assert_eq!(installed.items[0].plugin.as_ref().unwrap().meta.id, "fixture.source");
    let requests = &state.lock().unwrap().requests;
    assert!(requests.iter().any(|(path, _)| path == "/real/plugin.js"));
    assert!(!requests.iter().any(|(path, _)| path == "/root/repo/miru.js"));
    server.abort();
}

#[tokio::test]
async fn collection_isolates_failures_and_limits() {
    let (base, state, server) = server().await;
    state.lock().unwrap().files.extend([
        ("/sources".into(), collection(json!([
            {"type":"future","url":"unsupported"},
            {"type":"tvbox","url":"not-found"},
            {"type":"hpp","url":"empty-include","include":[]},
            {"type":"hpp","url":"list","include":["fixture.source","fixture.missing"]},
            {"type":"hpp","url":"list"}
        ]))),
        ("/list".into(), json!({"plugins":[
            {"id":"fixture.source","name":"Example","version":"1.0.0","url":"plugin.js"},
            {"id":"fixture.excluded","name":"Excluded","version":"1.0.0","url":"other.js"}
        ]}).to_string()),
        ("/plugin.js".into(), code("1.0.0")),
        ("/future".into(), json!({"format":"freetv-collection","version":2,"name":"Future","sources":[]}).to_string()),
        ("/empty".into(), collection(json!([]))),
        ("/oversized".into(), format!("{}{}", collection(json!([])), " ".repeat(1_048_577))),
        ("/too-many".into(), collection(json!(vec![json!({"type":"hpp","url":"list"}); 501]))),
    ]);
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let preview = collection_preview(&manager, &format!("{base}/sources"), "partial").await.unwrap();
    let rows = preview["items"].as_array().unwrap();
    assert!(rows.iter().any(|row| row["error"]["code"] == "UNSUPPORTED"));
    assert!(rows.iter().any(|row| row["error"]["code"] == "NETWORK"));
    assert!(rows.iter().any(|row| row["source"].as_str().unwrap().ends_with("/empty-include")
        && row["error"]["code"] == "INVALID_ARGUMENT"));
    assert!(rows.iter().any(|row| row["id"] == "fixture.missing" && !row["error"].is_null()));
    assert!(!rows.iter().any(|row| row["id"] == "fixture.excluded"));
    let selected = rows.iter().find(|row| row["id"] == "fixture.source").unwrap();
    let report = manager.apply_import(preview["token"].as_str().unwrap(),
        vec![selected["key"].as_str().unwrap().into()], false, false, "selected").await.unwrap();
    assert!(report.items[0].plugin.is_some());
    assert_eq!(state.lock().unwrap().requests.iter().filter(|(path,_)| path == "/list").count(), 1);
    assert!(!state.lock().unwrap().requests.iter().any(|(path, _)| path == "/empty-include"));
    for path in ["future", "oversized", "too-many"] {
        let invalid = collection_preview(&manager, &format!("{base}/{path}"), path).await.unwrap();
        assert_eq!(invalid["items"][0]["error"]["code"], "INVALID_ARGUMENT");
    }
    let empty = collection_preview(&manager, &format!("{base}/empty"), "empty").await.unwrap();
    assert_eq!(empty["items"], json!([]));
    server.abort();
}

#[tokio::test]
async fn collection_rejects_null_include_without_expanding_that_source() {
    let (base, state, server) = server().await;
    let list = |id| {
        json!({"plugins":[{"id":id,"name":"Fixture","version":"1.0.0","url":"plugin.js"}]})
            .to_string()
    };
    state.lock().unwrap().files.extend([
        ("/root".into(), collection(json!([
            {"type":"hpp","url":"null-include","include":null},
            {"type":"hpp","url":"valid-list"}
        ]))),
        ("/null-include".into(), list("fixture.unrequested")),
        ("/valid-list".into(), list("fixture.source")),
    ]);
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let preview = collection_preview(&manager, &format!("{base}/root"), "null-include")
        .await
        .unwrap();
    let rows = preview["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["error"]["code"], "INVALID_ARGUMENT");
    assert_eq!(rows[0]["id"], "");
    assert_eq!(rows[1]["id"], "fixture.source");
    assert!(rows[1]["error"].is_null());
    assert!(!state.lock().unwrap().requests.iter().any(|(path, _)| path == "/null-include"));
    server.abort();
}

#[tokio::test]
async fn collection_missing_ids_count_toward_batch_cap() {
    let (base, state, server) = server().await;
    let manifest = |count| {
        let mut include: Vec<_> = (0..count).map(|index| format!("missing.{index}")).collect();
        include.push("missing.0".into());
        collection(json!([
            {"type":"hpp","url":"valid-list"},
            {"type":"hpp","url":"empty-list","include":include},
            {"type":"hpp","url":"final-empty-list"}
        ]))
    };
    state.lock().unwrap().files.extend([
        ("/at-missing-cap".into(), manifest(1_999)),
        ("/over-missing-cap".into(), manifest(20_000)),
        ("/valid-list".into(), json!({"plugins":[
            {"id":"fixture.source","name":"Fixture","version":"1.0.0","url":"plugin.js"}
        ]}).to_string()),
        ("/empty-list".into(), json!({"plugins":[]}).to_string()),
        ("/final-empty-list".into(), json!({"plugins":[]}).to_string()),
    ]);
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let at_cap = collection_preview(&manager, &format!("{base}/at-missing-cap"), "at-missing-cap")
        .await
        .unwrap();
    let rows = at_cap["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2_000);
    assert!(rows[0]["error"].is_null());
    assert!(rows[1..].iter().all(|row| row["error"]["code"] == "NOT_FOUND"));
    state.lock().unwrap().requests.clear();

    let over_cap = collection_preview(&manager, &format!("{base}/over-missing-cap"), "over-missing-cap")
        .await
        .unwrap_err();
    assert_eq!(over_cap.code, "INVALID_ARGUMENT");
    assert!(!state.lock().unwrap().requests.iter().any(|(path, _)| path == "/final-empty-list"));
    server.abort();
}

#[tokio::test]
async fn collection_respects_batch_cap_and_cancel() {
    let (base, state, server) = server().await;
    let list = |prefix: &str, count: usize| {
        let plugins: Vec<_> = (0..count)
            .map(|index| json!({"id":format!("fixture.{prefix}{index}"),"name":"Fixture",
                "version":"1.0.0","url":"plugin.js"}))
            .collect();
        json!({"plugins":plugins}).to_string()
    };
    state.lock().unwrap().files.extend([
        ("/below-cap".into(), collection(json!([
            {"type":"hpp","url":"list-a"}, {"type":"hpp","url":"list-b"}
        ]))),
        ("/at-cap".into(), collection(json!([
            {"type":"hpp","url":"list-a"}, {"type":"hpp","url":"list-c"},
            {"type":"hpp","url":"list-d"}, {"type":"hpp","url":"list-e"}
        ]))),
        ("/cancel-collection".into(), collection(json!([
            {"type":"hpp","url":"slow"}, {"type":"hpp","url":"after-cancel"}
        ]))),
        ("/list-a".into(), list("a", 500)),
        ("/list-b".into(), list("b", 9)),
        ("/list-c".into(), list("c", 500)),
        ("/list-d".into(), list("d", 500)),
        ("/list-e".into(), list("e", 500)),
        ("/ordinary".into(), list("plain", 1)),
        ("/slow".into(), list("slow", 1)),
    ]);
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let preview = collection_preview(&manager, &format!("{base}/below-cap"), "below-cap").await.unwrap();
    assert_eq!(preview["items"].as_array().unwrap().len(), 509);
    for paths in [["ordinary", "at-cap"], ["at-cap", "ordinary"]] {
        let error = hghub_hpp::ipc::dispatch(&manager, "distribution.preview".into(), json!({
            "kind":"auto", "locations":paths.map(|path| format!("{base}/{path}")), "requestId":"over-cap"
        })).await.err().unwrap();
        assert_eq!(error.code, "INVALID_ARGUMENT");
    }

    let cancelling_manager = manager.clone();
    let location = format!("{base}/cancel-collection");
    let pending = tokio::spawn(async move {
        collection_preview(&cancelling_manager, &location, "cancel-collection").await
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !state.lock().unwrap().requests.iter().any(|(path, _)| path == "/slow") {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.unwrap();
    manager.cancel("cancel-collection").await;
    let error = tokio::time::timeout(Duration::from_millis(350), pending)
        .await.unwrap().unwrap().err().unwrap();
    assert_eq!(error.code, "CANCELLED");
    assert!(!state.lock().unwrap().requests.iter().any(|(path, _)| path == "/after-cancel"));
    server.abort();
}

#[tokio::test]
async fn collection_rejects_two_selected_candidates_with_one_id() {
    let (base, state, server) = server().await;
    let list = |version: &str| json!({"plugins":[{"id":"fixture.source","name":"Example","version":version,"url":"plugin.js"}]}).to_string();
    state.lock().unwrap().files.extend([
        ("/collection".into(), collection(json!([{"type":"hpp","url":"a/list"},{"type":"hpp","url":"b/list"}]))),
        ("/a/list".into(), list("1.0.0")), ("/b/list".into(), list("1.0.1")),
        ("/a/plugin.js".into(), code("1.0.0")), ("/b/plugin.js".into(), code("1.0.1")),
    ]);
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let first = manager.preview_import(ImportKind::Hpp, vec![format!("{base}/a/list")], "first").await.unwrap();
    manager.apply_import(&first.token, keys(&first), false, false, "first-install").await.unwrap();
    let preview = collection_preview(&manager, &format!("{base}/collection"), "conflict").await.unwrap();
    let rows = preview["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["matchesInstalledOrigin"], true);
    assert_eq!(rows[1]["matchesInstalledOrigin"], false);
    let chosen: Vec<String> = rows.iter().map(|row| row["key"].as_str().unwrap().into()).collect();
    let token = preview["token"].as_str().unwrap();
    match manager.apply_import(token, chosen.clone(), false, false, "duplicate").await {
        Err(error) => assert_eq!(error.code, "INVALID_ARGUMENT"),
        Ok(_) => panic!("one plugin ID must not install from two sources"),
    }
    let installed = manager.list().await;
    assert_eq!(installed[0].meta.version, "1.0.0");
    assert_eq!(installed[0].origin.as_ref().unwrap().manifest.as_deref(), Some(format!("{base}/a/list").as_str()));
    assert!(!state.lock().unwrap().requests.iter().any(|(path, _)| path == "/b/plugin.js"));
    let report = manager.apply_import(token, vec![chosen[1].clone()], false, false, "one-source").await.unwrap();
    assert_eq!(report.items[0].plugin.as_ref().unwrap().meta.version, "1.0.1");
    server.abort();
}

#[tokio::test]
async fn collection_progressive_preview_streams_and_allows_incremental_apply() {
    use hghub_hpp::ipc::dispatch;

    let (base, state, server) = server().await;
    let slow_gate = Arc::new(tokio::sync::Notify::new());
    let fast_plugin = r#"export const meta = { id: "fixture.fast", name: "Fast", version: "1.0.0", protocol: 1 };
export default () => ({ media: { getDetail(){}, resolvePlayback(){} } });"#;
    let slow_plugin = r#"export const meta = { id: "fixture.slow", name: "Slow", version: "1.0.0", protocol: 1 };
export default () => ({ media: { getDetail(){}, resolvePlayback(){} } });"#;
    {
        let mut fixture = state.lock().unwrap();
        fixture.gates.insert("/slow/list".into(), slow_gate.clone());
        fixture.files.extend([
            ("/collection".into(), collection(json!([
                {"type":"hpp","url":"fast/list"},
                {"type":"hpp","url":"slow/list"}
            ]))),
            ("/fast/list".into(), json!({"name":"Fast group","plugins":[
                {"id":"fixture.fast","name":"Fast","version":"1.0.0","url":"fast.js"}
            ]}).to_string()),
            ("/fast/fast.js".into(), fast_plugin.into()),
            ("/slow/list".into(), json!({"name":"Slow group","plugins":[
                {"id":"fixture.slow","name":"Slow","version":"1.0.0","url":"slow.js"}
            ]}).to_string()),
            ("/slow/slow.js".into(), slow_plugin.into()),
        ]);
    }
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let location = format!("{base}/collection");
    let preview_manager = manager.clone();
    let preview_location = location.clone();
    let task = tokio::spawn(async move {
        dispatch(&preview_manager, "distribution.preview".into(), json!({
            "kind": "auto",
            "locations": [preview_location],
            "progressive": true,
            "concurrency": 2,
            "requestId": "prog-preview",
        })).await
    });

    let (revision, partial) = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let progress = dispatch(&manager, "distribution.preview.progress".into(), json!({
                "requestId": "prog-preview",
            })).await.unwrap();
            if progress["preview"]["items"].as_array().is_some_and(|items| !items.is_empty()) {
                break (progress["revision"].as_u64().unwrap(), progress["preview"].clone());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(partial["loading"]["active"], true);
    assert_eq!(partial["loading"]["completedSources"], 1);
    assert_eq!(partial["loading"]["totalSources"], 2);
    assert_eq!(partial["items"][0]["id"], "fixture.fast");
    let token = partial["token"].as_str().unwrap().to_owned();
    let fast_key = partial["items"][0]["key"].as_str().unwrap().to_owned();

    let unchanged = dispatch(&manager, "distribution.preview.progress".into(), json!({
        "requestId": "prog-preview",
        "revision": revision,
    })).await.unwrap();
    assert_eq!(unchanged["unchanged"], true);
    assert!(unchanged.get("preview").is_none());

    // Save subscription and install the already-loaded item while slow/list is still blocked.
    let saved = dispatch(&manager, "subscriptions.save".into(), json!({
        "token": token,
        "locations": [location],
    })).await.unwrap();
    assert_eq!(saved["subscriptions"].as_array().unwrap().len(), 1);

    let applied_fast = dispatch(&manager, "distribution.apply".into(), json!({
        "token": token,
        "selected": [fast_key],
        "keepPreview": true,
        "requestId": "apply-fast-live",
    })).await.unwrap();
    assert_eq!(applied_fast["items"][0]["plugin"]["meta"]["id"], "fixture.fast");
    assert_eq!(manager.list().await.len(), 1);

    slow_gate.notify_waiters();
    let final_preview = task.await.unwrap().unwrap();
    assert_eq!(final_preview["token"], token);
    assert!(final_preview.get("loading").is_none());
    assert_eq!(final_preview["items"].as_array().unwrap().len(), 2);
    let slow_key = final_preview["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "fixture.slow")
        .unwrap()["key"]
        .as_str()
        .unwrap()
        .to_owned();

    let applied_slow = dispatch(&manager, "distribution.apply".into(), json!({
        "token": token,
        "selected": [slow_key],
        "keepPreview": false,
        "requestId": "apply-slow-final",
    })).await.unwrap();
    assert_eq!(applied_slow["items"][0]["plugin"]["meta"]["id"], "fixture.slow");
    assert_eq!(manager.list().await.len(), 2);

    let expired = dispatch(&manager, "distribution.apply".into(), json!({
        "token": token,
        "selected": [fast_key],
        "requestId": "apply-after-consume",
    })).await;
    assert_eq!(expired.unwrap_err().code, "INVALID_ARGUMENT");
    server.abort();
}

#[tokio::test]
async fn collection_progressive_preview_cancel_preserves_staged_items() {
    use hghub_hpp::ipc::dispatch;

    let (base, state, server) = server().await;
    let slow_gate = Arc::new(tokio::sync::Notify::new());
    let fast_plugin = r#"export const meta = { id: "fixture.fast-cancel", name: "Fast Cancel", version: "1.0.0", protocol: 1 };
export default () => ({ media: { getDetail(){}, resolvePlayback(){} } });"#;
    {
        let mut fixture = state.lock().unwrap();
        fixture.gates.insert("/slow/list".into(), slow_gate.clone());
        fixture.files.extend([
            ("/collection".into(), collection(json!([
                {"type":"hpp","url":"fast/list"},
                {"type":"hpp","url":"slow/list"}
            ]))),
            ("/fast/list".into(), json!({"name":"Fast group","plugins":[
                {"id":"fixture.fast-cancel","name":"Fast Cancel","version":"1.0.0","url":"fast.js"}
            ]}).to_string()),
            ("/fast/fast.js".into(), fast_plugin.into()),
            ("/slow/list".into(), json!({"name":"Slow group","plugins":[
                {"id":"fixture.slow-cancel","name":"Slow Cancel","version":"1.0.0","url":"slow.js"}
            ]}).to_string()),
        ]);
    }
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let location = format!("{base}/collection");
    let preview_manager = manager.clone();
    let task = tokio::spawn(async move {
        dispatch(&preview_manager, "distribution.preview".into(), json!({
            "kind": "auto",
            "locations": [location],
            "progressive": true,
            "concurrency": 2,
            "requestId": "prog-cancel",
        })).await
    });

    let partial = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let progress = dispatch(&manager, "distribution.preview.progress".into(), json!({
                "requestId": "prog-cancel",
            })).await.unwrap();
            if progress["preview"]["items"].as_array().is_some_and(|items| !items.is_empty()) {
                break progress["preview"].clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    manager.cancel("prog-cancel").await;
    let error = tokio::time::timeout(Duration::from_secs(2), task)
        .await.unwrap().unwrap().unwrap_err();
    assert_eq!(error.code, "CANCELLED");

    let token = partial["token"].as_str().unwrap();
    let key = partial["items"][0]["key"].as_str().unwrap();
    let applied = dispatch(&manager, "distribution.apply".into(), json!({
        "token": token,
        "selected": [key],
        "requestId": "apply-after-stop",
    })).await.unwrap();
    assert_eq!(applied["items"][0]["plugin"]["meta"]["id"], "fixture.fast-cancel");
    server.abort();
}

#[tokio::test]
async fn collection_progressive_apply_reports_incremental_installed_progress() {
    use hghub_hpp::ipc::dispatch;

    let (base, state, server) = server().await;
    let slow_gate = Arc::new(tokio::sync::Notify::new());
    let fast_plugin = r#"export const meta = { id: "fixture.inc-fast", name: "Inc Fast", version: "1.0.0", protocol: 1 };
export default () => ({ media: { getDetail(){}, resolvePlayback(){} } });"#;
    let slow_plugin = r#"export const meta = { id: "fixture.inc-slow", name: "Inc Slow", version: "1.0.0", protocol: 1 };
export default () => ({ media: { getDetail(){}, resolvePlayback(){} } });"#;
    {
        let mut fixture = state.lock().unwrap();
        fixture.gates.insert("/slow.js".into(), slow_gate.clone());
        fixture.files.extend([
            ("/list.json".into(), json!({"name":"Inc List","plugins":[
                {"id":"fixture.inc-fast","name":"Inc Fast","version":"1.0.0","url":"fast.js"},
                {"id":"fixture.inc-slow","name":"Inc Slow","version":"1.0.0","url":"slow.js"}
            ]}).to_string()),
            ("/fast.js".into(), fast_plugin.into()),
            ("/slow.js".into(), slow_plugin.into()),
        ]);
    }
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let preview = manager.preview_import(ImportKind::Hpp, vec![format!("{base}/list.json")], "inc-preview").await.unwrap();
    let selected = keys(&preview);
    let apply_manager = manager.clone();
    let token = preview.token.clone();
    let task = tokio::spawn(async move {
        dispatch(&apply_manager, "distribution.apply".into(), json!({
            "token": token,
            "selected": selected,
            "concurrency": 2,
            "requestId": "inc-apply",
        })).await
    });

    let first_progress = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let progress = dispatch(&manager, "distribution.progress".into(), json!({
                "requestId": "inc-apply",
                "installedOffset": 0,
            })).await.unwrap();
            if progress["installedTotal"].as_u64() == Some(1) {
                break progress;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    assert_eq!(first_progress["installed"][0]["meta"]["id"], "fixture.inc-fast");
    assert_eq!(first_progress["installedTotal"], 1);

    let after_offset = dispatch(&manager, "distribution.progress".into(), json!({
        "requestId": "inc-apply",
        "installedOffset": 1,
    })).await.unwrap();
    assert!(after_offset.get("installed").is_none());
    assert_eq!(after_offset["installedTotal"], 1);

    slow_gate.notify_waiters();
    let report = task.await.unwrap().unwrap();
    assert_eq!(report["items"].as_array().unwrap().len(), 2);
    assert_eq!(manager.list().await.len(), 2);
    server.abort();
}

#[tokio::test]
async fn tvbox_import_requires_a_kind_and_preserves_it_on_large_subscription_refresh() {
    use hghub_hpp::ipc::dispatch;

    let (base, state, server) = server().await;
    let location = format!("{base}/set/large");
    let sites = (0..1423)
        .map(|index| json!({"key":format!("entry-{index}"), "name":format!("Source {index}"), "type":1, "api":"./api"}))
        .collect::<Vec<_>>();
    let data = json!({"sites": sites, "parses": "x".repeat(2 * 1024 * 1024)}).to_string();
    state.lock().unwrap().files.extend([
        ("/set/large".into(), data),
        ("/set/plugin.js".into(), SOURCE.into()),
        (
            "/set/tvbox.json".into(),
            json!({"sites":[{"key":"small","name":"Small TVBox","type":1,"api":"./api"}]})
                .to_string(),
        ),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let preview_action = "distribution.preview";
    let missing_kind = dispatch(
        &manager,
        preview_action.into(),
        json!({"locations":[location],"requestId":"missing-kind"}),
    )
    .await;
    assert_eq!(missing_kind.unwrap_err().code, "INVALID_ARGUMENT");
    assert!(state.lock().unwrap().requests.is_empty());

    let wrong_mode = dispatch(&manager, preview_action.into(), json!({"kind":"hpp","locations":[format!("{base}/set/tvbox.json")],"requestId":"wrong-hpp"})).await.unwrap();
    assert!(wrong_mode["items"][0]["error"]["message"]
        .as_str()
        .unwrap()
        .contains("plugins"));
    let wrong_mode = dispatch(&manager, preview_action.into(), json!({"kind":"tvbox","locations":[format!("{base}/set/plugin.js")],"requestId":"wrong-tvbox"})).await.unwrap();
    assert_eq!(wrong_mode["items"][0]["error"]["code"], "INVALID_ARGUMENT");

    let preview = dispatch(
        &manager,
        preview_action.into(),
        json!({"kind":"tvbox","locations":[location],"requestId":"large-tvbox"}),
    )
    .await
    .unwrap();
    let items = preview["items"].as_array().unwrap();
    assert_eq!(items.len(), 1423);
    assert!(items.iter().all(|item| item["error"].is_null()));
    assert_eq!(items[1422]["source"], format!("{base}/set/api"));
    assert_eq!(preview["subscriptions"][0]["kind"], "tvbox");
    let saved = dispatch(
        &manager,
        "subscriptions.save".into(),
        json!({"token":preview["token"],"location":location}),
    )
    .await
    .unwrap();
    assert_eq!(saved["subscriptions"][0]["kind"], "tvbox");
    let subscription = saved["subscriptions"][0]["id"].clone();
    drop(manager);

    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let refreshed = dispatch(
        &manager,
        "subscriptions.refresh".into(),
        json!({"id":subscription,"requestId":"refresh-large-tvbox"}),
    )
    .await
    .unwrap();
    let selected = &refreshed["items"][1422];
    assert_eq!(selected["name"], "Source 1422");
    let applied = dispatch(&manager, "distribution.apply".into(), json!({"token":refreshed["token"],"selected":[selected["key"]],"installOnly":true,"requestId":"apply-large-tvbox"})).await.unwrap();
    assert_eq!(applied["items"][0]["plugin"]["meta"]["name"], "Source 1422");
    server.abort();
}

#[tokio::test]
async fn tvbox_js_spiders_resolve_opaque_episodes_through_the_hpp_player() {
    let (base, state, server) = server().await;
    let vod = json!({"vod_id":"one", "vod_name":"Spider fixture", "vod_play_from":"main", "vod_play_url":"第一集$opaque-episode"});
    let site = format!("{base}/set/list");
    let catvod = r#"
        import { Spider } from 'catvod';
        import { payload } from './helper.js';
        export default class extends Spider {
          async init(ext) { this.ext = JSON.parse(ext); }
          homeContent() { return { class: [{type_id:'movie',type_name:'Demo'}] }; }
          homeVideoContent() { return { list: [payload] }; }
          categoryContent(tid, pg) { return this.page([payload], pg, 20); }
          async searchContent() { return JSON.parse((await this.net.req(this.ext.url)).content); }
          detailContent(ids) { if (ids[0] !== 'one') throw Error('wrong ids'); return this.homeVideoContent(); }
          playerContent(flag, id) {
            if (flag !== 'main' || id !== 'opaque-episode') throw Error('wrong episode');
            return {parse:1,type:'application/vnd.apple.mpegurl',url:new URL('playlist',this.ext.url).href,header:{'X-Spider-Fixture':'catvod'}};
          }
        }
    "#;
    let drpy = r#"
        import asset from 'assets://js/lib/cheerio.min.js';
        import 'assets://js/lib/crypto-js.js';
        import { payload } from './helper.js';
        let rule;
        export default {
          init(ext) { rule = JSON.parse(req(ext).content); },
          home() { return {class:[{type_id:'movie',type_name:asset.jinja2('{{category}}',{category:'Demo'})}]}; },
          homeVod() { return JSON.stringify({list:[payload]}); },
          category() { return this.homeVod(); },
          search() {
            local.set('rule', 'visit', 'visited');
            if (local.get('rule', 'visit') !== 'visited') throw Error('wrong storage');
            const [row] = pdfa('<ul><li><a href="/one">First</a></li></ul>', 'li');
            if (pdfh(row, 'a&&Text') !== 'First' || asset.jp('$.x[0]',{x:[2]})[0] !== 2) throw Error('wrong rule parser');
            if (CryptoJS.MD5('a').toString() !== '0cc175b9c0f1b6a831c399e269772661') throw Error('wrong crypto');
            return req(rule.url).content;
          },
          detail(id) { if (String(id) !== 'one') throw Error('wrong id'); return this.homeVod(); },
          play(flag,id) {
            if (flag !== 'main' || id !== 'opaque-episode') throw Error('wrong episode');
            return JSON.stringify({parse:0,url:joinUrl(rule.url,'../movie.mp4'),header:{'X-Spider-Fixture':'drpy2'}});
          },
        };
    "#;
    let legacy = r#"
        import 'assets://js/lib/cat.js';
        import { payload } from './helper.js';
        let config;
        export function __jsEvalReturn() {
          return {
            init(options) { if (options.skey !== 'legacy' || options.stype !== 3) throw Error('wrong CatVod config'); config = options.ext; },
            home() { return {class:[{type_id:'movie',type_name:'Demo'}]}; },
            homeVod() { return {list:[payload]}; },
            category(tid, pg) {
              if (tid !== 'movie' || pg !== '1') throw Error('wrong category');
              return {...this.homeVod(), pagecount: 2};
            },
            async search(query, quick, pg) {
              if (query !== 'fixture' || quick || pg !== '1') throw Error('wrong search');
              return (await req(config.url)).content;
            },
            detail(id) { if (id !== 'one') throw Error('wrong legacy id'); return this.homeVod(); },
            play(flag, id, flags) {
              if (flag !== 'main' || id !== 'opaque-episode' || flags[0] !== 'vip') throw Error('wrong legacy episode');
              return {parse:0,url:joinUrl(config.url,'../movie.mp4'),header:'{"X-Spider-Fixture":"legacy"}'};
            },
          };
        }
    "#;
    state.lock().unwrap().files.extend([
        ("/set/list".into(), json!({"flags":["vip"], "sites":[
            {"key":"modern","name":"CatVod","type":3,"api":"./cat.js","ext":{"url":format!("{base}/set/result")}},
            {"key":"drpy2","name":"drpy2","type":3,"api":"./drpy2.min.js","ext":"./rule.js"},
            {"key":"legacy","name":"Legacy CatVod","type":3,"api":"./legacy.js","ext":{"url":format!("{base}/set/result")}},
            {"key":"jar","name":"Java","type":3,"api":"csp_Demo"},
            {"key":"python","name":"Python","type":3,"api":"./python.py"}
        ]}).to_string()),
        ("/set/cat.js".into(), catvod.into()),
        ("/set/drpy2.min.js".into(), drpy.into()),
        ("/set/legacy.js".into(), legacy.into()),
        ("/set/helper.js".into(), format!("export const payload = {vod};")),
        ("/set/rule.js".into(), json!({"url":format!("{base}/set/result")}).to_string()),
        ("/set/result".into(), json!({"list":[vod]}).to_string()),
        ("/movie.mp4".into(), "fixture mp4".into()),
        ("/set/playlist".into(), "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nsegment.ts\n#EXT-X-ENDLIST\n".into()),
        ("/set/segment.ts".into(), "fixture segment".into()),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let preview = manager
        .preview_import(ImportKind::TvBox, vec![site], "spider-preview")
        .await
        .unwrap();
    assert_eq!(
        keys(&preview).len(),
        3,
        "{:#?}",
        preview
            .items
            .iter()
            .map(|item| &item.error)
            .collect::<Vec<_>>()
    );
    for item in &preview.items[3..] {
        assert_eq!(item.error.as_ref().unwrap().code, "UNSUPPORTED");
    }
    assert_eq!(state.lock().unwrap().requests.len(), 1);
    let report = manager
        .apply_import(
            &preview.token,
            keys(&preview),
            false,
            false,
            "spider-install",
        )
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for outcome in report.items {
        let plugin = outcome.plugin.unwrap();
        let id = &plugin.meta.id;
        let categories = manager
            .call(id, "catalog.getCategories", json!({}), "categories".into())
            .await
            .unwrap();
        assert_eq!(categories[0]["label"], "Demo");
        let home = manager
            .call(id, "home.getSections", json!({}), "home".into())
            .await
            .unwrap();
        assert_eq!(home["items"][0]["items"][0]["title"], "Spider fixture");
        let category = manager
            .call(
                id,
                "catalog.list",
                json!({"categoryId":"movie"}),
                "category".into(),
            )
            .await
            .unwrap();
        assert_eq!(category["items"][0]["title"], "Spider fixture");
        if plugin.meta.name == "Legacy CatVod" {
            assert_eq!(category["next"], "2");
        }
        let results = manager
            .call(
                id,
                "search.search",
                json!({"query":"fixture"}),
                "search".into(),
            )
            .await
            .unwrap();
        assert_eq!(results["items"][0]["title"], "Spider fixture");
        let detail = manager
            .call(id, "media.getDetail", json!({"id":"one"}), "detail".into())
            .await
            .unwrap();
        let media = manager
            .prepare_media(
                id,
                json!({"mediaId":"one", "playlistId":detail["playlists"][0]["id"],
            "episodeId":detail["playlists"][0]["episodes"][0]["id"],"reason":"play"}),
                0,
                None,
                "play".into(),
            )
            .await
            .unwrap();
        let content = client
            .get(media.url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        if plugin.meta.name == "CatVod" {
            assert_eq!(media.format, "hls");
            let segment = content
                .lines()
                .find(|line| line.starts_with("http://"))
                .unwrap();
            assert_eq!(
                client
                    .get(segment)
                    .send()
                    .await
                    .unwrap()
                    .text()
                    .await
                    .unwrap(),
                "fixture segment"
            );
        } else {
            assert_eq!(content, "fixture mp4");
        }
    }
    let headers = state
        .lock()
        .unwrap()
        .requests
        .iter()
        .filter(|(path, _)| path == "/movie.mp4" || path == "/set/segment.ts")
        .map(|(_, headers)| headers["x-spider-fixture"].to_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(headers, ["catvod", "drpy2", "legacy"]);
    server.abort();
}

#[tokio::test]
async fn tvbox_spider_load_errors_describe_the_failed_download_or_script() {
    let (base, state, server) = server().await;
    state.lock().unwrap().files.extend([
        (
            "/config".into(),
            json!({"sites":[
                {"key":"html","name":"HTML instead of JS","type":3,"api":"./html.js"},
                {"key":"dependency","name":"Missing dependency","type":3,"api":"./entry.js"},
                {"key":"syntax","name":"Malformed JS","type":3,"api":"./syntax.js"}
            ]})
            .to_string(),
        ),
        (
            "/html.js".into(),
            "\u{feff} \n<!DOCTYPE HTML><title>Unavailable</title>".into(),
        ),
        (
            "/entry.js".into(),
            r#"import { name } from './missing.js';
            export default {
                home() { return {class:[{type_id:'ok',type_name:name}]}; },
                detail() { return {}; }, play() { return {}; },
            };"#
            .into(),
        ),
        ("/syntax.js".into(), "export const =;".into()),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    let preview = manager
        .preview_import(ImportKind::TvBox, vec![format!("{base}/config")], "preview")
        .await
        .unwrap();
    let report = manager
        .apply_import(&preview.token, keys(&preview), false, false, "install")
        .await
        .unwrap();
    for (index, (code, expected)) in [
        ("UPSTREAM_CHANGED", "HTML"),
        ("UPSTREAM_ERROR", "HTTP 404"),
        ("UPSTREAM_CHANGED", "语法"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = &report.items[index].plugin.as_ref().unwrap().meta.id;
        let error = manager
            .call(
                id,
                "catalog.getCategories",
                json!({}),
                format!("load-{index}"),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, code, "{error:?}");
        assert!(error.message.contains(expected), "{error:?}");
    }
    state.lock().unwrap().files.insert(
        "/missing.js".into(),
        "export const name = 'Dependency recovered';".into(),
    );
    let id = &report.items[1].plugin.as_ref().unwrap().meta.id;
    let categories = manager
        .call(id, "catalog.getCategories", json!({}), "recovered".into())
        .await
        .unwrap();
    assert_eq!(
        categories,
        json!([{"id":"ok", "label":"Dependency recovered"}])
    );
    server.abort();
}

#[tokio::test]
async fn tvbox_spider_can_load_after_repeated_entry_download_failures() {
    let (base, state, server) = server().await;
    state.lock().unwrap().files.insert(
        "/config".into(),
        json!({"sites":[{"key":"retry","name":"Retry JS","type":3,"api":"./spider.js"}]})
            .to_string(),
    );
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    let preview = manager
        .preview_import(ImportKind::TvBox, vec![format!("{base}/config")], "preview")
        .await
        .unwrap();
    let report = manager
        .apply_import(&preview.token, keys(&preview), false, false, "install")
        .await
        .unwrap();
    let id = &report.items[0].plugin.as_ref().unwrap().meta.id;
    for index in 0..32 {
        assert!(manager
            .call(
                id,
                "catalog.getCategories",
                json!({}),
                format!("load-{index}")
            )
            .await
            .is_err());
    }
    state.lock().unwrap().files.insert(
        "/spider.js".into(),
        "export default {
           home() { return {class:[{type_id:'ok',type_name:'Recovered'}]}; },
           detail() { return {}; }, play() { return {}; },
        };"
        .into(),
    );
    let categories = manager
        .call(id, "catalog.getCategories", json!({}), "recovered".into())
        .await
        .unwrap();
    assert_eq!(categories, json!([{"id":"ok", "label":"Recovered"}]));
    server.abort();
}

#[tokio::test]
async fn tvbox_cancels_loading_a_spider_and_can_retry_it() {
    let (base, state, server) = server().await;
    state.lock().unwrap().files.extend([
        (
            "/config".into(),
            json!({"sites":[{"key":"slow","name":"Slow JS","type":3,"api":"./slow.js"}]})
                .to_string(),
        ),
        (
            "/slow.js".into(),
            r#"let initCalls = 0;
            export default {
            init() {
                if (initCalls++ !== 0) return;
                print('pending fixture initialization');
                return new Promise(() => {});
            },
            home() { return {class:[{type_id:'retry',type_name:'Retry'}]}; },
            detail() { return {}; }, play() { return {}; },
        };"#
            .into(),
        ),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let preview = manager
        .preview_import(
            ImportKind::TvBox,
            vec![format!("{base}/config")],
            "slow-preview",
        )
        .await
        .unwrap();
    assert_eq!(keys(&preview).len(), 1);
    let report = manager
        .apply_import(&preview.token, keys(&preview), false, false, "slow-install")
        .await
        .unwrap();
    let id = report.items[0].plugin.as_ref().unwrap().meta.id.clone();
    let pending = {
        let manager = manager.clone();
        let id = id.clone();
        tokio::spawn(async move {
            manager
                .call(
                    &id,
                    "catalog.getCategories",
                    json!({}),
                    "cancel-spider".into(),
                )
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        while !state
            .lock()
            .unwrap()
            .requests
            .iter()
            .any(|(path, _)| path == "/slow.js")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    manager.cancel("cancel-spider").await;
    let cancelled = tokio::time::timeout(Duration::from_millis(350), pending)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(cancelled.code, "CANCELLED");
    let initializing = {
        let manager = manager.clone();
        let id = id.clone();
        tokio::spawn(async move {
            manager
                .call(
                    &id,
                    "catalog.getCategories",
                    json!({}),
                    "cancel-init".into(),
                )
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(2), async {
        while !manager
            .logs(&id)
            .await
            .unwrap()
            .iter()
            .any(|log| log["text"] == "pending fixture initialization")
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    manager.cancel("cancel-init").await;
    assert_eq!(initializing.await.unwrap().unwrap_err().code, "CANCELLED");
    let categories = tokio::time::timeout(
        Duration::from_secs(1),
        manager.call(
            &id,
            "catalog.getCategories",
            json!({}),
            "retry-spider".into(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(categories[0]["label"], "Retry");
    server.abort();
}

#[tokio::test]
async fn tvbox_json_and_xml_sites_work_as_hpp_sources() {
    let (base, state, server) = server().await;
    let json_video = json!({
        "vod_id": 7, "vod_name": "合成剧集", "vod_pic": "../cover.jpg",
        "vod_play_from": "网页$$$主线$$$备用",
        "vod_play_url": "第1集$/watch/one$$$第1集$/media/first.mp4#第2集$/media/second.mp4$$$第1集$/media/backup.mp4"
    });
    let xml_video = r#"<rss version="5.1"><list page="1" pagecount="1" recordcount="1">
      <video><id>8</id><name>测试 &amp; 演示</name><pic>../cover.jpg</pic>
      <dl><dd flag="page"><![CDATA[正片$/watch/one]]></dd>
      <dd flag="hls"><![CDATA[正片$/media/main.m3u8?x=1&y=2]]></dd></dl></video>
      </list><class><ty id="3">纪录片</ty></class></rss>"#;
    state.lock().unwrap().files.extend([
        (
            "/set/list".into(),
            json!({"sites":[
                {"key":"json", "name":"JSON 演示", "type":1, "api":"./json"},
                {"key":"xml", "name":"XML 演示", "type":0, "api":"./xml"},
                {"key":"spider", "name":"脚本演示", "type":3, "api":"csp_Synthetic"}
            ]})
            .to_string(),
        ),
        (
            "/set/json".into(),
            json!({"class":[{"type_id":2,"type_name":"剧集"}], "list":[]}).to_string(),
        ),
        (
            "/set/json?ac=detail&pg=1".into(),
            json!({"list":[json_video]}).to_string(),
        ),
        (
            "/set/json?ac=detail&t=2&pg=1".into(),
            json!({"pagecount":"2","list":[json_video]}).to_string(),
        ),
        (
            "/set/json?ac=detail&ids=7".into(),
            json!({"list":[json_video]}).to_string(),
        ),
        ("/set/xml".into(), xml_video.into()),
        ("/set/xml?wd=demo&pg=1".into(), xml_video.into()),
        ("/set/xml?ac=videolist&ids=8".into(), xml_video.into()),
        (
            "/media/second.mp4".into(),
            "synthetic progressive bytes".into(),
        ),
        (
            "/media/main.m3u8?x=1&y=2".into(),
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nsegment.ts\n#EXT-X-ENDLIST\n".into(),
        ),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let source = format!("{base}/download");
    let preview = manager
        .preview_import(ImportKind::TvBox, vec![source], "tvbox-preview")
        .await
        .unwrap();
    assert_eq!(
        preview.items.len(),
        3,
        "list errors {:?}",
        preview
            .items
            .iter()
            .filter_map(|item| item.error.as_ref())
            .collect::<Vec<_>>()
    );
    assert!(preview.items[0].source.ends_with("/set/json"));
    assert!(preview.items[1].error.is_none());
    assert_eq!(preview.items[2].error.as_ref().unwrap().code, "UNSUPPORTED");
    assert_eq!(
        state.lock().unwrap().requests.len(),
        2,
        "preview only downloads the configuration"
    );
    let report = manager
        .apply_import(
            &preview.token,
            keys(&preview),
            false,
            false,
            "tvbox-install",
        )
        .await
        .unwrap();
    let json_source = report.items[0].plugin.as_ref().unwrap();
    let xml_source = report.items[1].plugin.as_ref().unwrap();
    assert_eq!(json_source.status, "ready");
    assert_eq!(xml_source.status, "ready");
    let json_id = &json_source.meta.id;
    let xml_id = &xml_source.meta.id;

    let home = manager
        .call(json_id, "home.getSections", json!({}), "home".into())
        .await
        .unwrap();
    assert_eq!(home["items"][0]["items"][0]["title"], "合成剧集");
    let categories = manager
        .call(
            json_id,
            "catalog.getCategories",
            json!({}),
            "categories".into(),
        )
        .await
        .unwrap();
    assert_eq!(categories, json!([{"id":"2", "label":"剧集"}]));
    let page = manager
        .call(
            json_id,
            "catalog.list",
            json!({"categoryId":"2"}),
            "category".into(),
        )
        .await
        .unwrap();
    assert_eq!(page["next"], "2");
    assert_eq!(page["items"][0]["cover"], format!("{base}/cover.jpg"));
    let results = manager
        .call(
            xml_id,
            "search.search",
            json!({"query":"demo"}),
            "search".into(),
        )
        .await
        .unwrap();
    assert_eq!(results["items"][0]["title"], "测试 & 演示");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (source, media_id, episode_index) in [(json_id, "7", 1), (xml_id, "8", 0)] {
        let detail = manager
            .call(
                source,
                "media.getDetail",
                json!({"id":media_id}),
                "detail".into(),
            )
            .await
            .unwrap();
        if media_id == "7" {
            let labels = detail["playlists"]
                .as_array()
                .unwrap()
                .iter()
                .map(|line| line["label"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(labels, ["主线", "备用", "网页"]);
            assert_eq!(detail["playlists"][0]["episodes"][1]["episodeNumber"], 2);
            let page = &detail["playlists"][2];
            let playback = manager.call(
                source, "media.resolvePlayback",
                json!({"mediaId":media_id, "playlistId":page["id"], "episodeId":page["episodes"][0]["id"], "reason":"play"}),
                "manual-page".into()
            ).await.unwrap();
            assert_eq!(playback["streams"][0]["kind"], "page");
        } else {
            assert_eq!(detail["playlists"][0]["label"], "hls");
        }
        let params = json!({"mediaId":media_id, "playlistId":detail["playlists"][0]["id"],
            "episodeId":detail["playlists"][0]["episodes"][episode_index]["id"], "reason":"play"});
        let media = manager
            .prepare_media(source, params, 0, None, "play".into())
            .await
            .unwrap();
        let body = client
            .get(media.url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        if media_id == "7" {
            assert_eq!(body, "synthetic progressive bytes");
        } else {
            assert!(body.contains("#EXTM3U"));
            assert!(!body.contains("segment.ts"));
        }
    }
    server.abort();
}

#[tokio::test]
async fn tvbox_subscription_refresh_preserves_the_source_identity() {
    let (base, state, server) = server().await;
    let location = format!("{base}/set/list");
    let config = |name: &str, api: &str| {
        json!({"sites":[{"key":"sample", "name":name, "type":1, "api":api, "searchable":0}]})
            .to_string()
    };
    state.lock().unwrap().files.extend([
        ("/set/list".into(), config("初始片源", "./old")),
        (
            "/set/old".into(),
            r#"{"class":[{"type_id":"test","type_name":"原有来源"}]}"#.into(),
        ),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    let preview = manager
        .preview_import(ImportKind::TvBox, vec![location.clone()], "preview")
        .await
        .unwrap();
    assert_eq!(preview.subscriptions.len(), 1);
    let saved = manager
        .subscription_save(&preview.token, &location)
        .await
        .unwrap();
    let initial = manager
        .apply_import(&preview.token, keys(&preview), false, false, "install")
        .await
        .unwrap();
    let initial = initial.items[0].plugin.as_ref().unwrap();
    let id = initial.meta.id.clone();
    assert!(!initial
        .methods
        .iter()
        .any(|method| method == "search.search"));
    drop(manager);
    let path = dir.path().join(&id).join("plugin.js");
    let code = std::fs::read_to_string(&path).unwrap();
    let saved_config = code.lines().take(2).collect::<Vec<_>>().join("\n");
    std::fs::write(
        &path,
        format!("{saved_config}\nexport default () => {{ throw Error('old adapter'); }};"),
    )
    .unwrap();
    let manager = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    let categories = manager
        .call(&id, "catalog.getCategories", json!({}), "reopened".into())
        .await
        .unwrap();
    assert_eq!(categories, json!([{"id":"test", "label":"原有来源"}]));
    let unchanged = manager
        .subscription_refresh(&saved.subscriptions[0].id, "same")
        .await
        .unwrap();
    assert_eq!(unchanged.items[0].version, initial.meta.version);
    state
        .lock()
        .unwrap()
        .files
        .insert("/set/list".into(), config("改名片源", "./new"));
    let refreshed = manager
        .subscription_refresh(&saved.subscriptions[0].id, "changed")
        .await
        .unwrap();
    assert_eq!(refreshed.items[0].id, id);
    assert_ne!(refreshed.items[0].version, initial.meta.version);
    let checked = manager
        .check_updates(vec![id.clone()], "updates")
        .await
        .unwrap();
    assert_eq!(checked.statuses[0].status, "available");
    let updated = manager
        .apply_import(&refreshed.token, keys(&refreshed), false, false, "update")
        .await
        .unwrap();
    assert_eq!(
        updated.items[0].plugin.as_ref().unwrap().meta.name,
        "改名片源"
    );
    assert_eq!(manager.list().await.len(), 1);
    server.abort();
}

#[tokio::test]
async fn kazumi_index_installs_selected_rules_and_plays_through_hpp() {
    use hghub_hpp::ipc::dispatch;

    let (base, state, server) = server().await;
    let location = format!("{base}/download#rules");
    let index = |api_version: &str| {
        json!([
            {"name":"XPath","version":"1.0","lastUpdate":123},
            {"name":"Api","version":api_version,"lastUpdate":123},
            {"name":"NotSelected","version":"1.0","lastUpdate":123}
        ])
        .to_string()
    };
    let api_rule = |version: &str| {
        json!({
        "api":"9", "version":version, "name":"Api", "baseURL":base,
        "searchMode":"api", "chapterMode":"api",
        "referer":format!("{base}/player"),
        "searchApiConfig":{
            "request":{"method":"GET","url":format!("{base}/search"),"query":{"keyword":"@keyword"}},
            "listPath":"$.results[*]","namePath":"$.title","sourcePath":"$.id"
        },
        "chapterApiConfig":{
            "request":{"url":format!("{base}/details/@source")},"format":"nested",
            "roadsPath":"$.sources[*]","roadNamePath":"$.label","episodesPath":"$.episodes[*]",
            "episodeNamePath":"$.name","episodeUrlPath":"$.link"
        }
    }).to_string()
    };
    let api_details = |reordered: bool| {
        let mut episodes = vec![
            json!({"name":"正片","link":"/video.mp4"}),
            json!({"name":"正片","link":"/watch"}),
        ];
        if reordered {
            episodes.reverse();
        }
        let mut roads = vec![
            json!({"label":"普通线路","episodes":episodes}),
            json!({"label":"普通线路","episodes":[{"name":"正片","link":"/alt.mp4"}]}),
        ];
        if reordered {
            roads.reverse();
        }
        json!({"sources":roads}).to_string()
    };
    state.lock().unwrap().files.extend([
        ("/set/list".into(), index("1.0")),
        ("/set/Api.json".into(), api_rule("1.0")),
        (
            "/set/XPath.json".into(),
            json!({
                "api":"5","name":"XPath","version":"1.0","baseURL":base,
                "searchURL":format!("{base}/html?q=@keyword"),
                "searchList":"//div[contains(@class,'hit')]", "searchName":"//a/text()",
                "searchResult":"//a", "chapterRoads":"//ul[@class='road']",
                "chapterResult":"//li/a"
            })
            .to_string(),
        ),
        (
            "/search?keyword=demo".into(),
            json!({"results":[{"id":7,"title":"API 番剧"}]}).to_string(),
        ),
        ("/details/7".into(), api_details(false)),
        (
            "/html?q=demo".into(),
            r#"<div class="hit"><a href="./episodes">XPath 番剧</a></div>"#.into(),
        ),
        (
            "/episodes".into(),
            r#"<ul class="road"><li><a href="/play-page">第 1 集</a></li><li><a href="/source-page">第 2 集</a></li></ul>"#.into(),
        ),
        (
            "/play-page".into(),
            format!(
                r#"<script>player({{ container: ".player", url: "{base}/master.m3u8" }});</script>"#
            ),
        ),
        (
            "/source-page".into(),
            r#"<script>window.playerConfig = { id: "episode-2", source: "\/video\u002emp4", containerId: "player" };</script>"#.into(),
        ),
        (
            "/master.m3u8".into(),
            "#EXTM3U\n#EXTINF:4,\npart.ts\n#EXT-X-ENDLIST\n".into(),
        ),
        ("/video.mp4".into(), "fixture media bytes".into()),
    ]);
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let preview = dispatch(
        &manager,
        "distribution.preview".into(),
        json!({
            "kind":"kazumi", "locations":[location], "requestId":"kazumi-preview"
        }),
    )
    .await
    .unwrap();
    let rows = preview["items"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row["error"].is_null()));
    assert_eq!(rows[1]["version"], "1.0.0");
    assert_eq!(state.lock().unwrap().requests.len(), 2);
    let token = preview["token"].as_str().unwrap();
    let saved = manager.subscription_save(token, &location).await.unwrap();
    let report = manager
        .apply_import(
            token,
            rows[..2]
                .iter()
                .map(|row| row["key"].as_str().unwrap().to_owned())
                .collect(),
            false,
            false,
            "kazumi-install",
        )
        .await
        .unwrap();
    assert!(report.items.iter().all(|row| row.error.is_none()));
    assert!(!state
        .lock()
        .unwrap()
        .requests
        .iter()
        .any(|(path, _)| path == "/set/NotSelected.json"));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut saved_item = None;
    for (row, title, format, expected) in [
        (&report.items[0], "XPath 番剧", "hls", "#EXTM3U"),
        (
            &report.items[1],
            "API 番剧",
            "progressive",
            "fixture media bytes",
        ),
    ] {
        let plugin = row.plugin.as_ref().unwrap();
        assert_eq!(plugin.status, "ready");
        assert_eq!(plugin.origin.as_ref().unwrap().kind, "kazumi");
        let search = manager
            .call(
                &row.id,
                "search.search",
                json!({"query":"demo"}),
                "search".into(),
            )
            .await
            .unwrap();
        let item = &search["items"][0];
        assert_eq!(item["title"], title);
        assert_eq!(item["type"], "anime");
        if format == "hls" {
            manager.set_enabled(&row.id, false).await.unwrap();
            manager.set_enabled(&row.id, true).await.unwrap();
        }
        let detail = manager
            .call(
                &row.id,
                "media.getDetail",
                json!({"id":item["id"]}),
                "detail".into(),
            )
            .await
            .unwrap();
        assert_eq!(detail["title"], title);
        let playlist = &detail["playlists"][0];
        let episode = &playlist["episodes"][0];
        assert_eq!(episode["index"], 1);
        if format == "progressive" {
            state
                .lock()
                .unwrap()
                .files
                .insert("/details/7".into(), api_details(true));
        }
        let params = json!({"mediaId":item["id"], "playlistId":playlist["id"], "episodeId":episode["id"], "reason":"play"});
        let media = manager
            .prepare_media(&row.id, params, 0, None, "kazumi-play".into())
            .await
            .unwrap();
        assert_eq!(media.format, format);
        let text = client
            .get(media.url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(text.starts_with(expected));
        if format == "hls" {
            let params = json!({"mediaId":item["id"], "playlistId":playlist["id"], "episodeId":playlist["episodes"][1]["id"], "reason":"play"});
            let media = manager
                .prepare_media(&row.id, params, 0, None, "kazumi-source-page".into())
                .await
                .unwrap();
            assert_eq!(media.format, "progressive");
            let body = client
                .get(media.url)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .text()
                .await
                .unwrap();
            assert_eq!(body, "fixture media bytes");
        } else {
            let params = json!({"mediaId":item["id"], "playlistId":playlist["id"], "episodeId":playlist["episodes"][1]["id"], "reason":"play"});
            let media = manager
                .call(
                    &row.id,
                    "media.resolvePlayback",
                    params,
                    "kazumi-page".into(),
                )
                .await
                .unwrap();
            assert_eq!(media["streams"][0]["kind"], "page");
            saved_item = Some((row.id.clone(), item["id"].clone()));
        }
    }
    let expected_referer = format!("{base}/player");
    assert!(state
        .lock()
        .unwrap()
        .requests
        .iter()
        .any(|(path, headers)| {
            path == "/video.mp4"
                && headers
                    .get("referer")
                    .is_some_and(|header| header == expected_referer.as_str())
        }));
    let (id, item) = saved_item.unwrap();
    drop(manager);
    let manager = PluginManager::with_mode(data.path().into(), Some(false)).unwrap();
    let restored = manager
        .call(&id, "media.getDetail", json!({"id":item}), "reopen".into())
        .await
        .unwrap();
    assert_eq!(restored["title"], "API 番剧");
    state.lock().unwrap().files.extend([
        ("/set/list".into(), index("1.1")),
        ("/set/Api.json".into(), api_rule("1.1")),
    ]);
    let refreshed = manager
        .subscription_refresh(&saved.subscriptions[0].id, "kazumi-refresh")
        .await
        .unwrap();
    assert_eq!(refreshed.items[1].id, id);
    assert_eq!(refreshed.items[1].version, "1.1.0");
    let checked = manager
        .check_updates(vec![id.clone()], "kazumi-updates")
        .await
        .unwrap();
    assert_eq!(checked.statuses[0].status, "available");
    let updated = manager
        .apply_import(
            &checked.preview.token,
            keys(&checked.preview),
            false,
            false,
            "kazumi-install-update",
        )
        .await
        .unwrap();
    let plugin = updated.items[0].plugin.as_ref().unwrap();
    assert_eq!(plugin.meta.id, id);
    assert_eq!(plugin.meta.version, "1.1.0");
    let detail = manager
        .call(
            &id,
            "media.getDetail",
            json!({"id":item}),
            "after-update".into(),
        )
        .await
        .unwrap();
    assert_eq!(detail["title"], "API 番剧");
    server.abort();
}

#[tokio::test]
async fn kazumi_catalog_browses_html_and_api_without_search() {
    let (base, state, server) = server().await;
    let xpath = json!({
        "name":"HTML directory", "version":"1.0", "baseURL":base,
        "searchURL":format!("{base}/find?q=@keyword"),
        "searchList":"//li", "searchName":"//a", "searchResult":"//a",
        "chapterRoads":"//ul", "chapterResult":"//a",
        "hghubCatalog":{
            "mode":"xpath",
            "categories":[
                {"id":"series", "label":"番剧", "url":"/directory/one/"},
                {"id":"films", "label":"剧场版", "url":"/directory/films/"}
            ],
            "listPath":"//ul[@class='shows']/li", "namePath":"//a", "sourcePath":"//a",
            "coverPath":"//img", "coverAttribute":"data-src", "nextPath":"//a[@rel='next']"
        }
    });
    let api = json!({
        "api":"9", "name":"API directory", "version":"1.0", "baseURL":base,
        "searchMode":"api",
        "searchApiConfig":{
            "request":{"url":format!("{base}/api/search"),"query":{"keyword":"@keyword"}},
            "listPath":"$.rows[*]", "namePath":"$.title", "sourcePath":"$.id"
        },
        "chapterMode":"api",
        "chapterApiConfig":{
            "request":{"url":format!("{base}/api/detail/@source")},
            "roadsPath":"$.roads[*]"
        },
        "hghubCatalog":{
            "mode":"api",
            "categories":[{"id":"all", "label":"全部番剧", "url":"/api/list?offset=@offset&limit=@limit"}],
            "listPath":"$.rows[*]", "namePath":"$.title", "sourcePath":"$.id",
            "coverPath":"$.image", "totalPath":"$.count"
        }
    });
    let mut linked_api = api.clone();
    linked_api["name"] = json!("API directory with HTML episodes");
    linked_api["searchApiConfig"]["sourceTemplate"] = json!("series/@source");
    linked_api["chapterMode"] = json!("xpath");
    linked_api["chapterResult"] = json!("//a");
    let api_row = |id, title| json!({"id":id, "title":title, "image":"/covers/a.jpg"});
    state.lock().unwrap().files.extend([
        (
            "/directory/one/".into(),
            r#"<ul class="shows"><li><img data-src="../../covers/a.jpg"><a href="../../series/a/">风起星海</a></li></ul><a rel="next" href="../two/">下一页</a>"#.into(),
        ),
        (
            "/directory/two/".into(),
            r#"<ul class="shows"><li><a href="../../series/b">春日列车</a></li></ul><a rel="next" href="./">下一页</a>"#.into(),
        ),
        ("/directory/films/".into(), "<ul class='shows'></ul>".into()),
        ("/find?q=demo".into(), "<li><a href='/series/a'>风起星海</a></li>".into()),
        ("/series/a".into(), "<ul><li><a href='/video.mp4'>第1集</a></li></ul>".into()),
        ("/series/7".into(), "<ul><li><a href='/video.mp4'>第1集</a></li></ul>".into()),
        ("/api/list?offset=0&limit=1".into(), json!({"count":2,"rows":[api_row(7, "月岛旅店")]}).to_string()),
        ("/api/list?offset=1&limit=1".into(), json!({"count":2,"rows":[api_row(8, "雨天放映室")]}).to_string()),
        ("/api/search?keyword=demo".into(), json!({"rows":[api_row(7, "月岛旅店")]}).to_string()),
        ("/api/detail/7".into(), json!({"roads":[{"name":"默认","episodes":[{"name":"第1集","url":"/video.mp4"}]}]}).to_string()),
    ]);
    let data = tempfile::tempdir().unwrap();
    let manager = PluginManager::with_mode(data.path().into(), Some(false)).unwrap();
    let preview = manager
        .preview_import(
            ImportKind::Kazumi,
            vec![json!([xpath, api, linked_api]).to_string()],
            "catalog-preview",
        )
        .await
        .unwrap();
    assert_eq!(keys(&preview).len(), 3);
    let report = manager
        .apply_import(
            &preview.token,
            keys(&preview),
            false,
            false,
            "catalog-import",
        )
        .await
        .unwrap();
    assert!(report.items.iter().all(|row| row.error.is_none()));

    for (row, category, first_title, next_title) in [
        (&report.items[0], "series", "风起星海", "春日列车"),
        (&report.items[1], "all", "月岛旅店", "雨天放映室"),
        (&report.items[2], "all", "月岛旅店", "雨天放映室"),
    ] {
        let call = |method, args| manager.call(&row.id, method, args, method.to_owned());
        let categories = call("catalog.getCategories", json!({})).await.unwrap();
        let ids: Vec<_> = categories
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids,
            if category == "series" {
                vec!["series", "films"]
            } else {
                vec!["all"]
            }
        );
        let page = call("catalog.list", json!({"categoryId":category,"limit":1}))
            .await
            .unwrap();
        let item = &page["items"][0];
        assert_eq!(item["title"], first_title);
        assert_eq!(item["cover"], format!("{base}/covers/a.jpg"));
        let next = call(
            "catalog.list",
            json!({"categoryId":category,"limit":1,"cursor":page["next"]}),
        )
        .await
        .unwrap();
        assert_eq!(next["items"][0]["title"], next_title);
        assert!(next["next"].is_null());
        let detail = call("media.getDetail", json!({"id":item["id"]}))
            .await
            .unwrap();
        assert_eq!(detail["playlists"][0]["episodes"][0]["label"], "第1集");
        let search = call("search.search", json!({"query":"demo"}))
            .await
            .unwrap();
        assert_eq!(search["items"][0]["id"], item["id"]);
        let unknown = call("catalog.list", json!({"categoryId":"missing"}))
            .await
            .unwrap_err();
        assert_eq!(unknown.code, "INVALID_ARGUMENT");
    }
    server.abort();
}

#[tokio::test]
async fn kazumi_catalog_rejects_duplicate_category_ids_during_import_preview() {
    let rule = json!({
        "name":"Duplicate categories", "version":"1.0", "baseURL":"https://anime.example/",
        "searchURL":"https://anime.example/find?q=@keyword",
        "searchList":"//li", "searchName":"//a", "searchResult":"//a", "chapterResult":"//a",
        "hghubCatalog":{
            "mode":"xpath",
            "categories":[
                {"id":"anime", "label":"番剧", "url":"/series/"},
                {"id":"anime", "label":"剧场版", "url":"/films/"}
            ],
            "listPath":"//li", "namePath":"//a", "sourcePath":"//a"
        }
    });
    let data = tempfile::tempdir().unwrap();
    let manager = PluginManager::open(data.path().into()).unwrap();
    let preview = manager
        .preview_import(
            ImportKind::Kazumi,
            vec![rule.to_string()],
            "invalid-catalog",
        )
        .await
        .unwrap();
    assert_eq!(
        preview.items[0].error.as_ref().unwrap().code,
        "INVALID_ARGUMENT"
    );
}

#[tokio::test]
async fn kazumi_share_link_and_pasted_rule_have_the_same_identity() {
    use base64::{engine::general_purpose::STANDARD, Engine};

    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::open(data.path().into()).unwrap());
    let rule = json!({
        "name":"分享规则","version":"1.0","baseURL":"https://example.com",
        "searchURL":"https://example.com/?q=@keyword","searchList":"//a",
        "searchName":".","searchResult":".","chapterResult":"//a"
    });
    let pasted = manager
        .preview_import(ImportKind::Kazumi, vec![rule.to_string()], "paste")
        .await
        .unwrap();
    let link = format!("kazumi://{}", STANDARD.encode(rule.to_string()));
    let shared = manager
        .preview_import(ImportKind::Kazumi, vec![link.clone()], "share")
        .await
        .unwrap();
    assert!(pasted.items[0].error.is_none());
    assert!(shared.items[0].error.is_none());
    assert_eq!(shared.items[0].name, "分享规则");
    assert_eq!(shared.items[0].id, pasted.items[0].id);
    let detected = hghub_hpp::ipc::dispatch(&manager, "distribution.preview".into(),
        json!({"kind":"auto","locations":[link],"requestId":"share-auto"})).await.unwrap();
    assert_eq!(detected["items"][0]["kind"], "kazumi");
    assert_eq!(detected["items"][0]["id"], shared.items[0].id);
}

#[tokio::test]
async fn redirected_url_manifest_numeric_updates_stale_check_and_provenance() {
    let (base, state, server) = server().await;
    let list = |version: &str| {
        json!({"name":"重定向列表","plugins":[{"id":"fixture.source","name":"虚构源","version":version,"url":"plugin"}]}).to_string()
    };
    state.lock().unwrap().files.extend([
        ("/set/list".into(), list("1.9.0")),
        ("/set/plugin".into(), code("1.9.0")),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let manager = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    let source = format!("{base}/download");
    let preview = manager
        .preview_import(ImportKind::Hpp, vec![source.clone()], "remote")
        .await
        .unwrap();
    assert_eq!(preview.name, "重定向列表");
    assert!(preview.items[0].source.ends_with("/set/plugin"));
    assert!(!state
        .lock()
        .unwrap()
        .requests
        .iter()
        .any(|(p, _)| p == "/set/plugin"));
    let report = manager
        .apply_import(&preview.token, keys(&preview), false, false, "install")
        .await
        .unwrap();
    let initial = report.items[0].plugin.as_ref().unwrap();
    assert_eq!(initial.meta.version, "1.9.0");
    assert_eq!(
        initial.origin.as_ref().unwrap().manifest.as_ref().unwrap(),
        &source
    );
    state.lock().unwrap().files.extend([
        ("/set/list".into(), list("1.10.0")),
        ("/set/plugin".into(), code("1.10.0")),
    ]);
    let check = manager
        .check_updates(vec!["fixture.source".into()], "update-check")
        .await
        .unwrap();
    assert_eq!(check.statuses[0].status, "available");
    assert_eq!(manager.list().await[0].revision, initial.revision);
    assert_eq!(manager.list().await[0].meta.version, "1.9.0");
    manager
        .settings_set("fixture.source", "label".into(), json!("修订已变化"))
        .await
        .unwrap();
    let stale = manager
        .apply_import(
            &check.preview.token,
            keys(&check.preview),
            true,
            false,
            "stale-apply",
        )
        .await
        .unwrap();
    assert!(stale.items[0]
        .error
        .as_ref()
        .unwrap()
        .message
        .contains("重新检查"));
    let check = manager
        .check_updates(vec!["fixture.source".into()], "fresh-check")
        .await
        .unwrap();
    manager.set_enabled("fixture.source", false).await.unwrap();
    let updated = manager
        .apply_import(
            &check.preview.token,
            keys(&check.preview),
            false,
            false,
            "update",
        )
        .await
        .unwrap();
    let updated = updated.items[0].plugin.as_ref().unwrap();
    assert_eq!(updated.meta.version, "1.10.0");
    assert_eq!(updated.status, "disabled");
    assert_eq!(
        updated.origin.as_ref().unwrap().manifest.as_ref().unwrap(),
        &source
    );
    assert_eq!(
        manager
            .check_updates(vec!["fixture.source".into()], "manual-again")
            .await
            .unwrap()
            .statuses[0]
            .status,
        "current"
    );
    assert!(state
        .lock()
        .unwrap()
        .requests
        .iter()
        .all(|(_, h)| !h.contains_key("authorization") && !h.contains_key("cookie")));
    server.abort();
}

#[tokio::test]
async fn update_url_precedes_manifest_identity_mismatch_and_download_cancellation() {
    let (base, state, server) = server().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let initial = SOURCE.replacen(
        "protocol: 1,",
        &format!("protocol: 1, allowInsecureHttp: true, updateUrl: '{base}/direct',"),
        1,
    );
    manager
        .import_code(initial, Some(format!("{base}/unused-list")), false)
        .await
        .unwrap();
    state.lock().unwrap().files.insert(
        "/direct".into(),
        code("1.1.0").replace("fixture.source", "other.identity"),
    );
    let check = manager
        .check_updates(vec!["fixture.source".into()], "identity")
        .await
        .unwrap();
    assert_eq!(check.statuses[0].status, "failed");
    assert!(check.statuses[0]
        .error
        .as_ref()
        .unwrap()
        .message
        .contains("ID 不一致"));
    assert!(!state
        .lock()
        .unwrap()
        .requests
        .iter()
        .any(|(p, _)| p == "/unused-list"));
    let m = manager.clone();
    let url = format!("{base}/slow");
    let waiting = tokio::spawn(async move {
        m.preview_import(ImportKind::Hpp, vec![url], "cancel-download")
            .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    manager.cancel("cancel-download").await;
    assert_eq!(waiting.await.unwrap().err().unwrap().code, "CANCELLED");
    state
        .lock()
        .unwrap()
        .files
        .insert("/html".into(), "<!doctype html><title>Error</title>".into());
    let bad = manager
        .preview_import(ImportKind::Hpp, vec![format!("{base}/html")], "html")
        .await
        .unwrap();
    assert!(bad.items[0].error.is_some());
    assert_eq!(manager.list().await.len(), 1);
    server.abort();
}

#[tokio::test]
async fn collection_subscription_refreshes_new_and_newer_items() {
    use hghub_hpp::ipc::dispatch;

    let (base, state, server) = server().await;
    let location = format!("{base}/collection");
    let child_url = format!("{base}/child");
    let list = |version| json!({"plugins":[{"id":"fixture.source","name":"Example","version":version,"url":"plugin.js"}]});
    state.lock().unwrap().files.extend([
        (
            "/collection".into(),
            collection(json!([{"type":"hpp","url":"child"}])),
        ),
        ("/child".into(), list("1.0.0").to_string()),
        ("/plugin.js".into(), code("1.0.0")),
    ]);
    let data = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let preview = collection_preview(&manager, &location, "collection-subscription")
        .await
        .unwrap();
    assert_eq!(
        preview["subscriptions"],
        json!([{"location":location,"kind":"collection","name":"Fixture collection","description":""}])
    );
    let saved = dispatch(
        &manager,
        "subscriptions.save".into(),
        json!({"token":preview["token"],"location":location}),
    )
    .await
    .unwrap();
    let id = saved["subscriptions"][0]["id"].clone();
    let installed = dispatch(
        &manager,
        "distribution.apply".into(),
        json!({"token":preview["token"],"selected":[preview["items"][0]["key"]],"requestId":"install-collection-item"}),
    )
    .await
    .unwrap();
    assert_eq!(
        installed["items"][0]["plugin"]["origin"]["manifest"],
        child_url
    );
    drop(manager);

    let manager = Arc::new(PluginManager::with_mode(data.path().into(), Some(false)).unwrap());
    let saved = dispatch(&manager, "updates.state".into(), json!({}))
        .await
        .unwrap();
    assert_eq!(saved["subscriptions"][0]["id"], id);
    assert_eq!(saved["subscriptions"][0]["kind"], "collection");
    let extras: Vec<_> = (0..500)
        .map(|index| {
            json!({"id":format!("fixture.extra{index}"),"name":"Extra","version":"1.0.0","url":"plugin.js"})
        })
        .collect();
    let mut child = list("1.1.0");
    child["plugins"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"fixture.new","name":"New","version":"1.0.0","url":"new.js"}));
    state.lock().unwrap().files.extend([
        (
            "/collection".into(),
            collection(json!([{"type":"hpp","url":"child"},{"type":"hpp","url":"extras"}])),
        ),
        ("/child".into(), child.to_string()),
        ("/extras".into(), json!({"plugins":extras}).to_string()),
        ("/plugin.js".into(), code("1.1.0")),
    ]);

    let refreshed = dispatch(
        &manager,
        "subscriptions.refresh".into(),
        json!({"id":id,"requestId":"refresh-collection"}),
    )
    .await
    .unwrap();
    let items = refreshed["items"].as_array().unwrap();
    assert_eq!(items.len(), 502);
    assert!(items.iter().all(|item| item["error"].is_null()));
    let existing = items
        .iter()
        .find(|item| item["id"] == "fixture.source")
        .unwrap();
    let added = items
        .iter()
        .find(|item| item["id"] == "fixture.new")
        .unwrap();
    assert_eq!(existing["version"], "1.1.0");
    assert_eq!(existing["installedVersion"], "1.0.0");
    assert!(added["installedVersion"].is_null());

    state
        .lock()
        .unwrap()
        .files
        .insert("/collection".into(), child.to_string());
    let wrong_format = dispatch(
        &manager,
        "subscriptions.refresh".into(),
        json!({"id":id,"requestId":"refresh-wrong-format"}),
    )
    .await
    .unwrap();
    assert_eq!(
        wrong_format["items"][0]["error"]["code"],
        "INVALID_ARGUMENT"
    );
    assert_eq!(wrong_format["subscriptions"], json!([]));

    let update = dispatch(
        &manager,
        "updates.check".into(),
        json!({"ids":["fixture.source"],"requestId":"check-collection-child"}),
    )
    .await
    .unwrap();
    assert_eq!(update["preview"]["items"][0]["id"], "fixture.source");
    assert_eq!(update["preview"]["items"][0]["version"], "1.1.0");
    server.abort();
}

#[tokio::test]
async fn m3u_identifies_channels_separately_from_hls() {
    use hghub_hpp::ipc::dispatch;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let playlist = "\u{feff}#EXTM3U\n#EXTINF:-1 tvg-id=\"news\" group-title=\"新闻,纪录\",每日新闻\nhttps://fixture.example/live.m3u8\n#EXTINF:-1,坏频道\nfile:///hidden\n";
    let preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind":"auto","content":playlist,"requestId":"m3u"
    })).await.unwrap();
    assert_eq!(preview["items"][0]["kind"], "m3u", "{preview}");
    assert!(preview["items"][0]["error"].is_null(), "{preview}");
    let installed = dispatch(&manager, "distribution.apply".into(), json!({
        "token":preview["token"],"selected":[preview["items"][0]["key"]],"requestId":"m3u-install"
    })).await.unwrap();
    let id = installed["items"][0]["plugin"]["meta"]["id"].as_str().unwrap();
    let groups = manager.call(id, "live.getGroups", json!({}), "m3u-groups".into()).await.unwrap();
    assert_eq!(groups[0]["label"], "新闻,纪录");
    let channels = manager.call(id, "live.listChannels", json!({"groupId": groups[0]["id"]}), "m3u-channels".into()).await.unwrap();
    assert_eq!(channels["items"].as_array().unwrap().len(), 1);
    assert_eq!(channels["items"][0]["id"], "news");
    let stream = manager.call(id, "live.resolve", json!({"channelId":"news","reason":"play"}), "m3u-play".into()).await.unwrap();
    assert_eq!(stream["streams"][0]["format"], "hls");

    let hls = dispatch(&manager, "distribution.preview".into(), json!({
        "kind":"auto","content":"#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6,\nclip.ts\n","requestId":"hls"
    })).await.unwrap();
    assert_eq!(hls["items"][0]["error"]["code"], "UNSUPPORTED");
}

#[tokio::test]
async fn m3u_refresh_preserves_channel_id() {
    use hghub_hpp::ipc::dispatch;
    let (base, state, server) = server().await;
    state.lock().unwrap().redirects.insert("/channels".into(), "/nested/channels.m3u".into());
    let set = |title: &str, url: &str| {
        state.lock().unwrap().files.insert("/nested/channels.m3u".into(),
            format!("#EXTM3U\n#EXTINF:-1 tvg-id=\"news\" group-title=\"News\",{title}\n{url}\n"));
    };
    set("News", "./one.m3u8");
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let input = format!("{base}/channels");
    let preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind":"auto","locations":[input],"requestId":"m3u-preview"
    })).await.unwrap();
    let token = preview["token"].as_str().unwrap();
    let subscription = manager.subscription_save(token, &input).await.unwrap();
    let id = preview["items"][0]["id"].as_str().unwrap().to_owned();
    let selected = vec![preview["items"][0]["key"].as_str().unwrap().to_owned()];
    let installed = manager.apply_import(token, selected, false, false, "m3u-install").await.unwrap();
    assert!(installed.items[0].plugin.is_some());

    set("Renamed news", "./two.m3u8");
    let updated = manager.subscription_refresh(&subscription.subscriptions[0].id, "m3u-refresh").await.unwrap();
    assert_eq!(updated.items[0].id, id);
    assert_ne!(updated.items[0].version, preview["items"][0]["version"].as_str().unwrap());
    let result = manager.apply_import(&updated.token, keys(&updated), false, false, "m3u-update").await.unwrap();
    assert!(result.items[0].plugin.is_some());
    let stream = manager.call(&id, "live.resolve", json!({"channelId":"news","reason":"play"}), "m3u-after".into()).await.unwrap();
    assert_eq!(stream["streams"][0]["url"], format!("{base}/nested/two.m3u8"));
    server.abort();
}

#[tokio::test]
async fn tvbox_and_kazumi_reuse_recent_detail_on_play_and_refetch_on_refresh() {
    use hghub_hpp::ipc::dispatch;

    let (base, state, server) = server().await;
    let tv_v1 = json!({
        "vod_id": 7, "vod_name": "缓存测试剧",
        "vod_play_from": "主线",
        "vod_play_url": "第1集$/tv-v1.mp4"
    });
    let tv_v2 = json!({
        "vod_id": 7, "vod_name": "缓存测试剧",
        "vod_play_from": "主线",
        "vod_play_url": "第1集$/tv-v2.mp4"
    });
    let kz_rule = json!({
        "api": "9", "version": "1.0", "name": "DetailCacheKazumi", "baseURL": base,
        "searchMode": "api", "chapterMode": "api",
        "searchApiConfig": {
            "request": { "method": "GET", "url": format!("{base}/kz-search"), "query": { "keyword": "@keyword" } },
            "listPath": "$.results[*]", "namePath": "$.title", "sourcePath": "$.id"
        },
        "chapterApiConfig": {
            "request": { "url": format!("{base}/kz-details/@source") }, "format": "nested",
            "roadsPath": "$.sources[*]", "roadNamePath": "$.label", "episodesPath": "$.episodes[*]",
            "episodeNamePath": "$.name", "episodeUrlPath": "$.link"
        }
    });
    let kz_details = |link: &str| {
        json!({ "sources": [{ "label": "普通线路", "episodes": [{ "name": "正片", "link": link }] }] }).to_string()
    };
    state.lock().unwrap().files.extend([
        ("/tv-list".into(), json!({"sites":[{"key":"cache-tv","name":"CacheTV","type":1,"api":format!("{base}/tv-api")}]}).to_string()),
        ("/tv-api?ac=detail&ids=7".into(), json!({"list":[tv_v1]}).to_string()),
        ("/kz-rule".into(), kz_rule.to_string()),
        ("/kz-search?keyword=demo".into(), json!({"results":[{"id":9,"title":"缓存番剧"}]}).to_string()),
        ("/kz-details/9".into(), kz_details("/kz-v1.mp4")),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());

    // TVBox non-spider JSON site.
    let tv_preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind":"tvbox","locations":[format!("{base}/tv-list")],"requestId":"tv-prev"
    })).await.unwrap();
    let tv_installed = dispatch(&manager, "distribution.apply".into(), json!({
        "token":tv_preview["token"],"selected":[tv_preview["items"][0]["key"]],"requestId":"tv-inst"
    })).await.unwrap();
    let tv_id = tv_installed["items"][0]["id"].as_str().unwrap();

    let tv_detail = manager.call(tv_id, "media.getDetail", json!({"id":"7"}), "tv-detail".into()).await.unwrap();
    let tv_list = &tv_detail["playlists"][0];
    let tv_ep = &tv_list["episodes"][0];
    let tv_hits = || state.lock().unwrap().requests.iter().filter(|(p, _)| p == "/tv-api").count();
    assert_eq!(tv_hits(), 1);

    state.lock().unwrap().files.insert("/tv-api?ac=detail&ids=7".into(), json!({"list":[tv_v2]}).to_string());
    let tv_play = manager.call(tv_id, "media.resolvePlayback", json!({
        "mediaId":"7","playlistId":tv_list["id"],"episodeId":tv_ep["id"],"reason":"play"
    }), "tv-play".into()).await.unwrap();
    assert_eq!(tv_play["streams"][0]["url"], format!("{base}/tv-v1.mp4"));
    assert_eq!(tv_hits(), 1);

    let tv_refresh = manager.call(tv_id, "media.resolvePlayback", json!({
        "mediaId":"7","playlistId":tv_list["id"],"episodeId":tv_ep["id"],"reason":"refresh"
    }), "tv-refresh".into()).await.unwrap();
    assert_eq!(tv_refresh["streams"][0]["url"], format!("{base}/tv-v2.mp4"));
    assert_eq!(tv_hits(), 2);

    // Kazumi API rule.
    let kz_preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind":"kazumi","locations":[format!("{base}/kz-rule")],"requestId":"kz-prev"
    })).await.unwrap();
    let kz_installed = dispatch(&manager, "distribution.apply".into(), json!({
        "token":kz_preview["token"],"selected":[kz_preview["items"][0]["key"]],"requestId":"kz-inst"
    })).await.unwrap();
    let kz_id = kz_installed["items"][0]["id"].as_str().unwrap();

    let kz_search = manager.call(kz_id, "search.search", json!({"query":"demo"}), "kz-search".into()).await.unwrap();
    let kz_media_id = kz_search["items"][0]["id"].as_str().unwrap();
    let kz_detail = manager.call(kz_id, "media.getDetail", json!({"id":kz_media_id}), "kz-detail".into()).await.unwrap();
    let kz_list = &kz_detail["playlists"][0];
    let kz_ep = &kz_list["episodes"][0];
    let kz_hits = || state.lock().unwrap().requests.iter().filter(|(p, _)| p == "/kz-details/9").count();
    assert_eq!(kz_hits(), 1);

    state.lock().unwrap().files.insert("/kz-details/9".into(), kz_details("/kz-v2.mp4"));
    let kz_play = manager.call(kz_id, "media.resolvePlayback", json!({
        "mediaId":kz_media_id,"playlistId":kz_list["id"],"episodeId":kz_ep["id"],"reason":"play"
    }), "kz-play".into()).await.unwrap();
    assert_eq!(kz_play["streams"][0]["url"], format!("{base}/kz-v1.mp4"));
    assert_eq!(kz_hits(), 1);

    let kz_refresh = manager.call(kz_id, "media.resolvePlayback", json!({
        "mediaId":kz_media_id,"playlistId":kz_list["id"],"episodeId":kz_ep["id"],"reason":"refresh"
    }), "kz-refresh".into()).await.unwrap();
    assert_eq!(kz_refresh["streams"][0]["url"], format!("{base}/kz-v2.mp4"));
    assert_eq!(kz_hits(), 2);

    server.abort();
}

#[tokio::test]
async fn concurrent_import_runs_in_parallel_and_persists_order() {
    use hghub_hpp::ipc::dispatch;
    use tokio::sync::Barrier;

    let gate = Arc::new(Barrier::new(4));
    let make_plugin = |id: &str, name: &str| {
        format!(
            r#"export const meta = {{ id: "{id}", name: "{name}", version: "1.0.0", protocol: 1 }};
            export default function () {{
              return {{
                media: {{
                  async getDetail() {{ return {{ id: "1", title: "T", playlists: [] }}; }},
                  async resolvePlayback() {{ return {{ streams: [] }}; }},
                }},
              }};
            }}"#
        )
    };
    let manifest = json!({
        "name": "并发清单",
        "plugins": [
            { "id": "fixture.c1", "name": "C1", "version": "1.0.0", "url": "/p1.js" },
            { "id": "fixture.c2", "name": "C2", "version": "1.0.0", "url": "/p2.js" },
            { "id": "fixture.c3", "name": "C3", "version": "1.0.0", "url": "/p3.js" },
            { "id": "fixture.c4", "name": "C4", "version": "1.0.0", "url": "/p4.js" },
        ]
    });
    let app = Router::new()
        .route("/manifest.json", get({
            let body = manifest.to_string();
            move || async move { body.clone() }
        }))
        .route("/p1.js", get({
            let gate = gate.clone();
            let code = make_plugin("fixture.c1", "C1");
            move || async move { gate.wait().await; code.clone() }
        }))
        .route("/p2.js", get({
            let gate = gate.clone();
            let code = make_plugin("fixture.c2", "C2");
            move || async move { gate.wait().await; code.clone() }
        }))
        .route("/p3.js", get({
            let gate = gate.clone();
            let code = make_plugin("fixture.c3", "C3");
            move || async move { gate.wait().await; code.clone() }
        }))
        .route("/p4.js", get({
            let gate = gate.clone();
            let code = make_plugin("fixture.c4", "C4");
            move || async move { gate.wait().await; code.clone() }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind": "hpp",
        "locations": [format!("{base}/manifest.json")],
        "requestId": "concurrent-prev",
    })).await.unwrap();
    let keys: Vec<String> = preview["items"].as_array().unwrap()
        .iter().map(|item| item["key"].as_str().unwrap().to_owned()).collect();
    let report = tokio::time::timeout(
        Duration::from_secs(10),
        dispatch(&manager, "distribution.apply".into(), json!({
            "token": preview["token"],
            "selected": keys,
            "concurrency": 4,
            "requestId": "concurrent-apply",
        })),
    ).await.unwrap().unwrap();
    let ids: Vec<&str> = report["items"].as_array().unwrap()
        .iter().map(|item| item["plugin"]["meta"]["id"].as_str().unwrap()).collect();
    assert_eq!(ids, vec!["fixture.c1", "fixture.c2", "fixture.c3", "fixture.c4"]);
    drop(manager);

    let reopened = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    let mut persisted: Vec<String> = reopened.list().await.into_iter().map(|p| p.meta.id).collect();
    persisted.sort();
    assert_eq!(persisted, vec!["fixture.c1", "fixture.c2", "fixture.c3", "fixture.c4"]);

    server.abort();
}

#[tokio::test]
async fn downgrade_separation_per_item_confirmation_and_forced_snapshot() {
    use axum::http::StatusCode;
    use hghub_hpp::ipc::dispatch;

    let plugin_code = |id: &str, name: &str, version: &str| {
        format!(
            r#"export const meta = {{ id: "{id}", name: "{name}", version: "{version}", protocol: 1 }};
            export default function () {{
              return {{
                media: {{
                  async getDetail() {{ return {{ id: "1", title: "{version}", playlists: [] }}; }},
                  async resolvePlayback() {{ return {{ streams: [] }}; }},
                }},
              }};
            }}"#
        )
    };

    let manifest = json!({
        "name": "降级混批",
        "plugins": [
            { "id": "fixture.alpha", "name": "Alpha", "version": "1.0.0", "url": "/alpha.js" },
            { "id": "fixture.beta", "name": "Beta", "version": "1.5.0", "url": "/beta.js" },
            { "id": "fixture.new", "name": "NewPlugin", "version": "1.0.0", "url": "/new.js" },
            { "id": "fixture.missing", "name": "Missing", "version": "1.0.0", "url": "/missing.js" },
        ]
    });

    let app = Router::new()
        .route("/manifest.json", get({
            let body = manifest.to_string();
            move || async move { body.clone() }
        }))
        .route("/alpha.js", get({
            let code = plugin_code("fixture.alpha", "Alpha", "1.0.0");
            move || async move { code.clone() }
        }))
        .route("/beta.js", get({
            let code = plugin_code("fixture.beta", "Beta", "1.5.0");
            move || async move { code.clone() }
        }))
        .route("/new.js", get({
            let code = plugin_code("fixture.new", "NewPlugin", "1.0.0");
            move || async move { code.clone() }
        }))
        .route("/missing.js", get(|| async { StatusCode::NOT_FOUND }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());

    // Install alpha with installOnly=true (usable=false) and beta normally at v2.0.0.
    dispatch(&manager, "import".into(), json!({
        "code": plugin_code("fixture.alpha", "Alpha", "2.0.0"),
        "source": "local-alpha.js",
        "installOnly": true,
    })).await.unwrap();
    dispatch(&manager, "import".into(), json!({
        "code": plugin_code("fixture.beta", "Beta", "2.0.0"),
        "source": "local-beta.js",
        "installOnly": false,
    })).await.unwrap();

    let preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind": "hpp",
        "locations": [format!("{base}/manifest.json")],
        "requestId": "dg-preview",
    })).await.unwrap();
    let items = preview["items"].as_array().unwrap();
    assert_eq!(items[0]["versionRelation"], "downgrade");
    assert_eq!(items[0]["installedSummary"]["version"], "2.0.0");
    assert_eq!(items[0]["installedSummary"]["enabled"], false);
    assert_eq!(items[0]["installedSummary"]["canRestore"], false);
    assert_eq!(items[1]["versionRelation"], "downgrade");
    assert_eq!(items[2]["versionRelation"], "new");

    let alpha_key = items[0]["key"].as_str().unwrap().to_owned();
    let beta_key = items[1]["key"].as_str().unwrap().to_owned();
    let all_keys: Vec<&str> = items.iter().map(|i| i["key"].as_str().unwrap()).collect();

    let report = dispatch(&manager, "distribution.apply".into(), json!({
        "token": preview["token"],
        "selected": all_keys,
        "allowDowngrade": false,
        "installOnly": true,
        "requestId": "dg-apply-1",
    })).await.unwrap();

    let outcome_alpha = report["items"].as_array().unwrap().iter().find(|i| i["key"] == alpha_key).unwrap();
    let outcome_beta = report["items"].as_array().unwrap().iter().find(|i| i["key"] == beta_key).unwrap();
    let outcome_new = report["items"].as_array().unwrap().iter().find(|i| i["id"] == "fixture.new").unwrap();
    let outcome_missing = report["items"].as_array().unwrap().iter().find(|i| i["id"] == "fixture.missing").unwrap();

    assert!(outcome_new["plugin"].is_object());
    assert_eq!(outcome_alpha["downgradeBlocked"], true);
    assert_eq!(outcome_alpha["previousVersion"], "2.0.0");
    assert_eq!(outcome_alpha["version"], "1.0.0");
    assert_eq!(outcome_alpha["error"]["details"]["reason"], "downgrade");
    assert_eq!(outcome_beta["downgradeBlocked"], true);
    assert!(outcome_missing["downgradeBlocked"].is_null());

    assert_eq!(report["retry"]["selected"], json!([outcome_missing["key"]]));
    assert_eq!(report["downgrade"]["keys"], json!([alpha_key, beta_key]));

    // Confirm only alpha while preserving beta in the pending downgrade token.
    let partial = dispatch(&manager, "distribution.apply".into(), json!({
        "token": report["downgrade"]["token"],
        "selected": [alpha_key],
        "allowDowngrade": false,
        "allowDowngradeKeys": [alpha_key],
        "installOnly": true,
        "preserveUnselected": true,
        "requestId": "dg-apply-2",
    })).await.unwrap();
    let confirmed_alpha = &partial["items"][0];
    assert_eq!(confirmed_alpha["plugin"]["meta"]["version"], "1.0.0");
    assert_eq!(confirmed_alpha["plugin"]["canRestore"], true);
    assert_eq!(confirmed_alpha["previousVersion"], "2.0.0");
    assert_eq!(partial["downgrade"]["keys"], json!([beta_key]));

    // Restoring alpha recovers v2.0.0 even though original v2.0.0 was installOnly (usable=false).
    let restored = manager.restore_previous("fixture.alpha").await.unwrap();
    assert_eq!(restored.meta.version, "2.0.0");
    assert_eq!(
        manager.list().await.into_iter().find(|p| p.meta.id == "fixture.beta").unwrap().meta.version,
        "2.0.0"
    );

    server.abort();
}

#[tokio::test]
async fn compare_import_diffs_meta_hosts_code_and_handles_minified_without_running_factory() {
    use hghub_hpp::ipc::dispatch;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let factory_hits = Arc::new(AtomicUsize::new(0));
    let app = Router::new().route("/factory-hit", get({
        let hits = factory_hits.clone();
        move || async move {
            hits.fetch_add(1, Ordering::SeqCst);
            "ok"
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());

    let installed_code = r#"export const meta = {
  id: "fixture.cmp",
  name: "对比源",
  version: "2.0.0",
  protocol: 1,
  author: "AuthorA",
  defaultHeaders: { Referer: "https://old.example/" },
};
export default function () {
  const api = "https://old.example/api";
  return {
    media: {
      async getDetail() { return { id: "1", title: api, playlists: [] }; },
      async resolvePlayback() { return { streams: [] }; },
    },
  };
}"#;
    manager.import_code(installed_code.into(), Some("https://origin-a.example/cmp.js".into()), false).await.unwrap();

    // 1. Identical code from another origin -> sameCode=true, recommendation="keep".
    let same_preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind": "hpp",
        "content": installed_code,
        "requestId": "cmp-same-prev",
    })).await.unwrap();
    let same_cmp = dispatch(&manager, "distribution.compare".into(), json!({
        "token": same_preview["token"],
        "key": same_preview["items"][0]["key"],
        "requestId": "cmp-same",
    })).await.unwrap();
    assert_eq!(same_cmp["sameCode"], true);
    assert_eq!(same_cmp["recommendation"], "keep");

    // 2. Modified downgrade code -> metaChanges, hostChanges, line diff, factory untouched, token preserved.
    let cand_code = format!(
        r#"export const meta = {{
  id: "fixture.cmp",
  name: "对比源",
  version: "1.0.0",
  protocol: 1,
  author: "AuthorB",
  defaultHeaders: {{ Referer: "https://new.example/" }},
}};
export default function (hg) {{
  void hg.http.fetch({{ url: "{base}/factory-hit" }});
  const api = "https://new.example/api";
  return {{
    media: {{
      async getDetail() {{ return {{ id: "1", title: api, playlists: [] }}; }},
      async resolvePlayback() {{ return {{ streams: [] }}; }},
    }},
  }};
}}"#
    );
    let diff_preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind": "hpp",
        "content": cand_code,
        "requestId": "cmp-diff-prev",
    })).await.unwrap();
    let diff_key = diff_preview["items"][0]["key"].as_str().unwrap();
    let diff_cmp = dispatch(&manager, "distribution.compare".into(), json!({
        "token": diff_preview["token"],
        "key": diff_key,
        "requestId": "cmp-diff-1",
    })).await.unwrap();
    assert_eq!(diff_cmp["sameCode"], false);
    assert_eq!(diff_cmp["versionRelation"], "downgrade");
    assert_eq!(diff_cmp["hostChanges"]["added"], json!([base, "https://new.example"]));
    assert_eq!(diff_cmp["hostChanges"]["removed"], json!(["https://old.example"]));
    assert!(diff_cmp["metaChanges"].as_array().unwrap().iter().any(|c| c["field"] == "author"));
    assert_eq!(diff_cmp["diff"]["minified"], false);
    assert!(diff_cmp["diff"]["addedLines"].as_u64().unwrap() > 0);
    assert!(diff_cmp["diff"]["removedLines"].as_u64().unwrap() > 0);
    assert_eq!(factory_hits.load(Ordering::SeqCst), 0);

    // Token is not consumed by compare; can compare again and still apply.
    let _second_cmp = dispatch(&manager, "distribution.compare".into(), json!({
        "token": diff_preview["token"],
        "key": diff_key,
        "requestId": "cmp-diff-2",
    })).await.unwrap();
    let applied = dispatch(&manager, "distribution.apply".into(), json!({
        "token": diff_preview["token"],
        "selected": [diff_key],
        "allowDowngrade": false,
        "allowDowngradeKeys": [diff_key],
        "requestId": "cmp-apply",
    })).await.unwrap();
    assert_eq!(applied["items"][0]["plugin"]["meta"]["version"], "1.0.0");

    // 3. Minified long single line skips line diff safely.
    let padding = "a".repeat(1200);
    let minified_code = format!(
        r#"export const meta={{id:"fixture.cmp",name:"对比源",version:"0.9.0",protocol:1}};export default()=>({{media:{{async getDetail(){{return{{id:"1",title:"{padding}",playlists:[]}};}},async resolvePlayback(){{return{{streams:[]}};}}}}}});"#
    );
    let min_preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind": "hpp",
        "content": minified_code,
        "requestId": "cmp-min-prev",
    })).await.unwrap();
    let min_cmp = dispatch(&manager, "distribution.compare".into(), json!({
        "token": min_preview["token"],
        "key": min_preview["items"][0]["key"],
        "requestId": "cmp-min",
    })).await.unwrap();
    assert_eq!(min_cmp["diff"]["minified"], true);
    assert_eq!(min_cmp["diff"]["lines"], json!([]));

    server.abort();
}

#[tokio::test]
async fn probe_compare_uses_isolated_sandbox_and_respects_cancellation() {
    use axum::{http::{header, StatusCode}, response::IntoResponse};
    use hghub_hpp::ipc::dispatch;

    let app = Router::new()
        .route("/prefix", get(|| async {
            (
                [(header::CONTENT_TYPE, "video/mp4")],
                b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x01isomiso2".as_slice(),
            )
                .into_response()
        }))
        .route("/broken", get(|| async { StatusCode::INTERNAL_SERVER_ERROR }))
        .route("/slow-list", get(|| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            "[]"
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap(); });

    let make_source = |version: &str, media_path: &str, check_isolated_storage: bool| {
        let storage_guard = if check_isolated_storage {
            r#"const secret = await hg.storage.get("token"); if (secret) throw new Error("storage leaked into sandbox");"#
        } else {
            ""
        };
        format!(
            r#"export const meta = {{ id: "fixture.probe", name: "试测源", version: "{version}", protocol: 1, allowInsecureHttp: true }};
export default hg => ({{
  catalog: {{
    async getCategories() {{ return [{{ id: "main", label: "电影" }}]; }},
    async list() {{ {storage_guard} return {{ items: [{{ id: "one", title: "影片", type: "movie" }}] }}; }},
  }},
  media: {{
    async getDetail({{ id }}) {{ return {{ id, title: "影片", playlists: [{{ id: "p", episodes: [{{ id: "ep", index: 1 }}] }}] }}; }},
    async resolvePlayback() {{ return {{ streams: [{{ url: "{base}{media_path}", format: "progressive" }}] }}; }},
  }},
  ui: {{
    getActions() {{ return [{{ id: "seed", label: "写入" }}]; }},
    async submit() {{ await hg.storage.set("token", "keep-secret"); return {{ status: "ok" }}; }},
  }},
}});"#
        )
    };

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());

    // Scenario A: Installed v2.0.0 broken (/broken) + persisted secret vs candidate v1.0.0 working (/prefix).
    manager.import_code(make_source("2.0.0", "/broken", false), None, false).await.unwrap();
    dispatch(&manager, "form.submit".into(), json!({
        "id": "fixture.probe",
        "target": { "kind": "ui", "id": "seed" },
        "values": {},
        "requestId": "seed-secret",
    })).await.unwrap();
    let before_rev = manager.list().await[0].revision.clone();

    let preview_good = dispatch(&manager, "distribution.preview".into(), json!({
        "kind": "hpp",
        "content": make_source("1.0.0", "/prefix", true),
        "requestId": "probe-prev-a",
    })).await.unwrap();
    let key_good = preview_good["items"][0]["key"].as_str().unwrap();

    let res_a = dispatch(&manager, "distribution.probeCompare".into(), json!({
        "token": preview_good["token"],
        "key": key_good,
        "requestId": "probe-run-a",
    })).await.unwrap();
    assert_eq!(res_a["verdict"], "prefer_candidate");
    assert_eq!(res_a["candidate"]["check"]["state"], "available");
    assert_eq!(res_a["installed"]["check"]["state"], "unavailable");

    // Installed plugin revision, version, and token remain untouched.
    let after_info = manager.list().await.into_iter().find(|p| p.meta.id == "fixture.probe").unwrap();
    assert_eq!(after_info.meta.version, "2.0.0");
    assert_eq!(after_info.revision, before_rev);

    // Token was not consumed by probeCompare; still usable.
    let _cmp = dispatch(&manager, "distribution.compare".into(), json!({
        "token": preview_good["token"],
        "key": key_good,
        "requestId": "probe-token-still-valid",
    })).await.unwrap();

    // Scenario B: Installed v2.0.0 working (/prefix) vs candidate v1.0.0 broken (/broken).
    manager.import_code(make_source("2.0.0", "/prefix", false), None, false).await.unwrap();
    let preview_bad = dispatch(&manager, "distribution.preview".into(), json!({
        "kind": "hpp",
        "content": make_source("1.0.0", "/broken", false),
        "requestId": "probe-prev-b",
    })).await.unwrap();
    let res_b = dispatch(&manager, "distribution.probeCompare".into(), json!({
        "token": preview_bad["token"],
        "key": preview_bad["items"][0]["key"],
        "recheckInstalled": true,
        "requestId": "probe-run-b",
    })).await.unwrap();
    assert_eq!(res_b["verdict"], "prefer_installed");
    assert_eq!(res_b["installed"]["check"]["state"], "available");
    assert_eq!(res_b["candidate"]["check"]["state"], "unavailable");

    // Scenario C: Resolver comparison returns kind="resolver" with matches.
    let resolver_v2 = r#"export const meta = { id: "fixture.res", name: "解析器", version: "2.0.0", protocol: 1, kind: "resolver", matches: ["a.example"] };
export default () => ({ resolver: { async resolve() { return { streams: [] }; } } });"#;
    let resolver_v1 = r#"export const meta = { id: "fixture.res", name: "解析器", version: "1.0.0", protocol: 1, kind: "resolver", matches: ["a.example", "b.example"] };
export default () => ({ resolver: { async resolve() { return { streams: [] }; } } });"#;
    manager.import_code(resolver_v2.into(), None, false).await.unwrap();
    let res_preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind": "hpp",
        "content": resolver_v1,
        "requestId": "probe-res-prev",
    })).await.unwrap();
    let res_c = dispatch(&manager, "distribution.probeCompare".into(), json!({
        "token": res_preview["token"],
        "key": res_preview["items"][0]["key"],
        "requestId": "probe-res-run",
    })).await.unwrap();
    assert_eq!(res_c["kind"], "resolver");
    assert_eq!(res_c["verdict"], "tie");
    assert_eq!(res_c["installed"]["status"], "ready");
    assert_eq!(res_c["candidate"]["status"], "ready");
    assert_eq!(res_c["candidate"]["matches"], json!(["a.example", "b.example"]));

    // Scenario D: Cancellation returns CANCELLED cleanly.
    let slow_candidate = format!(
        r#"export const meta = {{ id: "fixture.probe", name: "试测源", version: "0.5.0", protocol: 1, allowInsecureHttp: true }};
export default hg => ({{
  catalog: {{
    async getCategories() {{ return [{{ id: "main", label: "电影" }}]; }},
    async list(args, ctx) {{ await hg.http.fetch({{ url: "{base}/slow-list", signal: ctx.signal }}); return {{ items: [] }}; }},
  }},
  media: {{
    async getDetail({{ id }}) {{ return {{ id, title: "影片", playlists: [] }}; }},
    async resolvePlayback() {{ return {{ streams: [] }}; }},
  }},
}});"#
    );
    let slow_preview = dispatch(&manager, "distribution.preview".into(), json!({
        "kind": "hpp",
        "content": slow_candidate,
        "requestId": "probe-slow-prev",
    })).await.unwrap();
    let slow_key = slow_preview["items"][0]["key"].as_str().unwrap().to_owned();
    let slow_token = slow_preview["token"].as_str().unwrap().to_owned();
    let mgr_for_task = manager.clone();
    let handle = tokio::spawn(async move {
        dispatch(&mgr_for_task, "distribution.probeCompare".into(), json!({
            "token": slow_token,
            "key": slow_key,
            "requestId": "probe-cancel-id",
        })).await
    });
    tokio::time::sleep(Duration::from_millis(250)).await;
    manager.cancel("probe-cancel-id").await;
    let err = tokio::time::timeout(Duration::from_secs(3), handle).await.unwrap().unwrap().unwrap_err();
    assert_eq!(err.code, "CANCELLED");

    server.abort();
}

#[tokio::test]
async fn collection_unifies_group_management_and_overrides_residual_update_url() {
    use hghub_hpp::ipc::dispatch;

    let (base, state, server) = server().await;
    let collection_url = format!("{base}/collection.json");
    let hpp_plugin = |version: &str, update_url: &str| {
        format!(
            "export const meta={{id:'fixture.col',name:'聚合源',version:'{version}',protocol:1,allowInsecureHttp:true,updateUrl:'{update_url}'}};\nexport default()=>({{media:{{getDetail(){{return{{id:'x',title:'x',playlists:[]}};}},resolvePlayback(){{return{{streams:[]}};}}}}}});"
        )
    };
    let old_upstream = format!("{base}/old-upstream.js");
    state.lock().unwrap().files.extend([
        (
            "/collection.json".into(),
            collection(json!([
                {"type":"hpp","url":"hpp/manifest.json"},
                {"type":"tvbox","url":"box.json"},
                {"type":"kazumi","url":"kazumi.json"},
                {"type":"miru","url":"miru.json"},
            ])),
        ),
        (
            "/hpp/manifest.json".into(),
            json!({"name":"HPP 子表","plugins":[{"id":"fixture.col","name":"聚合源","version":"1.0.0","url":"col.js"}]}).to_string(),
        ),
        ("/hpp/col.js".into(), hpp_plugin("1.0.0", &old_upstream)),
        ("/old-upstream.js".into(), hpp_plugin("9.9.9", &old_upstream)),
        ("/box.json".into(), json!({"sites":[{"key":"box1","name":"TVBox 子源","type":1,"api":"./vod"}]}).to_string()),
        (
            "/kazumi.json".into(),
            json!({
                "name":"Kazumi 子源","version":"1.0","baseURL":base,
                "searchURL":format!("{base}/s?q=@keyword"),
                "searchList":"//a","searchName":".","searchResult":".","chapterResult":"//a"
            }).to_string(),
        ),
        (
            "/miru.json".into(),
            json!([{"package":"fixture.col.miru","name":"Miru 子源","type":"bangumi","version":"1.0.0","url":"miru.js"}]).to_string(),
        ),
        (
            "/repo/miru.js".into(),
            format!(
                "// ==MiruExtension==\n// @name Miru 子源\n// @version 1.0.0\n// @package fixture.col.miru\n// @webSite {base}\n// @type bangumi\n// ==/MiruExtension==\nexport default class Ext extends Extension {{ async search(){{return [];}} async detail(url){{return {{title:'',episodes:[]}};}} async watch(){{return {{type:'mp4',url:''}};}} }}"
            ),
        ),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let preview = collection_preview(&manager, &collection_url, "col-preview").await.unwrap();
    let selected: Vec<String> = preview["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["key"].as_str().unwrap().to_owned())
        .collect();
    let report = manager
        .apply_import(preview["token"].as_str().unwrap(), selected, false, false, "col-apply")
        .await
        .unwrap();
    assert_eq!(report.items.len(), 4);
    assert!(report.items.iter().all(|item| item.error.is_none()));
    for plugin in manager.list().await {
        let origin = plugin.origin.as_ref().unwrap();
        assert_eq!(origin.collection.as_deref(), Some(collection_url.as_str()));
        assert_eq!(origin.collection_name.as_deref(), Some("Fixture collection"));
    }

    // Disabling one member's group disables every format in the same collection.
    dispatch(&manager, "groups.enable".into(), json!({"id":"fixture.col","enabled":false})).await.unwrap();
    assert!(manager.list().await.iter().all(|p| !p.group_enabled && !p.enabled));
    dispatch(&manager, "groups.enable".into(), json!({"id":"fixture.col","enabled":true})).await.unwrap();
    assert!(manager.list().await.iter().all(|p| p.group_enabled && p.enabled));

    // Updating fixture.col must follow the collection sub-source, ignoring residual meta.updateUrl.
    state.lock().unwrap().files.extend([
        (
            "/hpp/manifest.json".into(),
            json!({"name":"HPP 子表","plugins":[{"id":"fixture.col","name":"聚合源","version":"1.1.0","url":"col.js"}]}).to_string(),
        ),
        ("/hpp/col.js".into(), hpp_plugin("1.1.0", &old_upstream)),
    ]);
    let check = manager.check_updates(vec!["fixture.col".into()], "col-update-check").await.unwrap();
    assert_eq!(check.statuses[0].status, "available");
    assert_eq!(check.preview.items[0].version, "1.1.0");
    assert!(!state.lock().unwrap().requests.iter().any(|(path, _)| path == "/old-upstream.js"));
    let updated = manager
        .apply_import(&check.preview.token, keys(&check.preview), false, false, "col-update-apply")
        .await
        .unwrap();
    let updated_plugin = updated.items[0].plugin.as_ref().unwrap();
    assert_eq!(updated_plugin.meta.version, "1.1.0");
    assert_eq!(
        updated_plugin.origin.as_ref().and_then(|o| o.collection.as_deref()),
        Some(collection_url.as_str())
    );
    assert_eq!(
        updated_plugin.origin.as_ref().and_then(|o| o.collection_name.as_deref()),
        Some("Fixture collection")
    );
    server.abort();
}

#[tokio::test]
async fn collection_replaces_earlier_duplicates_and_migrates_library() {
    use hghub_hpp::ipc::dispatch;

    let (base, state, server) = server().await;
    let collection_url = format!("{base}/ive4/collection.json");
    let hpp_code = "export const meta={id:'fixture.dup',name:'HPP 重复源',version:'1.0.0',protocol:1,settings:[{key:'tag',type:'text',label:'标签'}]};export default()=>({media:{getDetail(){return{id:'m1',title:'片1',playlists:[]};},resolvePlayback(){return{streams:[]};}}});";
    let kazumi_rule = |version: &str| {
        json!({
            "name":"共享番剧源","version":version,"baseURL":base,
            "searchURL":format!("{base}/s?q=@keyword"),
            "searchList":"//a","searchName":".","searchResult":".","chapterResult":"//a"
        })
    };
    let box_cfg = json!({"sites":[{"key":"shared_box","name":"共享点播","type":1,"api":format!("{base}/vod")}]});
    let m3u_text = format!("#EXTM3U\n#EXTINF:-1 tvg-id=\"c1\",频道一\n{base}/live/1.m3u8\n");

    state.lock().unwrap().files.extend([
        ("/old/manifest.json".into(), json!({"name":"旧列表","plugins":[{"id":"fixture.dup","name":"HPP 重复源","version":"1.0.0","url":"dup.js"}]}).to_string()),
        ("/old/dup.js".into(), hpp_code.into()),
        ("/old-box.json".into(), box_cfg.to_string()),
        ("/ive4/collection.json".into(), json!({
            "format":"freetv-collection","version":1,"name":"ive4/free-tv-plugins",
            "sources":[
                {"type":"hpp","url":"hpp/manifest.json"},
                {"type":"kazumi","url":"kazumi/rule.json"},
                {"type":"tvbox","url":"tvbox/config.json"},
                {"type":"m3u","url":"live/tv.m3u"},
            ]
        }).to_string()),
        ("/ive4/hpp/manifest.json".into(), json!({"name":"聚合 HPP","plugins":[{"id":"fixture.dup","name":"HPP 重复源","version":"1.0.0","url":"dup.js"}]}).to_string()),
        ("/ive4/hpp/dup.js".into(), hpp_code.into()),
        ("/ive4/kazumi/rule.json".into(), kazumi_rule("1.1").to_string()),
        ("/ive4/tvbox/config.json".into(), box_cfg.to_string()),
        ("/ive4/live/tv.m3u".into(), m3u_text.clone()),
    ]);

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());

    // 1. Install earlier standalone/pasted plugins from other origins.
    let old_hpp = manager.preview_import(ImportKind::Hpp, vec![format!("{base}/old/manifest.json")], "old-hpp").await.unwrap();
    manager.apply_import(&old_hpp.token, keys(&old_hpp), false, false, "old-hpp-apply").await.unwrap();
    manager.settings_set("fixture.dup", "tag".into(), json!("kept-value")).await.unwrap();

    let old_kaz = manager.preview_import(ImportKind::Kazumi, vec![kazumi_rule("1.0").to_string()], "old-kaz").await.unwrap();
    let old_kaz_id = old_kaz.items[0].id.clone();
    manager.apply_import(&old_kaz.token, keys(&old_kaz), false, false, "old-kaz-apply").await.unwrap();

    let old_box = manager.preview_import(ImportKind::TvBox, vec![format!("{base}/old-box.json")], "old-box").await.unwrap();
    let old_box_id = old_box.items[0].id.clone();
    manager.apply_import(&old_box.token, keys(&old_box), false, false, "old-box-apply").await.unwrap();
    dispatch(&manager, "proxy.plugin.set".into(), json!({"id":old_box_id,"mode":"direct"})).await.unwrap();

    let old_m3u = dispatch(
        &manager,
        "distribution.preview".into(),
        json!({"kind":"m3u","content":m3u_text,"requestId":"old-m3u"}),
    )
    .await
    .unwrap();
    let old_m3u_id = old_m3u["items"][0]["id"].as_str().unwrap().to_owned();
    let old_m3u_key = old_m3u["items"][0]["key"].as_str().unwrap().to_owned();
    manager
        .apply_import(
            old_m3u["token"].as_str().unwrap(),
            vec![old_m3u_key],
            false,
            false,
            "old-m3u-apply",
        )
        .await
        .unwrap();

    // Add library favorites and playback progress under the old Kazumi and TVBox IDs.
    manager.library.operation("put", &json!({
        "pluginId": old_kaz_id,
        "item": {"id":"k1","title":"旧番剧"},
        "favorite": true,
        "tracking": true
    })).unwrap();
    manager.library.operation("progress.set", &json!({
        "pluginId": old_kaz_id, "mediaId": "k1", "episodeId": "ep1", "positionSec": 120.0
    })).unwrap();
    manager.library.operation("put", &json!({
        "pluginId": old_box_id,
        "item": {"id":"b1","title":"旧电影"},
        "favorite": true
    })).unwrap();

    // 2. Preview & import the collection; verify duplicate matching + compare + replacement.
    let preview = collection_preview(&manager, &collection_url, "ive4-preview").await.unwrap();
    let rows = preview["items"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[1]["replacesId"], old_kaz_id);
    assert_eq!(rows[1]["installedVersion"], "1.0.0");
    assert_eq!(rows[2]["replacesId"], old_box_id);
    assert_eq!(rows[3]["replacesId"], old_m3u_id);

    let cmp = dispatch(&manager, "distribution.compare".into(), json!({
        "token": preview["token"],
        "key": rows[1]["key"],
        "requestId": "cmp-kazumi-replace",
    })).await.unwrap();
    assert_eq!(cmp["installedVersion"], "1.0.0");
    assert_eq!(cmp["candidateVersion"], "1.1.0");

    let selected: Vec<String> = rows.iter().map(|r| r["key"].as_str().unwrap().to_owned()).collect();
    let report = manager
        .apply_import(preview["token"].as_str().unwrap(), selected, false, false, "ive4-apply")
        .await
        .unwrap();
    assert!(report.items.iter().all(|item| item.error.is_none()));
    assert_eq!(report.items[1].replaced_id.as_deref(), Some(old_kaz_id.as_str()));
    assert_eq!(report.items[2].replaced_id.as_deref(), Some(old_box_id.as_str()));
    assert_eq!(report.items[3].replaced_id.as_deref(), Some(old_m3u_id.as_str()));

    let installed = manager.list().await;
    assert_eq!(installed.len(), 4);
    assert!(!installed.iter().any(|p| p.meta.id == old_kaz_id || p.meta.id == old_box_id || p.meta.id == old_m3u_id));
    for plugin in &installed {
        let origin = plugin.origin.as_ref().unwrap();
        assert_eq!(origin.collection.as_deref(), Some(collection_url.as_str()));
        assert_eq!(origin.collection_name.as_deref(), Some("ive4/free-tv-plugins"));
    }
    let new_hpp = installed.iter().find(|p| p.meta.id == "fixture.dup").unwrap();
    assert_eq!(new_hpp.origin.as_ref().unwrap().manifest.as_deref(), Some(format!("{base}/ive4/hpp/manifest.json").as_str()));
    assert_eq!(manager.settings_get("fixture.dup").await.unwrap()["tag"], "kept-value");

    let new_box = installed.iter().find(|p| p.meta.id == report.items[2].id).unwrap();
    assert_eq!(new_box.proxy_mode, hghub_hpp::proxy::PluginMode::Direct);

    let new_kaz_id = &report.items[1].id;
    let new_box_id = &report.items[2].id;
    let entries = manager.library.operation("list", &json!({})).unwrap();
    let entries = entries.as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().any(|e| e["pluginId"] == *new_kaz_id && e["favorite"] == true && e["tracking"] == true && e["lastProgress"]["positionSec"] == 120.0));
    assert!(entries.iter().any(|e| e["pluginId"] == *new_box_id && e["favorite"] == true));
    assert!(!entries.iter().any(|e| e["pluginId"] == old_kaz_id || e["pluginId"] == old_box_id));
    server.abort();
}
