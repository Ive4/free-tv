use axum::{
    body::Body,
    http::{header, HeaderMap, Response, Uri},
    Router,
};
use hghub_hpp::{ipc::dispatch, proxy, PluginManager};
use serde_json::{json, Value};
use std::sync::Arc;

async fn serve(marker: &'static str) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(move |uri: Uri, headers: HeaderMap| async move {
        let response = Response::builder().header(header::CACHE_CONTROL, "public, max-age=300");
        match uri.path() {
            "/stream.m3u8" => response
                .header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")
                .body(Body::from(
                    "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nsegment.ts\n#EXT-X-ENDLIST\n",
                )),
            "/segment.ts" => response
                .header(header::CONTENT_TYPE, "video/mp2t")
                .body(Body::from(format!("ID3{marker}"))),
            "/file.mp4"
                if headers
                    .get(header::RANGE)
                    .is_some_and(|value| value == "bytes=0-4") =>
            {
                response
                    .status(206)
                    .header(header::CONTENT_TYPE, "video/mp4")
                    .header(header::CONTENT_RANGE, "bytes 0-4/10")
                    .header(header::ETAG, format!("\"{marker}\""))
                    .body(Body::from(marker))
            }
            _ => response.body(Body::from(marker)),
        }
        .unwrap()
    });
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (address, task)
}

fn source(id: &str, origin: &str) -> String {
    format!(
        r#"
        export const meta = {{id:'{id}',name:'Proxy fixture',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
        export default hg => ({{
            search: {{async search({{query}}) {{
                const r = await hg.http.fetch({{url:'{origin}/api'}});
                return {{items:[{{id:query==='resolver'?'resolver':'hls',title:r.data}}]}};
            }}}},
            media: {{
                getDetail({{id}}) {{return {{id,title:id,playlists:[{{id:'main',episodes:[{{id:'episode',index:1}}]}}]}};}},
                resolvePlayback({{mediaId}}) {{
                    if(mediaId==='resolver') return {{streams:[{{url:'{origin}/page',kind:'page',resolverId:'fixture.resolver'}}]}};
                    return {{streams:[mediaId==='hls' ? {{url:'{origin}/stream.m3u8',format:'hls'}} : {{url:'{origin}/file.mp4',format:'progressive'}}]}};
                }},
            }},
        }});
    "#
    )
}

async fn command(manager: &Arc<PluginManager>, action: &str, params: Value) -> Value {
    dispatch(manager, action.into(), params).await.unwrap()
}

async fn search(manager: &PluginManager, id: &str) -> String {
    let result = manager
        .call(
            id,
            "search.search",
            json!({"query":"sample"}),
            uuid::Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
    result["items"][0]["title"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn saved_default_and_plugin_overrides_route_real_http_and_media() {
    let (origin, origin_task) = serve("local").await;
    let (proxy_url, proxy_task) = serve("proxy").await;
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("proxy.json"),
        json!({"mode":"off","url":proxy_url}).to_string(),
    )
    .unwrap();
    proxy::bind(directory.path());
    let manager = Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    let config = command(&manager, "proxy.get", json!({})).await;
    assert_eq!(config["source"], "custom");
    assert_eq!(config["enabled"], false);
    assert_eq!(config["url"], proxy_url);

    for id in ["fixture.a", "fixture.b"] {
        manager
            .import_code(source(id, &origin), None, false)
            .await
            .unwrap();
    }
    assert_eq!(search(&manager, "fixture.a").await, "local");
    manager.set_enabled("fixture.a", false).await.unwrap();
    let saved = command(
        &manager,
        "proxy.plugin.set",
        json!({"id":"fixture.a","mode":"proxy"}),
    )
    .await;
    assert_eq!(saved["proxyMode"], "proxy");
    assert_eq!(saved["status"], "disabled");
    manager.set_enabled("fixture.a", true).await.unwrap();
    let (a, b) = tokio::join!(search(&manager, "fixture.a"), search(&manager, "fixture.b"));
    assert_eq!((a.as_str(), b.as_str()), ("proxy", "local"));

    command(
        &manager,
        "proxy.set",
        json!({"source":"custom","enabled":true,"url":proxy_url}),
    )
    .await;
    command(
        &manager,
        "proxy.plugin.set",
        json!({"id":"fixture.a","mode":"direct"}),
    )
    .await;
    let (a, b) = tokio::join!(search(&manager, "fixture.a"), search(&manager, "fixture.b"));
    assert_eq!((a.as_str(), b.as_str()), ("local", "proxy"));

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let asset = manager
        .prepare_assets("fixture.a", vec![json!(format!("{origin}/cover"))])
        .await
        .unwrap();
    assert_eq!(
        client
            .get(asset["urls"][0].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "local"
    );
    let params =
        json!({"mediaId":"file","episodeId":"episode","playlistId":"main","reason":"play"});
    let media = manager
        .prepare_media("fixture.b", params, 0, None, "probe-file".into())
        .await
        .unwrap();
    let response = client
        .get(&media.url)
        .header(header::RANGE, "bytes=0-4")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 206);
    assert_eq!(response.text().await.unwrap(), "proxy");

    let resolver = format!(
        r#"
        export const meta = {{id:'fixture.resolver',name:'Resolver',version:'1.0.0',protocol:1,kind:'resolver',matches:['*'],allowInsecureHttp:true}};
        export default hg => ({{resolver: {{async resolve() {{
            const result = await hg.http.fetch({{url:'{origin}/api'}});
            if (result.data !== 'proxy') throw new hg.PluginError('NETWORK', 'Resolver request must use the proxy');
            return {{streams:[{{url:'{origin}/stream.m3u8',format:'hls'}}]}};
        }}}}}});
    "#
    );
    manager.import_code(resolver, None, false).await.unwrap();
    let params =
        json!({"mediaId":"resolver","episodeId":"episode","playlistId":"main","reason":"play"});
    let media = manager
        .prepare_media("fixture.a", params, 0, None, "probe-resolver".into())
        .await
        .unwrap();
    let manifest = client
        .get(&media.url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let segment = manifest
        .lines()
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap();
    let segment = url::Url::parse(&media.url).unwrap().join(segment).unwrap();
    assert_eq!(
        client
            .get(segment.clone())
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "ID3proxy"
    );

    let check = command(
        &manager,
        "source.check",
        json!({"id":"fixture.a","requestId":"health","query":"resolver"}),
    )
    .await;
    assert_eq!(check["check"]["state"], "available");
    command(
        &manager,
        "proxy.plugin.set",
        json!({"id":"fixture.resolver","mode":"direct"}),
    )
    .await;
    assert_eq!(
        client
            .get(segment)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "ID3local"
    );
    let plugins = command(&manager, "list", json!({})).await;
    let a = plugins
        .as_array()
        .unwrap()
        .iter()
        .find(|plugin| plugin["meta"]["id"] == "fixture.a")
        .unwrap();
    assert!(
        a["sourceCheck"].is_null(),
        "changing the participating resolver expires detection evidence"
    );

    let index = directory.path().join("index.json");
    let original_index = directory.path().join("index.saved");
    std::fs::rename(&index, &original_index).unwrap();
    std::fs::create_dir(&index).unwrap();
    assert!(dispatch(
        &manager,
        "proxy.plugin.set".into(),
        json!({"id":"fixture.a","mode":"proxy"})
    )
    .await
    .is_err());
    std::fs::remove_dir(&index).unwrap();
    std::fs::rename(original_index, index).unwrap();
    assert_eq!(search(&manager, "fixture.a").await, "local");

    manager
        .import_code(source("fixture.a", &origin), None, false)
        .await
        .unwrap();
    drop(manager);
    proxy::bind(directory.path());
    let restarted =
        Arc::new(PluginManager::with_mode(directory.path().into(), Some(false)).unwrap());
    assert_eq!(search(&restarted, "fixture.a").await, "local");
    assert_eq!(search(&restarted, "fixture.b").await, "proxy");

    let unavailable = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unavailable_url = format!("http://{}", unavailable.local_addr().unwrap());
    drop(unavailable);
    command(
        &restarted,
        "proxy.set",
        json!({"source":"custom","enabled":false,"url":unavailable_url}),
    )
    .await;
    command(
        &restarted,
        "proxy.plugin.set",
        json!({"id":"fixture.b","mode":"proxy"}),
    )
    .await;
    let error = restarted
        .call(
            "fixture.b",
            "search.search",
            json!({"query":"sample"}),
            "proxy-failed".into(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "NETWORK");
    assert_eq!(search(&restarted, "fixture.a").await, "local");
    origin_task.abort();
    proxy_task.abort();
}
