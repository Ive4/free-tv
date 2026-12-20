use axum::{
    http::{StatusCode, Uri},
    response::{IntoResponse, Redirect},
    Router,
};
use hghub_hpp::{ipc::dispatch, proxy, PluginManager};
use serde_json::json;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::net::TcpListener;

static PROXY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn redirect_connection_failover_works_without_http_retries() {
    let _proxy_guard = PROXY_LOCK.lock().await;
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let failed = format!("http://{}/target", dead.local_addr().unwrap());
    let retry_dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let retry_url = format!("http://{}/retry", retry_dead.local_addr().unwrap());
    let playlist_dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let playlist_url = format!("http://{}/stream.m3u8", playlist_dead.local_addr().unwrap());
    drop((retry_dead, playlist_dead));
    drop(dead);
    let trace = Arc::new(AtomicUsize::new(0));
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/start", origin.local_addr().unwrap());
    let segment_url = format!("http://{}/segment.ts", origin.local_addr().unwrap());
    let request_trace = trace.clone();
    let origin_task = tokio::spawn(async move {
        axum::serve(
            origin,
            Router::new().fallback(move |uri: Uri| {
                if uri.path() == "/segment.ts" {
                    return std::future::ready(StatusCode::FORBIDDEN.into_response());
                }
                request_trace.fetch_add(1, Ordering::SeqCst);
                std::future::ready(Redirect::temporary(&failed).into_response())
            }),
        )
        .await
        .unwrap();
    });
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", server.local_addr().unwrap());
    let upstream_retries = Arc::new(AtomicUsize::new(0));
    let counted_retries = upstream_retries.clone();
    let proxy_task = tokio::spawn(async move {
        axum::serve(server, Router::new().fallback(move |uri: Uri| {
            let response = match uri.path() {
                "/target" => "via proxy".into_response(),
                "/retry" if counted_retries.fetch_add(1, Ordering::SeqCst) == 0 => StatusCode::BAD_GATEWAY.into_response(),
                "/retry" => "retry stayed on proxy".into_response(),
                "/stream.m3u8" => format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\n{segment_url}\n#EXT-X-ENDLIST\n").into_response(),
                "/segment.ts" => "via playlist proxy".into_response(),
                other => panic!("unexpected proxy target: {other}"),
            };
            std::future::ready(response)
        })).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"custom","policy":"auto","url":proxy_url}),
    )
    .await
    .unwrap();
    let code = format!(
        "export const meta = {{id:'fixture.auto',name:'Fixture',version:'1.0.0',protocol:1,allowInsecureHttp:true}}; export default hg => ({{media:{{getDetail(){{}},resolvePlayback(){{return {{streams:[{{url:'{playlist_url}',format:'hls'}}]}};}}}},search:{{async search({{query}}){{const retry=query==='retry';const r=await hg.http.fetch({{url:retry?'{retry_url}':'{url}',retry:retry?1:0,cache:{{ttlSec:0}}}});return {{items:[{{id:'item',title:r.data}}]}};}}}}}});"
    );
    manager.import_code(code, None, false).await.unwrap();
    let response = manager
        .call(
            "fixture.auto",
            "search.search",
            json!({"query":"auto"}),
            "probe".into(),
        )
        .await
        .unwrap();
    assert_eq!(response["items"][0]["title"], "via proxy");
    assert_eq!(trace.load(Ordering::SeqCst), 1);
    let retried = manager
        .call(
            "fixture.auto",
            "search.search",
            json!({"query":"retry"}),
            "retry".into(),
        )
        .await
        .unwrap();
    assert_eq!(retried["items"][0]["title"], "retry stayed on proxy");
    assert_eq!(upstream_retries.load(Ordering::SeqCst), 2);

    let media = manager
        .prepare_media(
            "fixture.auto",
            json!({"mediaId":"video","playlistId":"main","episodeId":"1","reason":"play"}),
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
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    let segment = playlist
        .lines()
        .find(|line| line.starts_with("http://"))
        .unwrap();
    assert_eq!(
        client
            .get(segment)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "via playlist proxy"
    );
    origin_task.abort();
    proxy_task.abort();
}

#[tokio::test]
async fn auto_proxy_caches_http_playlists_and_video_by_egress() {
    use axum::{body::Body, http::HeaderMap};
    let _proxy_guard = PROXY_LOCK.lock().await;

    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_base = format!("http://{}", dead.local_addr().unwrap());
    drop(dead);

    let direct_hits = Arc::new(AtomicUsize::new(0));
    let direct_counter = direct_hits.clone();
    let direct_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let direct_base = format!("http://{}", direct_listener.local_addr().unwrap());
    let direct_task = tokio::spawn(async move {
        axum::serve(
            direct_listener,
            Router::new().fallback(move |uri: Uri| {
                let direct_counter = direct_counter.clone();
                async move {
                    if uri.path() == "/direct.json" {
                        direct_counter.fetch_add(1, Ordering::SeqCst);
                        return axum::http::Response::builder()
                            .status(StatusCode::OK)
                            .header("cache-control", "public, max-age=60")
                            .body(Body::from("direct-ok"))
                            .unwrap();
                    }
                    axum::http::Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Body::empty())
                        .unwrap()
                }
            }),
        )
        .await
        .unwrap();
    });

    let p1_api = Arc::new(AtomicUsize::new(0));
    let p1_direct = Arc::new(AtomicUsize::new(0));
    let p1_hls = Arc::new(AtomicUsize::new(0));
    let p1_mp4 = Arc::new(AtomicUsize::new(0));
    let mp4_bytes: Vec<u8> = (0..128).map(|i| (i % 97) as u8).collect();
    let p1_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p1_url = format!("http://{}", p1_listener.local_addr().unwrap());
    let p1_task = {
        let (api_c, dir_c, hls_c, mp4_c, mp4) = (
            p1_api.clone(),
            p1_direct.clone(),
            p1_hls.clone(),
            p1_mp4.clone(),
            mp4_bytes.clone(),
        );
        tokio::spawn(async move {
            axum::serve(
                p1_listener,
                Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
                    let (api_c, dir_c, hls_c, mp4_c, mp4) = (
                        api_c.clone(),
                        dir_c.clone(),
                        hls_c.clone(),
                        mp4_c.clone(),
                        mp4.clone(),
                    );
                    async move {
                        match uri.path() {
                            "/auto.json" => {
                                api_c.fetch_add(1, Ordering::SeqCst);
                                axum::http::Response::builder()
                                    .status(StatusCode::OK)
                                    .header("cache-control", "public, max-age=60")
                                    .body(Body::from("p1-auto"))
                                    .unwrap()
                            }
                            "/direct.json" => {
                                dir_c.fetch_add(1, Ordering::SeqCst);
                                axum::http::Response::builder()
                                    .status(StatusCode::OK)
                                    .header("cache-control", "public, max-age=60")
                                    .body(Body::from("p1-override"))
                                    .unwrap()
                            }
                            "/auto.m3u8" => {
                                hls_c.fetch_add(1, Ordering::SeqCst);
                                axum::http::Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/vnd.apple.mpegurl")
                                    .header("cache-control", "public, max-age=60")
                                    .body(Body::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nseg.ts\n#EXT-X-ENDLIST\n"))
                                    .unwrap()
                            }
                            "/seg.ts" => axum::http::Response::builder()
                                .status(StatusCode::OK)
                                .header("cache-control", "public, max-age=60")
                                .body(Body::from("p1-seg"))
                                .unwrap(),
                            "/auto.mp4" => {
                                mp4_c.fetch_add(1, Ordering::SeqCst);
                                assert!(headers.contains_key("range"));
                                axum::http::Response::builder()
                                    .status(StatusCode::PARTIAL_CONTENT)
                                    .header("content-type", "video/mp4")
                                    .header("content-range", "bytes 0-127/128")
                                    .header("content-length", "128")
                                    .header("etag", "\"p1-v1\"")
                                    .header("cache-control", "public, max-age=60")
                                    .body(Body::from(mp4))
                                    .unwrap()
                            }
                            other => panic!("unexpected p1 path: {other}"),
                        }
                    }
                }),
            )
            .await
            .unwrap();
        })
    };

    let p2_api = Arc::new(AtomicUsize::new(0));
    let p2_hls = Arc::new(AtomicUsize::new(0));
    let p2_mp4 = Arc::new(AtomicUsize::new(0));
    let p2_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p2_url = format!("http://{}", p2_listener.local_addr().unwrap());
    let p2_task = {
        let (api_c, hls_c, mp4_c, mp4) = (p2_api.clone(), p2_hls.clone(), p2_mp4.clone(), mp4_bytes.clone());
        tokio::spawn(async move {
            axum::serve(
                p2_listener,
                Router::new().fallback(move |uri: Uri| {
                    let (api_c, hls_c, mp4_c, mp4) = (api_c.clone(), hls_c.clone(), mp4_c.clone(), mp4.clone());
                    async move {
                        match uri.path() {
                            "/auto.json" => {
                                api_c.fetch_add(1, Ordering::SeqCst);
                                axum::http::Response::builder()
                                    .status(StatusCode::OK)
                                    .header("cache-control", "public, max-age=60")
                                    .body(Body::from("p2-auto"))
                                    .unwrap()
                            }
                            "/auto.m3u8" => {
                                hls_c.fetch_add(1, Ordering::SeqCst);
                                axum::http::Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/vnd.apple.mpegurl")
                                    .header("cache-control", "public, max-age=60")
                                    .body(Body::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\nseg.ts\n#EXT-X-ENDLIST\n"))
                                    .unwrap()
                            }
                            "/auto.mp4" => {
                                mp4_c.fetch_add(1, Ordering::SeqCst);
                                axum::http::Response::builder()
                                    .status(StatusCode::PARTIAL_CONTENT)
                                    .header("content-type", "video/mp4")
                                    .header("content-range", "bytes 0-127/128")
                                    .header("content-length", "128")
                                    .header("etag", "\"p2-v1\"")
                                    .header("cache-control", "public, max-age=60")
                                    .body(Body::from(mp4))
                                    .unwrap()
                            }
                            other => panic!("unexpected p2 path: {other}"),
                        }
                    }
                }),
            )
            .await
            .unwrap();
        })
    };

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"custom","policy":"auto","url":p1_url}),
    )
    .await
    .unwrap();
    let code = format!(
        "export const meta={{id:'fixture.cache',name:'Cache',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
        export default hg=>({{
          media:{{
            getDetail(){{}},
            resolvePlayback({{episodeId}}){{
              if (episodeId==='hls') return {{streams:[{{url:'{dead_base}/auto.m3u8',format:'hls'}}]}};
              return {{streams:[{{url:'{dead_base}/auto.mp4',format:'progressive'}}]}};
            }}
          }},
          search:{{
            async search({{query}}){{
              const url = query==='direct' ? '{direct_base}/direct.json' : '{dead_base}/auto.json';
              const r = await hg.http.fetch({{url, cache:{{ttlSec:60}}}});
              return {{items:[{{id: r.fromCache ? 'hit' : 'miss', title: r.data}}]}};
            }}
          }}
        }});"
    );
    manager.import_code(code, None, false).await.unwrap();

    // Direct egress on auto caches HTTP response and reports cache usage.
    let d1 = manager.call("fixture.cache", "search.search", json!({"query":"direct"}), "d1".into()).await.unwrap();
    assert_eq!(d1["items"][0]["id"], "miss");
    assert_eq!(d1["items"][0]["title"], "direct-ok");
    let d2 = manager.call("fixture.cache", "search.search", json!({"query":"direct"}), "d2".into()).await.unwrap();
    assert_eq!(d2["items"][0]["id"], "hit");
    assert_eq!(direct_hits.load(Ordering::SeqCst), 1);

    // Dead origin fails over to proxy1 under auto and caches HTTP response by proxy1 egress.
    let a1 = manager.call("fixture.cache", "search.search", json!({"query":"auto"}), "a1".into()).await.unwrap();
    assert_eq!(a1["items"][0]["id"], "miss");
    assert_eq!(a1["items"][0]["title"], "p1-auto");
    let a2 = manager.call("fixture.cache", "search.search", json!({"query":"auto"}), "a2".into()).await.unwrap();
    assert_eq!(a2["items"][0]["id"], "hit");
    assert_eq!(p1_api.load(Ordering::SeqCst), 1);
    let cache_state = dispatch(&manager, "cache.state".into(), json!({})).await.unwrap();
    assert!(cache_state["http"]["usedBytes"].as_u64().is_some_and(|n| n > 0));

    // HLS playlist and MP4 disk cache are active under remembered auto->proxy1 egress across sessions.
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let hls1 = manager
        .prepare_media("fixture.cache", json!({"mediaId":"v","playlistId":"main","episodeId":"hls","reason":"play"}), 0, None, "h1".into())
        .await
        .unwrap();
    let _ = client.get(&hls1.url).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    let hls2 = manager
        .prepare_media("fixture.cache", json!({"mediaId":"v","playlistId":"main","episodeId":"hls","reason":"play"}), 0, None, "h2".into())
        .await
        .unwrap();
    let _ = client.get(&hls2.url).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    assert_eq!(p1_hls.load(Ordering::SeqCst), 1);

    let mp4_1 = manager
        .prepare_media("fixture.cache", json!({"mediaId":"v","playlistId":"main","episodeId":"mp4","reason":"play"}), 0, None, "m1".into())
        .await
        .unwrap();
    let res1 = client.get(&mp4_1.url).header("range", "bytes=0-").send().await.unwrap();
    assert_eq!(res1.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(res1.bytes().await.unwrap().len(), 128);
    let cache_state = dispatch(&manager, "cache.state".into(), json!({})).await.unwrap();
    assert!(cache_state["video"]["usedBytes"].as_u64().is_some_and(|n| n > 0));
    let mp4_2 = manager
        .prepare_media("fixture.cache", json!({"mediaId":"v","playlistId":"main","episodeId":"mp4","reason":"play"}), 0, None, "m2".into())
        .await
        .unwrap();
    let res2 = client.get(&mp4_2.url).header("range", "bytes=0-").send().await.unwrap();
    assert_eq!(res2.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(res2.bytes().await.unwrap().len(), 128);
    assert_eq!(p1_mp4.load(Ordering::SeqCst), 1);

    // Switching explicit policy to proxy prevents reusing the direct HTTP cache entry.
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"custom","policy":"proxy","url":p1_url}),
    )
    .await
    .unwrap();
    let d3 = manager.call("fixture.cache", "search.search", json!({"query":"direct"}), "d3".into()).await.unwrap();
    assert_eq!(d3["items"][0]["id"], "miss");
    assert_eq!(d3["items"][0]["title"], "p1-override");
    assert_eq!(p1_direct.load(Ordering::SeqCst), 1);

    // Switching auto to proxy2 isolates HTTP, HLS playlist, and video disk caches by egress.
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"custom","policy":"auto","url":p2_url}),
    )
    .await
    .unwrap();
    let a3 = manager.call("fixture.cache", "search.search", json!({"query":"auto"}), "a3".into()).await.unwrap();
    assert_eq!(a3["items"][0]["id"], "miss");
    assert_eq!(a3["items"][0]["title"], "p2-auto");
    assert_eq!(p2_api.load(Ordering::SeqCst), 1);
    let hls3 = manager
        .prepare_media("fixture.cache", json!({"mediaId":"v","playlistId":"main","episodeId":"hls","reason":"play"}), 0, None, "h3".into())
        .await
        .unwrap();
    let _ = client.get(&hls3.url).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    assert_eq!(p2_hls.load(Ordering::SeqCst), 1);
    let mp4_3 = manager
        .prepare_media("fixture.cache", json!({"mediaId":"v","playlistId":"main","episodeId":"mp4","reason":"play"}), 0, None, "m3".into())
        .await
        .unwrap();
    let res3 = client.get(&mp4_3.url).header("range", "bytes=0-").send().await.unwrap();
    assert_eq!(res3.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(res3.bytes().await.unwrap().len(), 128);
    assert_eq!(p2_mp4.load(Ordering::SeqCst), 1);

    direct_task.abort();
    p1_task.abort();
    p2_task.abort();
}

#[tokio::test]
async fn session_foreground_ring_cache_serves_hls_and_mp4_after_park_and_reactivate() {
    use axum::{body::Body, http::HeaderMap};
    use std::sync::Mutex;
    let _proxy_guard = PROXY_LOCK.lock().await;

    const MP4_LEN: usize = 2 * 1024 * 1024 + 4096;
    let mp4_body: Arc<Vec<u8>> = Arc::new((0..MP4_LEN).map(|i| (i % 251) as u8).collect());
    let hls_hits = Arc::new(AtomicUsize::new(0));
    let key_hits = Arc::new(AtomicUsize::new(0));
    let seg_hits = Arc::new(AtomicUsize::new(0));
    let mp4_ranges: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let key_bytes = [0x11u8; 16];
    let server_task = {
        let (mp4_body, hls_hits, key_hits, seg_hits, mp4_ranges) = (
            mp4_body.clone(),
            hls_hits.clone(),
            key_hits.clone(),
            seg_hits.clone(),
            mp4_ranges.clone(),
        );
        tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
                    let (mp4_body, hls_hits, key_hits, seg_hits, mp4_ranges) = (
                        mp4_body.clone(),
                        hls_hits.clone(),
                        key_hits.clone(),
                        seg_hits.clone(),
                        mp4_ranges.clone(),
                    );
                    async move {
                        match uri.path() {
                            "/signed.m3u8" => {
                                hls_hits.fetch_add(1, Ordering::SeqCst);
                                axum::http::Response::builder()
                                    .status(StatusCode::OK)
                                    .header("content-type", "application/vnd.apple.mpegurl")
                                    .header("cache-control", "no-store")
                                    .body(Body::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-KEY:METHOD=AES-128,URI=\"/key.bin?token=abc\",IV=0x00000000000000000000000000000001\n#EXTINF:4,\n/seg.ts?token=abc\n#EXT-X-ENDLIST\n"))
                                    .unwrap()
                            }
                            "/key.bin" => {
                                key_hits.fetch_add(1, Ordering::SeqCst);
                                axum::http::Response::builder()
                                    .status(StatusCode::OK)
                                    .header("cache-control", "no-store")
                                    .body(Body::from(key_bytes.to_vec()))
                                    .unwrap()
                            }
                            "/seg.ts" => {
                                seg_hits.fetch_add(1, Ordering::SeqCst);
                                axum::http::Response::builder()
                                    .status(StatusCode::OK)
                                    .header("cache-control", "no-store")
                                    .body(Body::from("segment-bytes-ok"))
                                    .unwrap()
                            }
                            "/video.mp4" => {
                                let raw_range = headers
                                    .get("range")
                                    .and_then(|v| v.to_str().ok())
                                    .unwrap_or("")
                                    .to_owned();
                                mp4_ranges.lock().unwrap().push(raw_range.clone());
                                let spec = raw_range.strip_prefix("bytes=").unwrap();
                                let (start_str, end_str) = spec.split_once('-').unwrap();
                                let start: usize = start_str.parse().unwrap();
                                let end = if end_str.is_empty() {
                                    MP4_LEN - 1
                                } else {
                                    end_str.parse::<usize>().unwrap().min(MP4_LEN - 1)
                                };
                                let slice = mp4_body[start..=end].to_vec();
                                axum::http::Response::builder()
                                    .status(StatusCode::PARTIAL_CONTENT)
                                    .header("content-range", format!("bytes {start}-{end}/{MP4_LEN}"))
                                    .header("content-length", slice.len().to_string())
                                    .header("etag", "\"mp4-v1\"")
                                    .header("cache-control", "no-store")
                                    .body(Body::from(slice))
                                    .unwrap()
                            }
                            other => panic!("unexpected path: {other}"),
                        }
                    }
                }),
            )
            .await
            .unwrap();
        })
    };

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"system","policy":"direct"}),
    )
    .await
    .unwrap();
    let code = format!(
        "export const meta={{id:'fixture.ring',name:'Ring',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
        export default ()=>({{
          media:{{
            getDetail(){{}},
            resolvePlayback({{episodeId}}){{
              const now=Date.now();
              if (episodeId==='hls') return {{expiresAt: now+600_000, streams:[{{url:'{base}/signed.m3u8?token=abc',format:'hls'}}]}};
              if (episodeId==='expiring') return {{expiresAt: now+4_000, streams:[{{url:'{base}/video.mp4?token=abc',format:'progressive'}}]}};
              return {{expiresAt: now+600_000, streams:[{{url:'{base}/video.mp4?token=abc',format:'progressive'}}]}};
            }}
          }}
        }});"
    );
    manager.import_code(code, None, false).await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Expiring signed VOD HLS: foreground fetches are captured into Session.cache.
    let hls = manager
        .prepare_media("fixture.ring", json!({"mediaId":"v","playlistId":"main","episodeId":"hls","reason":"play"}), 0, None, "r-hls".into())
        .await
        .unwrap();
    dispatch(&manager, "media.activity".into(), json!({"sessionId":hls.session_id,"version":hls.version,"playing":true})).await.unwrap();
    assert!(manager.sessions.has_playback());
    let playlist = client.get(&hls.url).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    let key_url = playlist
        .lines()
        .find_map(|line| line.split("URI=\"").nth(1)?.split('"').next())
        .unwrap()
        .to_owned();
    let seg_url = playlist.lines().find(|line| line.starts_with("http://")).unwrap().to_owned();
    assert_eq!(client.get(&key_url).send().await.unwrap().bytes().await.unwrap().as_ref(), &key_bytes);
    assert_eq!(client.get(&seg_url).send().await.unwrap().text().await.unwrap(), "segment-bytes-ok");
    assert_eq!((hls_hits.load(Ordering::SeqCst), key_hits.load(Ordering::SeqCst), seg_hits.load(Ordering::SeqCst)), (1, 1, 1));

    // Park (playing: false -> !has_playback()), reactivate, and verify zero upstream hits.
    dispatch(&manager, "media.activity".into(), json!({"sessionId":hls.session_id,"version":hls.version,"playing":false})).await.unwrap();
    assert!(!manager.sessions.has_playback());
    dispatch(&manager, "media.activity".into(), json!({"sessionId":hls.session_id,"version":hls.version,"playing":true})).await.unwrap();
    assert!(manager.sessions.has_playback());
    assert_eq!(client.get(&hls.url).send().await.unwrap().text().await.unwrap(), playlist);
    assert_eq!(client.get(&key_url).send().await.unwrap().bytes().await.unwrap().as_ref(), &key_bytes);
    assert_eq!(client.get(&seg_url).send().await.unwrap().text().await.unwrap(), "segment-bytes-ok");
    assert_eq!((hls_hits.load(Ordering::SeqCst), key_hits.load(Ordering::SeqCst), seg_hits.load(Ordering::SeqCst)), (1, 1, 1));

    // Cache-Control: no-cache bypasses preload::cached and re-hits upstream.
    let _ = client.get(&hls.url).header("cache-control", "no-cache").send().await.unwrap().error_for_status().unwrap();
    assert_eq!(hls_hits.load(Ordering::SeqCst), 2);
    dispatch(&manager, "media.release".into(), json!({"sessionId":hls.session_id})).await.unwrap();

    // 2. Expiring MP4: start prefix & seek range cached, tail beyond 2 MiB splices upstream.
    let mp4 = manager
        .prepare_media("fixture.ring", json!({"mediaId":"v","playlistId":"main","episodeId":"mp4","reason":"play"}), 0, None, "r-mp4".into())
        .await
        .unwrap();
    dispatch(&manager, "media.activity".into(), json!({"sessionId":mp4.session_id,"version":mp4.version,"playing":true})).await.unwrap();
    let full = client.get(&mp4.url).header("range", "bytes=0-").send().await.unwrap().bytes().await.unwrap();
    assert_eq!(full.as_ref(), mp4_body.as_slice());
    let seek = client.get(&mp4.url).header("range", "bytes=2100000-").send().await.unwrap().bytes().await.unwrap();
    assert_eq!(seek.as_ref(), &mp4_body[2100000..]);
    assert_eq!(mp4_ranges.lock().unwrap().len(), 2);

    dispatch(&manager, "media.activity".into(), json!({"sessionId":mp4.session_id,"version":mp4.version,"playing":false})).await.unwrap();
    assert!(!manager.sessions.has_playback());
    dispatch(&manager, "media.activity".into(), json!({"sessionId":mp4.session_id,"version":mp4.version,"playing":true})).await.unwrap();

    let head = client.get(&mp4.url).header("range", "bytes=0-1048575").send().await.unwrap().bytes().await.unwrap();
    assert_eq!(head.as_ref(), &mp4_body[..1048576]);
    let seek_cached = client.get(&mp4.url).header("range", "bytes=2100000-2100100").send().await.unwrap().bytes().await.unwrap();
    assert_eq!(seek_cached.as_ref(), &mp4_body[2100000..=2100100]);
    assert_eq!(mp4_ranges.lock().unwrap().len(), 2);

    let spliced = client.get(&mp4.url).header("range", "bytes=0-").send().await.unwrap().bytes().await.unwrap();
    assert_eq!(spliced.as_ref(), mp4_body.as_slice());
    let ranges = mp4_ranges.lock().unwrap().clone();
    assert_eq!(ranges.len(), 3);
    assert_eq!(ranges[2], format!("bytes=2097152-{}", MP4_LEN - 1));

    // 3. media.activity(playing: true) validation errors: wrong version, released, near-expiry.
    let bad_ver = dispatch(&manager, "media.activity".into(), json!({"sessionId":mp4.session_id,"version":mp4.version + 99,"playing":true})).await;
    assert!(bad_ver.is_err());
    dispatch(&manager, "media.release".into(), json!({"sessionId":mp4.session_id})).await.unwrap();
    let released_err = dispatch(&manager, "media.activity".into(), json!({"sessionId":mp4.session_id,"version":mp4.version,"playing":true})).await;
    assert!(released_err.is_err());

    let expiring = manager
        .prepare_media("fixture.ring", json!({"mediaId":"v","playlistId":"main","episodeId":"expiring","reason":"play"}), 0, None, "r-exp".into())
        .await
        .unwrap();
    let expiring_err = dispatch(&manager, "media.activity".into(), json!({"sessionId":expiring.session_id,"version":expiring.version,"playing":true})).await;
    assert!(expiring_err.is_err());

    server_task.abort();
}

#[tokio::test]
async fn auto_proxy_content_snapshots_survive_restart_and_isolate_proxy_changes() {
    use axum::body::Body;
    let _proxy_guard = PROXY_LOCK.lock().await;

    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_base = format!("http://{}", dead.local_addr().unwrap());
    drop(dead);

    let p1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p1_url = format!("http://{}", p1.local_addr().unwrap());
    let p1_task = tokio::spawn(async move {
        axum::serve(
            p1,
            Router::new().fallback(|uri: Uri| async move {
                let body = match uri.path() {
                    "/search.json" => r#"{"title":"代理一搜索"}"#,
                    "/detail.json" => r#"{"title":"代理一详情"}"#,
                    other => panic!("unexpected proxy1 request: {other}"),
                };
                axum::http::Response::builder()
                    .status(StatusCode::OK)
                    .header("cache-control", "public, max-age=60")
                    .body(Body::from(body))
                    .unwrap()
            }),
        )
        .await
        .unwrap();
    });

    let p2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p2_url = format!("http://{}", p2.local_addr().unwrap());
    let p2_task = tokio::spawn(async move {
        axum::serve(
            p2,
            Router::new().fallback(|_: Uri| async move { axum::http::Response::new(Body::from("{}")) }),
        )
        .await
        .unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let open = || {
        proxy::bind(dir.path());
        Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap())
    };
    let manager = open();
    dispatch(&manager, "proxy.set".into(), json!({"source":"custom","policy":"auto","url":p1_url})).await.unwrap();
    let code = format!(
        "export const meta={{id:'fixture.auto-snap',name:'AutoSnap',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
        export default hg=>({{
          search:{{async search({{query}}){{const r=await hg.http.fetch({{url:'{dead_base}/search.json'}});return {{items:[{{id:'i1',title:JSON.parse(r.data).title}}]}};}}}},
          media:{{async getDetail({{id}}){{const r=await hg.http.fetch({{url:'{dead_base}/detail.json'}});return {{id,title:JSON.parse(r.data).title,playlists:[{{id:'main',episodes:[{{id:'ep1',index:1}}]}}]}};}},resolvePlayback(){{return {{streams:[]}};}}}}
        }});"
    );
    manager.import_code(code, None, false).await.unwrap();

    for (method, args) in [
        ("media.getDetail", json!({"id":"d1"})),
        ("search.search", json!({"query":"q","filters":{},"limit":40})),
    ] {
        dispatch(
            &manager,
            "call".into(),
            json!({"id":"fixture.auto-snap","method":method,"args":args,"requestId":format!("req-{method}"),"saveSnapshot":true}),
        )
        .await
        .unwrap();
    }

    drop(manager);
    let restarted = open();

    let detail = dispatch(&restarted, "content.snapshot".into(), json!({"id":"fixture.auto-snap","method":"media.getDetail","args":{"id":"d1"},"withMeta":true})).await.unwrap();
    assert_eq!(detail["fresh"], true);
    assert_eq!(detail["value"]["title"], "代理一详情");

    let search = dispatch(&restarted, "content.snapshot".into(), json!({"id":"fixture.auto-snap","method":"search.search","args":{"query":"q","filters":{},"limit":40},"withMeta":true})).await.unwrap();
    assert_eq!(search["fresh"], true);
    assert_eq!(search["value"]["items"][0]["title"], "代理一搜索");

    // Changing proxy URL isolates persistent snapshot scope.
    dispatch(&restarted, "proxy.set".into(), json!({"source":"custom","policy":"auto","url":p2_url})).await.unwrap();
    assert_eq!(dispatch(&restarted, "content.snapshot".into(), json!({"id":"fixture.auto-snap","method":"media.getDetail","args":{"id":"d1"},"withMeta":true})).await.unwrap(), serde_json::Value::Null);
    assert_eq!(dispatch(&restarted, "content.snapshot".into(), json!({"id":"fixture.auto-snap","method":"search.search","args":{"query":"q","filters":{},"limit":40},"withMeta":true})).await.unwrap(), serde_json::Value::Null);

    p1_task.abort();
    p2_task.abort();
}

#[tokio::test]
async fn evicts_lru_parked_vod_session_past_capacity_without_rate_limiting() {
    use axum::body::Body;
    let _proxy_guard = PROXY_LOCK.lock().await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server_task = tokio::spawn(async move {
        axum::serve(
            listener,
            Router::new().fallback(|uri: Uri| async move {
                match uri.path() {
                    "/seg.ts" => axum::http::Response::new(Body::from("ok")),
                    _ => axum::http::Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/vnd.apple.mpegurl")
                        .body(Body::from("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\n/seg.ts\n#EXT-X-ENDLIST\n"))
                        .unwrap(),
                }
            }),
        )
        .await
        .unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    dispatch(&manager, "proxy.set".into(), json!({"source":"system","policy":"direct"})).await.unwrap();
    let code = format!(
        "export const meta={{id:'fixture.sessions',name:'Sessions',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
        export default ()=>({{media:{{getDetail(){{}},resolvePlayback({{episodeId}}){{return {{streams:[{{url:'{base}/'+episodeId+'.m3u8',format:'hls'}}]}};}}}}}});"
    );
    manager.import_code(code, None, false).await.unwrap();

    let prep = |ep: &str| {
        let mgr = manager.clone();
        let ep = ep.to_owned();
        async move {
            mgr.prepare_media(
                "fixture.sessions",
                json!({"mediaId":"v","playlistId":"main","episodeId":ep,"reason":"play"}),
                0,
                None,
                format!("req-{ep}"),
            )
            .await
            .unwrap()
        }
    };

    // 1 active session (oldest created) + 63 parked sessions = 64 capacity.
    let active = prep("active").await;
    dispatch(&manager, "media.activity".into(), json!({"sessionId":active.session_id,"version":active.version,"playing":true})).await.unwrap();
    let mut parked = Vec::new();
    for i in 0..63 {
        let s = prep(&format!("p-{i}")).await;
        dispatch(&manager, "media.activity".into(), json!({"sessionId":s.session_id,"version":s.version,"playing":false})).await.unwrap();
        parked.push(s);
    }

    // Touch p-0 so it becomes newer than p-1; p-1 is now the LRU parked VOD session.
    dispatch(&manager, "media.activity".into(), json!({"sessionId":parked[0].session_id,"version":parked[0].version,"playing":true})).await.unwrap();
    dispatch(&manager, "media.activity".into(), json!({"sessionId":parked[0].session_id,"version":parked[0].version,"playing":false})).await.unwrap();

    // 65th session succeeds without RATE_LIMITED by evicting p-1.
    let extra = prep("extra").await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    assert!(dispatch(&manager, "media.activity".into(), json!({"sessionId":parked[1].session_id,"version":parked[1].version,"playing":true})).await.is_err());
    assert_eq!(client.get(&parked[1].url).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert!(dispatch(&manager, "media.activity".into(), json!({"sessionId":active.session_id,"version":active.version,"playing":true})).await.is_ok());
    assert!(dispatch(&manager, "media.activity".into(), json!({"sessionId":parked[0].session_id,"version":parked[0].version,"playing":true})).await.is_ok());
    assert!(dispatch(&manager, "media.activity".into(), json!({"sessionId":extra.session_id,"version":extra.version,"playing":true})).await.is_ok());

    server_task.abort();
}

#[tokio::test]
async fn auto_switches_to_proxy_when_direct_drops_after_tcp_connect_or_fails_tls() {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let _proxy_guard = PROXY_LOCK.lock().await;

    let drop_hits = Arc::new(AtomicUsize::new(0));
    let drop_counter = drop_hits.clone();
    let drop_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let drop_url = format!("http://{}/drop", drop_listener.local_addr().unwrap());
    let drop_task = tokio::spawn(async move {
        while let Ok((socket, _)) = drop_listener.accept().await {
            drop_counter.fetch_add(1, Ordering::SeqCst);
            drop(socket);
        }
    });

    let tls_direct_hits = Arc::new(AtomicUsize::new(0));
    let tls_direct_counter = tls_direct_hits.clone();
    let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tls_addr = tls_listener.local_addr().unwrap();
    let tls_url = format!("https://{tls_addr}/tls");
    let tls_task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = tls_listener.accept().await {
            tls_direct_counter.fetch_add(1, Ordering::SeqCst);
            let mut record = [0u8; 5];
            let _ = socket.read_exact(&mut record).await;
            let _ = socket.shutdown().await;
        }
    });

    let proxy_tls_hits = Arc::new(AtomicUsize::new(0));
    let proxy_tls_counter = proxy_tls_hits.clone();
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_url = format!("http://{}", proxy_listener.local_addr().unwrap());
    let proxy_task = tokio::spawn(async move {
        while let Ok((socket, _)) = proxy_listener.accept().await {
            let proxy_tls_counter = proxy_tls_counter.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(socket);
                let mut request_line = String::new();
                if reader.read_line(&mut request_line).await.unwrap_or(0) == 0 {
                    return;
                }
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).await.unwrap_or(0) == 0 || header == "\r\n" {
                        break;
                    }
                }
                let mut socket = reader.into_inner();
                if request_line.starts_with("CONNECT ") {
                    proxy_tls_counter.fetch_add(1, Ordering::SeqCst);
                    let _ = socket
                        .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                        .await;
                } else {
                    let body = "via proxy after drop";
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = socket.write_all(response.as_bytes()).await;
                }
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    proxy::bind(dir.path());
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"custom","policy":"auto","url":proxy_url}),
    )
    .await
    .unwrap();
    let code = format!(
        "export const meta={{id:'fixture.tun-drop',name:'TunDrop',version:'1.0.0',protocol:1,allowInsecureHttp:true}};
        export default hg=>({{
            media:{{getDetail(){{}},resolvePlayback(){{return {{streams:[]}};}}}},
            search:{{async search({{query}}){{
                const url = query==='tls' ? '{tls_url}' : '{drop_url}';
                const r = await hg.http.fetch({{url, retry:0, cache:{{ttlSec:0}}}});
                return {{items:[{{id:'item',title:r.data}}]}};
            }}}}
        }});"
    );
    manager.import_code(code, None, false).await.unwrap();

    let dropped = manager
        .call(
            "fixture.tun-drop",
            "search.search",
            json!({"query":"drop"}),
            "drop-test".into(),
        )
        .await
        .unwrap();
    assert_eq!(dropped["items"][0]["title"], "via proxy after drop");
    assert_eq!(drop_hits.load(Ordering::SeqCst), 1);

    let tls_err = manager
        .call(
            "fixture.tun-drop",
            "search.search",
            json!({"query":"tls"}),
            "tls-test".into(),
        )
        .await
        .unwrap_err();
    assert_eq!(tls_err.code, "NETWORK");
    assert_eq!(tls_direct_hits.load(Ordering::SeqCst), 1);
    assert_eq!(proxy_tls_hits.load(Ordering::SeqCst), 1);

    drop_task.abort();
    tls_task.abort();
    proxy_task.abort();
}

#[tokio::test]
async fn auto_proxy_image_cache_writes_on_first_visit_and_hits_after_restart() {
    use axum::body::Body;
    let _proxy_guard = PROXY_LOCK.lock().await;

    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin_base = format!("http://{}", origin.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_for_origin = hits.clone();
    let origin_task = tokio::spawn(async move {
        axum::serve(
            origin,
            Router::new().route(
                "/poster.png",
                axum::routing::get(move || {
                    let hits = hits_for_origin.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        axum::http::Response::builder()
                            .status(StatusCode::OK)
                            .header("cache-control", "public, max-age=60")
                            .header("content-type", "image/png")
                            .body(Body::from(b"\x89PNG\r\n\x1a\nfirst-visit".as_slice()))
                            .unwrap()
                    }
                }),
            ),
        )
        .await
        .unwrap();
    });

    let p1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p1_url = format!("http://{}", p1.local_addr().unwrap());
    let p1_task = tokio::spawn(async move {
        axum::serve(
            p1,
            Router::new().fallback(|| async { axum::http::Response::new(Body::empty()) }),
        )
        .await
        .unwrap();
    });
    let p2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let p2_url = format!("http://{}", p2.local_addr().unwrap());
    let p2_task = tokio::spawn(async move {
        axum::serve(
            p2,
            Router::new().fallback(|| async { axum::http::Response::new(Body::empty()) }),
        )
        .await
        .unwrap();
    });

    let dir = tempfile::tempdir().unwrap();
    let open = || {
        proxy::bind(dir.path());
        Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap())
    };
    let fetch_poster = |manager: Arc<PluginManager>, base: String| async move {
        let assets = dispatch(
            &manager,
            "assets.prepare".into(),
            json!({"id":"fixture.auto-img","assets":[format!("{base}/poster.png")],"cacheArtwork":true}),
        )
        .await
        .unwrap();
        let resp = reqwest::Client::new()
            .get(assets["urls"][0].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let cc = resp
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let body = resp.bytes().await.unwrap();
        manager
            .sessions
            .release(assets["sessionId"].as_str().unwrap());
        (cc, body)
    };

    let manager = open();
    dispatch(
        &manager,
        "proxy.set".into(),
        json!({"source":"custom","policy":"auto","url":p1_url}),
    )
    .await
    .unwrap();
    let code = "export const meta={id:'fixture.auto-img',name:'AutoImg',version:'1.0.0',protocol:1,allowInsecureHttp:true};
        export default ()=>({media:{getDetail(){},resolvePlayback(){return {streams:[]};}}});";
    manager.import_code(code.into(), None, false).await.unwrap();

    // First visit under Auto must write to disk cache even before route is known.
    let (cc1, body1) = fetch_poster(manager.clone(), origin_base.clone()).await;
    assert_eq!(body1.as_ref(), b"\x89PNG\r\n\x1a\nfirst-visit");
    assert!(cc1.starts_with("private, max-age="), "unexpected cc: {cc1}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Restart must reuse persisted auto-routes.json and hit disk cache with 0 upstream hits.
    drop(manager);
    let restarted = open();
    let (cc2, body2) = fetch_poster(restarted.clone(), origin_base.clone()).await;
    assert_eq!(body2.as_ref(), b"\x89PNG\r\n\x1a\nfirst-visit");
    assert!(cc2.starts_with("private, max-age="), "unexpected cc: {cc2}");
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Changing proxy config must isolate the disk cache.
    dispatch(
        &restarted,
        "proxy.set".into(),
        json!({"source":"custom","policy":"auto","url":p2_url}),
    )
    .await
    .unwrap();
    let _ = fetch_poster(restarted, origin_base).await;
    assert_eq!(hits.load(Ordering::SeqCst), 2);

    origin_task.abort();
    p1_task.abort();
    p2_task.abort();
}
