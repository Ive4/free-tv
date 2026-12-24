#![cfg(feature = "builtin-proxy")]

use hghub_hpp::{ipc::dispatch, proxy, PluginManager};
use serde_json::json;
use std::sync::Arc;
use tokio::net::TcpListener;

static PROXY_TEST_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn closed_geox_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn uses_cached_geosite_to_select_the_route() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let port = closed_geox_port();
    let yaml = format!(
        "mode: rule\ngeox-url:\n  geosite: http://127.0.0.1:{port}/geosite.dat\nrules: ['GEOSITE,FIXTURE,DIRECT', 'MATCH,REJECT']"
    );

    let missing = proxy::prepare(yaml.clone(), "GeoSite fixture".into(), None)
        .await
        .unwrap_err();
    assert!(missing.contains("地理规则库"));

    let geodata = dir.path().join("proxy-geodata");
    std::fs::create_dir(&geodata).unwrap();
    // V2Ray GeoSiteList with one full-domain entry, localhost, in FIXTURE.
    std::fs::write(
        geodata.join("geosite.dat"),
        b"\x0a\x18\x0a\x07FIXTURE\x12\x0d\x08\x03\x12\x09localhost",
    )
    .unwrap();
    let draft = proxy::prepare(yaml, "GeoSite fixture".into(), None)
        .await
        .unwrap();
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"builtin", "policy":"proxy", "draftId":draft["draftId"]}),
    )
    .await
    .unwrap();
    proxy::bind(dir.path());

    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = origin.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        axum::serve(origin, axum::Router::new().fallback(|| async { "ok" }))
            .await
            .unwrap();
    });
    for (host, expected) in [("localhost", true), ("127.0.0.1", false)] {
        let result = dispatch(
            &manager,
            "proxy.test".into(),
            json!({"source":"builtin", "policy":"proxy", "target":format!("http://{host}:{port}/")}),
        )
        .await
        .unwrap();
        assert_eq!(result["ok"], expected, "{host}: {result}");
    }
    server.abort();
}

#[tokio::test]
async fn reports_missing_geoip_and_asn_databases_accurately() {
    let _serial = PROXY_TEST_SERIAL.lock().await;
    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let port = closed_geox_port();
    let mmdb_yaml = format!(
        "mode: rule\ngeox-url:\n  mmdb: http://127.0.0.1:{port}/geoip.metadb\nrules: ['GEOIP,CN,DIRECT', 'MATCH,REJECT']"
    );
    let asn_yaml = format!(
        "mode: rule\ngeox-url:\n  asn: http://127.0.0.1:{port}/GeoLite2-ASN.mmdb\nrules: ['IP-ASN,13335,DIRECT', 'MATCH,REJECT']"
    );

    for (label, yaml) in [
        ("GeoIP fixture", mmdb_yaml.as_str()),
        ("ASN fixture", asn_yaml.as_str()),
    ] {
        let missing = proxy::prepare(yaml.into(), label.into(), None)
            .await
            .unwrap_err();
        assert!(missing.contains("地理规则库"), "{label}: {missing}");
        assert!(
            !missing.contains("不支持的节点或规则"),
            "{label}: {missing}"
        );
    }
}
