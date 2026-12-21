#![cfg(feature = "builtin-proxy")]

use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::{future::BoxFuture, FutureExt};
use hghub_hpp::{ipc, proxy, PluginManager, Result};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::net::TcpListener;

static PROXY_TEST_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn dispatch(manager: &Arc<PluginManager>, action: String, params: Value) -> BoxFuture<'_, Result<Value>> {
    ipc::dispatch(manager, action, params).boxed()
}

#[tokio::test]
async fn imports_a_base64_trojan_list_and_uses_the_saved_node() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let secret = "test-only-password";
    let links = format!(
        "trojan://{secret}@{}?allowInsecure=1&peer=edge.test&sni=edge.test#First\n\
         trojan://{secret}@{}?allowInsecure=1&peer=edge.test&sni=edge.test#Second\n",
        first.local_addr().unwrap(),
        second.local_addr().unwrap()
    );
    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let prepared = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"Local file","yaml":STANDARD.encode(&links)}}),
    )
    .await
    .unwrap();
    let group = &prepared["profile"]["groups"][0];
    assert_eq!(group["nodes"], json!(["First", "Second"]));
    assert!(!prepared.to_string().contains(secret));
    let group_name = group["name"].as_str().unwrap();
    let settings = json!({
        "source":"builtin", "policy":"proxy", "nodes":{(group_name):"Second"},
        "draftId":prepared["draftId"]
    });
    dispatch(&manager, "proxy.set".into(), settings)
        .await
        .unwrap();
    proxy::bind(dir.path());
    assert_eq!(proxy::get()["profile"]["nodes"][group_name], "Second");

    let plain = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"Plain list","yaml":links}}),
    )
    .await
    .unwrap();
    assert_eq!(plain["profile"]["groups"][0], *group);

    let invalid = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"Invalid file","yaml": format!("proxies: true\npreview: |\n  {}", links.trim_end().replace('\n', "\n  "))}}),
    )
    .await;
    assert!(invalid.is_err());
    assert_eq!(proxy::get()["profile"]["nodes"][group_name], "Second");

    let probe = dispatch(
        &manager,
        "proxy.test".into(),
        json!({"source":"builtin","policy":"proxy","target":format!("http://{}/", origin.local_addr().unwrap())}),
    );
    let observe_node = async {
        let (socket, _) = second.accept().await.unwrap();
        drop(socket);
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(probe, observe_node)
    })
    .await
    .expect("the saved node must receive the connection");
    assert_eq!(result.unwrap()["ok"], false);

    let original_url = "https://first.example/subscription?token=private-fixture";
    let original = proxy::prepare(links.clone(), "first.example".into(), Some(original_url.into()))
        .await.unwrap();
    assert!(!original.to_string().contains("private-fixture"));
    dispatch(&manager, "proxy.set".into(), json!({
        "source":"builtin", "policy":"auto", "draftId":original["draftId"]
    })).await.unwrap();
    proxy::bind(dir.path());
    assert_eq!(proxy::get()["profile"]["updatedAt"], original["profile"]["updatedAt"]);
    assert_eq!(dispatch(&manager, "proxy.subscription.get".into(), json!({})).await.unwrap(), original_url);

    let new_url = "https://second.example/updated";
    let edited = proxy::prepare(links, "second.example".into(), Some(new_url.into())).await.unwrap();
    assert_eq!(dispatch(&manager, "proxy.subscription.get".into(), json!({"draftId":edited["draftId"]})).await.unwrap(), new_url);
    assert_eq!(proxy::get()["profile"]["name"], "first.example");
    dispatch(&manager, "proxy.set".into(), json!({
        "source":"builtin", "policy":"auto", "draftId":edited["draftId"]
    })).await.unwrap();
    assert_eq!(proxy::get()["profile"]["name"], "second.example");

    dispatch(&manager, "proxy.set".into(), json!({"source":"builtin", "policy":"auto", "removeProfile":true})).await.unwrap();
    proxy::bind(dir.path());
    let removed = proxy::get();
    assert!(removed["profile"].is_null());
    assert_eq!(removed["source"], "system");
    assert_eq!(removed["policy"], "auto");
    assert!(dispatch(&manager, "proxy.subscription.get".into(), json!({})).await.is_err());
    assert!(dispatch(&manager, "proxy.prepare".into(), json!({"input":{"kind":"refresh"}})).await.is_err());
}

#[tokio::test]
async fn imports_mihomo_yaml_with_encrypted_dns_and_expanded_protocols() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let yaml = r#"
mode: rule
allow-inbound-loopback: true
disallow-inbound-private: true
global-client-fingerprint: chrome
dns:
  enable: true
  prefer-h3: true
  respect-rules: true
  nameserver:
    - 'https://1.1.1.1/dns-query#Proxy&h3=true'
    - 'https://223.5.5.5/dns-query#DIRECT'
    - 'https://dns.google/dns-query#Proxy&h3=true'
    - 'tls://8.8.8.8:853'
    - 'quic://9.9.9.9:853'
    - 'quic://dns.adguard-dns.com#Proxy'
    - 'https://1.1.1.1/dns-query#MissingGroup'
    - 'https://1.1.1.1/dns-query#cloudflare-dns.com'
    - 'dhcp://system'
  nameserver-policy:
    'rule-set:cn': 'https://223.5.5.5/dns-query'
    'example.test': 'https://1.1.1.1/dns-query#DIRECT'
proxies:
  - { name: AnyTlsNode, type: anytls, server: 192.0.2.1, port: 443, password: fixture-password }
  - { name: TuicNode, type: tuic, server: 192.0.2.2, port: 443, uuid: "11111111-1111-1111-1111-111111111111", password: fixture-password }
  - { name: SsrNode, type: ssr, server: 192.0.2.3, port: 8388, cipher: aes-128-cfb, password: fixture-password, protocol: origin, obfs: plain }
  - { name: HysteriaNode, type: hysteria, server: 192.0.2.4, port: 443, auth-str: fixture-password, up: "10 mbps", down: "10 mbps", alpn: ["h3"] }
  - { name: SnellNode, type: snell, server: 192.0.2.5, port: 443, psk: fixture-psk, version: 4 }
  - { name: WireGuardNode, type: wireguard, server: 192.0.2.6, port: 51820, ip: 10.0.0.2, dns: [1.1.1.1], private-key: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=", public-key: "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB=" }
  - { name: SsObfsNode, type: ss, server: 192.0.2.7, port: 8388, cipher: aes-128-gcm, password: fixture-password, plugin: obfs, plugin-opts: { mode: http, host: example.test } }
  - { name: VlessRealityNode, type: vless, server: 192.0.2.8, port: 443, uuid: "11111111-1111-1111-1111-111111111111", tls: true, network: tcp, flow: xtls-rprx-vision, servername: example.test, reality-opts: { public-key: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", short-id: "1a2b" } }
  - { name: SshNode, type: ssh, server: 192.0.2.9, port: 22, username: fixture, password: fixture-password }
proxy-groups:
  - { name: Proxy, type: select, proxies: [AnyTlsNode, TuicNode, SsrNode, HysteriaNode, SnellNode, WireGuardNode, SsObfsNode, VlessRealityNode, SshNode] }
  - { name: FallbackChain, type: fallback, url: "https://www.gstatic.com/generate_204", chain-url: "https://www.gstatic.com/generate_204", proxies: [AnyTlsNode, SsObfsNode] }
rules:
  - 'MATCH,Proxy'
"#;
    let prepared = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"MihomoFull","yaml":yaml}}),
    )
    .await
    .unwrap();
    let groups = prepared["profile"]["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0]["name"], "Proxy");
    assert_eq!(groups[1]["name"], "FallbackChain");
    assert_eq!(
        groups[0]["nodes"],
        json!([
            "AnyTlsNode",
            "TuicNode",
            "SsrNode",
            "HysteriaNode",
            "SnellNode",
            "WireGuardNode",
            "SsObfsNode",
            "VlessRealityNode",
            "SshNode"
        ])
    );

    let large_yaml = format!("{yaml}\n# {}\n", "a".repeat(2_500_000));
    let large_prepared = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"LargeMihomo","yaml":large_yaml}}),
    )
    .await
    .unwrap();
    assert_eq!(large_prepared["profile"]["groups"][0]["name"], "Proxy");

    let oversize_yaml = format!("{yaml}\n# {}\n", "a".repeat(8 * 1024 * 1024));
    let oversize_err = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"OversizeMihomo","yaml":oversize_yaml}}),
    )
    .await
    .unwrap_err();
    assert!(
        oversize_err.message.contains("8 MiB"),
        "{}",
        oversize_err.message
    );
}

#[tokio::test]
async fn lenient_import_keeps_valid_nodes_and_skips_dead_placeholders_in_selector() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;

    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        let (mut socket, _) = origin.accept().await.unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut line = String::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                break;
            }
        }
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });

    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_port = proxy_listener.local_addr().unwrap().port();
    let (proxy_hit_tx, proxy_hit_rx) = tokio::sync::oneshot::channel();
    let proxy_task = tokio::spawn(async move {
        let (incoming, _) = proxy_listener.accept().await.unwrap();
        let mut buffered = BufReader::new(incoming);
        let mut line = String::new();
        buffered.read_line(&mut line).await.unwrap();
        let target: std::net::SocketAddr = line.split_whitespace().nth(1).unwrap().parse().unwrap();
        assert_eq!(target, origin_addr);
        loop {
            line.clear();
            if buffered.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                break;
            }
        }
        let mut incoming = buffered.into_inner();
        let mut upstream = TcpStream::connect(origin_addr).await.unwrap();
        incoming
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .unwrap();
        let _ = proxy_hit_tx.send(());
        let _ = tokio::io::copy_bidirectional(&mut incoming, &mut upstream).await;
    });

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let yaml = format!(
        "mode: rule\n\
         proxies:\n\
         - {{ name: Broken, type: unsupported-proto, server: 192.0.2.1, port: 443 }}\n\
         - {{ name: ExternalPlugin, type: ss, server: 192.0.2.2, port: 8388, cipher: aes-128-gcm, password: fixture-password, plugin: /nonexistent-external-bin }}\n\
         - {{ name: Valid, type: http, server: 127.0.0.1, port: {proxy_port} }}\n\
         proxy-groups:\n\
         - {{ name: Fixture, type: select, proxies: [Broken, ExternalPlugin, Valid] }}\n\
         rules:\n\
         - 'DOMAIN-SUFFIX,.example.com,Fixture'\n\
         - 'USER-AGENT,test,DIRECT'\n\
         - 'MATCH,Fixture'\n"
    );
    let prepared = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"LenientMihomo","yaml":yaml}}),
    )
    .await
    .unwrap();
    let probe = dispatch(
        &manager,
        "proxy.test".into(),
        json!({
            "source": "builtin",
            "policy": "proxy",
            "draftId": prepared["draftId"],
            "target": format!("http://{origin_addr}/")
        }),
    )
    .await
    .unwrap();
    assert_eq!(probe["ok"], true, "{probe}");
    proxy_hit_rx.await.expect("valid live node must be selected ahead of dead placeholders");

    origin_task.abort();
    proxy_task.abort();
}

#[tokio::test]
async fn supports_http_proxy_and_rule_providers_and_blocks_path_escape() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;

    let _serial = PROXY_TEST_SERIAL.lock().await;
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        axum::serve(origin, axum::Router::new().fallback(|| async { "ok" }))
            .await
            .unwrap();
    });

    let proxy_hits = Arc::new(AtomicUsize::new(0));
    let proxy_hits_srv = Arc::clone(&proxy_hits);
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_port = proxy_listener.local_addr().unwrap().port();
    let proxy_task = tokio::spawn(async move {
        while let Ok((incoming, _)) = proxy_listener.accept().await {
            let hits = Arc::clone(&proxy_hits_srv);
            tokio::spawn(async move {
                let mut buffered = BufReader::new(incoming);
                let mut line = String::new();
                buffered.read_line(&mut line).await.unwrap();
                let target: std::net::SocketAddr =
                    line.split_whitespace().nth(1).unwrap().parse().unwrap();
                assert_eq!(target, origin_addr);
                loop {
                    line.clear();
                    if buffered.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                let mut incoming = buffered.into_inner();
                let mut upstream = TcpStream::connect(origin_addr).await.unwrap();
                incoming
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await
                    .unwrap();
                hits.fetch_add(1, Ordering::Relaxed);
                let _ = tokio::io::copy_bidirectional(&mut incoming, &mut upstream).await;
            });
        }
    });

    let provider_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let provider_addr = provider_listener.local_addr().unwrap();
    let proxies_body = format!(
        "proxies:\n  - {{ name: ProviderNode, type: http, server: 127.0.0.1, port: {proxy_port} }}\n"
    );
    let rules_body = "payload:\n  - 'localhost'\n".to_owned();
    let provider_task = tokio::spawn(async move {
        let app = axum::Router::new()
            .route(
                "/proxies.yaml",
                axum::routing::get({
                    let body = proxies_body.clone();
                    move || {
                        let body = body.clone();
                        async move { body }
                    }
                }),
            )
            .route(
                "/rules.yaml",
                axum::routing::get({
                    let body = rules_body.clone();
                    move || {
                        let body = body.clone();
                        async move { body }
                    }
                }),
            );
        axum::serve(provider_listener, app).await.unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let yaml = format!(
        r#"mode: rule
hosts:
  localhost: 127.0.0.1
dns:
  enable: true
  nameserver:
    - 'system'
  nameserver-policy:
    'rule-set:direct-rules': 'https://223.5.5.5/dns-query'
proxy-providers:
  sub:
    type: http
    url: 'http://{provider_addr}/proxies.yaml'
    path: proxies/sub.yaml
rule-providers:
  direct-rules:
    type: http
    behavior: domain
    url: 'http://{provider_addr}/rules.yaml'
    path: rules/direct.yaml
proxy-groups:
  - {{ name: SubGroup, type: select, use: [sub] }}
rules:
  - 'RULE-SET,direct-rules,DIRECT'
  - 'MATCH,SubGroup'
"#
    );
    let prepared = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"ProviderSub","yaml":yaml}}),
    )
    .await
    .unwrap();
    assert_eq!(prepared["profile"]["groups"][0]["name"], "SubGroup");
    assert_eq!(
        prepared["profile"]["groups"][0]["nodes"],
        json!(["ProviderNode"])
    );

    let via_provider = dispatch(
        &manager,
        "proxy.test".into(),
        json!({
            "source": "builtin",
            "policy": "proxy",
            "draftId": prepared["draftId"],
            "target": format!("http://{origin_addr}/")
        }),
    )
    .await
    .unwrap();
    assert_eq!(via_provider["ok"], true, "{via_provider}");
    assert_eq!(proxy_hits.load(Ordering::Relaxed), 1);

    let via_rule_set = dispatch(
        &manager,
        "proxy.test".into(),
        json!({
            "source": "builtin",
            "policy": "proxy",
            "draftId": prepared["draftId"],
            "target": format!("http://localhost:{}/", origin_addr.port())
        }),
    )
    .await
    .unwrap();
    assert_eq!(via_rule_set["ok"], true, "{via_rule_set}");
    assert_eq!(proxy_hits.load(Ordering::Relaxed), 1);

    let escape = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"Escape","yaml":"strict: true\nproxy-providers:\n  Bad: { type: file, path: '../../outside.yaml' }\n"}}),
    )
    .await
    .unwrap_err();
    assert!(
        escape.message.contains("超出应用私有目录"),
        "{}",
        escape.message
    );

    origin_task.abort();
    proxy_task.abort();
    provider_task.abort();
}

#[tokio::test]
async fn lenient_share_link_list_skips_unsupported_schemes_and_deduplicates_names() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let links = "\
juicity://11111111-1111-1111-1111-111111111111:pw@192.0.2.1:443#Unsupported\n\
trojan://pw@192.0.2.2:443?sni=edge.test#DupNode\n\
trojan://pw@192.0.2.3:443?sni=edge.test#DupNode\n\
trojan://pw@192.0.2.4:443?sni=edge.test#DIRECT\n";
    let prepared = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"LenientLinks","yaml":STANDARD.encode(links)}}),
    )
    .await
    .unwrap();
    let group = &prepared["profile"]["groups"][0];
    assert_eq!(group["name"], "GLOBAL");
    assert_eq!(group["nodes"], json!(["DupNode", "DupNode #2", "DIRECT #2"]));
}

#[tokio::test]
async fn manages_multiple_builtin_profiles_switches_routing_and_isolates_caches() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpStream;

    async fn spawn_connect_proxy(
        origin_addr: std::net::SocketAddr,
    ) -> (u16, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            while let Ok((incoming, _)) = listener.accept().await {
                let hits = Arc::clone(&hits_srv);
                tokio::spawn(async move {
                    let mut buffered = BufReader::new(incoming);
                    let mut line = String::new();
                    if buffered.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    loop {
                        line.clear();
                        if buffered.read_line(&mut line).await.unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    let mut incoming = buffered.into_inner();
                    let Ok(mut upstream) = TcpStream::connect(origin_addr).await else {
                        return;
                    };
                    if incoming
                        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                        .await
                        .is_err()
                    {
                        return;
                    }
                    hits.fetch_add(1, Ordering::Relaxed);
                    let _ = tokio::io::copy_bidirectional(&mut incoming, &mut upstream).await;
                });
            }
        });
        (port, hits, task)
    }

    let _serial = PROXY_TEST_SERIAL.lock().await;
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_addr = origin.local_addr().unwrap();
    let origin_task = tokio::spawn(async move {
        axum::serve(origin, axum::Router::new().fallback(|| async { "ok" }))
            .await
            .unwrap();
    });
    let (port1, hits1, proxy1_task) = spawn_connect_proxy(origin_addr).await;
    let (port2, hits2, proxy2_task) = spawn_connect_proxy(origin_addr).await;

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());

    let yaml1 = format!(
        "mode: rule\nproxies:\n  - {{ name: NodeOne, type: http, server: 127.0.0.1, port: {port1} }}\nproxy-groups:\n  - {{ name: Proxy, type: select, proxies: [NodeOne] }}\nrules:\n  - 'MATCH,Proxy'\n"
    );
    let yaml2 = format!(
        "mode: rule\nproxies:\n  - {{ name: NodeTwo, type: http, server: 127.0.0.1, port: {port2} }}\nproxy-groups:\n  - {{ name: Proxy, type: select, proxies: [NodeTwo] }}\nrules:\n  - 'MATCH,Proxy'\n"
    );
    let sub1 = "https://one.example/sub?token=secret-one";
    let sub2 = "https://two.example/sub?token=secret-two";
    let p1 = proxy::prepare(yaml1, "ProfileOne".into(), Some(sub1.into()))
        .await
        .unwrap();
    let p2 = proxy::prepare(yaml2, "ProfileTwo".into(), Some(sub2.into()))
        .await
        .unwrap();
    let id1 = p1["draftId"].as_str().unwrap().to_owned();
    let id2 = p2["draftId"].as_str().unwrap().to_owned();

    let saved = dispatch(
        &manager,
        "proxy.set".into(),
        json!({
            "source": "builtin",
            "policy": "proxy",
            "activeProfileId": id1,
            "profiles": [
                { "id": id1, "draftId": id1, "name": "ProfileOne", "nodes": {} },
                { "id": id2, "draftId": id2, "name": "ProfileTwo", "nodes": {} }
            ]
        }),
    )
    .await
    .unwrap();
    assert_eq!(saved["activeProfileId"], id1);
    assert_eq!(saved["profile"]["id"], id1);
    assert_eq!(saved["profiles"].as_array().unwrap().len(), 2);
    assert!(!saved.to_string().contains("secret-one"));
    assert!(!saved.to_string().contains("secret-two"));

    // Restart and confirm persistence of both profiles and active selection.
    proxy::bind(dir.path());
    let reloaded = proxy::get();
    assert_eq!(reloaded["activeProfileId"], id1);
    assert_eq!(reloaded["profiles"].as_array().unwrap().len(), 2);

    let target = format!("http://{origin_addr}/");
    let test1 = dispatch(
        &manager,
        "proxy.test".into(),
        json!({ "source": "builtin", "policy": "proxy", "target": target }),
    )
    .await
    .unwrap();
    assert_eq!(test1["ok"], true, "{test1}");
    assert_eq!(hits1.load(Ordering::Relaxed), 1);
    assert_eq!(hits2.load(Ordering::Relaxed), 0);

    // Switch active profile via quick profileId switch.
    let switched = dispatch(
        &manager,
        "proxy.set".into(),
        json!({ "source": "builtin", "policy": "proxy", "profileId": id2 }),
    )
    .await
    .unwrap();
    assert_eq!(switched["activeProfileId"], id2);
    let test2 = dispatch(
        &manager,
        "proxy.test".into(),
        json!({ "source": "builtin", "policy": "proxy", "target": target }),
    )
    .await
    .unwrap();
    assert_eq!(test2["ok"], true, "{test2}");
    assert_eq!(hits1.load(Ordering::Relaxed), 1);
    assert_eq!(hits2.load(Ordering::Relaxed), 1);

    // Rename inactive Profile 1 without changing active Profile 2.
    let renamed = dispatch(
        &manager,
        "proxy.set".into(),
        json!({
            "source": "builtin",
            "policy": "proxy",
            "activeProfileId": id2,
            "profiles": [
                { "id": id1, "name": "RenamedOne", "nodes": {} },
                { "id": id2, "name": "ProfileTwo", "nodes": {} }
            ]
        }),
    )
    .await
    .unwrap();
    assert_eq!(renamed["activeProfileId"], id2);
    assert_eq!(renamed["profiles"][0]["name"], "RenamedOne");

    // Read subscription URL and probe nodes of inactive Profile 1.
    assert_eq!(
        dispatch(
            &manager,
            "proxy.subscription.get".into(),
            json!({ "profileId": id1 })
        )
        .await
        .unwrap(),
        sub1
    );
    let node_report = dispatch(
        &manager,
        "proxy.nodes.test".into(),
        json!({ "profileId": id1, "target": target }),
    )
    .await
    .unwrap();
    assert_eq!(node_report["available"], 1, "{node_report}");
    assert_eq!(proxy::get()["activeProfileId"], id2);

    // Create an orphaned UUID provider cache directory and confirm deletion prunes it.
    let orphan_dir = dir
        .path()
        .join("proxy-providers")
        .join(uuid::Uuid::new_v4().to_string());
    let p1_cache_dir = dir.path().join("proxy-providers").join(&id1);
    let p2_cache_dir = dir.path().join("proxy-providers").join(&id2);
    std::fs::create_dir_all(&orphan_dir).unwrap();
    std::fs::create_dir_all(&p1_cache_dir).unwrap();
    std::fs::create_dir_all(&p2_cache_dir).unwrap();

    let after_first_delete = dispatch(
        &manager,
        "proxy.set".into(),
        json!({ "source": "builtin", "policy": "proxy", "removeProfile": true, "profileId": id1 }),
    )
    .await
    .unwrap();
    assert_eq!(after_first_delete["source"], "builtin");
    assert_eq!(after_first_delete["activeProfileId"], id2);
    assert_eq!(after_first_delete["profiles"].as_array().unwrap().len(), 1);
    assert!(!orphan_dir.exists());
    assert!(!p1_cache_dir.exists());
    assert!(p2_cache_dir.exists());

    // Deleting the last profile falls back to system and clears provider cache dir.
    let after_last_delete = dispatch(
        &manager,
        "proxy.set".into(),
        json!({ "source": "builtin", "policy": "proxy", "removeProfile": true }),
    )
    .await
    .unwrap();
    assert_eq!(after_last_delete["source"], "system");
    assert!(after_last_delete["profile"].is_null());
    assert_eq!(after_last_delete["profiles"], json!([]));
    assert!(!p2_cache_dir.exists());

    origin_task.abort();
    proxy1_task.abort();
    proxy2_task.abort();
}
