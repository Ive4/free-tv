use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, Response, StatusCode, Uri},
    routing::get,
    Router,
};
use hghub_hpp::PluginManager;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

const MP4_SIZE: usize = 6 * 1024 * 1024;
const MOOV_START: usize = MP4_SIZE - 512 * 1024;

fn mp4_bytes() -> Vec<u8> {
    (0..MP4_SIZE).map(|i| ((i * 31 + 7) % 251) as u8).collect()
}

fn seg_bytes(name: &str) -> Vec<u8> {
    let seed = name.bytes().fold(0u8, |acc, b| acc.wrapping_add(b));
    (0..64 * 1024)
        .map(|i| seed.wrapping_add((i % 241) as u8))
        .collect()
}

struct InFlightGuard {
    cur: Arc<AtomicUsize>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.cur.fetch_sub(1, Ordering::AcqRel);
    }
}

struct Mp4Fixture {
    data: Vec<u8>,
    ranges: Mutex<Vec<String>>,
    attempts: Mutex<HashMap<String, usize>>,
    in_flight: Arc<AtomicUsize>,
    peak: AtomicUsize,
    stall_range: Option<String>,
    latency: Duration,
}

async fn mp4_handler(
    State(state): State<Arc<Mp4Fixture>>,
    uri: Uri,
    headers: HeaderMap,
) -> Response<Body> {
    if uri.path() != "/movie.mp4" {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Body::empty())
            .unwrap();
    }
    let range = headers
        .get("range")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let cur = state.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
    state.peak.fetch_max(cur, Ordering::AcqRel);
    let _guard = InFlightGuard {
        cur: state.in_flight.clone(),
    };
    let attempt = {
        state.ranges.lock().unwrap().push(range.clone());
        let mut attempts = state.attempts.lock().unwrap();
        let entry = attempts.entry(range.clone()).or_insert(0);
        *entry += 1;
        *entry
    };
    if state.stall_range.as_deref() == Some(range.as_str()) && attempt == 1 {
        tokio::time::sleep(Duration::from_secs(30)).await;
    } else {
        tokio::time::sleep(state.latency).await;
    }
    let total = state.data.len();
    let out = Response::builder()
        .header("content-type", "video/mp4")
        .header("etag", "\"stream-v1\"")
        .header("accept-ranges", "bytes");
    if let Some(raw) = range.strip_prefix("bytes=") {
        let (start_s, end_s) = raw.split_once('-').unwrap();
        let (start, end) = if start_s.is_empty() {
            let suffix: usize = end_s.parse().unwrap();
            (total.saturating_sub(suffix), total - 1)
        } else {
            let start: usize = start_s.parse().unwrap();
            let end = if end_s.is_empty() {
                total - 1
            } else {
                end_s.parse::<usize>().unwrap().min(total - 1)
            };
            (start, end)
        };
        if start >= total || start > end {
            return out.status(StatusCode::RANGE_NOT_SATISFIABLE).body(Body::empty()).unwrap();
        }
        return out
            .status(StatusCode::PARTIAL_CONTENT)
            .header("content-range", format!("bytes {start}-{end}/{total}"))
            .header("content-length", end - start + 1)
            .body(Body::from(state.data[start..=end].to_vec()))
            .unwrap();
    }
    out.status(StatusCode::OK)
        .header("content-length", total)
        .body(Body::from(state.data.clone()))
        .unwrap()
}

async fn setup_manager_with_id(
    dir: &tempfile::TempDir,
    plugin_id: &str,
    url: &str,
    format: &str,
) -> Arc<PluginManager> {
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let source = format!(
        r#"
export const meta={{id:'{plugin_id}',name:'Stream',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{media:{{
  getDetail({{id}}){{return {{id,title:id,playlists:[{{id:'main',episodes:[{{id:'one',index:1}}]}}]}};}},
  resolvePlayback(){{return {{streams:[{{url:'{url}',format:'{format}'}}]}};}}
}}}});
"#
    );
    assert_eq!(
        manager
            .import_code(source, None, false)
            .await
            .unwrap()
            .status,
        "ready"
    );
    manager
}

async fn setup_manager(
    dir: &tempfile::TempDir,
    url: &str,
    format: &str,
) -> Arc<PluginManager> {
    setup_manager_with_id(dir, "fixture.stream", url, format).await
}

#[cfg(feature = "builtin-proxy")]
static GLOBAL_PROXY_LOCK: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

#[tokio::test]
async fn progressive_playback_accelerates_with_parallel_ranges_moov_seek_and_cleanup() {
    #[cfg(feature = "builtin-proxy")]
    let _proxy = GLOBAL_PROXY_LOCK.read().await;
    let state = Arc::new(Mp4Fixture {
        data: mp4_bytes(),
        ranges: Default::default(),
        attempts: Default::default(),
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: AtomicUsize::new(0),
        stall_range: None,
        latency: Duration::from_millis(80),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/movie.mp4", get(mp4_handler))
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let manager = setup_manager(&dir, &format!("{base}/movie.mp4"), "progressive").await;
    let media = manager
        .prepare_media(
            "fixture.stream",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "play".into(),
        )
        .await
        .unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let resp = client
        .get(&media.url)
        .header("range", "bytes=0-")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
    let body = resp.bytes().await.unwrap();
    assert_eq!(body.len(), MP4_SIZE);
    assert_eq!(body.as_ref(), state.data.as_slice());

    assert!(
        state.peak.load(Ordering::Acquire) >= 3,
        "expected >= 3 concurrent Range requests, got {}",
        state.peak.load(Ordering::Acquire)
    );
    let expected_moov = format!("bytes={MOOV_START}-{}", MP4_SIZE - 1);
    assert!(
        state.ranges.lock().unwrap().iter().any(|r| r == &expected_moov),
        "expected tail moov prefetch {expected_moov}, saw {:?}",
        *state.ranges.lock().unwrap()
    );

    let buf_dir = dir.path().join(".cache/stream-buffer");
    let has_bin = std::fs::read_dir(&buf_dir)
        .unwrap()
        .flatten()
        .any(|e| e.path().extension().and_then(|s| s.to_str()) == Some("bin"));
    assert!(has_bin, "expected active stream buffer .bin file");

    let seek_start = 4 * 1024 * 1024;
    let seek_resp = client
        .get(&media.url)
        .header("range", format!("bytes={seek_start}-"))
        .send()
        .await
        .unwrap();
    assert_eq!(seek_resp.status(), StatusCode::PARTIAL_CONTENT);
    let seek_body = seek_resp.bytes().await.unwrap();
    assert_eq!(seek_body.as_ref(), &state.data[seek_start..]);

    manager.sessions.release(&media.session_id);
    let leftover: Vec<_> = std::fs::read_dir(&buf_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("bin"))
        .collect();
    assert!(leftover.is_empty(), "expected temp .bin cleanup, left {leftover:?}");

    let weak = Arc::downgrade(&manager);
    drop(manager);
    assert!(weak.upgrade().is_none(), "PluginManager must drop cleanly");
    server.abort();
}

#[tokio::test]
async fn progressive_playback_rescues_stalled_range_chunk() {
    #[cfg(feature = "builtin-proxy")]
    let _proxy = GLOBAL_PROXY_LOCK.read().await;
    let stall = format!("bytes={}-{}", 2 * 1024 * 1024, 3 * 1024 * 1024 - 1);
    let state = Arc::new(Mp4Fixture {
        data: mp4_bytes(),
        ranges: Default::default(),
        attempts: Default::default(),
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: AtomicUsize::new(0),
        stall_range: Some(stall.clone()),
        latency: Duration::from_millis(40),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/movie.mp4", get(mp4_handler))
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let manager = setup_manager(&dir, &format!("{base}/movie.mp4"), "progressive").await;
    let media = manager
        .prepare_media(
            "fixture.stream",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "play".into(),
        )
        .await
        .unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let body = tokio::time::timeout(
        Duration::from_secs(10),
        async {
            let resp = client
                .get(&media.url)
                .header("range", "bytes=0-")
                .send()
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
            resp.bytes().await.unwrap()
        },
    )
    .await
    .expect("hedged rescue must finish well before chunk timeout");
    assert_eq!(body.as_ref(), state.data.as_slice());
    assert!(
        state.attempts.lock().unwrap().get(&stall).copied().unwrap_or(0) >= 2,
        "expected hedged retry for {stall}"
    );
    manager.sessions.release(&media.session_id);
    server.abort();
}

struct HlsFixture {
    hits: Mutex<HashMap<String, usize>>,
    in_flight: Arc<AtomicUsize>,
    peak: AtomicUsize,
    stall_path: Option<String>,
    latency: Duration,
}

async fn hls_handler(State(state): State<Arc<HlsFixture>>, uri: Uri) -> Response<Body> {
    let path = uri.path().to_owned();
    if path == "/playlist.m3u8" {
        let mut text = String::from(
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXT-X-MAP:URI=\"init.mp4\"\n",
        );
        for i in 0..8 {
            text.push_str(&format!("#EXTINF:4,\nseg{i}.ts\n"));
        }
        text.push_str("#EXT-X-ENDLIST\n");
        return Response::builder()
            .header("content-type", "application/vnd.apple.mpegurl")
            .header("cache-control", "public, max-age=60")
            .body(Body::from(text))
            .unwrap();
    }
    let attempt = {
        let mut hits = state.hits.lock().unwrap();
        let entry = hits.entry(path.clone()).or_insert(0);
        *entry += 1;
        *entry
    };
    let cur = state.in_flight.fetch_add(1, Ordering::AcqRel) + 1;
    state.peak.fetch_max(cur, Ordering::AcqRel);
    let _guard = InFlightGuard {
        cur: state.in_flight.clone(),
    };
    if state.stall_path.as_deref() == Some(path.as_str()) && attempt == 1 {
        tokio::time::sleep(Duration::from_secs(30)).await;
    } else {
        tokio::time::sleep(state.latency).await;
    }
    let data = seg_bytes(path.trim_start_matches('/'));
    Response::builder()
        .header("content-type", "video/mp2t")
        .header("content-length", data.len())
        .header("cache-control", "public, max-age=60")
        .body(Body::from(data))
        .unwrap()
}

#[tokio::test]
async fn hls_playback_prefetches_sliding_window_dedups_and_handles_seek() {
    #[cfg(feature = "builtin-proxy")]
    let _proxy = GLOBAL_PROXY_LOCK.read().await;
    let state = Arc::new(HlsFixture {
        hits: Default::default(),
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: AtomicUsize::new(0),
        stall_path: None,
        latency: Duration::from_millis(80),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/*path", get(hls_handler))
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let manager = setup_manager(&dir, &format!("{base}/playlist.m3u8"), "hls").await;
    let media = manager
        .prepare_media(
            "fixture.stream",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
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
        .text()
        .await
        .unwrap();
    assert!(
        state.hits.lock().unwrap().is_empty(),
        "playlist fetch must trigger 0 segment fetches, got {:?}",
        *state.hits.lock().unwrap()
    );
    let seg_urls: Vec<String> = playlist
        .lines()
        .filter(|line| line.starts_with("http://"))
        .map(str::to_owned)
        .collect();
    assert_eq!(seg_urls.len(), 8);

    // Fetching seg0 triggers concurrent lookahead prefetch.
    let seg0 = client.get(&seg_urls[0]).send().await.unwrap().bytes().await.unwrap();
    assert_eq!(seg0.as_ref(), seg_bytes("seg0.ts").as_slice());
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert!(
        state.peak.load(Ordering::Acquire) >= 2,
        "expected concurrent HLS prefetch, peak={}",
        state.peak.load(Ordering::Acquire)
    );

    // Fetching seg1..seg3 hits cache or SingleFlight (upstream hit count == 1 each).
    for i in 1..=3 {
        let bytes = client
            .get(&seg_urls[i])
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), seg_bytes(&format!("seg{i}.ts")).as_slice());
    }
    {
        let hits = state.hits.lock().unwrap();
        for i in 1..=3 {
            let key = format!("/seg{i}.ts");
            assert_eq!(hits.get(&key).copied().unwrap_or(0), 1, "expected 1 hit for {key}");
        }
        assert!(hits.contains_key("/key.bin"), "expected key.bin to be prefetched");
        assert!(hits.contains_key("/init.mp4"), "expected init.mp4 to be prefetched");
    }

    // Seek to seg6 prefetches seg7 with exact bytes.
    let seg6 = client.get(&seg_urls[6]).send().await.unwrap().bytes().await.unwrap();
    assert_eq!(seg6.as_ref(), seg_bytes("seg6.ts").as_slice());
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if state.hits.lock().unwrap().get("/seg7.ts").copied().unwrap_or(0) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("seek to seg6 must prefetch seg7");
    let seg7 = client.get(&seg_urls[7]).send().await.unwrap().bytes().await.unwrap();
    assert_eq!(seg7.as_ref(), seg_bytes("seg7.ts").as_slice());
    assert_eq!(state.hits.lock().unwrap().get("/seg7.ts").copied().unwrap_or(0), 1);

    manager.sessions.release(&media.session_id);
    let weak = Arc::downgrade(&manager);
    drop(manager);
    assert!(weak.upgrade().is_none(), "PluginManager must drop cleanly");
    server.abort();
}

#[tokio::test]
async fn hls_playback_rescues_stalled_segment() {
    #[cfg(feature = "builtin-proxy")]
    let _proxy = GLOBAL_PROXY_LOCK.read().await;
    let state = Arc::new(HlsFixture {
        hits: Default::default(),
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: AtomicUsize::new(0),
        stall_path: Some("/seg1.ts".into()),
        latency: Duration::from_millis(30),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/*path", get(hls_handler))
        .with_state(state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let manager = setup_manager(&dir, &format!("{base}/playlist.m3u8"), "hls").await;
    let media = manager
        .prepare_media(
            "fixture.stream",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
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
        .text()
        .await
        .unwrap();
    let seg_urls: Vec<String> = playlist
        .lines()
        .filter(|line| line.starts_with("http://"))
        .map(str::to_owned)
        .collect();

    let seg1 = tokio::time::timeout(Duration::from_secs(10), async {
        client
            .get(&seg_urls[1])
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap()
    })
    .await
    .expect("hedged segment rescue must complete before chunk timeout");
    assert_eq!(seg1.as_ref(), seg_bytes("seg1.ts").as_slice());
    assert!(
        state.hits.lock().unwrap().get("/seg1.ts").copied().unwrap_or(0) >= 2,
        "expected hedged retry for /seg1.ts"
    );
    manager.sessions.release(&media.session_id);
    server.abort();
}

#[cfg(feature = "builtin-proxy")]
#[tokio::test]
async fn progressive_multi_node_striping_and_403_fallback() {
    use hghub_hpp::{ipc::dispatch, proxy};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    let _guard = GLOBAL_PROXY_LOCK.write().await;
    let data = mp4_bytes();
    let spawn_origin = |forbid: bool| {
        let data = data.clone();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = hits.clone();
        async move {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let app = Router::new().route(
                "/movie.mp4",
                get(move |headers: HeaderMap| {
                    let data = data.clone();
                    let hits_c = hits_c.clone();
                    async move {
                        hits_c.fetch_add(1, Ordering::AcqRel);
                        if forbid {
                            return Response::builder()
                                .status(StatusCode::FORBIDDEN)
                                .body(Body::empty())
                                .unwrap();
                        }
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        let total = data.len();
                        let range = headers
                            .get("range")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let Some(raw) = range.strip_prefix("bytes=") else {
                            return Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "video/mp4")
                                .header("etag", "\"stripe-v1\"")
                                .header("content-length", total)
                                .body(Body::from(data))
                                .unwrap();
                        };
                        let (s, e) = raw.split_once('-').unwrap();
                        let start: usize = s.parse().unwrap();
                        let end = if e.is_empty() {
                            total - 1
                        } else {
                            e.parse::<usize>().unwrap().min(total - 1)
                        };
                        Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header("content-type", "video/mp4")
                            .header("etag", "\"stripe-v1\"")
                            .header("accept-ranges", "bytes")
                            .header("content-range", format!("bytes {start}-{end}/{total}"))
                            .header("content-length", end - start + 1)
                            .body(Body::from(data[start..=end].to_vec()))
                            .unwrap()
                    }
                }),
            );
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            (addr, hits, task)
        }
    };

    let spawn_proxy_node = |target: std::net::SocketAddr| async move {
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
                        line.clear();
                        if buffered.read_line(&mut line).await.unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    let mut incoming = buffered.into_inner();
                    let Ok(mut upstream) = TcpStream::connect(target).await else {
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
    };

    let (origin_a_addr, hits_a, origin_a_task) = spawn_origin(false).await;
    let (origin_b_ok_addr, hits_b_ok, origin_b_ok_task) = spawn_origin(false).await;
    let (node_a_port, node_a_task) = spawn_proxy_node(origin_a_addr).await;
    let (node_b_ok_port, node_b_ok_task) = spawn_proxy_node(origin_b_ok_addr).await;

    let configure = |manager: &Arc<PluginManager>, p1: u16, p2: u16| {
        let manager = manager.clone();
        async move {
            let yaml = format!(
                r#"
mixed-port: 0
mode: rule
proxies:
  - {{ name: node-a, type: http, server: 127.0.0.1, port: {p1} }}
  - {{ name: node-b, type: http, server: 127.0.0.1, port: {p2} }}
proxy-groups:
  - name: AUTO
    type: select
    proxies: [node-a, node-b]
rules:
  - MATCH,AUTO
"#
            );
            let draft = dispatch(
                &manager,
                "proxy.prepare".into(),
                json!({"input":{"kind":"yaml","name":"Stripe","yaml":yaml}}),
            )
            .await
            .unwrap();
            dispatch(
                &manager,
                "proxy.set".into(),
                json!({
                    "source":"builtin",
                    "policy":"direct",
                    "multiNodeMedia":true,
                    "draftId":draft["draftId"],
                }),
            )
            .await
            .unwrap();
        }
    };

    // Subtest 1: both nodes healthy -> chunks stripe across node-a and node-b.
    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = setup_manager_with_id(
        &dir,
        "fixture.stripe",
        &format!("http://{origin_a_addr}/movie.mp4"),
        "progressive",
    )
    .await;
    configure(&manager, node_a_port, node_b_ok_port).await;
    dispatch(
        &manager,
        "proxy.plugin.set".into(),
        json!({"id":"fixture.stripe","mode":"proxy"}),
    )
    .await
    .unwrap();
    let media = manager
        .prepare_media(
            "fixture.stripe",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "play-stripe".into(),
        )
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let body = client
        .get(&media.url)
        .header("range", "bytes=0-")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(body.as_ref(), data.as_slice());
    assert!(hits_a.load(Ordering::Acquire) >= 1, "expected node-a traffic");
    assert!(hits_b_ok.load(Ordering::Acquire) >= 1, "expected node-b traffic");
    manager.sessions.release(&media.session_id);

    // Subtest 2: node-b returns 403 -> automatic single-node fallback completes with exact bytes.
    let (origin_b_403_addr, hits_b_403, origin_b_403_task) = spawn_origin(true).await;
    let (node_b_403_port, node_b_403_task) = spawn_proxy_node(origin_b_403_addr).await;
    configure(&manager, node_a_port, node_b_403_port).await;
    let media2 = manager
        .prepare_media(
            "fixture.stripe",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "play-fallback".into(),
        )
        .await
        .unwrap();
    let body2 = client
        .get(&media2.url)
        .header("range", "bytes=0-")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(body2.as_ref(), data.as_slice());
    assert!(
        hits_b_403.load(Ordering::Acquire) >= 1,
        "expected node-b to be attempted before falling back"
    );
    manager.sessions.release(&media2.session_id);
    let _ = dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"custom","policy":"direct","multiNodeMedia":false}),
    )
    .await;

    origin_a_task.abort();
    origin_b_ok_task.abort();
    origin_b_403_task.abort();
    node_a_task.abort();
    node_b_ok_task.abort();
    node_b_403_task.abort();
}

#[cfg(feature = "builtin-proxy")]
#[tokio::test]
async fn hls_multi_node_striping_uses_canonical_cache_key_without_refetch() {
    use hghub_hpp::{ipc::dispatch, proxy};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, TcpStream};

    let _guard = GLOBAL_PROXY_LOCK.write().await;

    let spawn_hls_origin = || async {
        let hits = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
        let hits_c = hits.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route(
            "/*path",
            get(move |uri: Uri| {
                let hits_c = hits_c.clone();
                async move {
                    let path = uri.path().to_owned();
                    if path == "/playlist.m3u8" {
                        let mut text = String::from(
                            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXT-X-MAP:URI=\"init.mp4\"\n",
                        );
                        for i in 0..8 {
                            text.push_str(&format!("#EXTINF:4,\nseg{i}.ts\n"));
                        }
                        text.push_str("#EXT-X-ENDLIST\n");
                        return Response::builder()
                            .header("content-type", "application/vnd.apple.mpegurl")
                            .header("cache-control", "no-store")
                            .body(Body::from(text))
                            .unwrap();
                    }
                    *hits_c.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    let data = seg_bytes(path.trim_start_matches('/'));
                    Response::builder()
                        .header("content-type", "video/mp2t")
                        .header("content-length", data.len())
                        .header("cache-control", "public, max-age=60")
                        .body(Body::from(data))
                        .unwrap()
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (addr, hits, task)
    };

    let spawn_proxy_node = |target: std::net::SocketAddr| async move {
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
                        line.clear();
                        if buffered.read_line(&mut line).await.unwrap_or(0) == 0 || line == "\r\n" {
                            break;
                        }
                    }
                    let mut incoming = buffered.into_inner();
                    let Ok(mut upstream) = TcpStream::connect(target).await else {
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
    };

    let (origin_a_addr, hits_a, origin_a_task) = spawn_hls_origin().await;
    let (origin_b_addr, hits_b, origin_b_task) = spawn_hls_origin().await;
    let (node_a_port, node_a_task) = spawn_proxy_node(origin_a_addr).await;
    let (node_b_port, node_b_task) = spawn_proxy_node(origin_b_addr).await;

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = setup_manager_with_id(
        &dir,
        "fixture.hls-stripe",
        &format!("http://{origin_a_addr}/playlist.m3u8"),
        "hls",
    )
    .await;
    let yaml = format!(
        r#"
mixed-port: 0
mode: rule
proxies:
  - {{ name: node-a, type: http, server: 127.0.0.1, port: {node_a_port} }}
  - {{ name: node-b, type: http, server: 127.0.0.1, port: {node_b_port} }}
proxy-groups:
  - name: AUTO
    type: select
    proxies: [node-a, node-b]
rules:
  - MATCH,AUTO
"#
    );
    let draft = dispatch(
        &manager,
        "proxy.prepare".into(),
        json!({"input":{"kind":"yaml","name":"HlsStripe","yaml":yaml}}),
    )
    .await
    .unwrap();
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({
            "source":"builtin",
            "policy":"direct",
            "multiNodeMedia":true,
            "draftId":draft["draftId"],
        }),
    )
    .await
    .unwrap();
    dispatch(
        &manager,
        "proxy.plugin.set".into(),
        json!({"id":"fixture.hls-stripe","mode":"proxy"}),
    )
    .await
    .unwrap();

    let media = manager
        .prepare_media(
            "fixture.hls-stripe",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "hls-stripe-play".into(),
        )
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let playlist = client
        .get(&media.url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(hits_a.lock().unwrap().is_empty());
    assert!(hits_b.lock().unwrap().is_empty());

    let seg_urls: Vec<String> = playlist
        .lines()
        .filter(|line| line.starts_with("http://"))
        .map(str::to_owned)
        .collect();
    assert_eq!(seg_urls.len(), 8);

    // Fetch seg0 (triggers lookahead across node-a & node-b), wait briefly so prefetched
    // secondary-node segments land in session.cache before foreground reads seg1..seg7.
    let seg0 = client.get(&seg_urls[0]).send().await.unwrap().bytes().await.unwrap();
    assert_eq!(seg0.as_ref(), seg_bytes("seg0.ts").as_slice());
    tokio::time::sleep(Duration::from_millis(200)).await;

    for (i, url) in seg_urls.iter().enumerate().skip(1) {
        let bytes = client.get(url).send().await.unwrap().bytes().await.unwrap();
        assert_eq!(bytes.as_ref(), seg_bytes(&format!("seg{i}.ts")).as_slice());
    }

    let ha = hits_a.lock().unwrap().clone();
    let hb = hits_b.lock().unwrap().clone();
    let seg_hits_a: usize = (0..8)
        .map(|i| ha.get(&format!("/seg{i}.ts")).copied().unwrap_or(0))
        .sum();
    let seg_hits_b: usize = (0..8)
        .map(|i| hb.get(&format!("/seg{i}.ts")).copied().unwrap_or(0))
        .sum();
    assert!(seg_hits_a >= 1, "expected node-a segment hits, got a={ha:?} b={hb:?}");
    assert!(seg_hits_b >= 1, "expected node-b segment hits, got a={ha:?} b={hb:?}");
    for i in 0..8 {
        let key = format!("/seg{i}.ts");
        let total = ha.get(&key).copied().unwrap_or(0) + hb.get(&key).copied().unwrap_or(0);
        assert_eq!(total, 1, "expected exactly 1 upstream fetch for {key}, got a={ha:?} b={hb:?}");
    }
    assert_eq!(hb.get("/key.bin").copied().unwrap_or(0), 0, "key.bin must stay single-node");
    assert_eq!(hb.get("/init.mp4").copied().unwrap_or(0), 0, "init.mp4 must stay single-node");

    manager.sessions.release(&media.session_id);
    let _ = dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"custom","policy":"direct","multiNodeMedia":false}),
    )
    .await;
    origin_a_task.abort();
    origin_b_task.abort();
    node_a_task.abort();
    node_b_task.abort();
}
