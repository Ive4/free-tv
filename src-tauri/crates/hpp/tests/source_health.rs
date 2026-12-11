use axum::{
    http::{header, StatusCode},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use hghub_hpp::{ipc::dispatch, PluginManager};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

fn source(id: &str, listing: &str) -> String {
    format!(
        r#"export const meta = {{ id: "fixture.{id}", name: "虚构来源", version: "1.0.0", protocol: 1, allowInsecureHttp:true }};
export default hg => ({{
    catalog: {{
        getCategories() {{ return [{{id:"one", label:"电影"}}, {{id:"two", label:"剧集"}}]; }},
        list({{categoryId}}) {{ {listing} }},
    }},
    media: {{
        getDetail({{id}}) {{ return {{id, title:"影片", playlists:[{{id:"main",episodes:[{{id:"ep",index:1}}]}}]}}; }},
        resolvePlayback() {{ return {{streams:[{{url:"https://media.example/item.mp4",format:"progressive"}}]}}; }},
    }},
}});"#
    )
}

async fn serve(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (origin, task)
}

async fn mp4_prefix() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "video/mp4")],
        b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x01isomiso2".as_slice(),
    )
}

async fn check(manager: &Arc<PluginManager>, id: &str) -> Value {
    dispatch(
        manager,
        "source.check".into(),
        json!({"id":format!("fixture.{id}"),"requestId":format!("probe-{id}")}),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn diagnosis_reports_first_failing_stage() {
    let (origin, server) = serve(
        Router::new()
            .route("/forbidden", get(|| async { StatusCode::FORBIDDEN }))
            .route("/prefix", get(mp4_prefix)),
    )
    .await;
    let root = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(root.path().into(), Some(false)).unwrap());
    let listing = r#"return {items:[{id:"one",title:"影片",type:"movie"}]};"#;
    for (id, code, expected) in [
        (
            "diagnostic-plugin",
            source("diagnostic-plugin", listing)
                .replace("return {id, title:", "throw new Error('fixture'); return {id, title:"),
            ["failed", "notRun", "notRun", "notRun"],
        ),
        (
            "diagnostic-resolver",
            source("diagnostic-resolver", listing)
                .replace(r#"format:"progressive""#, r#"kind:"page",resolverId:"fixture.diagnostic.parser""#),
            ["passed", "failed", "notRun", "notRun"],
        ),
        (
            "diagnostic-media",
            source("diagnostic-media", listing)
                .replace("https://media.example/item.mp4", &format!("{origin}/forbidden")),
            ["passed", "passed", "failed", "notRun"],
        ),
        (
            "diagnostic-player",
            source("diagnostic-player", listing)
                .replace("https://media.example/item.mp4", &format!("{origin}/prefix")),
            ["passed", "passed", "passed", "notRun"],
        ),
    ] {
        manager.import_code(code, None, false).await.unwrap();
        let checked = check(&manager, id).await;
        let diagnosis = &checked["check"]["diagnosis"];
        assert_eq!(diagnosis["requestId"], format!("probe-{id}"));
        for (index, status) in expected.iter().enumerate() {
            assert_eq!(diagnosis["steps"][index]["status"], *status, "{id} {diagnosis}");
        }
        if id == "diagnostic-media" {
            assert!(diagnosis["steps"][2]["message"].as_str().unwrap().contains("403"));
        }
    }

    let request_id = uuid::Uuid::new_v4().to_string();
    let prepared = dispatch(&manager, "media.prepare".into(), json!({
        "id":"fixture.diagnostic-player","args":{"mediaId":"one","episodeId":"ep","playlistId":"main","reason":"play"},
        "requestId": request_id
    })).await.unwrap();
    assert!(reqwest::get(prepared["url"].as_str().unwrap()).await.unwrap().bytes().await.unwrap().starts_with(b"\0\0\0\x18ftyp"));
    let event = json!({"sessionId":prepared["sessionId"],"version":prepared["version"],"event":"decodeFailed"});
    let diagnosis = dispatch(&manager, "media.diagnosis.event".into(), event.clone()).await.unwrap();
    assert_eq!(diagnosis["requestId"], request_id);
    assert_eq!(diagnosis["steps"].as_array().unwrap().iter().map(|step| step["status"].as_str().unwrap()).collect::<Vec<_>>(),
        ["passed", "passed", "passed", "failed"]);
    dispatch(&manager, "media.release".into(), json!({"sessionId":prepared["sessionId"]})).await.unwrap();
    assert_eq!(dispatch(&manager, "media.diagnosis.event".into(), event).await.unwrap_err().code, "CANCELLED");
    server.abort();
}

#[tokio::test]
async fn dash_diagnosis_checks_media_after_the_manifest() {
    let (base, server) = serve(Router::new()
        .route("/manifest.mpd", get(|| async {
            r#"<MPD type="static" mediaPresentationDuration="PT4S"><Period><AdaptationSet mimeType="video/mp4"><Representation id="one" bandwidth="1"><SegmentList><Initialization sourceURL="init.mp4"/><SegmentURL media="missing.m4s"/></SegmentList></Representation></AdaptationSet></Period></MPD>"#
        }))
        .route("/init.mp4", get(mp4_prefix))
        .route("/missing.m4s", get(|| async {StatusCode::FORBIDDEN}))).await;
    let directory = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let code = source("dash-diagnosis", r#"return {items:[{id:"one",title:"影片",type:"movie"}]};"#)
        .replace("https://media.example/item.mp4", &format!("{base}/manifest.mpd"))
        .replace(r#"format:"progressive""#, r#"format:"dash""#);
    manager.import_code(code, None, false).await.unwrap();
    let result = check(&manager, "dash-diagnosis").await;
    assert_eq!(result["check"]["state"], "unavailable");
    assert_eq!(result["check"]["diagnosis"]["steps"][2], json!({"stage":"media","status":"failed","message":"请求返回 HTTP 403"}));
    server.abort();
}

#[tokio::test]
async fn source_detection_timeout_is_configurable_and_requests_review() {
    let (origin, server) = serve(Router::new().route("/clip.mp4", get(mp4_prefix))).await;
    let directory = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let code = source("slow", r#"
        await new Promise(resolve => setTimeout(resolve, 1400));
        return {items:[{id:"one", title:"影片", type:"movie"}]};
    "#)
    .replace("list({categoryId})", "async list({categoryId})")
    .replace("https://media.example/item.mp4", &format!("{origin}/clip.mp4"));
    manager.import_code(code, None, false).await.unwrap();

    let short = dispatch(&manager, "source.check".into(), json!({
        "id": "fixture.slow", "requestId": "timeout-one", "timeoutSec": 1,
    })).await.unwrap();
    assert_eq!(short["check"]["state"], "unavailable");
    assert_eq!(short["check"]["networkError"], true);
    assert!(short["check"]["durationMs"].as_u64().is_some());
    assert_eq!(short["check"]["evidence"][0]["label"], "检测超时");
    let invalid = dispatch(&manager, "source.check".into(), json!({
        "id": "fixture.slow", "requestId": "timeout-invalid", "timeoutSec": 0,
    })).await.unwrap_err();
    assert_eq!(invalid.code, "INVALID_ARGUMENT");

    assert_eq!(check(&manager, "slow").await["check"]["state"], "available");
    server.abort();
}

#[tokio::test]
async fn broken_playback_can_be_marked_invalid_without_disabling_the_plugin() {
    let directory = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::open(directory.path().into()).unwrap());
    let code = source(
        "broken",
        r#"return {items:[{id:categoryId,title:categoryId,type:"movie"}]};"#,
    )
    .replace(
        r#"return {id, title:"影片", playlists:[{id:"main",episodes:[{id:"ep",index:1}]}]};"#,
        r#"throw new hg.PluginError("UPSTREAM_CHANGED","作品详情已失效");"#,
    );
    let other = code.replace("fixture.broken", "fixture.other");
    manager.import_code(code, None, false).await.unwrap();
    manager.import_code(other, None, false).await.unwrap();
    let checked = check(&manager, "broken").await;
    let checked_other = check(&manager, "other").await;
    assert_eq!(checked["check"]["state"], "unavailable");
    assert_eq!(checked["check"]["evidence"].as_array().unwrap().len(), 2);
    let first = json!({"id":"fixture.broken","revision":checked["revision"]});
    let stale = dispatch(
        &manager,
        "source.setAvailability".into(),
        json!({"mode":"invalid","targets":[first,{"id":"fixture.other","revision":"obsolete"}]}),
    )
    .await;
    assert!(stale.is_err());
    let list = dispatch(&manager, "list".into(), json!({})).await.unwrap();
    assert!(list
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["sourceInvalid"] == false));
    dispatch(
        &manager,
        "source.setAvailability".into(),
        json!({"mode":"invalid","targets":[first,{"id":"fixture.other","revision":checked_other["revision"]}]}),
    )
    .await
    .unwrap();
    drop(manager);
    let reopened = Arc::new(PluginManager::open(directory.path().into()).unwrap());
    let list = dispatch(&reopened, "list".into(), json!({})).await.unwrap();
    assert!(list
        .as_array()
        .unwrap()
        .iter()
        .all(|p| p["sourceInvalid"] == true && p["enabled"] == true));
    assert_eq!(
        check(&reopened, "broken").await["check"]["state"],
        "unavailable"
    );
}

#[tokio::test]
async fn checks_require_real_content_and_retain_only_current_results_across_restart() {
    let (origin, server) = serve(Router::new().route("/clip.mp4", get(mp4_prefix))).await;
    let origin = format!("{origin}/clip.mp4");
    let fixture = |id: &str, listing: &str| {
        source(id, listing).replace("https://media.example/item.mp4", &origin)
    };
    let directory = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let changed = r#"throw new hg.PluginError("UPSTREAM_CHANGED", "内容接口已变更");"#;
    let movie = r#"return {items:[{id:"one", title:"影片", type:"movie"}]};"#;
    let cases = [
        ("gone", changed, "unavailable"),
        ("empty", "return {items:[]};", "unavailable"),
        (
            "timeout",
            r#"throw new hg.PluginError("TIMEOUT", "接口超时");"#,
            "unavailable",
        ),
        (
            "login",
            r#"throw new hg.PluginError("AUTH_REQUIRED", "需要登录");"#,
            "unavailable",
        ),
    ];
    for (id, listing, state) in cases {
        manager
            .import_code(fixture(id, listing), None, false)
            .await
            .unwrap();
        assert_eq!(check(&manager, id).await["check"]["state"], state);
    }
    manager
        .import_code(
            fixture(
                "partial",
                &format!(r#"if (categoryId === "one") {{ {changed} }} {movie}"#),
            ),
            None,
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        check(&manager, "partial").await["check"]["state"],
        "available"
    );
    drop(manager);

    let reopened =
        Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let info = dispatch(&reopened, "list".into(), json!({})).await.unwrap();
    let gone = info
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["meta"]["id"] == "fixture.gone")
        .unwrap();
    assert_eq!(gone["sourceCheck"]["state"], "unavailable");
    reopened
        .import_code(fixture("gone", movie), None, false)
        .await
        .unwrap();
    let info = dispatch(&reopened, "list".into(), json!({})).await.unwrap();
    let gone = info
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["meta"]["id"] == "fixture.gone")
        .unwrap();
    assert!(gone.get("sourceCheck").is_none());
    assert_eq!(
        check(&reopened, "gone").await["check"]["state"],
        "available"
    );
    server.abort();
}

#[tokio::test]
async fn search_only_source_checks_the_hls_segment_in_addition_to_the_manifest() {
    let gone = Arc::new(AtomicBool::new(true));
    let router = Router::new()
        .route(
            "/live.m3u8",
            get(|| async { "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:10,\nsegment.m4s\n" }),
        )
        .route(
            "/segment.m4s",
            get({
                let gone = gone.clone();
                move || {
                    let gone = gone.clone();
                    async move {
                        if gone.load(Ordering::Relaxed) {
                            StatusCode::GONE.into_response()
                        } else {
                            mp4_prefix().await.into_response()
                        }
                    }
                }
            }),
        );
    let (origin, server) = serve(router).await;
    let directory = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let code = format!(
        r#"export const meta = {{id:"fixture.searchonly",name:"Search fixture",version:"1.0.0",protocol:1,allowInsecureHttp:true}};
export default () => ({{
    search: {{search({{query}}) {{
        return {{items:query==="fixture" ? [{{id:"a",title:"First"}},{{id:"b",title:"Second"}}] : []}};
    }}}},
    media: {{
        getDetail({{id}}) {{ return {{id,title:id,playlists:[{{id:"main",episodes:[{{id:"ep",index:1}}]}}]}}; }},
        resolvePlayback() {{ return {{streams:[{{url:"{origin}/live.m3u8",format:"hls"}}]}}; }},
    }},
}});"#
    );
    manager.import_code(code, None, false).await.unwrap();
    let check = |query| {
        dispatch(
            &manager,
            "source.check".into(),
            json!({"id":"fixture.searchonly","requestId":"search-only","query":query}),
        )
    };
    let blank = check("").await.unwrap();
    assert_eq!(blank["check"]["state"], "unavailable");
    assert_eq!(blank["check"]["needsQuery"], true);
    assert_eq!(check("missing").await.unwrap()["check"]["state"], "unavailable");
    let failed = check("fixture").await.unwrap();
    assert_eq!(failed["check"]["state"], "unavailable");
    assert!(failed["check"]["reason"].as_str().unwrap().contains("410"));
    gone.store(false, Ordering::Relaxed);
    assert_eq!(
        check("fixture").await.unwrap()["check"]["state"],
        "available"
    );
    server.abort();
}

#[tokio::test]
async fn tvbox_probe_marks_http_gone_and_recovers_the_same_source() {
    let gone = Arc::new(AtomicBool::new(true));
    let router = Router::new()
        .route(
            "/feed",
            get(|| async {
                Json(json!({"sites":[{
                    "key":"demo","name":"虚构站点","type":1,"api":"./vod"
                }]}))
            }),
        ).route("/clip.mp4", get(mp4_prefix))
        .route(
            "/vod",
            get({
                let gone = gone.clone();
                move || {
                    let gone = gone.clone();
                    async move {
                        if gone.load(Ordering::Relaxed) {
                            return StatusCode::GONE.into_response();
                        }
                        Json(json!({
                            "class":[{"type_id":"1","type_name":"电影"}],
                            "list":[{"vod_id":"a","vod_name":"山间来信","vod_play_from":"main","vod_play_url":"正片$./clip.mp4"}],
                            "page":1,"pagecount":1
                        }))
                        .into_response()
                    }
                }
            }),
        );
    let (origin, server) = serve(router).await;
    let config = format!("{origin}/feed");
    let directory = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let preview = dispatch(
        &manager,
        "distribution.preview".into(),
        json!({"kind":"tvbox","locations":[config],"requestId":"read"}),
    )
    .await
    .unwrap();
    let id = preview["items"][0]["id"].as_str().unwrap();
    let report = dispatch(&manager, "distribution.apply".into(),
        json!({"token":preview["token"],"selected":[preview["items"][0]["key"]],"requestId":"apply"})).await.unwrap();
    assert!(report["items"][0]["plugin"].is_object());
    let probe = |request_id| {
        dispatch(
            &manager,
            "source.check".into(),
            json!({"id":id,"requestId":request_id}),
        )
    };
    let failed = probe("first").await.unwrap();
    assert_eq!(failed["check"]["state"], "unavailable");
    let apply = |mode| {
        dispatch(
            &manager,
            "source.setAvailability".into(),
            json!({"mode":mode,"targets":[{"id":id,"revision":failed["revision"]}]}),
        )
    };
    apply("invalid").await.unwrap();
    assert!(apply("restore").await.is_err());
    gone.store(false, Ordering::Relaxed);
    let passed = probe("second").await.unwrap();
    assert_eq!(passed["check"]["state"], "available");
    assert_eq!(failed["revision"], passed["revision"]);
    let list = dispatch(&manager, "list".into(), json!({})).await.unwrap();
    assert_eq!(list[0]["sourceInvalid"], true);
    apply("restore").await.unwrap();
    let list = dispatch(&manager, "list".into(), json!({})).await.unwrap();
    assert_eq!(list[0]["sourceInvalid"], false);
    server.abort();
}

#[tokio::test]
async fn probe_falls_back_from_range_rejection_and_accepts_disguised_ts() {
    let mut disguised = b"\x89PNG\r\n\x1a\nfakeheader000000".to_vec();
    let ts_offset = disguised.len();
    disguised.resize(ts_offset + 188 * 3, 0);
    disguised[ts_offset] = 0x47;
    disguised[ts_offset + 188] = 0x47;
    disguised[ts_offset + 376] = 0x47;
    let payload = Arc::new(disguised);
    let router = Router::new().route(
        "/segment.png",
        get({
            let payload = payload.clone();
            move |headers: axum::http::HeaderMap| {
                let payload = payload.clone();
                async move {
                    if headers.contains_key(header::RANGE) {
                        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                    }
                    ([(header::CONTENT_TYPE, "image/png")], payload.as_slice().to_vec()).into_response()
                }
            }
        }),
    );
    let (origin, server) = serve(router).await;
    let directory = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let code = source("disguised", r#"return {items:[{id:"one",title:"影片",type:"movie"}]};"#)
        .replace("https://media.example/item.mp4", &format!("{origin}/segment.png"));
    manager.import_code(code, None, false).await.unwrap();
    let checked = check(&manager, "disguised").await;
    assert_eq!(checked["check"]["state"], "available");
    assert!(checked["check"]["durationMs"].as_u64().is_some());
    server.abort();
}

#[tokio::test]
async fn saved_check_query_and_multi_query_fallback() {
    let (origin, server) = serve(Router::new().route("/clip.mp4", get(mp4_prefix))).await;
    let directory = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let code = format!(
        r#"export const meta = {{id:"fixture.query",name:"Query fixture",version:"1.0.0",protocol:1,allowInsecureHttp:true}};
export default () => ({{
    search: {{search({{query}}) {{
        return {{items: (query === "saved-hit" || query === "a") ? [{{id:"one",title:"Hit"}}] : []}};
    }}}},
    media: {{
        getDetail({{id}}) {{ return {{id,title:id,playlists:[{{id:"main",episodes:[{{id:"ep",index:1}}]}}]}}; }},
        resolvePlayback() {{ return {{streams:[{{url:"{origin}/clip.mp4",format:"progressive"}}]}}; }},
    }},
}});"#
    );
    manager.import_code(code, None, false).await.unwrap();
    // Default fallback ["的", "a"] hits on the second query.
    let default_checked = check(&manager, "query").await;
    assert_eq!(default_checked["check"]["state"], "available");

    // Save custom query on plugin.
    let saved = dispatch(
        &manager,
        "source.setCheckQuery".into(),
        json!({"id":"fixture.query","query":"saved-hit"}),
    )
    .await
    .unwrap();
    assert_eq!(saved, "saved-hit");

    // One-off query overrides without changing saved query.
    let one_off = dispatch(
        &manager,
        "source.check".into(),
        json!({"id":"fixture.query","requestId":"one-off","query":"miss"}),
    )
    .await
    .unwrap();
    assert_eq!(one_off["check"]["state"], "unavailable");

    // Persists across restart and is used when query is omitted.
    drop(manager);
    let reopened = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let list = dispatch(&reopened, "list".into(), json!({})).await.unwrap();
    assert_eq!(list[0]["sourceCheckQuery"], "saved-hit");
    assert_eq!(check(&reopened, "query").await["check"]["state"], "available");

    // Clearing custom query reverts to default fallback.
    let cleared = dispatch(
        &reopened,
        "source.setCheckQuery".into(),
        json!({"id":"fixture.query","query":""}),
    )
    .await
    .unwrap();
    assert!(cleared.is_null());
    server.abort();
}

#[tokio::test]
async fn manual_invalidation_works_without_prior_check_and_supports_undo() {
    let (origin, server) = serve(Router::new().route("/clip.mp4", get(mp4_prefix))).await;
    let directory = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let unchecked_code = source(
        "manual-unchecked",
        r#"throw new hg.PluginError("UPSTREAM_CHANGED", "分类不可用");"#,
    );
    let checked_code = source(
        "manual-checked",
        r#"return {items:[{id:"one",title:"影片",type:"movie"}]};"#,
    )
    .replace("https://media.example/item.mp4", &format!("{origin}/clip.mp4"));
    manager.import_code(unchecked_code, None, false).await.unwrap();
    manager.import_code(checked_code, None, false).await.unwrap();

    let list = dispatch(&manager, "list".into(), json!({})).await.unwrap();
    let unchecked = list
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["meta"]["id"] == "fixture.manual-unchecked")
        .unwrap();
    let unchecked_rev = unchecked["revision"].as_str().unwrap().to_owned();

    // Probe-verified invalidation still rejects an unchecked plugin.
    assert!(dispatch(
        &manager,
        "source.setAvailability".into(),
        json!({"mode":"invalid","targets":[{"id":"fixture.manual-unchecked","revision":unchecked_rev}]}),
    )
    .await
    .is_err());

    // Manual invalidation succeeds without any source.check and persists across restart.
    dispatch(
        &manager,
        "source.setAvailability".into(),
        json!({"mode":"manualInvalid","targets":[{"id":"fixture.manual-unchecked","revision":unchecked_rev}]}),
    )
    .await
    .unwrap();
    drop(manager);

    let reopened = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let list = dispatch(&reopened, "list".into(), json!({})).await.unwrap();
    let unchecked = list
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["meta"]["id"] == "fixture.manual-unchecked")
        .unwrap();
    assert_eq!(unchecked["sourceInvalid"], true);
    assert_eq!(unchecked["enabled"], true);
    let unchecked_rev = unchecked["revision"].as_str().unwrap().to_owned();

    // Stale revision is rejected for manualUndo, keeping sourceInvalid true.
    assert!(dispatch(
        &reopened,
        "source.setAvailability".into(),
        json!({"mode":"manualUndo","targets":[{"id":"fixture.manual-unchecked","revision":"obsolete"}]}),
    )
    .await
    .is_err());
    let list = dispatch(&reopened, "list".into(), json!({})).await.unwrap();
    assert_eq!(
        list.as_array()
            .unwrap()
            .iter()
            .find(|row| row["meta"]["id"] == "fixture.manual-unchecked")
            .unwrap()["sourceInvalid"],
        true
    );

    // Current revision succeeds for manualUndo.
    dispatch(
        &reopened,
        "source.setAvailability".into(),
        json!({"mode":"manualUndo","targets":[{"id":"fixture.manual-unchecked","revision":unchecked_rev}]}),
    )
    .await
    .unwrap();
    let list = dispatch(&reopened, "list".into(), json!({})).await.unwrap();
    assert_eq!(
        list.as_array()
            .unwrap()
            .iter()
            .find(|row| row["meta"]["id"] == "fixture.manual-unchecked")
            .unwrap()["sourceInvalid"],
        false
    );

    // Manual invalidation clears a prior Available check so restore requires re-testing.
    let checked = check(&reopened, "manual-checked").await;
    assert_eq!(checked["check"]["state"], "available");
    let checked_rev = checked["revision"].as_str().unwrap().to_owned();
    dispatch(
        &reopened,
        "source.setAvailability".into(),
        json!({"mode":"manualInvalid","targets":[{"id":"fixture.manual-checked","revision":checked_rev}]}),
    )
    .await
    .unwrap();
    let list = dispatch(&reopened, "list".into(), json!({})).await.unwrap();
    let checked_entry = list
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["meta"]["id"] == "fixture.manual-checked")
        .unwrap();
    assert_eq!(checked_entry["sourceInvalid"], true);
    assert!(checked_entry.get("sourceCheck").is_none());
    assert!(dispatch(
        &reopened,
        "source.setAvailability".into(),
        json!({"mode":"restore","targets":[{"id":"fixture.manual-checked","revision":checked_rev}]}),
    )
    .await
    .is_err());

    let rechecked = check(&reopened, "manual-checked").await;
    assert_eq!(rechecked["check"]["state"], "available");
    dispatch(
        &reopened,
        "source.setAvailability".into(),
        json!({"mode":"restore","targets":[{"id":"fixture.manual-checked","revision":rechecked["revision"]}]}),
    )
    .await
    .unwrap();
    let list = dispatch(&reopened, "list".into(), json!({})).await.unwrap();
    assert_eq!(
        list.as_array()
            .unwrap()
            .iter()
            .find(|row| row["meta"]["id"] == "fixture.manual-checked")
            .unwrap()["sourceInvalid"],
        false
    );

    // Disabled plugins cannot be manually marked invalid.
    dispatch(
        &reopened,
        "enable".into(),
        json!({"id":"fixture.manual-unchecked","enabled":false}),
    )
    .await
    .unwrap();
    let disabled_err = dispatch(
        &reopened,
        "source.setAvailability".into(),
        json!({"mode":"manualInvalid","targets":[{"id":"fixture.manual-unchecked","revision":unchecked_rev}]}),
    )
    .await
    .unwrap_err();
    assert_eq!(disabled_err.code, "INVALID_ARGUMENT");
    server.abort();
}
