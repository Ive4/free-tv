use axum::{
    http::{StatusCode, Uri},
    response::{IntoResponse, Redirect},
    Router,
};
use hghub_hpp::{ipc::dispatch, proxy, PluginManager};
use serde_json::json;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::net::TcpListener;

#[tokio::test]
async fn redirect_connection_failover_works_without_http_retries() {
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let failed = format!("http://{}/target", dead.local_addr().unwrap());
    let retry_dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let retry_url = format!("http://{}/retry", retry_dead.local_addr().unwrap());
    let playlist_dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let playlist_url = format!("http://{}/stream.m3u8", playlist_dead.local_addr().unwrap());
    drop((retry_dead, playlist_dead));
    drop(dead);
    let trace = Arc::new(AtomicUsize::new(0));
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/start", origin.local_addr().unwrap());
    let segment_url = format!("http://{}/segment.ts", origin.local_addr().unwrap());
    let request_trace = trace.clone();
    let origin_task = tokio::spawn(async move {
        axum::serve(
            origin,
            Router::new().fallback(move |uri: Uri| {
                if uri.path() == "/segment.ts" {
                    return std::future::ready(StatusCode::FORBIDDEN.into_response());
                }
                request_trace.fetch_add(1, Ordering::SeqCst);
                std::future::ready(Redirect::temporary(&failed).into_response())
            }),
        )
        .await
        .unwrap();
    });
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", server.local_addr().unwrap());
    let upstream_retries = Arc::new(AtomicUsize::new(0));
    let counted_retries = upstream_retries.clone();
    let proxy_task = tokio::spawn(async move {
        axum::serve(server, Router::new().fallback(move |uri: Uri| {
            let response = match uri.path() {
                "/target" => "via proxy".into_response(),
                "/retry" if counted_retries.fetch_add(1, Ordering::SeqCst) == 0 => StatusCode::BAD_GATEWAY.into_response(),
                "/retry" => "retry stayed on proxy".into_response(),
                "/stream.m3u8" => format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\n{segment_url}\n#EXT-X-ENDLIST\n").into_response(),
                "/segment.ts" => "via playlist proxy".into_response(),
                other => panic!("unexpected proxy target: {other}"),
            };
            std::future::ready(response)
        })).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"custom","policy":"auto","url":proxy_url}),
    )
    .await
    .unwrap();
    let code = format!(
        "export const meta = {{id:'fixture.auto',name:'Fixture',version:'1.0.0',protocol:1,allowInsecureHttp:true}}; export default hg => ({{media:{{getDetail(){{}},resolvePlayback(){{return {{streams:[{{url:'{playlist_url}',format:'hls'}}]}};}}}},search:{{async search({{query}}){{const retry=query==='retry';const r=await hg.http.fetch({{url:retry?'{retry_url}':'{url}',retry:retry?1:0,cache:{{ttlSec:0}}}});return {{items:[{{id:'item',title:r.data}}]}};}}}}}});"
    );
    manager.import_code(code, None, false).await.unwrap();
    let response = manager
        .call(
            "fixture.auto",
            "search.search",
            json!({"query":"auto"}),
            "probe".into(),
        )
        .await
        .unwrap();
    assert_eq!(response["items"][0]["title"], "via proxy");
    assert_eq!(trace.load(Ordering::SeqCst), 1);
    let retried = manager
        .call(
            "fixture.auto",
            "search.search",
            json!({"query":"retry"}),
            "retry".into(),
        )
        .await
        .unwrap();
    assert_eq!(retried["items"][0]["title"], "retry stayed on proxy");
    assert_eq!(upstream_retries.load(Ordering::SeqCst), 2);

    let media = manager
        .prepare_media(
            "fixture.auto",
            json!({"mediaId":"video","playlistId":"main","episodeId":"1","reason":"play"}),
            0,
            None,
            "play".into(),
        )
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let playlist = client
        .get(&media.url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    let segment = playlist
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
        "via playlist proxy"
    );
    origin_task.abort();
    proxy_task.abort();
}
