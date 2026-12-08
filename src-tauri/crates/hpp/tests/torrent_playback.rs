use hghub_hpp::media::torrent::{TorrentInput, TorrentRoute, TorrentTransfers};
use serde_json::{json, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, sync::Arc};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::time::{sleep, timeout, Duration};
use tokio_util::sync::CancellationToken;
use wt_core::{Client, ClientConfig, ClientStorage, MemoryClientStorage, TorrentSpec};
use wt_meta::{self, FileInfo, Info, MetaInfo};

async fn download_op(host: &Arc<hghub_hpp::PluginManager>, action: &str, params: Value) -> Value {
    hghub_hpp::ipc::dispatch(host, action.into(), params)
        .await
        .unwrap()
}

async fn download_state(
    host: &Arc<hghub_hpp::PluginManager>,
    id: &Value,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    timeout(Duration::from_secs(12), async {
        loop {
            let jobs = download_op(host, "download.list", json!({})).await;
            let item = jobs
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == *id)
                .unwrap();
            assert_ne!(item["state"], "failed", "{item}");
            if predicate(item) {
                return item.clone();
            }
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("BT 下载未达到指定状态")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn torrent_download_survives_player_release() {
    use std::sync::atomic::{AtomicU16, Ordering};
    let _proxy = PROXY_FIXTURE.lock().await;
    let dir = TempDir::new().unwrap();
    let data: Vec<u8> = (0..PIECE * 64)
        .map(|i| ((i * 21 + i / 257) % 253) as u8)
        .collect();
    let (mut meta, spec, _) = fixture(&data, Version::V2);
    let first = seed(spec.clone(), &data[..256 * 1024], 0);
    let port = Arc::new(AtomicU16::new(first.local_port()));
    let tracker_socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    meta.announce = format!("http://{}/announce", tracker_socket.local_addr().unwrap());
    let tracker = tokio::spawn({
        let port = port.clone();
        async move {
            let router = axum::Router::new().route(
                "/announce",
                axum::routing::get(move || {
                    let peer = SocketAddr::from(([127, 0, 0, 1], port.load(Ordering::SeqCst)));
                    async move { tcp_tracker_body(peer) }
                }),
            );
            axum::serve(tracker_socket, router).await.unwrap();
        }
    });
    let transfers = TorrentTransfers::new(dir.path().join("initial"));
    let transfer = transfers
        .open(
            TorrentInput::Metainfo(wt_meta::encode_metainfo(&meta).unwrap()),
            LOCAL,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let index = transfer.files()[0].index;
    let before = Arc::new(
        hghub_hpp::PluginManager::with_mode(dir.path().join("host"), Some(false)).unwrap(),
    );
    hghub_hpp::proxy::bind(dir.path());
    let previous = hghub_hpp::proxy::get();
    download_op(
        &before,
        "proxy.set",
        json!({"source":"system","policy":"direct"}),
    )
    .await;
    let media = before.register_torrent_file(transfer, index).await.unwrap();
    let added = download_op(
        &before,
        "download.add",
        json!({"sessionId":media.session_id,"version":0}),
    )
    .await;
    let id = &added["id"];
    before.sessions.release(&media.session_id);
    let partial = download_state(&before, id, |item| item["bytes"].as_u64().unwrap_or(0) > 0).await;
    assert_eq!(partial["bytes"], 256 * 1024);
    assert_eq!(transfers.active(), 1);
    let paused = download_op(&before, "download.pause", json!({"id":id})).await;
    assert_eq!(paused["state"], "paused");
    timeout(Duration::from_secs(3), async {
        while transfers.active() != 0 {
            sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    drop(before);
    first.close();

    let full = seed(spec, &data, 16);
    port.store(full.local_port(), Ordering::SeqCst);
    let after = Arc::new(
        hghub_hpp::PluginManager::with_mode(dir.path().join("host"), Some(false)).unwrap(),
    );
    let jobs = download_op(&after, "download.list", json!({})).await;
    assert_eq!(jobs[0]["bytes"], partial["bytes"]);
    download_op(&after, "download.resume", json!({"id":id})).await;
    download_state(&after, id, |item| item["state"] == "complete").await;
    full.close();
    let offline = download_op(&after, "download.open", json!({"id":id})).await;
    assert_eq!(offline["playback"]["local"]["id"], media.playback["local"]["id"]);
    let played = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(offline["url"].as_str().unwrap())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(played.as_ref(), data.as_slice());

    let (mut hybrid_info, hybrid_spec, hybrid_magnet) = fixture(&data, Version::Hybrid);
    hybrid_info.announce = meta.announce;
    let hybrid_seed = seed(hybrid_spec, &data, 0);
    port.store(hybrid_seed.local_port(), Ordering::SeqCst);
    let via_file = transfers
        .open(
            TorrentInput::Metainfo(wt_meta::encode_metainfo(&hybrid_info).unwrap()),
            LOCAL,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let mut magnet = url::Url::parse(&hybrid_magnet).unwrap();
    magnet
        .query_pairs_mut()
        .append_pair("tr", &hybrid_info.announce);
    let via_magnet = transfers
        .open(
            TorrentInput::Magnet(magnet.into()),
            LOCAL,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let left = after.register_torrent_file(via_file, 0).await.unwrap();
    let right = after.register_torrent_file(via_magnet, 0).await.unwrap();
    let first_hybrid = download_op(
        &after,
        "download.add",
        json!({"sessionId":left.session_id,"version":0}),
    )
    .await;
    let second_hybrid = download_op(
        &after,
        "download.add",
        json!({"sessionId":right.session_id,"version":0}),
    )
    .await;
    assert_eq!(first_hybrid["id"], second_hybrid["id"]);
    download_op(&after, "download.remove", json!({"id":first_hybrid["id"]})).await;
    after.sessions.release(&left.session_id);
    after.sessions.release(&right.session_id);
    hybrid_seed.close();
    tracker.abort();
    download_op(&after, "proxy.set", previous).await;
}

const PIECE: usize = 16 * 1024;
const LOCAL: TorrentRoute = TorrentRoute::Direct {
    strict: false,
    dht: false,
};
static PROXY_FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Copy, Debug)]
enum Version {
    V1,
    V2,
    Hybrid,
}

fn fixture(data: &[u8], version: Version) -> (MetaInfo, TorrentSpec, String) {
    let v1 = matches!(version, Version::V1 | Version::Hybrid);
    let v2 = matches!(version, Version::V2 | Version::Hybrid);
    let leaves: Vec<[u8; 32]> = data
        .chunks(PIECE)
        .map(|chunk| Sha256::digest(chunk).into())
        .collect();
    let root = v2.then(|| wt_meta::merkle::root(&leaves).unwrap());
    let file_info = FileInfo {
        path: if v2 { vec!["clip.mp4".into()] } else { vec![] },
        length: data.len() as i64,
        torrent_offset: 0,
        attr: String::new(),
        pieces_root: root,
    };
    let info = Info {
        name: "clip.mp4".into(),
        piece_length: PIECE as i64,
        single_file: v1,
        files: vec![file_info],
        pieces: if v1 {
            data.chunks(PIECE)
                .flat_map(|chunk| Sha1::digest(chunk).to_vec())
                .collect()
        } else {
            vec![]
        },
        meta_version: if v2 { 2 } else { 0 },
        ..Info::default()
    };
    let info_bytes = wt_meta::encode_info(&info).unwrap();
    let hash_v1 = v1.then(|| wt_meta::info_hash_v1(&info_bytes));
    let hash_v2 = v2.then(|| wt_meta::info_hash_v2(&info_bytes));
    let piece_layers = root
        .map(|root| vec![(root, leaves.into_iter().flatten().collect())])
        .unwrap_or_default();
    let mut magnet = url::Url::parse("magnet:?").unwrap();
    if let Some(hash) = hash_v1 {
        magnet
            .query_pairs_mut()
            .append_pair("xt", &format!("urn:btih:{}", hash.to_hex()));
    }
    if let Some(hash) = hash_v2 {
        magnet
            .query_pairs_mut()
            .append_pair("xt", &format!("urn:btmh:1220{}", hash.to_hex()));
    }
    let torrent = MetaInfo {
        info_bytes: info_bytes.clone(),
        piece_layers: piece_layers.clone(),
        ..Default::default()
    };
    let spec = TorrentSpec {
        info_hash: hash_v1,
        info_hash_v2: hash_v2,
        info_bytes: Some(info_bytes),
        piece_layers,
        ..Default::default()
    };
    (torrent, spec, magnet.into())
}

fn seed(spec: TorrentSpec, data: &[u8], skip_pieces: usize) -> Client {
    let storage = Arc::new(MemoryClientStorage::new());
    let client = Client::new(ClientConfig {
        seed: true,
        no_dht: true,
        disable_utp: true,
        disable_webtorrent: true,
        dial_for_peer_conns: false,
        default_storage: storage.clone(),
        ..Default::default()
    })
    .unwrap();
    let (torrent, _) = client.add_torrent_spec(spec).unwrap();
    let info = torrent.info().unwrap();
    let bytes = storage.open_torrent(&info, torrent.info_hash()).unwrap();
    let mut pieces = torrent.inner.pieces_mut();
    for (i, chunk) in data.chunks(PIECE).enumerate().skip(skip_pieces) {
        let piece = bytes.piece(info.piece(i as u32), info.piece_hash_v1(i as u32));
        assert_eq!(piece.write_at(chunk, 0).unwrap(), chunk.len());
        piece.mark_complete().unwrap();
        pieces[i].complete = true;
        pieces[i].ok = true;
    }
    drop(pieces);
    torrent.set_give_back(true);
    client
}

fn tcp_tracker_body(peer: SocketAddr) -> Vec<u8> {
    let SocketAddr::V4(peer) = peer else {
        unreachable!()
    };
    let mut body = b"d8:intervali60e5:peers6:".to_vec();
    body.extend_from_slice(&peer.ip().octets());
    body.extend_from_slice(&peer.port().to_be_bytes());
    body.push(b'e');
    body
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_v1_v2_and_hybrid_swarms() {
    let mut original: Vec<u8> = (0..PIECE * 128)
        .map(|i| ((i * 19 + i / 257) % 256) as u8)
        .collect();
    original[4..8].copy_from_slice(b"ftyp");
    let cache = TempDir::new().unwrap();
    let transfers = TorrentTransfers::new(cache.path().into());
    for version in [Version::V1, Version::V2, Version::Hybrid] {
        let (mut meta, spec, magnet) = fixture(&original, version);
        let seed = seed(spec, &original, 0);
        let peer = SocketAddr::from(([127, 0, 0, 1], seed.local_port()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        meta.announce = format!("http://{}/announce", listener.local_addr().unwrap());
        let tracker = tokio::spawn(async move {
            let router = axum::Router::new().route(
                "/announce",
                axum::routing::get(move || async move { tcp_tracker_body(peer) }),
            );
            axum::serve(listener, router).await.unwrap();
        });
        let mut magnet = url::Url::parse(&magnet).unwrap();
        magnet
            .query_pairs_mut()
            .append_pair("x.pe", &peer.to_string());
        for input in [
            TorrentInput::Magnet(magnet.into()),
            TorrentInput::Metainfo(wt_meta::encode_metainfo(&meta).unwrap()),
        ] {
            let transfer = timeout(
                Duration::from_secs(15),
                transfers.open(input, LOCAL, CancellationToken::new()),
            )
            .await
            .unwrap_or_else(|_| panic!("failed opening {version:?}"))
            .unwrap();
            let files = transfer.files();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].name, "clip.mp4");
            let index = files[0].index;
            for start in [0, original.len() - 9123] {
                let expected = &original[start..start + 9000];
                let actual = transfer
                    .read_range(
                        index,
                        start as u64,
                        expected.len(),
                        CancellationToken::new(),
                    )
                    .await
                    .unwrap_or_else(|error| panic!("{version:?}: {error:?}"));
                assert_eq!(actual, expected, "{version:?}, offset={start}");
            }
        }
        tracker.abort();
        seed.close();
    }
}

#[tokio::test]
async fn torrent_metadata_cancel_releases_transport() {
    let cache = TempDir::new().unwrap();
    let transfers = TorrentTransfers::new(cache.path().into());
    let cancel = CancellationToken::new();
    let task = tokio::spawn({
        let transfers = transfers.clone();
        let cancel = cancel.clone();
        async move {
            let input = TorrentInput::Magnet("magnet:?xt=urn:btmh:12200123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".into());
            transfers.open(input, LOCAL, cancel).await
        }
    });
    timeout(Duration::from_secs(2), async {
        while transfers.active() == 0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    cancel.cancel();
    let result = timeout(Duration::from_secs(2), task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.err().unwrap().code, "CANCELLED");
    timeout(Duration::from_secs(2), async {
        while transfers.active() != 0 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("metadata cancellation releases the transfer");
}

#[tokio::test]
async fn torrent_route_rejection_has_no_direct_dial() {
    let tracker = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tracker_url = format!("http://{}/announce", tracker.local_addr().unwrap());
    let mut magnet =
        url::Url::parse("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567").unwrap();
    magnet.query_pairs_mut().append_pair("tr", &tracker_url);
    let cache = TempDir::new().unwrap();
    let transfers = TorrentTransfers::new(cache.path().into());
    let result = timeout(
        Duration::from_secs(1),
        transfers.open(
            TorrentInput::Magnet(magnet.into()),
            TorrentRoute::ProxyRequired,
            CancellationToken::new(),
        ),
    )
    .await
    .expect("proxy-only route must be rejected before a peer or tracker is contacted");
    assert_eq!(result.err().unwrap().code, "UNSUPPORTED");
    assert_eq!(transfers.active(), 0);
    assert!(timeout(Duration::from_millis(50), tracker.accept())
        .await
        .is_err());
}

#[tokio::test]
async fn torrent_strict_filters_explicit_peer_and_trackers() {
    let peer = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tracker = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let udp_tracker = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut magnet =
        url::Url::parse("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567").unwrap();
    magnet
        .query_pairs_mut()
        .append_pair("x.pe", &peer.local_addr().unwrap().to_string())
        .append_pair(
            "tr",
            &format!("http://{}/announce", tracker.local_addr().unwrap()),
        )
        .append_pair(
            "tr",
            &format!("udp://{}/announce", udp_tracker.local_addr().unwrap()),
        );
    let cache = TempDir::new().unwrap();
    let transfers = TorrentTransfers::new(cache.path().into());
    let cancel = CancellationToken::new();
    let opening = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            transfers
                .open(
                    TorrentInput::Magnet(magnet.into()),
                    TorrentRoute::Direct {
                        strict: true,
                        dht: false,
                    },
                    cancel,
                )
                .await
        }
    });
    let mut packet = [0; 1024];
    let unexpected_connection = timeout(Duration::from_millis(500), async {
        tokio::select! {
            _ = peer.accept() => "peer",
            _ = tracker.accept() => "HTTP tracker",
            _ = udp_tracker.recv_from(&mut packet) => "UDP tracker",
        }
    })
    .await;
    cancel.cancel();
    assert!(unexpected_connection.is_err(), "{unexpected_connection:?}");
    assert_eq!(opening.await.unwrap().err().unwrap().code, "CANCELLED");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn torrent_file_serves_head_and_byte_ranges() {
    let cache = TempDir::new().unwrap();
    let manager = Arc::new(hghub_hpp::PluginManager::open(cache.path().join("plugins")).unwrap());
    let transfers = TorrentTransfers::new(cache.path().join("torrent"));
    let data: Vec<u8> = (0..2 * PIECE).map(|i| (i % 251) as u8).collect();
    let (meta, spec, magnet) = fixture(&data, Version::V1);
    let cancel = CancellationToken::new();
    let no_peers = transfers
        .open(
            TorrentInput::Metainfo(wt_meta::encode_metainfo(&meta).unwrap()),
            LOCAL,
            cancel.clone(),
        )
        .await
        .unwrap();
    let files = no_peers.files();
    let prepared = manager
        .register_torrent_file(no_peers, files[0].index)
        .await
        .unwrap();
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let head = http.head(&prepared.url).send().await.unwrap();
    assert_eq!(head.status(), reqwest::StatusCode::OK);
    assert_eq!(head.headers()["content-length"], data.len().to_string());
    assert_eq!(head.headers()["accept-ranges"], "bytes");
    let wrong = http
        .get(&prepared.url)
        .header("range", format!("bytes={}-", data.len()))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), reqwest::StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        wrong.headers()["content-range"],
        format!("bytes */{}", data.len())
    );

    let seed = seed(spec, &data, 0);
    let mut magnet = url::Url::parse(&magnet).unwrap();
    magnet
        .query_pairs_mut()
        .append_pair("x.pe", &format!("127.0.0.1:{}", seed.local_port()));
    let transfer = transfers
        .open(TorrentInput::Magnet(magnet.into()), LOCAL, cancel)
        .await
        .unwrap();
    let prepared = manager
        .register_torrent_file(transfer, files[0].index)
        .await
        .unwrap();
    let tail = http
        .get(&prepared.url)
        .header("range", "bytes=-1")
        .send()
        .await
        .unwrap();
    assert_eq!(tail.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        tail.headers()["content-range"],
        format!("bytes {0}-{0}/{1}", data.len() - 1, data.len())
    );
    assert_eq!(
        tail.bytes().await.unwrap().as_ref(),
        &data[data.len() - 1..]
    );
    let full = http.get(&prepared.url).send().await.unwrap();
    assert_eq!(full.status(), reqwest::StatusCode::OK);
    assert_eq!(full.bytes().await.unwrap().as_ref(), data);
    seed.close();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seek_cancels_only_the_old_reader() {
    let data: Vec<u8> = (0..4 * PIECE).map(|i| (i % 251) as u8).collect();
    let (_, spec, magnet) = fixture(&data, Version::V1);
    let seed = seed(spec, &data, 2);
    let mut magnet = url::Url::parse(&magnet).unwrap();
    magnet
        .query_pairs_mut()
        .append_pair("x.pe", &format!("127.0.0.1:{}", seed.local_port()));
    let cache = TempDir::new().unwrap();
    let transfers = TorrentTransfers::new(cache.path().into());
    let transfer = transfers
        .open(
            TorrentInput::Magnet(magnet.into()),
            LOCAL,
            CancellationToken::new(),
        )
        .await
        .unwrap();
    let index = transfer.files()[0].index;
    let seek = CancellationToken::new();
    let old = tokio::spawn({
        let transfer = transfer.clone();
        let seek = seek.clone();
        async move { transfer.read_range(index, 0, PIECE, seek).await }
    });
    sleep(Duration::from_millis(50)).await;
    assert!(!old.is_finished(), "the first two pieces are unavailable");
    let start = 3 * PIECE;
    let tail = tokio::spawn({
        let transfer = transfer.clone();
        async move {
            transfer
                .read_range(index, start as u64, PIECE, CancellationToken::new())
                .await
        }
    });
    seek.cancel();
    assert_eq!(
        timeout(Duration::from_secs(1), old)
            .await
            .unwrap()
            .unwrap()
            .err()
            .unwrap()
            .code,
        "CANCELLED"
    );
    assert_eq!(
        timeout(Duration::from_secs(3), tail)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        data[start..]
    );
    assert_eq!(transfers.active(), 1);
    seed.close();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manual_magnet_opens_in_player() {
    let _proxy = PROXY_FIXTURE.lock().await;
    let temp = TempDir::new().unwrap();
    let manager =
        Arc::new(hghub_hpp::PluginManager::with_mode(temp.path().into(), Some(false)).unwrap());
    let original = vec![17u8; 2 * PIECE];
    let (_, spec, magnet) = fixture(&original, Version::V2);
    let seed = seed(spec, &original, 0);
    let mut address = url::Url::parse(&magnet).unwrap();
    address
        .query_pairs_mut()
        .append_pair("x.pe", &format!("127.0.0.1:{}", seed.local_port()));
    hghub_hpp::proxy::bind(temp.path());
    let previous = hghub_hpp::proxy::get();
    hghub_hpp::ipc::dispatch(
        &manager,
        "proxy.set".into(),
        serde_json::json!({"source":"system","policy":"direct"}),
    )
    .await
    .unwrap();
    let opened = hghub_hpp::ipc::dispatch(
        &manager,
        "media.open_input".into(),
        serde_json::json!({
            "url":address.as_str(), "requestId":"manual"
        }),
    )
    .await;
    let prepared = opened.unwrap();
    assert!(prepared["playback"]["local"]["id"]
        .as_str()
        .unwrap()
        .starts_with("btmh:1220"));
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let bytes = http
        .get(prepared["url"].as_str().unwrap())
        .header("range", "bytes=-7")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), &original[original.len() - 7..]);
    hghub_hpp::ipc::dispatch(&manager, "proxy.set".into(), previous)
        .await
        .unwrap();
    assert_eq!(
        http.head(prepared["url"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::NOT_FOUND
    );
    seed.close();
}
