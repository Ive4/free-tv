use axum::{extract::State, http::HeaderMap, routing::get, Router};
use hghub_hpp::PluginManager;
use serde_json::json;
use std::sync::{Arc, Mutex};

#[tokio::test]
async fn refreshed_endpoints_replace_removed_selection_and_probe_without_credentials() {
    let seen: Arc<Mutex<Vec<HeaderMap>>> = Default::default();
    let router = Router::new()
        .route(
            "/",
            get(
                |State(seen): State<Arc<Mutex<Vec<HeaderMap>>>>, headers: HeaderMap| async move {
                    seen.lock().unwrap().push(headers);
                    "fixture"
                },
            ),
        )
        .with_state(seen.clone());
    let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first_url = format!("http://{}", first.local_addr().unwrap());
    let second_url = format!("http://{}", second.local_addr().unwrap());
    let app = router.clone();
    let a = tokio::spawn(async move {
        axum::serve(first, app).await.unwrap();
    });
    let b = tokio::spawn(async move {
        axum::serve(second, router).await.unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let source = format!(
        r#"
      export const meta={{id:"fixture.endpoints",name:"线路测试",version:"0.0.1",protocol:1,allowInsecureHttp:true,defaultHeaders:{{Authorization:"Bearer do-not-forward"}}}};
      export default hg=>({{
        endpoints:{{async list({{refresh}}){{hg.log.info("Discovering endpoints");if(refresh)await hg.storage.set("refreshed",true);return await hg.storage.get("refreshed")?[{{id:"second",url:"{second_url}"}}]:[{{id:"first",url:"{first_url}"}},{{id:"second",url:"{second_url}"}}];}}}},
        media:{{getDetail(){{return {{id:"one",title:hg.endpoint.current.url,playlists:[{{id:"p",episodes:[]}}]}};}},resolvePlayback(){{return {{streams:[{{url:hg.endpoint.url("/clip.mp4"),format:"progressive"}}]}};}}}}
      }});
    "#
    );
    let initial = manager.import_code(source, None, false).await.unwrap();
    let media = manager
        .prepare_media(
            "fixture.endpoints",
            json!({"mediaId":"one","episodeId":"one","reason":"play","codecs":["h264"]}),
            0,
            None,
            "media".into(),
        )
        .await
        .unwrap();
    let probes = manager
        .endpoint_probe("fixture.endpoints", "probe".into())
        .await
        .unwrap();
    assert_eq!(probes.as_array().unwrap().len(), 2);
    assert!(probes.as_array().unwrap().iter().all(|p| p["ok"] == true));
    assert_eq!(manager.list().await[0].endpoint["id"], "first");
    assert_eq!(manager.list().await[0].revision, initial.revision);
    manager
        .endpoint_list("fixture.endpoints", true, "refresh".into())
        .await
        .unwrap();
    assert_eq!(manager.list().await[0].endpoint["id"], "second");
    assert_ne!(manager.list().await[0].revision, initial.revision);
    let detail = manager
        .call(
            "fixture.endpoints",
            "media.getDetail",
            json!({"id":"one"}),
            "detail".into(),
        )
        .await
        .unwrap();
    assert_eq!(detail["title"], second_url);
    assert_eq!(reqwest::get(&media.url).await.unwrap().status(), 404);
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .all(|h| !h.contains_key("authorization") && !h.contains_key("cookie")));
    drop(manager);
    let manager = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
    let listed = manager.list().await.remove(0);
    assert_eq!(listed.status, "unloaded");
    assert!(listed.methods.contains(&"media.getDetail".into()));
    assert_eq!(listed.endpoint["id"], "second");
    let restarted_detail = manager
        .call(
            "fixture.endpoints",
            "media.getDetail",
            json!({"id":"one"}),
            "after-restart".into(),
        )
        .await
        .unwrap();
    assert_eq!(restarted_detail["title"], second_url);
    assert_eq!(manager.list().await[0].revision, listed.revision);
    assert!(manager.logs("fixture.endpoints").await.unwrap().is_empty());
    a.abort();
    b.abort();
}

#[tokio::test]
async fn discovery_rebuilds_legacy_indexes_and_rejects_a_changed_plugin_identity() {
    let dir = tempfile::tempdir().unwrap();
    let open = || PluginManager::open(dir.path().into()).unwrap();
    let manager = open();
    let source = r#"
      export const meta={id:"fixture.legacy-index",name:"Legacy index",version:"1.0.0",protocol:1};
      export default () => ({ media: { getDetail(){}, resolvePlayback(){} } });
    "#;
    manager.import_code(source.into(), None, false).await.unwrap();
    drop(manager);
    let path = dir.path().join("index.json");
    let mut index: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    index[0].as_object_mut().unwrap().remove("discovery").unwrap();
    std::fs::write(&path, serde_json::to_vec(&index).unwrap()).unwrap();
    assert_eq!(open().list().await[0].status, "ready");
    assert_eq!(open().list().await[0].status, "unloaded");

    std::fs::write(dir.path().join("fixture.legacy-index/plugin.js"), source.replace("fixture.legacy-index", "fixture.changed-id")).unwrap();
    let manager = open();
    assert_eq!(manager.list().await[0].status, "failed");
    assert_eq!(manager.list().await[0].meta.id, "fixture.legacy-index");
}

#[tokio::test]
async fn site_set_and_reset_rewrite_endpoint_and_persist_across_restart() {
    let seen_a: Arc<Mutex<Vec<String>>> = Default::default();
    let seen_b: Arc<Mutex<Vec<(String, Option<String>)>>> = Default::default();
    let router_a = Router::new()
        .route("/video.mp4", get({
            let seen = seen_a.clone();
            move || {
                seen.lock().unwrap().push("/video.mp4".into());
                async { "old" }
            }
        }));
    let router_b = Router::new()
        .route("/item", get({
            let seen = seen_b.clone();
            move |headers: HeaderMap| {
                seen.lock().unwrap().push((
                    "/item".into(),
                    headers.get("referer").and_then(|v| v.to_str().ok()).map(str::to_owned),
                ));
                async { "mirrored" }
            }
        }))
        .route("/video.mp4", get(|| async { ([("content-type", "video/mp4")], "bytes") }));
    let listener_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url_a = format!("http://{}", listener_a.local_addr().unwrap());
    let url_b = format!("http://{}", listener_b.local_addr().unwrap());
    let task_a = tokio::spawn(async move { axum::serve(listener_a, router_a).await.unwrap(); });
    let task_b = tokio::spawn(async move { axum::serve(listener_b, router_b).await.unwrap(); });

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let source = format!(
        r#"
      export const meta={{id:"fixture.site-override",name:"站点修改",version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{{Referer:"{url_a}/"}}}};
      export default hg=>({{
        endpoints:{{list(){{return [{{id:"main",label:"主站",url:"{url_a}"}}];}}}},
        media:{{
          async getDetail(){{
            const r=await hg.http.fetch({{url:"{url_a}/item",headers:{{Referer:"{url_a}/"}}}});
            return {{id:"m1",title:hg.endpoint.current.url+"|"+r.data,playlists:[{{id:"p1",episodes:[{{id:"e1",index:1}}]}}]}};
          }},
          resolvePlayback(){{return {{streams:[{{url:hg.endpoint.url("/video.mp4"),format:"progressive"}}]}};}}
        }}
      }});
    "#
    );
    let initial = manager.import_code(source, None, false).await.unwrap();
    assert_eq!(initial.site_base_url.as_deref(), Some(url_a.as_str()));
    assert_eq!(initial.endpoint["url"], url_a);

    let media = manager
        .prepare_media("fixture.site-override", json!({"mediaId":"m1","episodeId":"e1","reason":"play","codecs":["h264"]}), 0, None, "m-old".into())
        .await
        .unwrap();

    let updated = manager.site_set("fixture.site-override", &format!("{url_b}/"), None).await.unwrap();
    assert_eq!(updated.endpoint["url"], url_b);
    assert_eq!(updated.site_base_url.as_deref(), Some(url_a.as_str()));
    assert_eq!(updated.site_override.as_ref().unwrap().url, url_b);
    assert_ne!(updated.revision, initial.revision);
    assert_eq!(reqwest::get(&media.url).await.unwrap().status(), 404);

    let detail = manager
        .call("fixture.site-override", "media.getDetail", json!({"id":"m1"}), "d1".into())
        .await
        .unwrap();
    assert_eq!(detail["title"], format!("{url_b}|mirrored"));
    assert_eq!(seen_b.lock().unwrap().as_slice(), &[("/item".into(), Some(format!("{url_b}/")))]);

    drop(manager);
    let reopened = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let listed = reopened.list().await.remove(0);
    assert_eq!(listed.endpoint["url"], url_b);
    let detail_after = reopened
        .call("fixture.site-override", "media.getDetail", json!({"id":"m1"}), "d2".into())
        .await
        .unwrap();
    assert_eq!(detail_after["title"], format!("{url_b}|mirrored"));

    let reset = reopened.site_reset("fixture.site-override").await.unwrap();
    assert!(reset.site_override.is_none());
    assert_eq!(reset.endpoint["url"], url_a);
    assert!(seen_a.lock().unwrap().is_empty());

    task_a.abort();
    task_b.abort();
}

#[tokio::test]
async fn non_endpoint_plugin_rewrites_matching_origin_and_keeps_cdn_intact() {
    let cdn_hits: Arc<Mutex<usize>> = Default::default();
    let mirror_hits: Arc<Mutex<usize>> = Default::default();
    let mirror_router = Router::new().route("/search", get({
        let hits = mirror_hits.clone();
        move || {
            *hits.lock().unwrap() += 1;
            async { "from-mirror" }
        }
    }));
    let cdn_router = Router::new().route("/poster.jpg", get({
        let hits = cdn_hits.clone();
        move || {
            *hits.lock().unwrap() += 1;
            async { "cdn-bytes" }
        }
    }));
    let listener_m = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listener_c = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url_m = format!("http://{}", listener_m.local_addr().unwrap());
    let url_c = format!("http://{}", listener_c.local_addr().unwrap());
    let task_m = tokio::spawn(async move { axum::serve(listener_m, mirror_router).await.unwrap(); });
    let task_c = tokio::spawn(async move { axum::serve(listener_c, cdn_router).await.unwrap(); });

    let old_origin = "http://dead-site.invalid";
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let source = format!(
        r#"
      export const meta={{id:"fixture.no-endpoints",name:"无Endpoints",version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{{Referer:"{old_origin}/"}}}};
      export default hg=>({{
        search:{{async search(){{
          const a=await hg.http.fetch({{url:"{old_origin}/search"}});
          const c=await hg.http.fetch({{url:"{url_c}/poster.jpg"}});
          return {{items:[{{id:"1",title:a.data+":"+c.data}}]}};
        }}}},
        media:{{getDetail(){{return {{id:"1",title:"one",playlists:[]}};}},resolvePlayback(){{return {{streams:[]}};}}}}
      }});
    "#
    );
    let info = manager.import_code(source, None, false).await.unwrap();
    assert_eq!(info.site_base_url.as_deref(), Some(old_origin));

    let updated = manager.site_set("fixture.no-endpoints", &url_m, None).await.unwrap();
    assert_eq!(updated.site_override.as_ref().unwrap().url, url_m);
    let res = manager
        .call("fixture.no-endpoints", "search.search", json!({"query":"x"}), "s1".into())
        .await
        .unwrap();
    assert_eq!(res["items"][0]["title"], "from-mirror:cdn-bytes");
    assert_eq!(*mirror_hits.lock().unwrap(), 1);
    assert_eq!(*cdn_hits.lock().unwrap(), 1);

    task_m.abort();
    task_c.abort();
}

#[tokio::test]
async fn redirect_detection_respects_manual_and_auto_modes_and_ignores_non_site_redirects() {
    use axum::http::header::LOCATION;
    use axum::http::StatusCode;
    use std::sync::atomic::{AtomicBool, Ordering};

    let reverse_a = Arc::new(AtomicBool::new(false));
    let reverse_b = reverse_a.clone();

    let listener_a = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listener_b = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listener_cdn = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url_a = format!("http://{}", listener_a.local_addr().unwrap());
    let url_b = format!("http://{}", listener_b.local_addr().unwrap());
    let url_cdn = format!("http://{}", listener_cdn.local_addr().unwrap());

    let url_b_for_a = url_b.clone();
    let url_cdn_for_a = url_cdn.clone();
    let router_a = Router::new()
        .route("/", get({
            let url_b = url_b_for_a.clone();
            move || async move {
                (StatusCode::MOVED_PERMANENTLY, [(LOCATION, format!("{url_b}/"))], "")
            }
        }))
        .route("/clip.mp4", get({
            let url_cdn = url_cdn_for_a.clone();
            move || async move {
                (StatusCode::FOUND, [(LOCATION, format!("{url_cdn}/media.mp4"))], "")
            }
        }))
        .route("/downgrade", get(|| async {
            (StatusCode::MOVED_PERMANENTLY, [(LOCATION, "https://another.example/")], "")
        }));

    let url_a_for_b = url_a.clone();
    let router_b = Router::new().route("/", get(move || {
        let reverse = reverse_b.clone();
        let url_a = url_a_for_b.clone();
        async move {
            if reverse.load(Ordering::Acquire) {
                (StatusCode::MOVED_PERMANENTLY, [(LOCATION, format!("{url_a}/"))], "").into_response()
            } else {
                (StatusCode::OK, "new-home").into_response()
            }
        }
    }));

    let router_cdn = Router::new().route("/media.mp4", get(|| async { "video-payload" }));

    use axum::response::IntoResponse;
    let task_a = tokio::spawn(async move { axum::serve(listener_a, router_a).await.unwrap(); });
    let task_b = tokio::spawn(async move { axum::serve(listener_b, router_b).await.unwrap(); });
    let task_cdn = tokio::spawn(async move { axum::serve(listener_cdn, router_cdn).await.unwrap(); });

    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let source = format!(
        r#"
      export const meta={{id:"fixture.redirect",name:"重定向",version:"1.0.0",protocol:1,allowInsecureHttp:true}};
      export default hg=>({{
        endpoints:{{list(){{return [{{id:"main",url:"{url_a}"}}];}}}},
        home:{{async getSections(){{
          const r=await hg.http.fetch({{url:hg.endpoint.url("/"),cache:{{ttlSec:0}}}});
          return {{items:[{{id:"s1",layout:"grid",items:[{{id:"m1",title:r.data}}]}}]}};
        }}}},
        media:{{
          getDetail(){{return {{id:"m1",title:"t",playlists:[{{id:"p",episodes:[{{id:"e1",index:1}}]}}]}};}},
          async resolvePlayback(){{
            const r=await hg.http.fetch({{url:hg.endpoint.url("/clip.mp4"),cache:{{ttlSec:0}}}});
            return {{streams:[{{url:r.url,format:"progressive"}}]}};
          }}
        }}
      }});
    "#
    );
    manager.import_code(source, None, false).await.unwrap();

    // Playback CDN redirect must NOT record a site change.
    manager
        .call("fixture.redirect", "media.resolvePlayback", json!({"mediaId":"m1","episodeId":"e1","reason":"play","codecs":["h264"]}), "p1".into())
        .await
        .unwrap();
    assert!(manager.list().await[0].detected_site_change.is_none());

    // Endpoint probe reports redirectedOrigin without auto-switching in manual mode.
    let probes = manager.endpoint_probe("fixture.redirect", "ep1".into()).await.unwrap();
    assert_eq!(probes[0]["redirectedOrigin"], url_b);
    assert_eq!(probes[0]["redirectStatus"], 301);
    let after_manual_probe = manager.list().await.remove(0);
    assert_eq!(after_manual_probe.endpoint["url"], url_a);
    assert_eq!(after_manual_probe.detected_site_change.as_ref().unwrap().to_origin, url_b);

    // Dismiss clears banner; passive home call records it again in manual mode.
    let dismissed = manager.site_dismiss_detected("fixture.redirect").await.unwrap();
    assert!(dismissed.detected_site_change.is_none());
    manager.call("fixture.redirect", "home.getSections", json!({}), "h1".into()).await.unwrap();
    assert_eq!(manager.list().await[0].detected_site_change.as_ref().unwrap().to_origin, url_b);

    // Apply detected change switches endpoint to B.
    let applied = manager.site_apply_detected("fixture.redirect").await.unwrap();
    assert_eq!(applied.endpoint["url"], url_b);
    assert!(applied.detected_site_change.is_none());

    // Reset back to A, enable auto-adjust, and test auto-switch + A->B->A loop guard.
    manager.site_reset("fixture.redirect").await.unwrap();
    let auto_on = manager.site_set_auto_adjust("fixture.redirect", true).await.unwrap();
    assert!(auto_on.site_auto_adjust);

    let detect = manager.site_detect("fixture.redirect", "sd1".into()).await.unwrap();
    assert_eq!(detect["redirectedOrigin"], url_b);
    assert_eq!(detect["redirectStatus"], 301);
    assert_eq!(detect["applied"], true);
    assert_eq!(detect["plugin"]["endpoint"]["url"], url_b);
    assert_eq!(detect["plugin"]["siteOverride"]["auto"], true);

    // Now B redirects back to A: loop guard must stop auto-oscillation (keeps endpoint B).
    reverse_a.store(true, Ordering::Release);
    let detect_loop = manager.site_detect("fixture.redirect", "sd2".into()).await.unwrap();
    assert_eq!(detect_loop["applied"], false);
    assert_eq!(manager.list().await[0].endpoint["url"], url_b);

    task_a.abort();
    task_b.abort();
    task_cdn.abort();
}
