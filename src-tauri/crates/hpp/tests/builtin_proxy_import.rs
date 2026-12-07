#![cfg(all(
    feature = "builtin-proxy",
    any(target_os = "windows", target_os = "macos", target_os = "android")
))]

use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::{future::BoxFuture, FutureExt};
use hghub_hpp::{ipc, proxy, PluginManager, Result};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::net::TcpListener;

fn dispatch(manager: &Arc<PluginManager>, action: String, params: Value) -> BoxFuture<'_, Result<Value>> {
    ipc::dispatch(manager, action, params).boxed()
}

#[tokio::test]
async fn imports_a_base64_trojan_list_and_uses_the_saved_node() {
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
