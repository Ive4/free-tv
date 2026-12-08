use axum::{extract::State, http::StatusCode, response::Redirect, routing::get, Router};
use hghub_hpp::{ipc::dispatch, PluginManager};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const SCRIPT: &str = r#"// ==MiruExtension==
// @name Sample extension
// @package sample.video
// @version v1.0.0
// @type bangumi
// @webSite https://sample.example/api
// @nsfw true
// ==/MiruExtension==

export default class Sample extends Extension {
  async load() {
    await this.registerSetting({ key: 'label', title: 'Label', type: 'input', defaultValue: 'Fixture' });
  }
  async latest(page) {
    const nodes = await this.querySelectorAll('<a href="/one">One</a><a href="/two">Two</a>', 'a');
    return Promise.all(nodes.map(async node => ({
      title: await node.text,
      url: (page === 1 ? await this.getAttributeText(node.content, 'a', 'href')
        : this.queryXPath(node.content, '//a/@href').attr + '-second'),
      cover: '/cover.png',
    })));
  }
  async createFilter() {
    return { mode: { title:'Mode', default:'works', min:1, max:1, options:{works:'Works', recent:'Recent'} } };
  }
  async search(kw, page, filter) {
    if (filter.mode[0] !== 'works') kw = filter.mode[0] + ' ' + kw;
    return [{ title: kw, url: '/one', update: String(page) }];
  }
  async detail(url) {
    const title = await this.getSetting('label');
    return {title, desc: url, episodes:[
      {title:'MP4', urls:[{name:'1', url:'/ep'}, {name:'2', url:'long-' + 'x'.repeat(300)}]},
      {title:'HLS', urls:[{name:'1', url:'/hls'}]},
    ]};
  }
  async watch(url) {
    return url === '/hls' ? {type:'hls', url:'/master.m3u8'} : {
      type:'mp4', url:'/movie', headers:{Referer:'https://sample.example/player'},
      subtitles:[{title:'English', language:'en', url:'/captions.srt'}],
    };
  }
}"#;

async fn command(manager: &Arc<PluginManager>, action: &str, params: Value) -> Value {
    dispatch(manager, action.into(), params).await.unwrap()
}

async fn call(manager: &PluginManager, method: &str, params: Value) -> Value {
    manager
        .call("miru.sample.video", method, params, method.into())
        .await
        .unwrap()
}

#[tokio::test]
async fn pasted_extension_browses_searches_and_maps_playback_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::open(root.path().into()).unwrap());
    let preview = command(
        &manager,
        "distribution.preview",
        json!({
            "kind":"auto", "content":SCRIPT, "requestId":"read"
        }),
    )
    .await;
    let row = &preview["items"][0];
    assert_eq!(row["kind"], "miru", "{row}");
    assert_eq!(row["id"], "miru.sample.video");
    assert_eq!(row["version"], "1.0.0");
    assert!(manager.list().await.is_empty());

    let report = command(
        &manager,
        "distribution.apply",
        json!({
            "token":preview["token"], "selected":[row["key"]], "requestId":"install"
        }),
    )
    .await;
    let plugin = &report["items"][0]["plugin"];
    assert_eq!(plugin["status"], "ready", "{report}");
    assert_eq!(plugin["origin"]["kind"], "miru");
    assert_eq!(plugin["meta"]["mature"], true);

    let home = call(&manager, "home.getSections", json!({})).await;
    let item = &home["items"][0]["items"][0];
    assert_eq!(item["title"], "One");
    assert_eq!(item["cover"]["url"], "https://sample.example/cover.png");
    let search = call(
        &manager,
        "search.search",
        json!({"query":"a \"quoted\" title"}),
    )
    .await;
    assert_eq!(search["items"][0]["id"], item["id"]);
    assert_eq!(search["items"][0]["title"], "a \"quoted\" title");
    let filtered = call(
        &manager,
        "search.search",
        json!({"query":"sample", "filters":{"mode":["recent"]}}),
    )
    .await;
    assert_eq!(filtered["items"][0]["title"], "recent sample");
    let category = call(&manager, "catalog.list", json!({"categoryId":"latest"})).await;
    let next = call(
        &manager,
        "catalog.list",
        json!({"categoryId":"latest", "cursor":category["next"]}),
    )
    .await;
    assert_ne!(next["items"][0]["id"], item["id"]);
    assert_eq!(
        call(
            &manager,
            "media.getDetail",
            json!({"id":next["items"][0]["id"]})
        )
        .await["description"],
        "/one-second"
    );

    let detail = call(&manager, "media.getDetail", json!({"id":item["id"]})).await;
    assert_eq!(detail["title"], "Fixture");
    assert_eq!(detail["description"], "/one");
    assert_eq!(detail["playlists"][1]["label"], "HLS");
    let episode = &detail["playlists"][0]["episodes"][1];
    assert_eq!(episode["index"], 2);
    assert!(episode["id"].as_str().unwrap().len() <= 256);
    let form = call(&manager, "ui.getActions", json!({})).await;
    assert_eq!(form[0]["form"]["fields"][0]["value"], "Fixture");
    let saved = call(
        &manager,
        "ui.submit",
        json!({"actionId":"miru.settings", "values":{"label":"Custom"}}),
    )
    .await;
    assert_eq!(saved["status"], "ok");
    drop(manager);

    let reopened = Arc::new(PluginManager::open(root.path().into()).unwrap());
    reopened.initialize_enabled().await;
    let form = call(&reopened, "ui.getActions", json!({})).await;
    assert_eq!(form[0]["form"]["fields"][0]["value"], "Custom");
    let playback = call(&reopened, "media.resolvePlayback", json!({
        "mediaId":item["id"], "playlistId":detail["playlists"][0]["id"], "episodeId":episode["id"], "reason":"play"
    })).await;
    assert_eq!(playback["streams"][0]["format"], "progressive");
    assert_eq!(
        playback["streams"][0]["headers"]["referer"],
        "https://sample.example/player"
    );
    assert_eq!(playback["subtitles"][0]["format"], "srt");
    let hls = call(&reopened, "media.resolvePlayback", json!({
        "mediaId":item["id"], "episodeId":detail["playlists"][1]["episodes"][0]["id"], "reason":"refresh"
    })).await;
    assert_eq!(hls["streams"][0]["format"], "hls");
}

#[derive(Default)]
struct Registry {
    version: Mutex<u8>,
    downloads: Mutex<Vec<&'static str>>,
}

async fn index(State(registry): State<Arc<Registry>>) -> String {
    let version = *registry.version.lock().unwrap();
    json!([
        {"package":"sample.video", "type":"bangumi", "version":format!("v{version}.0.0"), "name":"Video", "url":"sample.video.js"},
        {"package":"sample.other", "type":"bangumi", "version":"v1.0.0", "name":"Wrong package", "url":"wrong.js"},
        {"package":"sample.manga", "type":"manga", "version":"v1.0.0", "name":"Manga", "url":"sample.manga.js"}
    ]).to_string()
}

#[tokio::test]
async fn repository_previews_then_verifies_selected_scripts_and_updates_by_index() {
    let root = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(root.path().into(), Some(false)).unwrap());
    let registry = Arc::new(Registry::default());
    *registry.version.lock().unwrap() = 1;
    let app = Router::new()
        .route(
            "/",
            get(|| async { "<!doctype html><title>Registry</title>" }),
        )
        .route(
            "/index.json",
            get(|| async { Redirect::temporary("/releases/index.json") }),
        )
        .route("/releases/index.json", get(index))
        .route(
            "/releases/repo/sample.video.js",
            get(|State(registry): State<Arc<Registry>>| async move {
                registry.downloads.lock().unwrap().push("video");
                SCRIPT.replace(
                    "v1.0.0",
                    &format!("v{}.0.0", *registry.version.lock().unwrap()),
                )
            }),
        )
        .route(
            "/releases/repo/wrong.js",
            get(|State(registry): State<Arc<Registry>>| async move {
                registry.downloads.lock().unwrap().push("wrong");
                SCRIPT
            }),
        )
        .route(
            "/releases/repo/sample.manga.js",
            get(|State(registry): State<Arc<Registry>>| async move {
                registry.downloads.lock().unwrap().push("manga");
                StatusCode::BAD_REQUEST
            }),
        )
        .with_state(registry.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let preview = command(
        &manager,
        "distribution.preview",
        json!({
            "kind":"auto", "locations":[address], "requestId":"repo"
        }),
    )
    .await;
    assert_eq!(preview["subscriptions"][0]["kind"], "miru", "{preview}");
    assert_eq!(preview["items"][2]["error"]["code"], "UNSUPPORTED");
    assert!(registry.downloads.lock().unwrap().is_empty());

    command(
        &manager,
        "subscriptions.save",
        json!({"token":preview["token"], "location":address}),
    )
    .await;
    let report = command(&manager, "distribution.apply", json!({
        "token":preview["token"], "selected":[preview["items"][0]["key"], preview["items"][1]["key"]], "requestId":"repo-install"
    })).await;
    assert_eq!(
        report["items"][0]["plugin"]["meta"]["id"], "miru.sample.video",
        "{report}"
    );
    assert_eq!(report["items"][1]["error"]["code"], "INVALID_ARGUMENT");
    assert_eq!(*registry.downloads.lock().unwrap(), ["video", "wrong"]);

    *registry.version.lock().unwrap() = 2;
    let update = command(
        &manager,
        "updates.check",
        json!({"ids":["miru.sample.video"], "requestId":"check"}),
    )
    .await;
    assert_eq!(update["statuses"][0]["status"], "available", "{update}");
    assert_eq!(manager.list().await[0].meta.version, "1.0.0");
    let preview = &update["preview"];
    command(
        &manager,
        "distribution.apply",
        json!({
            "token":preview["token"], "selected":[preview["items"][0]["key"]], "requestId":"upgrade"
        }),
    )
    .await;
    assert_eq!(manager.list().await[0].meta.version, "2.0.0");
    assert_eq!(
        *registry.downloads.lock().unwrap(),
        ["video", "wrong", "video"]
    );
    server.abort();
}

#[tokio::test]
async fn maps_magnet_to_torrent_stream() {
    let root = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::open(root.path().into()).unwrap());
    let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";
    let script = SCRIPT.replace(
        "async watch(url) {",
        &format!("async watch(url) {{ if (url === '/ep') return {{ type:'torrent', url:'{magnet}' }};"),
    );
    let preview = command(&manager, "distribution.preview", json!({
        "kind":"auto", "content":script, "requestId":"read"
    })).await;
    command(&manager, "distribution.apply", json!({
        "token":preview["token"], "selected":[preview["items"][0]["key"]], "requestId":"install"
    })).await;
    let home = call(&manager, "home.getSections", json!({})).await;
    let id = &home["items"][0]["items"][0]["id"];
    let detail = call(&manager, "media.getDetail", json!({"id":id})).await;
    let first = &detail["playlists"][0]["episodes"][0]["id"];
    let playback = call(&manager, "media.resolvePlayback", json!({"mediaId":id, "episodeId":first,"reason":"play"})).await;
    assert_eq!(playback["streams"][0]["kind"], "torrent");
    assert_eq!(playback["streams"][0]["url"], magnet);
}
