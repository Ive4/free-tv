#![cfg(all(
    feature = "builtin-proxy",
    any(target_os = "windows", target_os = "macos", target_os = "android")
))]

use hghub_hpp::{ipc::dispatch, proxy, PluginManager};
use serde_json::json;
use std::sync::{
    atomic::{AtomicU16, Ordering},
    Arc,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

async fn node(
    origin: std::net::SocketAddr,
    name: &'static str,
    connected: tokio::sync::mpsc::UnboundedSender<&'static str>,
    connect_status: Arc<AtomicU16>,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        while let Ok((incoming, _)) = listener.accept().await {
            let connected = connected.clone();
            let connect_status = connect_status.clone();
            tokio::spawn(async move {
                let mut buffered = BufReader::new(incoming);
                let mut line = String::new();
                buffered.read_line(&mut line).await.unwrap();
                let target: std::net::SocketAddr =
                    line.split_whitespace().nth(1).unwrap().parse().unwrap();
                assert_eq!(target.port(), origin.port());
                assert!(target.ip().is_loopback());
                assert!(line.starts_with("CONNECT "));
                loop {
                    line.clear();
                    if buffered.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let mut incoming = buffered.into_inner();
                let status = if target == origin {
                    connect_status.load(Ordering::Acquire)
                } else {
                    503
                };
                if status != 200 {
                    incoming
                        .write_all(format!("HTTP/1.1 {status} Connect failed\r\n\r\n").as_bytes())
                        .await
                        .unwrap();
                    return;
                }
                let mut upstream = TcpStream::connect(origin).await.unwrap();
                incoming
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .unwrap();
                connected.send(name).unwrap();
                let _ = tokio::io::copy_bidirectional(&mut incoming, &mut upstream).await;
            });
        }
    });
    (port, task)
}

#[tokio::test]
async fn requests_go_through_meow_and_only_the_selected_plugin_uses_it() {
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        axum::serve(origin, axum::Router::new().fallback(|| async { "origin" }))
            .await
            .unwrap();
    });

    let (connected, mut evidence) = tokio::sync::mpsc::unbounded_channel();
    let primary_status = Arc::new(AtomicU16::new(200));
    let (primary_port, primary) = node(
        origin_addr,
        "primary",
        connected.clone(),
        primary_status.clone(),
    )
    .await;
    let (backup_port, backup) = node(
        origin_addr,
        "backup",
        connected,
        Arc::new(AtomicU16::new(200)),
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let yaml = format!(
        "mode: rule\ntun: {{ enable: true }}\nexternal-controller: 0.0.0.0:9090\nproxies:\n  - {{ name: Primary, type: http, server: 127.0.0.1, port: {primary_port} }}\n  - {{ name: Backup, type: http, server: 127.0.0.1, port: {backup_port} }}\nproxy-groups:\n  - {{ name: Fixture, type: fallback, proxies: [Primary, Backup] }}\nrules: [ 'MATCH,Fixture' ]\n"
    );
    let draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"Fixture","yaml":yaml}}),
    )
    .await
    .unwrap();
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"builtin","policy":"direct","draftId":draft["draftId"]}),
    )
    .await
    .unwrap();
    let invalid = dispatch(&manager, "proxy.prepare".into(), json!({"input":{
        "kind":"yaml", "name":"Invalid", "yaml":"proxy-providers:\n  Sample: { type: http, url: 'https://example.invalid/proxies' }"
    }})).await.unwrap_err();
    assert!(!invalid.message.contains("example.invalid"));
    assert_eq!(proxy::get()["profile"]["name"], "Fixture");
    assert!(proxy::get()["profile"].get("yaml").is_none());

    for id in ["fixture.builtin", "fixture.direct"] {
        let code = format!(
            "export const meta = {{id:'{id}',name:'Fixture',version:'1.0.0',protocol:1,allowInsecureHttp:true}}; export default hg => ({{media:{{getDetail(){{}},resolvePlayback(){{return {{streams:[{{url:'http://{origin_addr}/file.mp4',format:'progressive'}}]}};}}}},search: {{async search() {{const r=await hg.http.fetch({{url:'http://{origin_addr}/',cache:{{ttlSec:0}}}}); return {{items:[{{id:'result',title:r.data}}]}};}}}}}});"
        );
        manager.import_code(code, None, false).await.unwrap();
    }
    dispatch(
        &manager,
        "proxy.plugin.set".into(),
        json!({"id":"fixture.builtin","mode":"proxy"}),
    )
    .await
    .unwrap();
    for id in ["fixture.direct", "fixture.builtin"] {
        let response = manager
            .call(
                id,
                "search.search",
                json!({"query":"fixture"}),
                id.to_owned(),
            )
            .await
            .unwrap();
        assert_eq!(response["items"][0]["title"], "origin");
        if id == "fixture.direct" {
            assert!(matches!(
                evidence.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ));
        } else {
            assert_eq!(evidence.try_recv(), Ok("primary"));
        }
    }
    let media = manager
        .prepare_media(
            "fixture.builtin",
            json!({"mediaId":"video","playlistId":"main","episodeId":"1","reason":"play"}),
            0,
            None,
            "play".into(),
        )
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let initial = client.get(&media.url).send().await.unwrap();
    assert_eq!(initial.text().await.unwrap(), "origin");
    assert_eq!(evidence.try_recv(), Ok("primary"));
    primary_status.store(503, Ordering::Release);
    let probe = dispatch(
        &manager,
        "proxy.test".into(),
        json!({
            "source": "builtin", "policy": "proxy", "target": format!("http://{origin_addr}/test")
        }),
    )
    .await
    .unwrap();
    assert_eq!(probe["ok"], true);
    assert_eq!(evidence.try_recv(), Ok("backup"));
    primary_status.store(200, Ordering::Release);
    let unchanged = client.get(&media.url).send().await.unwrap();
    assert_eq!(unchanged.text().await.unwrap(), "origin");
    assert_eq!(evidence.try_recv(), Ok("primary"));

    let dual_stack = dispatch(&manager, "proxy.test".into(), json!({
        "source": "builtin", "policy": "proxy", "target": format!("http://localhost:{}/test", origin_addr.port())
    })).await.unwrap();
    assert_eq!(dual_stack["ok"], true);
    assert_eq!(evidence.try_recv(), Ok("primary"));

    primary_status.store(407, Ordering::Release);
    let auth_failure = dispatch(
        &manager,
        "proxy.test".into(),
        json!({
            "source": "builtin", "policy": "proxy", "target": format!("http://{origin_addr}/test")
        }),
    )
    .await
    .unwrap();
    assert_eq!(auth_failure["ok"], false);
    assert!(
        evidence.try_recv().is_err(),
        "authentication failures are terminal"
    );
    primary_status.store(200, Ordering::Release);

    let direct_draft = dispatch(&manager, "proxy.prepare".into(), json!({"input":{
        "kind":"yaml", "name":"Direct group",
        "yaml":yaml.replace("type: fallback, proxies: [Primary, Backup]", "type: select, proxies: [DIRECT, Primary]")
    }})).await.unwrap();
    let direct = dispatch(&manager, "proxy.test".into(), json!({
        "source":"builtin","policy":"proxy","draftId":direct_draft["draftId"],"target":format!("http://{origin_addr}/direct")
    })).await.unwrap();
    assert_eq!(direct["route"], "direct");
    assert!(evidence.try_recv().is_err());

    primary.abort();
    let _ = primary.await;
    let terminal = client.get(&media.url).send().await.unwrap();
    assert_eq!(terminal.status(), reqwest::StatusCode::BAD_GATEWAY);
    assert_eq!(evidence.try_recv(), Ok("backup"));
    let refreshed = manager
        .refresh_media(&media.session_id, media.version, "refresh".into())
        .await
        .unwrap();
    assert!(refreshed.version > media.version);
    assert_eq!(
        client
            .get(&refreshed.url)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "origin"
    );
    assert_eq!(evidence.try_recv(), Ok("backup"));
    origin_task.abort();
    backup.abort();
}
