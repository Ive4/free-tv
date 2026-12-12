use axum::{
    extract::{Path, State},
    http::StatusCode,
    routing::get,
    Json, Router,
};
use hghub_hpp::PluginManager;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

#[tokio::test]
async fn cache_retry_stale_and_cookie_opt_out() {
    let counts = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
    let router = Router::new()
        .route(
            "/:key",
            get(
                |State(counts): State<Arc<Mutex<HashMap<String, usize>>>>,
                 Path(key): Path<String>,
                 headers: axum::http::HeaderMap| async move {
                    let mut counts = counts.lock().unwrap();
                    let count = counts.entry(key.clone()).or_default();
                    *count += 1;
                    let status = if key == "flaky" && *count == 1 || key == "stale" && *count > 1 {
                        StatusCode::SERVICE_UNAVAILABLE
                    } else {
                        StatusCode::OK
                    };
                    use axum::response::IntoResponse;
                    if key == "validator" {
                        let meta = [("etag", "\"fixture\""), ("cache-control", "no-cache")];
                        if headers
                            .get("if-none-match")
                            .is_some_and(|value| value == "\"fixture\"")
                        {
                            return (StatusCode::NOT_MODIFIED, meta).into_response();
                        }
                        return (StatusCode::OK, meta, Json(json!({"count":count})))
                            .into_response();
                    }
                    if key.starts_with("large-") {
                        let payload = "x".repeat(3 * 1024 * 1024);
                        return (status, Json(json!({"count": count, "payload": payload})))
                            .into_response();
                    }
                    (status, Json(json!({"count":count}))).into_response()
                },
            ),
        )
        .with_state(counts.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let m = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let code = format!(
        r#"
      export const meta={{id:"fixture.cache",name:"缓存测试",version:"1.0.0",protocol:1,allowInsecureHttp:true}};
      export default hg=>({{
        media:{{getDetail(){{return {{id:"one",title:"one",playlists:[{{id:"main",episodes:[]}}]}};}},resolvePlayback(){{return {{streams:[{{url:"https://fixture.invalid/a.mp4",format:"progressive"}}]}};}}}},
        search:{{async search({{query}}){{const options={{url:"{base}/"+query,responseType:"json",maxBytes:8*1024*1024}};
          if(query==="cookie") await hg.cookies.set({{url:"{base}/cookie",cookie:{{name:"session",value:"private",path:"/cookie"}}}});
          else if(query!=="default"&&query!=="validator"&&!query.startsWith("item-")&&!query.startsWith("large-")) Object.assign(options,{{credentials:"omit",cache:{{ttlSec:query==="stale"?0.01:60,staleIfErrorSec:60}},retry:query==="flaky"?1:0}});
          const r=await hg.http.fetch(options);return {{items:[{{id:"one",title:r.fromCache+":"+r.data.count}}]}};}}}}
      }});
    "#
    );
    assert_eq!(
        m.import_code(code, None, false).await.unwrap().status,
        "ready"
    );
    async fn call(m: &PluginManager, q: &str) -> Value {
        m.call(
            "fixture.cache",
            "search.search",
            json!({"query":q}),
            uuid::Uuid::new_v4().to_string(),
        )
        .await
        .unwrap()["items"][0]["title"]
            .clone()
    }
    assert_eq!(call(&m, "cache").await, "false:1");
    assert_eq!(call(&m, "cache").await, "true:1");
    assert_eq!(call(&m, "cookie").await, "false:1");
    assert_eq!(call(&m, "cookie").await, "false:2");
    assert_eq!(call(&m, "flaky").await, "false:2");
    assert_eq!(call(&m, "stale").await, "false:1");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(call(&m, "stale").await, "true:1");
    assert_eq!(call(&m, "default").await, "false:1");
    assert_eq!(call(&m, "default").await, "true:1");
    assert_eq!(call(&m, "validator").await, "false:1");
    assert_eq!(call(&m, "validator").await, "true:1");
    assert_eq!(counts.lock().unwrap()["cache"], 1);
    let state = hghub_hpp::ipc::dispatch(&m, "cache.clear".into(), json!({"kind":"http"}))
        .await
        .unwrap();
    assert_eq!(state["http"]["usedBytes"], 0);
    assert_eq!(call(&m, "default").await, "false:2");

    // >128 small HTTP cache entries remain cached without header TTL or 128-entry cap.
    for i in 0..150 {
        assert_eq!(call(&m, &format!("item-{i}")).await, "false:1");
    }
    assert_eq!(call(&m, "item-0").await, "true:1");
    assert_eq!(counts.lock().unwrap()["item-0"], 1);

    // Past 8 MiB HTTP cache budget, LRU entry is evicted while recently touched & newest entries remain.
    hghub_hpp::ipc::dispatch(&m, "cache.clear".into(), json!({"kind":"http"}))
        .await
        .unwrap();
    assert_eq!(call(&m, "large-1").await, "false:1");
    assert_eq!(call(&m, "large-2").await, "false:1");
    assert_eq!(call(&m, "large-1").await, "true:1"); // large-1 is now MRU; large-2 is LRU
    assert_eq!(call(&m, "large-3").await, "false:1"); // ~9 MiB total > 8 MiB -> evicts large-2
    assert_eq!(call(&m, "large-1").await, "true:1");
    assert_eq!(call(&m, "large-3").await, "true:1");
    assert_eq!(call(&m, "large-2").await, "false:2");

    server.abort();
}
