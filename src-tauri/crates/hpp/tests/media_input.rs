use hghub_hpp::{ipc, PluginManager};
use serde_json::json;
use std::{io::Write, sync::Arc};

#[tokio::test]
async fn chosen_local_file_has_real_ranges() {
    let workspace = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(workspace.path().into(), Some(false)).unwrap());
    let mut file = tempfile::tempfile().unwrap();
    let data = b"\0\0\0\x18ftypmp42file-data";
    file.write_all(data).unwrap();
    let prepared = manager
        .open_picked_media(file, "original.mp4".into(), "pick")
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let response = client
        .get(&prepared.url)
        .header("range", "bytes=4-7")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        response.headers()["content-range"],
        format!("bytes 4-7/{}", data.len())
    );
    assert_eq!(response.bytes().await.unwrap().as_ref(), b"ftyp");
    let head = client.head(&prepared.url).send().await.unwrap();
    assert_eq!(head.headers()["content-length"], data.len().to_string());
    ipc::dispatch(
        &manager,
        "media.release".into(),
        json!({"sessionId":prepared.session_id}),
    )
    .await
    .unwrap();
    assert_eq!(
        client.get(&prepared.url).send().await.unwrap().status(),
        reqwest::StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn bad_media_address_preserves_input() {
    let root = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(root.path().into(), Some(false)).unwrap());
    for (index, address) in [
        "file:///confidential",
        "https://user:secret@example.com/movie.mp4",
        "http://bad\naddress",
    ]
    .into_iter()
    .enumerate()
    {
        let response = ipc::dispatch(
            &manager,
            "media.open_input".into(),
            json!({"url":address, "requestId":format!("open-{index}")}),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(response.code, "INVALID_ARGUMENT", "{address} {response:?}");
        assert!(!manager.sessions.has_playback());
    }
}
