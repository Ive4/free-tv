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
    let status = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": media.session_id, "version": media.version}),
    )
    .await
    .unwrap();
    assert_eq!(status["active"], true, "{status}");
    assert_eq!(status["mode"], "progressive", "{status}");
    assert_eq!(status["multiNode"]["state"], "active", "{status}");
    assert!(
        status["multiNode"]["nodeCount"].as_u64().unwrap_or(0) >= 2,
        "expected >= 2 striped nodes in status, got {status}"
    );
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
    let status2 = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": media2.session_id, "version": media2.version}),
    )
    .await
    .unwrap();
    assert_eq!(status2["multiNode"]["state"], "fallback", "{status2}");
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

#[tokio::test]
async fn global_acceleration_toggle_persists_and_pauses_lookahead() {
    use hghub_hpp::ipc::dispatch;
    #[cfg(feature = "builtin-proxy")]
    let _proxy = GLOBAL_PROXY_LOCK.read().await;

    let hls_state = Arc::new(HlsFixture {
        hits: Default::default(),
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: AtomicUsize::new(0),
        stall_path: None,
        latency: Duration::from_millis(40),
    });
    let mp4_state = Arc::new(Mp4Fixture {
        data: mp4_bytes(),
        ranges: Default::default(),
        attempts: Default::default(),
        in_flight: Arc::new(AtomicUsize::new(0)),
        peak: AtomicUsize::new(0),
        stall_range: None,
        latency: Duration::from_millis(30),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/movie.mp4", get(mp4_handler).with_state(mp4_state.clone()))
        .route("/*path", get(hls_handler).with_state(hls_state.clone()));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let manager = setup_manager_with_id(
        &dir,
        "fixture.toggle-hls",
        &format!("{base}/playlist.m3u8"),
        "hls",
    )
    .await;

    let initial = dispatch(&manager, "media.acceleration.status".into(), json!({}))
        .await
        .unwrap();
    assert_eq!(initial["enabled"], true, "{initial}");

    // Disable acceleration and verify persistence on disk.
    let disabled = dispatch(
        &manager,
        "media.acceleration.set".into(),
        json!({"enabled": false}),
    )
    .await
    .unwrap();
    assert_eq!(disabled["enabled"], false, "{disabled}");
    assert_eq!(disabled["active"], false, "{disabled}");
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("stream-acceleration.json")).unwrap())
            .unwrap();
    assert_eq!(saved["enabled"], false, "{saved}");

    // Reopening a PluginManager on the same dir preserves disabled state.
    drop(manager);
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let persisted = dispatch(&manager, "media.acceleration.status".into(), json!({}))
        .await
        .unwrap();
    assert_eq!(persisted["enabled"], false, "{persisted}");

    // While disabled, HLS playback triggers zero lookahead prefetch.
    let media = manager
        .prepare_media(
            "fixture.toggle-hls",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "toggle-hls".into(),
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
        .filter(|l| l.starts_with("http://"))
        .map(str::to_owned)
        .collect();
    let seg0 = client
        .get(&seg_urls[0])
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(seg0.as_ref(), seg_bytes("seg0.ts").as_slice());
    tokio::time::sleep(Duration::from_millis(120)).await;
    {
        let hits = hls_state.hits.lock().unwrap();
        assert_eq!(hits.get("/seg0.ts").copied().unwrap_or(0), 1);
        assert!(
            !hits.contains_key("/seg1.ts")
                && !hits.contains_key("/key.bin")
                && !hits.contains_key("/init.mp4"),
            "unexpected lookahead while acceleration disabled: {hits:?}"
        );
    }
    let st_off = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": media.session_id, "version": media.version}),
    )
    .await
    .unwrap();
    assert_eq!(st_off["enabled"], false, "{st_off}");
    assert_eq!(st_off["active"], false, "{st_off}");
    assert_eq!(st_off["reason"], "已关闭多连接加速", "{st_off}");
    manager.sessions.release(&media.session_id);

    // Re-enable acceleration, start progressive buffer, then disable mid-stream without closing it.
    let reenabled = dispatch(
        &manager,
        "media.acceleration.set".into(),
        json!({"enabled": true}),
    )
    .await
    .unwrap();
    assert_eq!(reenabled["enabled"], true, "{reenabled}");
    let mp4_source = format!(
        r#"
export const meta={{id:'fixture.toggle-mp4',name:'MP4',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{media:{{
  getDetail({{id}}){{return {{id,title:id,playlists:[{{id:'main',episodes:[{{id:'one',index:1}}]}}]}};}},
  resolvePlayback(){{return {{streams:[{{url:'{base}/movie.mp4',format:'progressive'}}]}};}}
}}}});
"#
    );
    assert_eq!(
        manager
            .import_code(mp4_source, None, false)
            .await
            .unwrap()
            .status,
        "ready"
    );
    let mp4_media = manager
        .prepare_media(
            "fixture.toggle-mp4",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "toggle-mp4".into(),
        )
        .await
        .unwrap();
    let head_resp = client
        .get(&mp4_media.url)
        .header("range", "bytes=0-65535")
        .send()
        .await
        .unwrap();
    assert_eq!(head_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(head_resp.bytes().await.unwrap().as_ref(), &mp4_state.data[..65536]);
    let paused = dispatch(
        &manager,
        "media.acceleration.set".into(),
        json!({"enabled": false, "sessionId": mp4_media.session_id, "version": mp4_media.version}),
    )
    .await
    .unwrap();
    assert_eq!(paused["enabled"], false, "{paused}");
    assert_eq!(paused["active"], false, "{paused}");
    let tail_start = 2 * 1024 * 1024;
    let tail_end = tail_start + 65535;
    let tail_resp = client
        .get(&mp4_media.url)
        .header("range", format!("bytes={tail_start}-{tail_end}"))
        .send()
        .await
        .unwrap();
    assert_eq!(tail_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        tail_resp.bytes().await.unwrap().as_ref(),
        &mp4_state.data[tail_start..=tail_end]
    );
    manager.sessions.release(&mp4_media.session_id);

    // Reopen once more and verify enabled=true persists.
    dispatch(
        &manager,
        "media.acceleration.set".into(),
        json!({"enabled": true}),
    )
    .await
    .unwrap();
    drop(manager);
    let reopened = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    assert!(reopened.stream_acceleration_enabled());
    server.abort();
}

#[tokio::test]
async fn hls_byterange_prefetches_and_reports_status() {
    use hghub_hpp::ipc::dispatch;
    #[cfg(feature = "builtin-proxy")]
    let _proxy = GLOBAL_PROXY_LOCK.read().await;

    const INIT_LEN: usize = 512;
    const SEG_LEN: usize = 64 * 1024;
    const SEG_COUNT: usize = 6;
    let media_data: Vec<u8> = (0..(INIT_LEN + SEG_LEN * SEG_COUNT))
        .map(|i| ((i * 17 + 3) % 251) as u8)
        .collect();
    let media_data_c = media_data.clone();
    let hits = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
    let hits_c = hits.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/*path",
        get(move |uri: Uri, headers: HeaderMap| {
            let media_data_c = media_data_c.clone();
            let hits_c = hits_c.clone();
            async move {
                match uri.path() {
                    "/byterange.m3u8" => {
                        let mut text = format!(
                            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"media.mp4\",BYTERANGE=\"{INIT_LEN}@0\"\n#EXTINF:4,\n#EXT-X-BYTERANGE:{SEG_LEN}@{INIT_LEN}\nmedia.mp4\n"
                        );
                        for _ in 1..SEG_COUNT {
                            text.push_str(&format!("#EXTINF:4,\n#EXT-X-BYTERANGE:{SEG_LEN}\nmedia.mp4\n"));
                        }
                        text.push_str("#EXT-X-ENDLIST\n");
                        Response::builder()
                            .header("content-type", "application/vnd.apple.mpegurl")
                            .header("cache-control", "public, max-age=60")
                            .body(Body::from(text))
                            .unwrap()
                    }
                    "/media.mp4" => {
                        let range = headers
                            .get("range")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned();
                        *hits_c.lock().unwrap().entry(range.clone()).or_insert(0) += 1;
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        let total = media_data_c.len();
                        let Some(raw) = range.strip_prefix("bytes=") else {
                            return Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "video/mp4")
                                .header("etag", "\"br-v1\"")
                                .header("content-length", total)
                                .body(Body::from(media_data_c))
                                .unwrap();
                        };
                        let (s, e) = raw.split_once('-').unwrap();
                        let start: usize = s.parse().unwrap();
                        let end = e.parse::<usize>().unwrap().min(total - 1);
                        Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header("content-type", "video/mp4")
                            .header("etag", "\"br-v1\"")
                            .header("accept-ranges", "bytes")
                            .header("content-range", format!("bytes {start}-{end}/{total}"))
                            .header("content-length", end - start + 1)
                            .body(Body::from(media_data_c[start..=end].to_vec()))
                            .unwrap()
                    }
                    _ => Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Body::empty())
                        .unwrap(),
                }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let manager = setup_manager_with_id(
        &dir,
        "fixture.byterange",
        &format!("{base}/byterange.m3u8"),
        "hls",
    )
    .await;
    let media = manager
        .prepare_media(
            "fixture.byterange",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "br-play".into(),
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
    assert!(hits.lock().unwrap().is_empty(), "playlist fetch must trigger 0 range hits");
    let seg_url = playlist
        .lines()
        .find(|l| l.starts_with("http://"))
        .unwrap()
        .to_owned();

    let seg_range = |i: usize| {
        let start = INIT_LEN + i * SEG_LEN;
        (start, start + SEG_LEN - 1)
    };
    let (s0, e0) = seg_range(0);
    let r0 = client
        .get(&seg_url)
        .header("range", format!("bytes={s0}-{e0}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r0.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(r0.bytes().await.unwrap().as_ref(), &media_data[s0..=e0]);

    let init_key = format!("bytes=0-{}", INIT_LEN - 1);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if hits.lock().unwrap().get(&init_key).copied().unwrap_or(0) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("expected #EXT-X-MAP BYTERANGE init prefetch");

    for i in 1..=3 {
        let (s, e) = seg_range(i);
        let resp = client
            .get(&seg_url)
            .header("range", format!("bytes={s}-{e}"))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(resp.bytes().await.unwrap().as_ref(), &media_data[s..=e]);
    }
    let snapshot = hits.lock().unwrap().clone();
    assert_eq!(snapshot.get(&init_key).copied().unwrap_or(0), 1, "{snapshot:?}");
    for i in 0..=3 {
        let (s, e) = seg_range(i);
        let key = format!("bytes={s}-{e}");
        assert_eq!(snapshot.get(&key).copied().unwrap_or(0), 1, "expected 1 hit for {key}, got {snapshot:?}");
    }
    let status = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": media.session_id, "version": media.version}),
    )
    .await
    .unwrap();
    assert_eq!(status["enabled"], true, "{status}");
    assert_eq!(status["active"], true, "{status}");
    assert_eq!(status["mode"], "hlsByterange", "{status}");

    manager.sessions.release(&media.session_id);
    server.abort();
}

#[tokio::test]
async fn dash_segment_base_isolates_video_audio_and_reports_dash_mode() {
    use hghub_hpp::ipc::dispatch;
    #[cfg(feature = "builtin-proxy")]
    let _proxy = GLOBAL_PROXY_LOCK.read().await;

    const TRACK_SIZE: usize = 5 * 1024 * 1024;
    let video_data: Vec<u8> = (0..TRACK_SIZE).map(|i| ((i * 19 + 5) % 251) as u8).collect();
    let audio_data: Vec<u8> = (0..TRACK_SIZE).map(|i| ((i * 29 + 11) % 251) as u8).collect();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mpd = format!(
        r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT10S">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <Representation id="v1" bandwidth="1000000">
        <BaseURL>{base}/v.mp4</BaseURL>
        <SegmentBase indexRange="0-511"/>
      </Representation>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4">
      <Representation id="a1" bandwidth="128000">
        <BaseURL>{base}/a.mp4</BaseURL>
        <SegmentBase indexRange="0-511"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#
    );
    let video_c = video_data.clone();
    let audio_c = audio_data.clone();
    let app = Router::new().route(
        "/*path",
        get(move |uri: Uri, headers: HeaderMap| {
            let mpd = mpd.clone();
            let video_c = video_c.clone();
            let audio_c = audio_c.clone();
            async move {
                let data = match uri.path() {
                    "/base.mpd" => {
                        return Response::builder()
                            .header("content-type", "application/dash+xml")
                            .body(Body::from(mpd))
                            .unwrap();
                    }
                    "/v.mp4" => &video_c,
                    "/a.mp4" => &audio_c,
                    _ => {
                        return Response::builder()
                            .status(StatusCode::NOT_FOUND)
                            .body(Body::empty())
                            .unwrap();
                    }
                };
                let total = data.len();
                let range = headers
                    .get("range")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                let Some(raw) = range.strip_prefix("bytes=") else {
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "video/mp4")
                        .header("etag", "\"sb-v1\"")
                        .header("content-length", total)
                        .body(Body::from(data.clone()))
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
                    .header("etag", format!("\"sb-{}\"", uri.path()))
                    .header("accept-ranges", "bytes")
                    .header("content-range", format!("bytes {start}-{end}/{total}"))
                    .header("content-length", end - start + 1)
                    .body(Body::from(data[start..=end].to_vec()))
                    .unwrap()
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let manager = setup_manager_with_id(
        &dir,
        "fixture.dash-base",
        &format!("{base}/base.mpd"),
        "dash",
    )
    .await;
    let media = manager
        .prepare_media(
            "fixture.dash-base",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "dash-base".into(),
        )
        .await
        .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let manifest = client
        .get(&media.url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let base_urls: Vec<String> = manifest
        .split("<BaseURL>")
        .skip(1)
        .map(|s| s.split("</BaseURL>").next().unwrap().replace("&amp;", "&"))
        .collect();
    assert_eq!(base_urls.len(), 2, "{manifest}");

    let (v_resp, a_resp) = tokio::join!(
        client.get(&base_urls[0]).header("range", "bytes=0-").send(),
        client.get(&base_urls[1]).header("range", "bytes=0-").send(),
    );
    let v_bytes = v_resp.unwrap().bytes().await.unwrap();
    let a_bytes = a_resp.unwrap().bytes().await.unwrap();
    assert_eq!(v_bytes.as_ref(), video_data.as_slice());
    assert_eq!(a_bytes.as_ref(), audio_data.as_slice());

    let status = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": media.session_id, "version": media.version}),
    )
    .await
    .unwrap();
    assert_eq!(status["enabled"], true, "{status}");
    assert_eq!(status["active"], true, "{status}");
    assert_eq!(status["mode"], "dash", "{status}");

    manager.sessions.release(&media.session_id);
    server.abort();
}

#[tokio::test]
async fn dash_segment_list_and_template_prefetch() {
    use hghub_hpp::ipc::dispatch;
    #[cfg(feature = "builtin-proxy")]
    let _proxy = GLOBAL_PROXY_LOCK.read().await;

    const INIT_LEN: usize = 512;
    const SEG_LEN: usize = 64 * 1024;
    const LIST_SEGS: usize = 6;
    let all_data: Vec<u8> = (0..(INIT_LEN + SEG_LEN * LIST_SEGS))
        .map(|i| ((i * 13 + 9) % 251) as u8)
        .collect();
    let hits = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
    let hits_c = hits.clone();
    let all_c = all_data.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut seg_urls_xml = String::new();
    for i in 0..LIST_SEGS {
        let start = INIT_LEN + i * SEG_LEN;
        let end = start + SEG_LEN - 1;
        seg_urls_xml.push_str(&format!(
            r#"<SegmentURL media="all.mp4" mediaRange="{start}-{end}"/>"#
        ));
    }
    let list_mpd = format!(
        r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT24S">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <Representation id="v1" bandwidth="1000000">
        <SegmentList timescale="1" duration="4">
          <Initialization sourceURL="all.mp4" range="0-{}"/>
          {seg_urls_xml}
        </SegmentList>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#,
        INIT_LEN - 1
    );
    let tmpl_mpd = r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT24S">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <Representation id="v1" bandwidth="1000000">
        <SegmentTemplate timescale="1" duration="4" startNumber="1" initialization="t_init.mp4" media="t_seg$Number$.m4s"/>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#
        .to_owned();
    let app = Router::new().route(
        "/*path",
        get(move |uri: Uri, headers: HeaderMap| {
            let list_mpd = list_mpd.clone();
            let tmpl_mpd = tmpl_mpd.clone();
            let all_c = all_c.clone();
            let hits_c = hits_c.clone();
            async move {
                let path = uri.path().to_owned();
                if path == "/list.mpd" {
                    return Response::builder()
                        .header("content-type", "application/dash+xml")
                        .body(Body::from(list_mpd))
                        .unwrap();
                }
                if path == "/tmpl.mpd" {
                    return Response::builder()
                        .header("content-type", "application/dash+xml")
                        .body(Body::from(tmpl_mpd))
                        .unwrap();
                }
                if path == "/all.mp4" {
                    let range = headers
                        .get("range")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_owned();
                    *hits_c
                        .lock()
                        .unwrap()
                        .entry(format!("{path}#{range}"))
                        .or_insert(0) += 1;
                    tokio::time::sleep(Duration::from_millis(30)).await;
                    let total = all_c.len();
                    let raw = range.strip_prefix("bytes=").unwrap();
                    let (s, e) = raw.split_once('-').unwrap();
                    let start: usize = s.parse().unwrap();
                    let end = e.parse::<usize>().unwrap().min(total - 1);
                    return Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header("content-type", "video/mp4")
                        .header("etag", "\"list-v1\"")
                        .header("accept-ranges", "bytes")
                        .header("content-range", format!("bytes {start}-{end}/{total}"))
                        .header("content-length", end - start + 1)
                        .body(Body::from(all_c[start..=end].to_vec()))
                        .unwrap();
                }
                *hits_c.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
                tokio::time::sleep(Duration::from_millis(30)).await;
                let data = seg_bytes(path.trim_start_matches('/'));
                Response::builder()
                    .header("content-type", "video/mp4")
                    .header("content-length", data.len())
                    .header("cache-control", "public, max-age=60")
                    .body(Body::from(data))
                    .unwrap()
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. SegmentList with Initialization range + SegmentURL mediaRange.
    let dir = tempfile::tempdir().unwrap();
    let manager = setup_manager_with_id(
        &dir,
        "fixture.dash-list",
        &format!("{base}/list.mpd"),
        "dash",
    )
    .await;
    let list_media = manager
        .prepare_media(
            "fixture.dash-list",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "dash-list".into(),
        )
        .await
        .unwrap();
    let list_xml = client
        .get(&list_media.url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let list_slot_url = list_xml
        .split("media=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .replace("&amp;", "&");
    let seg0_s = INIT_LEN;
    let seg0_e = INIT_LEN + SEG_LEN - 1;
    let s0 = client
        .get(&list_slot_url)
        .header("range", format!("bytes={seg0_s}-{seg0_e}"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(s0.as_ref(), &all_data[seg0_s..=seg0_e]);
    let init_key = format!("/all.mp4#bytes=0-{}", INIT_LEN - 1);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if hits.lock().unwrap().get(&init_key).copied().unwrap_or(0) >= 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("SegmentList must prefetch Initialization range");
    for i in 1..=3 {
        let s = INIT_LEN + i * SEG_LEN;
        let e = s + SEG_LEN - 1;
        let bytes = client
            .get(&list_slot_url)
            .header("range", format!("bytes={s}-{e}"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(bytes.as_ref(), &all_data[s..=e]);
        assert_eq!(
            hits.lock()
                .unwrap()
                .get(&format!("/all.mp4#bytes={s}-{e}"))
                .copied()
                .unwrap_or(0),
            1
        );
    }
    let list_status = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": list_media.session_id, "version": list_media.version}),
    )
    .await
    .unwrap();
    assert_eq!(list_status["active"], true, "{list_status}");
    assert_eq!(list_status["mode"], "dash", "{list_status}");
    manager.sessions.release(&list_media.session_id);

    // 2. Finite SegmentTemplate ($Number$ with mediaPresentationDuration).
    let tmpl_source = format!(
        r#"
export const meta={{id:'fixture.dash-tmpl',name:'DashTmpl',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{media:{{
  getDetail({{id}}){{return {{id,title:id,playlists:[{{id:'main',episodes:[{{id:'one',index:1}}]}}]}};}},
  resolvePlayback(){{return {{streams:[{{url:'{base}/tmpl.mpd',format:'dash'}}]}};}}
}}}});
"#
    );
    assert_eq!(
        manager
            .import_code(tmpl_source, None, false)
            .await
            .unwrap()
            .status,
        "ready"
    );
    let tmpl_media = manager
        .prepare_media(
            "fixture.dash-tmpl",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "dash-tmpl".into(),
        )
        .await
        .unwrap();
    let tmpl_xml = client
        .get(&tmpl_media.url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let tmpl_pattern = tmpl_xml
        .split("media=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .replace("&amp;", "&");
    let t1 = client
        .get(tmpl_pattern.replace("$Number$", "1"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(t1.as_ref(), seg_bytes("t_seg1.m4s").as_slice());
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let h = hits.lock().unwrap();
            if h.get("/t_init.mp4").copied().unwrap_or(0) >= 1
                && h.get("/t_seg2.m4s").copied().unwrap_or(0) >= 1
            {
                break;
            }
            drop(h);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("SegmentTemplate must prefetch t_init.mp4 and t_seg2.m4s");
    let t2 = client
        .get(tmpl_pattern.replace("$Number$", "2"))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(t2.as_ref(), seg_bytes("t_seg2.m4s").as_slice());
    assert_eq!(hits.lock().unwrap().get("/t_seg2.m4s").copied().unwrap_or(0), 1);
    let tmpl_status = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": tmpl_media.session_id, "version": tmpl_media.version}),
    )
    .await
    .unwrap();
    assert_eq!(tmpl_status["active"], true, "{tmpl_status}");
    assert_eq!(tmpl_status["mode"], "dash", "{tmpl_status}");
    manager.sessions.release(&tmpl_media.session_id);
    server.abort();
}

#[tokio::test]
async fn article_open_input_and_inactive_reasons() {
    use hghub_hpp::ipc::dispatch;
    #[cfg(feature = "builtin-proxy")]
    let _proxy = GLOBAL_PROXY_LOCK.read().await;

    let big_data = mp4_bytes();
    let small_data = vec![0x42u8; 512 * 1024];
    let big_c = big_data.clone();
    let big_no_range = big_data.clone();
    let small_c = small_data.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().route(
        "/*path",
        get(move |uri: Uri, headers: HeaderMap| {
            let big_c = big_c.clone();
            let big_no_range = big_no_range.clone();
            let small_c = small_c.clone();
            async move {
                match uri.path() {
                    "/movie.mp4" => {
                        let total = big_c.len();
                        let range = headers
                            .get("range")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let Some(raw) = range.strip_prefix("bytes=") else {
                            return Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "video/mp4")
                                .header("content-length", total)
                                .body(Body::from(big_c))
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
                            .header("etag", "\"vod-v1\"")
                            .header("accept-ranges", "bytes")
                            .header("content-range", format!("bytes {start}-{end}/{total}"))
                            .header("content-length", end - start + 1)
                            .body(Body::from(big_c[start..=end].to_vec()))
                            .unwrap()
                    }
                    "/norange.mp4" => Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "video/mp4")
                        .header("content-length", big_no_range.len())
                        .body(Body::from(big_no_range))
                        .unwrap(),
                    "/small.mp4" => {
                        let total = small_c.len();
                        let range = headers
                            .get("range")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let Some(raw) = range.strip_prefix("bytes=") else {
                            return Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "video/mp4")
                                .header("content-length", total)
                                .body(Body::from(small_c))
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
                            .header("accept-ranges", "bytes")
                            .header("content-range", format!("bytes {start}-{end}/{total}"))
                            .header("content-length", end - start + 1)
                            .body(Body::from(small_c[start..=end].to_vec()))
                            .unwrap()
                    }
                    _ => Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Body::empty())
                        .unwrap(),
                }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. articles.getDetail VOD acceleration.
    let art_source = format!(
        r#"
export const meta={{id:'fixture.article',name:'Article',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{
  media:{{
    getDetail({{id}}){{return {{id,title:id,playlists:[{{id:'main',episodes:[{{id:'one',index:1}}]}}]}};}},
    resolvePlayback(){{return {{streams:[{{url:'{base}/movie.mp4',format:'progressive'}}]}};}}
  }},
  articles:{{
    list(){{return {{items:[]}};}},
    getDetail({{id}}){{return {{id,title:'Art',contentHtml:'<p>hi</p>',streams:[{{url:'{base}/movie.mp4',format:'progressive'}}]}};}}
  }}
}});
"#
    );
    assert_eq!(
        manager.import_code(art_source, None, false).await.unwrap().status,
        "ready"
    );
    let art_media = dispatch(
        &manager,
        "article.prepare".into(),
        json!({"id":"fixture.article","requestId":"art-1","args":{"articleId":"a1","reason":"play"}}),
    )
    .await
    .unwrap();
    let art_body = client
        .get(art_media["url"].as_str().unwrap())
        .header("range", "bytes=0-")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(art_body.as_ref(), big_data.as_slice());
    let art_status = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": art_media["sessionId"], "version": art_media["version"]}),
    )
    .await
    .unwrap();
    assert_eq!(art_status["active"], true, "{art_status}");
    assert_eq!(art_status["mode"], "progressive", "{art_status}");
    manager
        .sessions
        .release(art_media["sessionId"].as_str().unwrap());

    // 2. open_media_input VOD acceleration.
    let open_media = dispatch(
        &manager,
        "media.open_input".into(),
        json!({"url": format!("{base}/movie.mp4"), "requestId": "open-vod"}),
    )
    .await
    .unwrap();
    let open_body = client
        .get(open_media["url"].as_str().unwrap())
        .header("range", "bytes=0-")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(open_body.as_ref(), big_data.as_slice());
    let open_status = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": open_media["sessionId"], "version": open_media["version"]}),
    )
    .await
    .unwrap();
    assert_eq!(open_status["active"], true, "{open_status}");
    assert_eq!(open_status["mode"], "progressive", "{open_status}");
    manager
        .sessions
        .release(open_media["sessionId"].as_str().unwrap());

    // 3. Inactive reason: 200 OK non-Range response.
    let norange_src = format!(
        r#"
export const meta={{id:'fixture.norange',name:'NoRange',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{media:{{
  getDetail({{id}}){{return {{id,title:id,playlists:[{{id:'main',episodes:[{{id:'one',index:1}}]}}]}};}},
  resolvePlayback(){{return {{streams:[{{url:'{base}/norange.mp4',format:'progressive'}}]}};}}
}}}});
"#
    );
    assert_eq!(
        manager.import_code(norange_src, None, false).await.unwrap().status,
        "ready"
    );
    let nr_media = manager
        .prepare_media(
            "fixture.norange",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "nr".into(),
        )
        .await
        .unwrap();
    let nr_resp = client
        .get(&nr_media.url)
        .header("range", "bytes=0-")
        .send()
        .await
        .unwrap();
    assert_eq!(nr_resp.status(), StatusCode::OK);
    let _ = nr_resp.bytes().await.unwrap();
    let nr_status = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": nr_media.session_id, "version": nr_media.version}),
    )
    .await
    .unwrap();
    assert_eq!(nr_status["active"], false, "{nr_status}");
    assert_eq!(nr_status["reason"], "来源不支持 Range 分片请求", "{nr_status}");
    manager.sessions.release(&nr_media.session_id);

    // 4. Inactive reason: file < 4 MiB.
    let small_src = format!(
        r#"
export const meta={{id:'fixture.small',name:'Small',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{media:{{
  getDetail({{id}}){{return {{id,title:id,playlists:[{{id:'main',episodes:[{{id:'one',index:1}}]}}]}};}},
  resolvePlayback(){{return {{streams:[{{url:'{base}/small.mp4',format:'progressive'}}]}};}}
}}}});
"#
    );
    assert_eq!(
        manager.import_code(small_src, None, false).await.unwrap().status,
        "ready"
    );
    let sm_media = manager
        .prepare_media(
            "fixture.small",
            json!({"mediaId":"m","episodeId":"one","reason":"play"}),
            0,
            None,
            "sm".into(),
        )
        .await
        .unwrap();
    let sm_resp = client
        .get(&sm_media.url)
        .header("range", "bytes=0-")
        .send()
        .await
        .unwrap();
    assert_eq!(sm_resp.status(), StatusCode::PARTIAL_CONTENT);
    let _ = sm_resp.bytes().await.unwrap();
    let sm_status = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": sm_media.session_id, "version": sm_media.version}),
    )
    .await
    .unwrap();
    assert_eq!(sm_status["active"], false, "{sm_status}");
    assert_eq!(sm_status["reason"], "文件小于 4 MiB，未启用并发分片", "{sm_status}");
    manager.sessions.release(&sm_media.session_id);

    // 5. Inactive reason: live.resolve.
    let live_src = format!(
        r#"
export const meta={{id:'fixture.live-accel',name:'Live',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
export default hg=>({{live:{{
  getGroups(){{return [];}},
  listChannels(){{return {{items:[]}};}},
  resolve(){{return {{streams:[{{url:'{base}/movie.mp4',format:'progressive'}}]}};}}
}}}});
"#
    );
    assert_eq!(
        manager.import_code(live_src, None, false).await.unwrap().status,
        "ready"
    );
    let live_media = dispatch(
        &manager,
        "live.prepare".into(),
        json!({"id":"fixture.live-accel","requestId":"lv-1","args":{"channelId":"ch1","reason":"play"}}),
    )
    .await
    .unwrap();
    let live_status = dispatch(
        &manager,
        "media.acceleration.status".into(),
        json!({"sessionId": live_media["sessionId"], "version": live_media["version"]}),
    )
    .await
    .unwrap();
    assert_eq!(live_status["active"], false, "{live_status}");
    assert_eq!(live_status["reason"], "直播流未启用多连接加速", "{live_status}");
    manager
        .sessions
        .release(live_media["sessionId"].as_str().unwrap());
    server.abort();
}
