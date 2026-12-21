use aes::{
    cipher::{generic_array::GenericArray, BlockEncrypt, KeyInit},
    Aes128,
};
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::get,
    Router,
};
use base64::Engine;
use hghub_hpp::{ipc::dispatch, PluginManager};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

const SAMPLE_PNG: &[u8] = &[
    0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R',
];
const SAMPLE_JPEG: &[u8] = &[
    0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
    0xFF, 0xD9,
];

fn aes_cbc_encrypt(key: &[u8; 16], iv: &[u8; 16], plain: &[u8], pkcs7: bool) -> Vec<u8> {
    let mut data = plain.to_vec();
    if pkcs7 {
        let pad = 16 - (data.len() % 16);
        data.extend(std::iter::repeat_n(pad as u8, pad));
    } else {
        while data.len() % 16 != 0 {
            data.push(0);
        }
    }
    let cipher = Aes128::new_from_slice(key).unwrap();
    let mut prev = *iv;
    let mut out = Vec::with_capacity(data.len());
    for chunk in data.chunks_exact(16) {
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = chunk[i] ^ prev[i];
        }
        let mut arr = GenericArray::clone_from_slice(&block);
        cipher.encrypt_block(&mut arr);
        prev.copy_from_slice(&arr);
        out.extend_from_slice(&arr);
    }
    out
}

#[derive(Default)]
struct ServerState {
    hits: HashMap<String, usize>,
    last_headers: HashMap<String, Vec<(String, String)>>,
    key: [u8; 16],
    iv: [u8; 16],
}

async fn start_server() -> (String, Arc<Mutex<ServerState>>, tokio::task::JoinHandle<()>) {
    let state = Arc::new(Mutex::new(ServerState {
        key: *b"0123456789abcdef",
        iv: *b"fedcba9876543210",
        ..Default::default()
    }));
    let router = Router::new()
        .route(
            "/:name",
            get(
                |State(state): State<Arc<Mutex<ServerState>>>,
                 Path(name): Path<String>,
                 headers: HeaderMap| async move {
                    let mut st = state.lock().unwrap();
                    *st.hits.entry(name.clone()).or_default() += 1;
                    let hdrs: Vec<(String, String)> = headers
                        .iter()
                        .filter_map(|(k, v)| Some((k.as_str().to_owned(), v.to_str().ok()?.to_owned())))
                        .collect();
                    st.last_headers.insert(name.clone(), hdrs.clone());
                    let key = st.key;
                    let iv = st.iv;
                    drop(st);

                    match name.as_str() {
                        "enc.jpeg" => {
                            let body = aes_cbc_encrypt(&key, &iv, SAMPLE_JPEG, true);
                            (
                                StatusCode::OK,
                                [
                                    (header::CONTENT_TYPE, "binary/octet-stream"),
                                    (header::CACHE_CONTROL, "public, max-age=60"),
                                ],
                                body,
                            )
                                .into_response()
                        }
                        "plain-octet.png" => (
                            StatusCode::OK,
                            [
                                (header::CONTENT_TYPE, "application/octet-stream"),
                                (header::CACHE_CONTROL, "public, max-age=60"),
                            ],
                            SAMPLE_PNG.to_vec(),
                        )
                            .into_response(),
                        "plain.png" => (
                            StatusCode::OK,
                            [
                                (header::CONTENT_TYPE, "image/png"),
                                (header::CACHE_CONTROL, "public, max-age=60"),
                            ],
                            SAMPLE_PNG.to_vec(),
                        )
                            .into_response(),
                        "html-block.jpg" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                            b"<!doctype html><html><body>blocked</body></html>".to_vec(),
                        )
                            .into_response(),
                        "bad-binary.jpg" => (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "binary/octet-stream")],
                            vec![0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x00],
                        )
                            .into_response(),
                        "missing.jpg" => StatusCode::NOT_FOUND.into_response(),
                        "forbidden.jpg" => StatusCode::FORBIDDEN.into_response(),
                        "need-referer.png" => {
                            let has_ref = hdrs
                                .iter()
                                .any(|(k, v)| k == "referer" && v == "https://site.example/");
                            if has_ref {
                                (
                                    StatusCode::OK,
                                    [(header::CONTENT_TYPE, "image/png")],
                                    SAMPLE_PNG.to_vec(),
                                )
                                    .into_response()
                            } else {
                                StatusCode::FORBIDDEN.into_response()
                            }
                        }
                        "no-referer.png" => {
                            let has_ref = hdrs.iter().any(|(k, _)| k == "referer");
                            if has_ref {
                                StatusCode::FORBIDDEN.into_response()
                            } else {
                                (
                                    StatusCode::OK,
                                    [(header::CONTENT_TYPE, "image/png")],
                                    SAMPLE_PNG.to_vec(),
                                )
                                    .into_response()
                            }
                        }
                        _ => StatusCode::NOT_FOUND.into_response(),
                    }
                },
            ),
        )
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, state, handle)
}

fn base_plugin(id: &str, site_url: &str) -> String {
    format!(
        r#"
export const meta = {{
  id: "{id}",
  name: "测试修复源",
  version: "1.0.2",
  protocol: 1,
  allowInsecureHttp: true,
  defaultHeaders: {{ Referer: "{site_url}/" }},
  settings: [{{ key: "apiKey", type: "password", label: "密钥" }}]
}};
export default hg => ({{
  media: {{
    getDetail({{ id }}) {{ return {{ id, title: "剧集", playlists: [{{ id: "main", episodes: [{{ id: "1", index: 1 }}] }}] }}; }},
    resolvePlayback() {{ return {{ streams: [{{ url: "{site_url}/video.mp4", format: "progressive" }}] }}; }}
  }}
}});
"#
    )
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[tokio::test]
async fn aes_cbc_image_decrypts_sniffs_mime_caches_and_passes_through_plain() {
    let (base, state, server) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    manager
        .import_code(base_plugin("fixture.aes", &base), None, false)
        .await
        .unwrap();

    let key1_b64 = b64(b"0123456789abcdef");
    let iv_b64 = b64(b"fedcba9876543210");
    let key2_b64 = b64(b"abcdef0123456789");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Encrypted JPEG served as binary/octet-stream -> decrypted, sniffed as image/jpeg, cached.
    let asset = json!({
        "url": format!("{base}/enc.jpeg"),
        "transform": { "type": "aes-cbc", "key": key1_b64, "iv": iv_b64, "padding": "pkcs7" }
    });
    for _ in 0..2 {
        let prep = dispatch(
            &manager,
            "assets.prepare".into(),
            json!({ "id": "fixture.aes", "assets": [asset], "cacheArtwork": true }),
        )
        .await
        .unwrap();
        let resp = client
            .get(prep["urls"][0].as_str().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers().get("content-type").unwrap(), "image/jpeg");
        assert_eq!(resp.bytes().await.unwrap().as_ref(), SAMPLE_JPEG);
        manager
            .sessions
            .release(prep["sessionId"].as_str().unwrap());
    }
    assert_eq!(state.lock().unwrap().hits["enc.jpeg"], 1);

    // 2. Changing AES key produces a cache miss (key is part of cache identity).
    let wrong_asset = json!({
        "url": format!("{base}/enc.jpeg"),
        "transform": { "type": "aes-cbc", "key": key2_b64, "iv": iv_b64, "padding": "none" }
    });
    let prep = dispatch(
        &manager,
        "assets.prepare".into(),
        json!({ "id": "fixture.aes", "assets": [wrong_asset], "cacheArtwork": true }),
    )
    .await
    .unwrap();
    let bad_resp = client
        .get(prep["urls"][0].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert!(!bad_resp.status().is_success());
    assert_eq!(state.lock().unwrap().hits["enc.jpeg"], 2);

    let list = manager.list().await;
    let diag = list[0].image_diagnostics.as_ref().unwrap();
    assert_eq!(
        diag.dominant_kind,
        Some(hghub_hpp::repair::ImageIssueKind::DecryptFailed)
    );
    manager
        .sessions
        .release(prep["sessionId"].as_str().unwrap());

    // 3. Plain PNG with octet-stream header passes straight through aes-cbc transform and gets image/png MIME + cache.
    let plain_asset = json!({
        "url": format!("{base}/plain-octet.png"),
        "transform": { "type": "aes-cbc", "key": key1_b64, "iv": iv_b64, "padding": "pkcs7" }
    });
    for _ in 0..2 {
        let prep = dispatch(
            &manager,
            "assets.prepare".into(),
            json!({ "id": "fixture.aes", "assets": [plain_asset], "cacheArtwork": true }),
        )
        .await
        .unwrap();
        let resp = client
            .get(prep["urls"][0].as_str().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers().get("content-type").unwrap(), "image/png");
        assert_eq!(resp.bytes().await.unwrap().as_ref(), SAMPLE_PNG);
        manager
            .sessions
            .release(prep["sessionId"].as_str().unwrap());
    }
    assert_eq!(state.lock().unwrap().hits["plain-octet.png"], 1);
    server.abort();
}

#[tokio::test]
async fn image_fallbacks_recover_from_ciphertext_html_and_404() {
    let (base, state, server) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    manager
        .import_code(base_plugin("fixture.fb", &base), None, false)
        .await
        .unwrap();

    let key_b64 = b64(b"0123456789abcdef");
    let iv_b64 = b64(b"fedcba9876543210");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let assets = vec![
        // Primary is undecrypted ciphertext without transform -> falls back to decrypted candidate.
        json!({
            "url": format!("{base}/bad-binary.jpg"),
            "fallbacks": [
                {
                    "url": format!("{base}/enc.jpeg"),
                    "transform": { "type": "aes-cbc", "key": key_b64, "iv": iv_b64, "padding": "pkcs7" }
                }
            ]
        }),
        // Primary is HTML anti-bot block -> falls back to plain mirror.
        json!({
            "url": format!("{base}/html-block.jpg"),
            "fallbacks": [format!("{base}/plain.png")]
        }),
        // Primary is 404 -> falls back to octet-stream plain PNG (sniffed as image/png).
        json!({
            "url": format!("{base}/missing.jpg"),
            "fallbacks": [format!("{base}/plain-octet.png")]
        }),
    ];

    let prep = dispatch(
        &manager,
        "assets.prepare".into(),
        json!({ "id": "fixture.fb", "assets": assets, "cacheArtwork": true }),
    )
    .await
    .unwrap();
    let urls = prep["urls"].as_array().unwrap();

    let r0 = client.get(urls[0].as_str().unwrap()).send().await.unwrap();
    assert_eq!(r0.status(), 200);
    assert_eq!(r0.headers().get("content-type").unwrap(), "image/jpeg");
    assert_eq!(r0.bytes().await.unwrap().as_ref(), SAMPLE_JPEG);

    let r1 = client.get(urls[1].as_str().unwrap()).send().await.unwrap();
    assert_eq!(r1.status(), 200);
    assert_eq!(r1.headers().get("content-type").unwrap(), "image/png");
    assert_eq!(r1.bytes().await.unwrap().as_ref(), SAMPLE_PNG);

    let r2 = client.get(urls[2].as_str().unwrap()).send().await.unwrap();
    assert_eq!(r2.status(), 200);
    assert_eq!(r2.headers().get("content-type").unwrap(), "image/png");
    assert_eq!(r2.bytes().await.unwrap().as_ref(), SAMPLE_PNG);

    assert_eq!(state.lock().unwrap().hits["bad-binary.jpg"], 1);
    assert_eq!(state.lock().unwrap().hits["html-block.jpg"], 1);
    assert_eq!(state.lock().unwrap().hits["missing.jpg"], 1);
    let info = manager.list().await.remove(0);
    let diag = info.image_diagnostics.unwrap();
    assert_eq!(diag.ok_count, 3);
    assert_eq!(diag.fail_count, 0);
    assert!(!diag.recent_failure);
    server.abort();
}

#[tokio::test]
async fn passive_diagnostics_rules_and_prompt_privacy() {
    let (base, state, server) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    manager
        .import_code(base_plugin("fixture.diag", &base), None, false)
        .await
        .unwrap();
    // Configure a secret setting and synthetic cookies/storage files that MUST stay out of AI prompts.
    dispatch(
        &manager,
        "settings.set".into(),
        json!({ "id": "fixture.diag", "key": "apiKey", "value": "SUPER-SECRET-PASSWORD-999" }),
    )
    .await
    .unwrap();
    std::fs::write(
        dir.path().join("fixture.diag/cookies.json"),
        r#"[{"name":"sid","value":"COOKIE-SECRET-XYZ"}]"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("fixture.diag/storage.json"),
        r#"{"token":"STORAGE-SECRET-ABC"}"#,
    )
    .unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let prep = dispatch(
        &manager,
        "assets.prepare".into(),
        json!({
            "id": "fixture.diag",
            "assets": [
                format!("{base}/bad-binary.jpg?token=SECRET-QUERY-123"),
                format!("{base}/html-block.jpg"),
                format!("{base}/forbidden.jpg"),
            ],
            "cacheArtwork": true
        }),
    )
    .await
    .unwrap();
    for url in prep["urls"].as_array().unwrap() {
        let _ = client.get(url.as_str().unwrap()).send().await.unwrap();
    }
    manager
        .sessions
        .release(prep["sessionId"].as_str().unwrap());

    let info = manager.list().await.remove(0);
    let diag = info.image_diagnostics.unwrap();
    assert!(diag.recent_failure);
    assert_eq!(diag.fail_count, 3);
    let bin_sample = diag
        .samples
        .iter()
        .find(|s| s.kind == hghub_hpp::repair::ImageIssueKind::EncryptedOrNonImage)
        .unwrap();
    assert_eq!(bin_sample.status, Some(200));
    assert_eq!(bin_sample.content_type.as_deref(), Some("binary/octet-stream"));
    assert_eq!(
        bin_sample.head_hex.as_deref(),
        Some("112233445566778899aabbccddeeff00")
    );
    assert!(!bin_sample.url.contains("SECRET-QUERY-123"));
    assert!(bin_sample.url.ends_with("?..."));

    let prompt_res = dispatch(
        &manager,
        "plugin.aiPrompt".into(),
        json!({ "id": "fixture.diag", "problem": "封面白图", "includeSource": true }),
    )
    .await
    .unwrap();
    let prompt = prompt_res["prompt"].as_str().unwrap();
    assert!(prompt.contains("fixture.diag"));
    assert!(prompt.contains("封面白图"));
    assert!(prompt.contains("112233445566778899aabbccddeeff00"));
    assert!(prompt.contains("export const meta"));
    assert!(!prompt.contains("SUPER-SECRET-PASSWORD-999"));
    assert!(!prompt.contains("COOKIE-SECRET-XYZ"));
    assert!(!prompt.contains("STORAGE-SECRET-ABC"));
    assert!(!prompt.contains("SECRET-QUERY-123"));

    // Validation rejects credentials in rule headers and SSRF private IPs in strict mode.
    assert!(dispatch(
        &manager,
        "repair.rules.set".into(),
        json!({
            "id": "fixture.diag",
            "rules": [{ "hostPattern": "*", "headers": { "Cookie": "bad=1" } }]
        }),
    )
    .await
    .is_err());

    let strict_dir = tempfile::tempdir().unwrap();
    let strict_mgr = Arc::new(PluginManager::with_mode(strict_dir.path().into(), Some(true)).unwrap());
    strict_mgr
        .import_code(
            base_plugin("fixture.strict", "https://site.example").replace("allowInsecureHttp: true,", ""),
            None,
            false,
        )
        .await
        .unwrap();
    assert!(dispatch(
        &strict_mgr,
        "repair.rules.set".into(),
        json!({
            "id": "fixture.strict",
            "rules": [{ "hostPattern": "*", "rewriteHost": "https://127.0.0.1" }]
        }),
    )
    .await
    .is_err());

    // Applying stripReferer rule resets diagnostics and strips meta.defaultHeaders.Referer.
    let updated = dispatch(
        &manager,
        "repair.rules.set".into(),
        json!({
            "id": "fixture.diag",
            "rules": [{
                "hostPattern": "127.0.0.1",
                "stripReferer": true
            }]
        }),
    )
    .await
    .unwrap();
    assert!(updated["imageDiagnostics"].is_null());

    let ref_prep = dispatch(
        &manager,
        "assets.prepare".into(),
        json!({
            "id": "fixture.diag",
            "assets": [format!("{base}/no-referer.png")],
            "cacheArtwork": false
        }),
    )
    .await
    .unwrap();
    let resp = client
        .get(ref_prep["urls"][0].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.bytes().await.unwrap().as_ref(), SAMPLE_PNG);
    assert!(state.lock().unwrap().last_headers["no-referer.png"]
        .iter()
        .all(|(k, _)| k != "referer"));

    // Host rewrite rule redirects to plain mirror (and falls back to original when mirror fails).
    let (plain_base, plain_state, plain_server) = start_server().await;
    dispatch(
        &manager,
        "repair.rules.set".into(),
        json!({
            "id": "fixture.diag",
            "rules": [{
                "hostPattern": "127.0.0.1",
                "rewriteHost": plain_base,
                "fallbackOriginal": true
            }]
        }),
    )
    .await
    .unwrap();
    let rw_prep = dispatch(
        &manager,
        "assets.prepare".into(),
        json!({
            "id": "fixture.diag",
            "assets": [format!("{base}/plain.png")],
            "cacheArtwork": true
        }),
    )
    .await
    .unwrap();
    let rw_resp = client
        .get(rw_prep["urls"][0].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(rw_resp.status(), 200);
    assert_eq!(rw_resp.bytes().await.unwrap().as_ref(), SAMPLE_PNG);
    assert_eq!(plain_state.lock().unwrap().hits["plain.png"], 1);
    plain_server.abort();

    // If rewritten host is unreachable and fallbackOriginal is true, original host serves it.
    let dead_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_base = format!("http://{}", dead_listener.local_addr().unwrap());
    drop(dead_listener);
    dispatch(
        &manager,
        "repair.rules.set".into(),
        json!({
            "id": "fixture.diag",
            "rules": [{
                "hostPattern": "127.0.0.1",
                "rewriteHost": dead_base,
                "fallbackOriginal": true
            }]
        }),
    )
    .await
    .unwrap();
    let fb_prep = dispatch(
        &manager,
        "assets.prepare".into(),
        json!({
            "id": "fixture.diag",
            "assets": [format!("{base}/plain.png")],
            "cacheArtwork": false
        }),
    )
    .await
    .unwrap();
    let fb_resp = client
        .get(fb_prep["urls"][0].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(fb_resp.status(), 200);
    assert_eq!(fb_resp.bytes().await.unwrap().as_ref(), SAMPLE_PNG);
    assert_eq!(state.lock().unwrap().hits["plain.png"], 1);
    server.abort();
}

#[tokio::test]
async fn repair_preview_and_apply_supports_rules_patch_full_source_and_rollback() {
    let (base, state, server) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    manager
        .import_code(base_plugin("fixture.repair", &base), None, false)
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let key_b64 = b64(b"0123456789abcdef");
    let iv_b64 = b64(b"fedcba9876543210");

    // 1. freetv-repair block embedded inside markdown prose (AES rule + proxyMode).
    let ai_rules_reply = format!(
        "分析完成，可用下方通用规则修复：\n\n```freetv-repair\n{{\n  \"kind\": \"repair-rules\",\n  \"pluginId\": \"fixture.repair\",\n  \"proxyMode\": \"direct\",\n  \"imageRules\": [\n    {{\n      \"hostPattern\": \"127.0.0.1\",\n      \"aesCbc\": {{ \"key\": \"{key_b64}\", \"iv\": \"{iv_b64}\", \"padding\": \"pkcs7\" }},\n      \"fallbackOriginal\": true\n    }}\n  ]\n}}\n```\n"
    );
    let preview = dispatch(
        &manager,
        "repair.preview".into(),
        json!({ "id": "fixture.repair", "input": ai_rules_reply }),
    )
    .await
    .unwrap();
    assert_eq!(preview["mode"], "repair-rules");

    let applied = dispatch(
        &manager,
        "repair.apply".into(),
        json!({ "id": "fixture.repair", "input": ai_rules_reply }),
    )
    .await
    .unwrap();
    assert_eq!(applied["mode"], "repair-rules");
    assert_eq!(applied["plugin"]["proxyMode"], "direct");
    assert_eq!(applied["plugin"]["imageRules"].as_array().unwrap().len(), 1);

    // Atomic validation: an invalid image rule header rejects the entire freetv-repair without changing proxyMode.
    let invalid_atomic = json!({
        "kind": "repair-rules",
        "pluginId": "fixture.repair",
        "proxyMode": "proxy",
        "imageRules": [{ "hostPattern": "*", "headers": { "Cookie": "sid=forbidden" } }]
    })
    .to_string();
    assert!(dispatch(
        &manager,
        "repair.apply".into(),
        json!({ "id": "fixture.repair", "input": invalid_atomic }),
    )
    .await
    .is_err());
    let after_err = json!(manager.list().await);
    assert_eq!(after_err[0]["proxyMode"], "direct");

    let prep = dispatch(
        &manager,
        "assets.prepare".into(),
        json!({
            "id": "fixture.repair",
            "assets": [format!("{base}/enc.jpeg")],
            "cacheArtwork": true
        }),
    )
    .await
    .unwrap();
    let resp = client
        .get(prep["urls"][0].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers().get("content-type").unwrap(), "image/jpeg");
    assert_eq!(resp.bytes().await.unwrap().as_ref(), SAMPLE_JPEG);
    assert_eq!(state.lock().unwrap().hits["enc.jpeg"], 1);
    manager
        .sessions
        .release(prep["sessionId"].as_str().unwrap());

    // 2. freetv-patch JSON patches plugin.js and saves plugin.previous.json for rollback.
    let patch_reply = r#"
建议修补版本与标题：
```freetv-patch
{
  "kind": "code-patch",
  "pluginId": "fixture.repair",
  "replacements": [
    { "find": "version: \"1.0.2\"", "replace": "version: \"1.0.3\"" },
    { "find": "title: \"剧集\"", "replace": "title: \"已修复剧集\"" }
  ]
}
```
"#;
    let patch_preview = dispatch(
        &manager,
        "repair.preview".into(),
        json!({ "id": "fixture.repair", "input": patch_reply }),
    )
    .await
    .unwrap();
    assert_eq!(patch_preview["mode"], "code-patch");
    assert_eq!(patch_preview["newVersion"], "1.0.3");

    let patch_apply = dispatch(
        &manager,
        "repair.apply".into(),
        json!({ "id": "fixture.repair", "input": patch_reply }),
    )
    .await
    .unwrap();
    assert_eq!(patch_apply["plugin"]["meta"]["version"], "1.0.3");
    assert_eq!(patch_apply["plugin"]["canRestore"], true);

    let detail = manager
        .call(
            "fixture.repair",
            "media.getDetail",
            json!({ "id": "one" }),
            "detail-1".into(),
        )
        .await
        .unwrap();
    assert_eq!(detail["title"], "已修复剧集");

    // 3. Full JS fenced block rejects mismatched meta.id and checks downgrade unless allowed.
    let mismatched = base_plugin("other.id", &base);
    assert!(dispatch(
        &manager,
        "repair.preview".into(),
        json!({ "id": "fixture.repair", "input": mismatched }),
    )
    .await
    .is_err());

    let downgrade_js = format!(
        "```js\n{}\n```",
        base_plugin("fixture.repair", &base)
            .replace("1.0.2", "1.0.1")
            .replace("剧集", "回退版")
    );
    let dg_preview = dispatch(
        &manager,
        "repair.preview".into(),
        json!({ "id": "fixture.repair", "input": downgrade_js }),
    )
    .await
    .unwrap();
    assert_eq!(dg_preview["needsDowngradeConfirm"], true);
    assert!(dispatch(
        &manager,
        "repair.apply".into(),
        json!({ "id": "fixture.repair", "input": downgrade_js, "allowDowngrade": false }),
    )
    .await
    .is_err());

    let full_apply = dispatch(
        &manager,
        "repair.apply".into(),
        json!({ "id": "fixture.repair", "input": downgrade_js, "allowDowngrade": true }),
    )
    .await
    .unwrap();
    assert_eq!(full_apply["mode"], "full-source");
    assert_eq!(full_apply["plugin"]["meta"]["version"], "1.0.1");

    // Rollback restores previous version (1.0.3).
    let restored = dispatch(&manager, "restore".into(), json!({ "id": "fixture.repair" }))
        .await
        .unwrap();
    assert_eq!(restored["meta"]["version"], "1.0.3");

    server.abort();
}

#[tokio::test]
async fn ai_prompt_includes_endpoint_and_site_override_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let code = r#"
export const meta = { id: "fixture.endpoints", name: "线路测试", version: "1.0.0", protocol: 1, kind: "source" };
export default hg => ({
  endpoints: {
    list: () => [
      { id: "main", label: "主站", url: "https://main.example" },
      { id: "alt", label: "备用", url: "https://landing.example" }
    ]
  },
  search: { search: async () => ({ items: [], next: null }) },
  media: {
    getDetail: async () => ({ id: "1", title: "x", playlists: [] }),
    resolvePlayback: async () => ({ streams: [] })
  }
});
"#;
    manager.import_code(code.into(), None, false).await.unwrap();
    manager.endpoint_set("fixture.endpoints", "alt").await.unwrap();
    manager
        .site_set("fixture.endpoints", "https://mirror.example", None)
        .await
        .unwrap();

    let prompt_res = dispatch(
        &manager,
        "plugin.aiPrompt".into(),
        json!({ "id": "fixture.endpoints", "includeSource": false }),
    )
    .await
    .unwrap();
    let prompt = prompt_res["prompt"].as_str().unwrap();
    assert!(prompt.contains("已选线路（endpoint）：id=`alt`, label=`备用`, url=https://landing.example"));
    assert!(prompt.contains("站点覆写（siteOverride）：https://landing.example -> https://mirror.example"));
    assert!(prompt.contains("仅调整 `endpoints.list()` 的数组顺序不会切换掉已选 `endpoint.id`"));
}

#[tokio::test]
async fn image_diagnostics_json_preserves_empty_arrays_after_successful_loads() {
    let (base, _state, server) = start_server().await;
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    manager
        .import_code(base_plugin("fixture.diag_ok", &base), None, false)
        .await
        .unwrap();

    let prep = dispatch(
        &manager,
        "assets.prepare".into(),
        json!({ "id": "fixture.diag_ok", "assets": [{ "url": format!("{base}/plain.png") }] }),
    )
    .await
    .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = client
        .get(prep["urls"][0].as_str().unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    manager
        .sessions
        .release(prep["sessionId"].as_str().unwrap());

    let list = dispatch(&manager, "list".into(), json!({})).await.unwrap();
    let diag = &list[0]["imageDiagnostics"];
    assert_eq!(diag["okCount"], 1);
    assert_eq!(diag["failCount"], 0);
    assert_eq!(diag["affectedHosts"], json!([]));
    assert_eq!(diag["samples"], json!([]));

    server.abort();
}
