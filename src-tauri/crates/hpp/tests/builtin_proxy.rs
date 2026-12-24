#![cfg(feature = "builtin-proxy")]

use hghub_hpp::{ipc::dispatch, proxy, PluginManager};
use serde_json::json;
use std::sync::{
    atomic::{AtomicU16, Ordering},
    Arc,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

static PROXY_TEST_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn node_with_reset(
    origin: std::net::SocketAddr,
    name: &'static str,
    connected: tokio::sync::mpsc::UnboundedSender<&'static str>,
    targets: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    connect_status: Arc<AtomicU16>,
    reset: Option<Arc<tokio::sync::Notify>>,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        while let Ok((incoming, _)) = listener.accept().await {
            let connected = connected.clone();
            let targets = targets.clone();
            let connect_status = connect_status.clone();
            let reset = reset.clone();
            tokio::spawn(async move {
                let mut buffered = BufReader::new(incoming);
                let mut line = String::new();
                buffered.read_line(&mut line).await.unwrap();
                assert!(line.starts_with("CONNECT "));
                if let Some(tx) = &targets {
                    let _ = tx.send(line.trim().to_owned());
                }
                let raw_target = line.split_whitespace().nth(1).unwrap();
                let (allowed_target, target_port) =
                    if let Ok(addr) = raw_target.parse::<std::net::SocketAddr>() {
                        assert_eq!(addr.port(), origin.port());
                        assert!(addr.ip().is_loopback());
                        (addr == origin, addr.port())
                    } else {
                        let (host, port_str) = raw_target.rsplit_once(':').unwrap();
                        let parsed_port: u16 = port_str.parse().unwrap();
                        assert_eq!(parsed_port, origin.port());
                        assert!(
                            matches!(host, "localhost" | "remote-only.invalid"),
                            "unexpected domain target: {raw_target}"
                        );
                        (true, parsed_port)
                    };
                assert_eq!(target_port, origin.port());
                loop {
                    line.clear();
                    if buffered.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let mut incoming = buffered.into_inner();
                let status = if allowed_target {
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
                if let Some(reset) = reset {
                    tokio::select! {
                        _ = reset.notified() => {}
                        _ = tokio::io::copy_bidirectional(&mut incoming, &mut upstream) => {}
                    }
                } else {
                    let _ = tokio::io::copy_bidirectional(&mut incoming, &mut upstream).await;
                }
            });
        }
    });
    (port, task)
}

async fn node_capturing(
    origin: std::net::SocketAddr,
    name: &'static str,
    connected: tokio::sync::mpsc::UnboundedSender<&'static str>,
    targets: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    connect_status: Arc<AtomicU16>,
) -> (u16, tokio::task::JoinHandle<()>) {
    node_with_reset(origin, name, connected, targets, connect_status, None).await
}

async fn node(
    origin: std::net::SocketAddr,
    name: &'static str,
    connected: tokio::sync::mpsc::UnboundedSender<&'static str>,
    connect_status: Arc<AtomicU16>,
) -> (u16, tokio::task::JoinHandle<()>) {
    node_capturing(origin, name, connected, None, connect_status).await
}

#[tokio::test]
async fn requests_go_through_concord_and_only_the_selected_plugin_uses_it() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        let routes = axum::Router::new()
            .route("/sample.mp4", axum::routing::get(|| async {
                ([(axum::http::header::CONTENT_TYPE, "video/mp4")],
                    b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x01isomiso2".as_slice())
            }))
            .fallback(|| async { "origin" });
        axum::serve(origin, routes).await.unwrap();
    });

    let (connected, mut evidence) = tokio::sync::mpsc::unbounded_channel();
    let primary_status = Arc::new(AtomicU16::new(200));
    let primary_reset = Arc::new(tokio::sync::Notify::new());
    let (primary_port, primary) = node_with_reset(
        origin_addr,
        "primary",
        connected.clone(),
        None,
        primary_status.clone(),
        Some(primary_reset.clone()),
    )
    .await;
    let backup_status = Arc::new(AtomicU16::new(200));
    let backup_reset = Arc::new(tokio::sync::Notify::new());
    let (backup_port, backup) = node_with_reset(
        origin_addr,
        "backup",
        connected,
        None,
        backup_status.clone(),
        Some(backup_reset.clone()),
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let proxy_yaml = |primary_port, backup_port| format!(
        "mode: rule\ntun: {{ enable: true }}\nexternal-controller: 0.0.0.0:9090\nproxies:\n  - {{ name: Primary, type: http, server: 127.0.0.1, port: {primary_port} }}\n  - {{ name: Backup, type: http, server: 127.0.0.1, port: {backup_port} }}\nproxy-groups:\n  - {{ name: Fixture, type: fallback, proxies: [Primary, Backup] }}\nrules: [ 'MATCH,Fixture' ]\n"
    );
    let yaml = proxy_yaml(primary_port, backup_port);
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
        "kind":"yaml", "name":"Invalid", "yaml":"strict: true\nproxy-providers:\n  Sample: { type: file, path: '../example.invalid/proxies.yaml' }"
    }})).await.unwrap_err();
    assert!(!invalid.message.contains("example.invalid"));
    assert_eq!(proxy::get()["profile"]["name"], "Fixture");
    assert!(proxy::get()["profile"].get("yaml").is_none());

    for id in ["fixture.builtin", "fixture.direct"] {
        let code = format!(
            r#"export const meta = {{id:'{id}',name:'Fixture',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg => ({{
    media: {{
        getDetail({{id}}) {{
            return {{id,title:'Fixture',playlists:[{{id:'main',episodes:[{{id:'1',index:1}}]}}]}};
        }},
        resolvePlayback({{reason}}) {{
            const file = reason === 'preload' ? 'sample.mp4' : 'file.mp4';
            return {{streams:[{{url:'http://{origin_addr}/' + file,format:'progressive'}}]}};
        }},
    }},
    search: {{
        async search({{query}}) {{
            const r = await hg.http.fetch({{url:'http://{origin_addr}/',cache:{{ttlSec:0}}}});
            if (query === 'slow') await new Promise(resolve => setTimeout(resolve, 2000));
            return {{items:[{{id:'result',title:r.data}}]}};
        }},
    }},
}});"#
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
    // Reuses the pooled pinned connection opened by search.search on the same origin.
    assert!(evidence.try_recv().is_err());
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
    assert!(evidence.try_recv().is_err());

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

    primary_status.store(503, Ordering::Release);
    primary_reset.notify_waiters();
    let checked = dispatch(&manager, "source.check".into(), json!({
        "id":"fixture.builtin","requestId":"source-slow","query":"slow","timeoutSec":1,
    })).await.unwrap();
    assert_eq!(evidence.try_recv(), Ok("backup"));
    assert_eq!(checked["check"]["state"], "unavailable");
    assert_eq!(checked["check"]["evidence"][0]["label"], "检测超时");
    let plugins = dispatch(&manager, "list".into(), json!({})).await.unwrap();
    let plugin = plugins.as_array().unwrap().iter()
        .find(|plugin| plugin["meta"]["id"] == "fixture.builtin").unwrap();
    assert_eq!(plugin["sourceCheck"], checked["check"]);
    assert_eq!(plugin["sourceInvalid"], false);

    primary_status.store(200, Ordering::Release);
    backup_status.store(503, Ordering::Release);
    backup_reset.notify_waiters();
    let checked = dispatch(&manager, "source.check".into(), json!({
        "id":"fixture.builtin","requestId":"source-recheck","query":"fixture","timeoutSec":5,
    })).await.unwrap();
    assert_eq!(checked["check"]["state"], "available");
    assert_eq!(evidence.try_recv(), Ok("primary"));
    while let Ok(next) = evidence.try_recv() {
        assert_eq!(next, "primary", "all source.check dials must stay on primary");
    }
    backup_status.store(200, Ordering::Release);

    primary.abort();
    primary_reset.notify_waiters();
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
    assert!(evidence.try_recv().is_err(), "refreshed media reuses pooled backup tunnel");
    origin_task.abort();
    backup.abort();

    let tls_origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tls_addr = tls_origin.local_addr().unwrap();
    let close_on_hello = tokio::spawn(async move {
        while let Ok((mut socket, _)) = tls_origin.accept().await {
            let mut record = [0; 5];
            socket.read_exact(&mut record).await.unwrap();
            assert_eq!(record[0], 22, "only TLS setup reached the target");
            socket.shutdown().await.unwrap();
        }
    });
    let (connected, mut evidence) = tokio::sync::mpsc::unbounded_channel();
    let (tls_primary_port, tls_primary) = node(
        tls_addr, "tls primary", connected.clone(), Arc::new(AtomicU16::new(200)),
    ).await;
    let (tls_backup_port, tls_backup) = node(
        tls_addr, "tls backup", connected, Arc::new(AtomicU16::new(200)),
    ).await;
    let draft = dispatch(&manager, "proxy.prepare".into(), json!({"input":{
        "kind":"yaml","name":"TLS fixture",
        "yaml":proxy_yaml(tls_primary_port, tls_backup_port)
    }})).await.unwrap();
    let probe = dispatch(&manager, "proxy.test".into(), json!({
        "source":"builtin","policy":"proxy","draftId":draft["draftId"],"target":format!("https://{tls_addr}/")
    })).await.unwrap();
    assert_eq!(probe["ok"], false);
    assert_eq!(evidence.try_recv(), Ok("tls primary"));
    assert_eq!(evidence.try_recv(), Ok("tls backup"));
    assert!(evidence.try_recv().is_err(), "at most one backup is tried");
    close_on_hello.abort();
    tls_primary.abort();
    tls_backup.abort();
}

#[tokio::test]
async fn auto_group_wildcards_hedged_dial_and_share_links() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    use base64::{engine::general_purpose, Engine as _};

    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        let routes = axum::Router::new().fallback(|| async { "auto-ok" });
        axum::serve(origin, routes).await.unwrap();
    });

    // Stalled node accepts TCP and holds the CONNECT handshake open without replying.
    let stalled_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stalled_port = stalled_listener.local_addr().unwrap().port();
    let (stalled_tx, mut stalled_rx) = tokio::sync::mpsc::unbounded_channel();
    let stalled_task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = stalled_listener.accept().await {
            let _ = stalled_tx.send(());
            held.push(socket);
        }
    });

    let (connected, mut evidence) = tokio::sync::mpsc::unbounded_channel();
    let fast_status = Arc::new(AtomicU16::new(200));
    let (fast_port, fast_task) = node(origin_addr, "fast", connected, fast_status).await;

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());

    let yaml = format!(
        "mode: rule\nproxies:\n  - {{ name: Auto-1-Stalled, type: http, server: 127.0.0.1, port: {stalled_port} }}\n  - {{ name: Auto-2-Fast, type: http, server: 127.0.0.1, port: {fast_port} }}\n  - {{ name: Other, type: http, server: 127.0.0.1, port: {fast_port} }}\nproxy-groups:\n  - {{ name: AutoBest, type: auto, proxies: [\"Auto-1-*\", \"Auto-2-*\"], hedge-delay-ms: 150 }}\nrules: [ 'MATCH,AutoBest' ]\n"
    );
    let draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"AutoYAML","yaml":yaml}}),
    )
    .await
    .unwrap();
    let groups = draft["profile"]["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["name"], "AutoBest");
    assert_eq!(
        groups[0]["nodes"],
        json!(["Auto-1-Stalled", "Auto-2-Fast"]),
        "wildcard Auto-1-* / Auto-2-* must expand matching proxies in tier order"
    );

    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"builtin","policy":"proxy","draftId":draft["draftId"]}),
    )
    .await
    .unwrap();

    // Install a plugin using the saved builtin AutoBest profile so requests share one Engine.
    let plugin_code = format!(
        r#"export const meta = {{id:'fixture.auto',name:'AutoFixture',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg => ({{
    media: {{
        getDetail({{id}}) {{
            return {{id,title:'AutoFixture',playlists:[{{id:'main',episodes:[{{id:'1',index:1}}]}}]}};
        }},
        resolvePlayback() {{
            return {{streams:[{{url:'http://{origin_addr}/file.mp4',format:'progressive'}}]}};
        }},
    }},
    search: {{
        async search() {{
            const r = await hg.http.fetch({{url:'http://{origin_addr}/',cache:{{ttlSec:0}}}});
            return {{items:[{{id:'result',title:r.data}}]}};
        }},
    }},
}});"#
    );
    manager.import_code(plugin_code, None, false).await.unwrap();
    dispatch(
        &manager,
        "proxy.plugin.set".into(),
        json!({"id":"fixture.auto","mode":"proxy"}),
    )
    .await
    .unwrap();

    // Hedged dial must race Auto-2-Fast after ~150ms instead of waiting 4s on Auto-1-Stalled.
    let started = std::time::Instant::now();
    let res = manager
        .call(
            "fixture.auto",
            "search.search",
            json!({"query":"hedge"}),
            "req-hedge".into(),
        )
        .await
        .unwrap();
    let elapsed = started.elapsed();
    assert_eq!(res["items"][0]["title"], "auto-ok");
    assert!(
        elapsed < std::time::Duration::from_millis(1500),
        "hedged dial took too long: {elapsed:?}"
    );
    assert!(stalled_rx.try_recv().is_ok());
    assert_eq!(evidence.try_recv(), Ok("fast"));

    // Hard refusal on Auto-1-Stalled trips the circuit breaker immediately and switches to Auto-2-Fast.
    stalled_task.abort();
    let _ = stalled_task.await;
    while stalled_rx.try_recv().is_ok() {}
    let res1 = manager
        .call(
            "fixture.auto",
            "search.search",
            json!({"query":"trip"}),
            "req-trip".into(),
        )
        .await
        .unwrap();
    assert_eq!(res1["items"][0]["title"], "auto-ok");
    assert_eq!(evidence.try_recv(), Ok("fast"));

    // Subsequent request on the same Engine predicts Auto-2-Fast via the tripped circuit breaker
    // and reuses the pooled pinned tunnel opened by res1 without opening a new CONNECT.
    let res2 = manager
        .call(
            "fixture.auto",
            "search.search",
            json!({"query":"after-trip"}),
            "req-after-trip".into(),
        )
        .await
        .unwrap();
    assert_eq!(res2["items"][0]["title"], "auto-ok");
    assert!(
        evidence.try_recv().is_err(),
        "subsequent request must reuse pooled Auto-2-Fast tunnel without a new CONNECT"
    );

    // Pinning Auto-1-Stalled must strictly enforce that node without failing over.
    let pinned = dispatch(
        &manager,
        "proxy.test".into(),
        json!({
            "source":"builtin","policy":"proxy","nodes":{"AutoBest":"Auto-1-Stalled"},
            "target":format!("http://{origin_addr}/pinned")
        }),
    )
    .await
    .unwrap();
    assert_eq!(pinned["ok"], false);
    assert!(evidence.try_recv().is_err());

    // Base64 share-link import still builds an adaptive GLOBAL group.
    let links = "ss://YWVzLTEyOC1nY206cGFzcw==@127.0.0.1:8388#NodeA\nss://YWVzLTI1Ni1nY206c2VjcmV0@127.0.0.1:8389#NodeB\n";
    let encoded = general_purpose::STANDARD.encode(links);
    let link_draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"Links","yaml":encoded}}),
    )
    .await
    .unwrap();
    assert_eq!(
        link_draft["profile"]["groups"],
        json!([{"name":"GLOBAL","nodes":["NodeA","NodeB"]}])
    );

    fast_task.abort();
    origin_task.abort();
}

#[tokio::test]
async fn auto_group_tls_failover_retries_all_three_candidates_without_panicking() {
    let _serial = PROXY_TEST_SERIAL.lock().await;

    let tls_origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tls_addr = tls_origin.local_addr().unwrap();
    let close_on_hello = tokio::spawn(async move {
        while let Ok((mut socket, _)) = tls_origin.accept().await {
            let mut record = [0; 5];
            socket.read_exact(&mut record).await.unwrap();
            assert_eq!(record[0], 22, "only TLS setup reached the target");
            socket.shutdown().await.unwrap();
        }
    });

    let (connected, mut evidence) = tokio::sync::mpsc::unbounded_channel();
    let (p1, n1) = node(
        tls_addr,
        "tls auto 1",
        connected.clone(),
        Arc::new(AtomicU16::new(200)),
    )
    .await;
    let (p2, n2) = node(
        tls_addr,
        "tls auto 2",
        connected.clone(),
        Arc::new(AtomicU16::new(200)),
    )
    .await;
    let (p3, n3) = node(
        tls_addr,
        "tls auto 3",
        connected,
        Arc::new(AtomicU16::new(200)),
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let yaml = format!(
        "mode: rule\nproxies:\n  - {{ name: Node1, type: http, server: 127.0.0.1, port: {p1} }}\n  - {{ name: Node2, type: http, server: 127.0.0.1, port: {p2} }}\n  - {{ name: Node3, type: http, server: 127.0.0.1, port: {p3} }}\nproxy-groups:\n  - {{ name: AutoTls, type: auto, proxies: [Node1, Node2, Node3], hedge-delay-ms: 5000 }}\nrules: [ 'MATCH,AutoTls' ]\n"
    );
    let draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"AutoTLS","yaml":yaml}}),
    )
    .await
    .unwrap();
    let probe = dispatch(
        &manager,
        "proxy.test".into(),
        json!({
            "source":"builtin",
            "policy":"proxy",
            "draftId":draft["draftId"],
            "target":format!("https://{tls_addr}/")
        }),
    )
    .await
    .unwrap();
    assert_eq!(probe["ok"], false);
    assert_eq!(evidence.try_recv(), Ok("tls auto 1"));
    assert_eq!(evidence.try_recv(), Ok("tls auto 2"));
    assert_eq!(evidence.try_recv(), Ok("tls auto 3"));
    assert!(
        evidence.try_recv().is_err(),
        "no more than three candidates are tried"
    );

    close_on_hello.abort();
    n1.abort();
    n2.abort();
    n3.abort();
}

async fn probe_node(
    origin: std::net::SocketAddr,
    delay: std::time::Duration,
    hang: bool,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        while let Ok((incoming, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buffered = BufReader::new(incoming);
                let mut line = String::new();
                if buffered.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                loop {
                    let mut header = String::new();
                    if buffered.read_line(&mut header).await.unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                }
                if hang {
                    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
                    return;
                }
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                let mut incoming = buffered.into_inner();
                let Ok(mut upstream) = TcpStream::connect(origin).await else {
                    let _ = incoming
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
                        .await;
                    return;
                };
                if incoming
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .is_err()
                {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut incoming, &mut upstream).await;
            });
        }
    });
    (port, task)
}

#[tokio::test]
async fn node_test_reports_available_failed_and_cancelled_nodes() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        let routes = axum::Router::new()
            .route("/204", axum::routing::get(|| async { axum::http::StatusCode::NO_CONTENT }))
            .route(
                "/redirect",
                axum::routing::get(|| async {
                    (
                        axum::http::StatusCode::FOUND,
                        [(axum::http::header::LOCATION, "/204")],
                    )
                }),
            )
            .route(
                "/fail",
                axum::routing::get(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
            )
            .fallback(|| async { "origin" });
        axum::serve(origin, routes).await.unwrap();
    });

    let (fast_port, fast_task) = probe_node(origin_addr, std::time::Duration::ZERO, false).await;
    let (slow_port, slow_task) =
        probe_node(origin_addr, std::time::Duration::from_millis(80), false).await;
    let (hang_port, hang_task) = probe_node(origin_addr, std::time::Duration::ZERO, true).await;
    let broken_port = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let yaml = format!(
        "mode: rule\nproxies:\n  - {{ name: Fast, type: http, server: 127.0.0.1, port: {fast_port} }}\n  - {{ name: Slow, type: http, server: 127.0.0.1, port: {slow_port} }}\n  - {{ name: Broken, type: http, server: 127.0.0.1, port: {broken_port} }}\n  - {{ name: Hang, type: http, server: 127.0.0.1, port: {hang_port} }}\nproxy-groups:\n  - {{ name: Main, type: select, proxies: [Fast, Slow, Broken, Hang, DIRECT, REJECT] }}\n  - {{ name: Auto, type: url-test, url: http://{origin_addr}/204, proxies: [Fast, Slow, Broken] }}\nrules: [ 'MATCH,Main' ]\n"
    );
    let draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"NodeTest","yaml":yaml}}),
    )
    .await
    .unwrap();
    let draft_id = draft["draftId"].as_str().unwrap().to_owned();

    let by_name = |report: &serde_json::Value, name: &str| {
        report["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .unwrap()
            .clone()
    };

    // Unsaved draft test across all groups (deduplicated) with explicit target.
    let all = dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({
            "draftId": draft_id,
            "target": format!("http://{origin_addr}/204"),
            "timeoutMs": 1000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(all["total"], 6);
    assert_eq!(all["tested"], 6);
    assert_eq!(all["available"], 3);
    assert_eq!(all["cancelled"], false);
    for ok_name in ["Fast", "Slow", "DIRECT"] {
        let entry = by_name(&all, ok_name);
        assert_eq!(entry["ok"], true, "{ok_name}: {entry}");
        assert!(entry["ms"].as_u64().unwrap() >= 1);
    }
    let broken = by_name(&all, "Broken");
    assert_eq!(broken["ok"], false);
    let broken_err = broken["error"].as_str().unwrap();
    assert!(!broken_err.contains("127.0.0.1"), "leaked host: {broken_err}");
    assert!(
        !broken_err.contains(&broken_port.to_string()),
        "leaked port: {broken_err}"
    );
    assert_eq!(by_name(&all, "Hang")["error"], "超时");
    assert_eq!(by_name(&all, "REJECT")["error"], "拒绝连接");

    // Single group test without explicit target uses the group's configured URL.
    let auto_group = dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({
            "draftId": draft_id,
            "group": "Auto",
            "timeoutMs": 1000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(auto_group["total"], 3);
    assert_eq!(auto_group["tested"], 3);
    assert_eq!(auto_group["available"], 2);
    assert_eq!(by_name(&auto_group, "Fast")["ok"], true);
    assert_eq!(by_name(&auto_group, "Slow")["ok"], true);
    assert_eq!(by_name(&auto_group, "Broken")["ok"], false);

    // Subset filter tests only the requested node.
    let subset = dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({
            "draftId": draft_id,
            "nodes": ["Fast"],
            "target": format!("http://{origin_addr}/204"),
            "timeoutMs": 1000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(subset["total"], 1);
    assert_eq!(subset["tested"], 1);
    assert_eq!(subset["available"], 1);
    assert_eq!(subset["results"][0]["name"], "Fast");

    // Explicit redirect target passes (200-399); 503 reports HTTP 503.
    let redirect = dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({
            "draftId": draft_id,
            "nodes": ["Fast"],
            "target": format!("http://{origin_addr}/redirect"),
            "timeoutMs": 1000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(redirect["results"][0]["ok"], true);
    let fail = dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({
            "draftId": draft_id,
            "nodes": ["Fast"],
            "target": format!("http://{origin_addr}/fail"),
            "timeoutMs": 1000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(fail["results"][0]["ok"], false);
    assert_eq!(fail["results"][0]["error"], "HTTP 503");

    // Save profile and verify a failed node test does not corrupt live routing.
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({
            "source": "builtin",
            "policy": "proxy",
            "draftId": draft_id,
            "nodes": { "Main": "Fast" },
        }),
    )
    .await
    .unwrap();
    let failed_saved = dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({
            "nodes": ["Fast"],
            "target": format!("http://{origin_addr}/fail"),
            "timeoutMs": 1000,
        }),
    )
    .await
    .unwrap();
    assert_eq!(failed_saved["results"][0]["ok"], false);
    let live = dispatch(
        &manager,
        "proxy.test".into(),
        json!({
            "source": "builtin",
            "policy": "proxy",
            "target": format!("http://{origin_addr}/204"),
        }),
    )
    .await
    .unwrap();
    assert_eq!(live["ok"], true, "failed node probe must not kill live select node: {live}");

    // Cancellation stops in-flight test and clears progress state.
    let cancel_manager = manager.clone();
    let cancel_target = format!("http://{origin_addr}/204");
    let cancel_task = tokio::spawn(async move {
        dispatch(
            &cancel_manager,
            "proxy.nodes.test".into(),
            json!({
                "group": "Main",
                "nodes": ["Hang"],
                "target": cancel_target,
                "timeoutMs": 5000,
                "requestId": "cancel-node-test",
            }),
        )
        .await
    });
    let mut saw_progress = false;
    for _ in 0..40 {
        let progress = dispatch(
            &manager,
            "proxy.nodes.progress".into(),
            json!({"requestId": "cancel-node-test"}),
        )
        .await
        .unwrap();
        if !progress.is_null() {
            saw_progress = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(saw_progress, "expected active node test progress snapshot");
    dispatch(
        &manager,
        "cancel".into(),
        json!({"requestId": "cancel-node-test"}),
    )
    .await
    .unwrap();
    let cancelled = tokio::time::timeout(std::time::Duration::from_secs(2), cancel_task)
        .await
        .expect("cancelled node test must return promptly")
        .unwrap()
        .unwrap();
    assert_eq!(cancelled["cancelled"], true);
    let cleared = dispatch(
        &manager,
        "proxy.nodes.progress".into(),
        json!({"requestId": "cancel-node-test"}),
    )
    .await
    .unwrap();
    assert!(cleared.is_null(), "progress entry must be cleared on exit");

    // Strict security rejects private IP targets.
    let strict_manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(true)).unwrap());
    assert!(
        dispatch(
            &strict_manager,
            "proxy.nodes.test".into(),
            json!({
                "target": "http://127.0.0.1:80/test",
                "timeoutMs": 1000,
            }),
        )
        .await
        .is_err(),
        "strict mode must reject private IP target"
    );

    origin_task.abort();
    fast_task.abort();
    slow_task.abort();
    hang_task.abort();
}

async fn capture_connect_proxy() -> (
    u16,
    tokio::sync::mpsc::UnboundedReceiver<String>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        while let Ok((incoming, _)) = listener.accept().await {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut buffered = BufReader::new(incoming);
                let mut line = String::new();
                if buffered.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let _ = tx.send(line);
                loop {
                    let mut header = String::new();
                    if buffered.read_line(&mut header).await.unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                }
                let mut incoming = buffered.into_inner();
                let _ = incoming
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n")
                    .await;
            });
        }
    });
    (port, rx, task)
}

#[tokio::test]
async fn node_test_uses_cloudflare_default_and_preserves_group_url() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        let routes = axum::Router::new()
            .route("/204", axum::routing::get(|| async { axum::http::StatusCode::NO_CONTENT }));
        axum::serve(origin, routes).await.unwrap();
    });

    let (capture_a_port, mut capture_a_rx, capture_a_task) = capture_connect_proxy().await;
    let (capture_b_port, mut capture_b_rx, capture_b_task) = capture_connect_proxy().await;
    let (shared_port, shared_task) = probe_node(origin_addr, std::time::Duration::ZERO, false).await;

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let yaml = format!(
        "mode: rule\nproxies:\n  - {{ name: CaptureA, type: http, server: 127.0.0.1, port: {capture_a_port} }}\n  - {{ name: CaptureB, type: http, server: 127.0.0.1, port: {capture_b_port} }}\n  - {{ name: Shared, type: http, server: 127.0.0.1, port: {shared_port} }}\nproxy-groups:\n  - {{ name: SelectDefault, type: select, proxies: [CaptureA] }}\n  - {{ name: AutoDefault, type: auto, proxies: [CaptureB, Shared] }}\n  - {{ name: CustomUrl, type: url-test, url: http://{origin_addr}/204, proxies: [Shared] }}\nrules: [ 'MATCH,SelectDefault' ]\n"
    );
    let draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"DefaultUrlTest","yaml":yaml}}),
    )
    .await
    .unwrap();
    let draft_id = draft["draftId"].as_str().unwrap().to_owned();

    let by_name = |report: &serde_json::Value, name: &str| {
        report["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["name"] == name)
            .unwrap()
            .clone()
    };

    dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({"draftId": draft_id, "group": "SelectDefault", "timeoutMs": 1000}),
    )
    .await
    .unwrap();
    let select_req = tokio::time::timeout(std::time::Duration::from_secs(2), capture_a_rx.recv())
        .await
        .expect("timed out waiting for CaptureA request")
        .unwrap();
    assert!(
        select_req.starts_with("CONNECT cp.cloudflare.com:443 "),
        "unexpected SelectDefault probe target: {select_req:?}"
    );

    dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({"draftId": draft_id, "group": "AutoDefault", "nodes": ["CaptureB"], "timeoutMs": 1000}),
    )
    .await
    .unwrap();
    let auto_req = tokio::time::timeout(std::time::Duration::from_secs(2), capture_b_rx.recv())
        .await
        .expect("timed out waiting for CaptureB request")
        .unwrap();
    assert!(
        auto_req.starts_with("CONNECT cp.cloudflare.com:443 "),
        "unexpected AutoDefault probe target: {auto_req:?}"
    );

    let custom_group = dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({"draftId": draft_id, "group": "CustomUrl", "timeoutMs": 1000}),
    )
    .await
    .unwrap();
    assert_eq!(custom_group["available"], 1);
    assert_eq!(by_name(&custom_group, "Shared")["ok"], true);

    let all = dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({"draftId": draft_id, "timeoutMs": 1000}),
    )
    .await
    .unwrap();
    assert_eq!(
        by_name(&all, "Shared")["ok"],
        true,
        "explicit url from CustomUrl must override defaulted AutoDefault URL for shared node: {all}"
    );

    origin_task.abort();
    capture_a_task.abort();
    capture_b_task.abort();
    shared_task.abort();
}

#[tokio::test]
async fn builtin_proxy_sends_domains_remotely_and_keeps_strict_direct_validation() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        let routes = axum::Router::new().fallback(|| async { "remote-domain-ok" });
        axum::serve(origin, routes).await.unwrap();
    });

    let (connected, mut evidence) = tokio::sync::mpsc::unbounded_channel();
    let (target_tx, mut target_rx) = tokio::sync::mpsc::unbounded_channel();
    let (proxy_port, proxy_task) = node_capturing(
        origin_addr,
        "remote-node",
        connected,
        Some(target_tx),
        Arc::new(AtomicU16::new(200)),
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let yaml = format!(
        "mode: rule\nproxies:\n  - {{ name: RemoteNode, type: http, server: 127.0.0.1, port: {proxy_port} }}\nproxy-groups:\n  - {{ name: RemoteGroup, type: select, proxies: [RemoteNode] }}\nrules: [ 'MATCH,RemoteGroup' ]\n"
    );
    let draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"RemoteDomain","yaml":yaml}}),
    )
    .await
    .unwrap();
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"builtin","policy":"proxy","draftId":draft["draftId"]}),
    )
    .await
    .unwrap();

    let remote_url = format!("http://remote-only.invalid:{}/", origin_addr.port());
    let plugin_code = format!(
        r#"export const meta = {{id:'fixture.remote-domain',name:'RemoteDomain',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg => ({{
    media: {{
        getDetail({{id}}) {{ return {{id,title:'RemoteDomain',playlists:[]}}; }},
        resolvePlayback() {{ return {{streams:[]}}; }},
    }},
    search: {{
        async search() {{
            const r = await hg.http.fetch({{url:'{remote_url}',cache:{{ttlSec:0}}}});
            return {{items:[{{id:'item',title:r.data}}]}};
        }},
    }},
}});"#
    );
    manager.import_code(plugin_code, None, false).await.unwrap();

    let via_proxy = manager
        .call(
            "fixture.remote-domain",
            "search.search",
            json!({"query":"proxy"}),
            "remote-proxy".into(),
        )
        .await
        .unwrap();
    assert_eq!(via_proxy["items"][0]["title"], "remote-domain-ok");
    assert_eq!(evidence.try_recv(), Ok("remote-node"));
    assert_eq!(
        target_rx.try_recv().unwrap(),
        format!("CONNECT remote-only.invalid:{} HTTP/1.1", origin_addr.port())
    );

    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"builtin","policy":"auto"}),
    )
    .await
    .unwrap();
    let via_auto = manager
        .call(
            "fixture.remote-domain",
            "search.search",
            json!({"query":"auto"}),
            "remote-auto".into(),
        )
        .await
        .unwrap();
    assert_eq!(via_auto["items"][0]["title"], "remote-domain-ok");
    // Auto switching to the same builtin egress reuses the pooled remote tunnel.
    assert!(
        evidence.try_recv().is_err(),
        "auto switching to the same builtin egress must reuse the pooled remote tunnel"
    );
    assert!(
        target_rx.try_recv().is_err(),
        "reused remote tunnel must not issue a second CONNECT"
    );

    // A DIRECT rule inside the built-in proxy must still enforce strict SSRF checks.
    let strict_manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(true)).unwrap());
    let direct_draft = dispatch(
        &strict_manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"StrictDirect","yaml":"mode: rule\nrules: [ 'MATCH,DIRECT' ]\n"}}),
    )
    .await
    .unwrap();
    let blocked = dispatch(
        &strict_manager,
        "proxy.test".into(),
        json!({
            "source":"builtin",
            "policy":"proxy",
            "draftId":direct_draft["draftId"],
            "target":format!("http://localhost:{}/", origin_addr.port())
        }),
    )
    .await
    .unwrap();
    assert_eq!(blocked["ok"], false, "strict DIRECT must block localhost: {blocked}");
    assert!(evidence.try_recv().is_err());

    origin_task.abort();
    proxy_task.abort();
}

#[tokio::test]
async fn draft_proxy_and_node_tests_use_scoped_host_resolver() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        let routes = axum::Router::new().fallback(|| async {
            axum::http::StatusCode::NO_CONTENT
        });
        axum::serve(origin, routes).await.unwrap();
    });

    let (connected, mut evidence) = tokio::sync::mpsc::unbounded_channel();
    let (proxy_port, proxy_task) = node(
        origin_addr,
        "draft-host-node",
        connected,
        Arc::new(AtomicU16::new(200)),
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let yaml = format!(
        "mode: rule\ndns:\n  enable: true\nhosts:\n  'draft-proxy.test': 127.0.0.1\nproxies:\n  - {{ name: DraftHostNode, type: http, server: draft-proxy.test, port: {proxy_port} }}\nproxy-groups:\n  - {{ name: DraftGroup, type: select, proxies: [DraftHostNode] }}\nrules: [ 'MATCH,DraftGroup' ]\n"
    );
    let draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"DraftHostResolver","yaml":yaml}}),
    )
    .await
    .unwrap();
    let draft_id = draft["draftId"].as_str().unwrap();
    let target = format!("http://{origin_addr}/generate_204");

    let node_report = dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({"draftId":draft_id,"group":"DraftGroup","target":target,"timeoutMs":3000}),
    )
    .await
    .unwrap();
    assert_eq!(node_report["total"], 1, "{node_report}");
    assert_eq!(node_report["available"], 1, "{node_report}");
    assert_eq!(node_report["results"][0]["ok"], true, "{node_report}");
    assert_eq!(evidence.try_recv(), Ok("draft-host-node"));

    let probe = dispatch(
        &manager,
        "proxy.test".into(),
        json!({"source":"builtin","policy":"proxy","draftId":draft_id,"target":target}),
    )
    .await
    .unwrap();
    assert_eq!(probe["ok"], true, "{probe}");
    assert_eq!(probe["route"], "builtin", "{probe}");
    assert_eq!(evidence.try_recv(), Ok("draft-host-node"));

    origin_task.abort();
    proxy_task.abort();
}

#[tokio::test]
async fn builtin_proxy_cold_start_image_cache_hits_disk_before_any_api_call() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_base = format!("http://{origin_addr}");
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_for_origin = hits.clone();
    let origin_task = tokio::spawn(async move {
        let routes = axum::Router::new().route(
            "/poster.png",
            axum::routing::get(move || {
                let hits = hits_for_origin.clone();
                async move {
                    hits.fetch_add(1, Ordering::SeqCst);
                    axum::http::Response::builder()
                        .status(axum::http::StatusCode::OK)
                        .header("cache-control", "public, max-age=60")
                        .header("content-type", "image/png")
                        .body(axum::body::Body::from(b"\x89PNG\r\n\x1a\nbuiltin-cold".as_slice()))
                        .unwrap()
                }
            }),
        );
        axum::serve(origin, routes).await.unwrap();
    });

    let (connected, mut evidence) = tokio::sync::mpsc::unbounded_channel();
    let (proxy_port, proxy_task) = node(
        origin_addr,
        "cold-img-node",
        connected,
        Arc::new(AtomicU16::new(200)),
    )
    .await;

    let dir = tempfile::tempdir().unwrap();
    let open = || {
        proxy::bind(dir.path());
        Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap())
    };
    let fetch_poster = |manager: Arc<PluginManager>, base: String| async move {
        let assets = dispatch(
            &manager,
            "assets.prepare".into(),
            json!({"id":"fixture.builtin-img","assets":[format!("{base}/poster.png")],"cacheArtwork":true}),
        )
        .await
        .unwrap();
        let body = reqwest::Client::new()
            .get(assets["urls"][0].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        manager
            .sessions
            .release(assets["sessionId"].as_str().unwrap());
        body
    };

    let manager = open();
    let yaml = format!(
        "mode: rule\nproxies:\n  - {{ name: ColdNode, type: http, server: 127.0.0.1, port: {proxy_port} }}\nproxy-groups:\n  - {{ name: ColdGroup, type: select, proxies: [ColdNode] }}\nrules: [ 'MATCH,ColdGroup' ]\n"
    );
    let draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"ColdCache","yaml":yaml}}),
    )
    .await
    .unwrap();
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"builtin","policy":"proxy","draftId":draft["draftId"]}),
    )
    .await
    .unwrap();
    let code = "export const meta={id:'fixture.builtin-img',name:'BuiltinImg',version:'1.0.0',protocol:1,allowInsecureHttp:true};
        export default ()=>({media:{getDetail(){},resolvePlayback(){return {streams:[]};}}});";
    manager.import_code(code.into(), None, false).await.unwrap();

    let first = fetch_poster(manager.clone(), origin_base.clone()).await;
    assert_eq!(first.as_ref(), b"\x89PNG\r\n\x1a\nbuiltin-cold");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert_eq!(evidence.try_recv(), Ok("cold-img-node"));

    // Cold restart with NO API calls beforehand must initialize engine prediction and hit disk.
    drop(manager);
    let restarted = open();
    let second = fetch_poster(restarted, origin_base).await;
    assert_eq!(second.as_ref(), b"\x89PNG\r\n\x1a\nbuiltin-cold");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(evidence.try_recv().is_err());

    origin_task.abort();
    proxy_task.abort();
}

#[tokio::test]
async fn builtin_proxy_pools_pinned_peer_and_fails_over_on_drop() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        let routes = axum::Router::new().route(
            "/peer",
            axum::routing::get(
                |axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<
                    std::net::SocketAddr,
                >| async move { peer.to_string() },
            ),
        );
        axum::serve(
            origin,
            routes.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let (connected, mut evidence) = tokio::sync::mpsc::unbounded_channel();
    let primary_status = Arc::new(AtomicU16::new(200));
    let primary_reset = Arc::new(tokio::sync::Notify::new());
    let (primary_port, primary_task) = node_with_reset(
        origin_addr,
        "primary",
        connected.clone(),
        None,
        primary_status.clone(),
        Some(primary_reset.clone()),
    )
    .await;
    let backup_status = Arc::new(AtomicU16::new(200));
    let (backup_port, backup_task) =
        node(origin_addr, "backup", connected, backup_status).await;

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let yaml = format!(
        "mode: rule\nproxies:\n  - {{ name: Primary, type: http, server: 127.0.0.1, port: {primary_port} }}\n  - {{ name: Backup, type: http, server: 127.0.0.1, port: {backup_port} }}\nproxy-groups:\n  - {{ name: PoolGroup, type: fallback, proxies: [Primary, Backup] }}\nrules: [ 'MATCH,PoolGroup' ]\n"
    );
    let draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"PoolFixture","yaml":yaml}}),
    )
    .await
    .unwrap();
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"builtin","policy":"proxy","draftId":draft["draftId"]}),
    )
    .await
    .unwrap();

    let plugin_code = format!(
        r#"export const meta = {{id:'fixture.pool',name:'PoolFixture',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg => ({{
    media: {{
        getDetail({{id}}) {{
            return {{id,title:'PoolFixture',playlists:[{{id:'main',episodes:[{{id:'1',index:1}}]}}]}};
        }},
        resolvePlayback() {{
            return {{streams:[{{url:'http://{origin_addr}/peer',format:'progressive'}}]}};
        }},
    }},
    search: {{
        async search() {{
            const r = await hg.http.fetch({{url:'http://{origin_addr}/peer',cache:{{ttlSec:0}}}});
            return {{items:[{{id:'peer',title:r.data}}]}};
        }},
    }},
}});"#
    );
    manager.import_code(plugin_code, None, false).await.unwrap();

    // (a) Sequential requests reuse the exact same upstream TCP peer and keep Egress consistent.
    let first = manager
        .call("fixture.pool", "search.search", json!({"query":"1"}), "pool-1".into())
        .await
        .unwrap();
    let peer1 = first["items"][0]["title"].as_str().unwrap().to_owned();
    assert_eq!(evidence.try_recv(), Ok("primary"));

    let second = manager
        .call("fixture.pool", "search.search", json!({"query":"2"}), "pool-2".into())
        .await
        .unwrap();
    let peer2 = second["items"][0]["title"].as_str().unwrap().to_owned();
    assert_eq!(peer2, peer1, "sequential requests must reuse pooled upstream peer socket");
    assert!(evidence.try_recv().is_err(), "pooled hit must not open a second CONNECT");

    let media = manager
        .prepare_media(
            "fixture.pool",
            json!({"mediaId":"video","playlistId":"main","episodeId":"1","reason":"play"}),
            0,
            None,
            "pool-media".into(),
        )
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let media_peer = client
        .get(&media.url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(media_peer, peer1, "media request must keep the same pooled peer and egress");
    assert!(evidence.try_recv().is_err());

    // (b) When the pinned primary drops/refuses, evict pooled client, trip failover, succeed on backup.
    primary_status.store(503, Ordering::Release);
    primary_task.abort();
    primary_reset.notify_waiters();
    let _ = primary_task.await;

    let failed_over = manager
        .call("fixture.pool", "search.search", json!({"query":"3"}), "pool-3".into())
        .await
        .unwrap();
    let peer3 = failed_over["items"][0]["title"].as_str().unwrap().to_owned();
    assert_ne!(peer3, peer1, "failover to backup must establish a new upstream peer socket");
    assert_eq!(evidence.try_recv(), Ok("backup"));

    // Subsequent requests reuse the newly pinned backup peer.
    let reused_backup = manager
        .call("fixture.pool", "search.search", json!({"query":"4"}), "pool-4".into())
        .await
        .unwrap();
    assert_eq!(reused_backup["items"][0]["title"], peer3);
    assert!(evidence.try_recv().is_err());

    // Earlier media session pinned to Primary rejects the switched Backup egress.
    let egress_mismatch = client.get(&media.url).send().await.unwrap();
    assert_eq!(egress_mismatch.status(), reqwest::StatusCode::BAD_GATEWAY);

    origin_task.abort();
    backup_task.abort();
}

#[tokio::test]
async fn multi_node_media_setting_defaults_persists_and_preserves_when_omitted() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());

    assert_eq!(
        dispatch(&manager, "proxy.get".into(), json!({}))
            .await
            .unwrap()["multiNodeMedia"],
        false
    );

    let enabled = dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"system","policy":"proxy","multiNodeMedia":true}),
    )
    .await
    .unwrap();
    assert_eq!(enabled["multiNodeMedia"], true);

    // Omitting multiNodeMedia preserves the existing saved value.
    let preserved = dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"system","policy":"direct"}),
    )
    .await
    .unwrap();
    assert_eq!(preserved["multiNodeMedia"], true);

    // Reloading from disk preserves multiNodeMedia: true.
    drop(manager);
    proxy::bind(dir.path());
    let reopened = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    assert_eq!(
        dispatch(&reopened, "proxy.get".into(), json!({}))
            .await
            .unwrap()["multiNodeMedia"],
        true
    );

    let disabled = dispatch(
        &reopened,
        "proxy.set".into(),
        json!({"source":"system","policy":"proxy","multiNodeMedia":false}),
    )
    .await
    .unwrap();
    assert_eq!(disabled["multiNodeMedia"], false);
}
