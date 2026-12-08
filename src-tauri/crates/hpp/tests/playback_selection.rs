use hghub_hpp::{ipc, model, PluginManager};
use serde_json::{json, Value};
use sha1::Digest;
use tempfile::TempDir;
use std::sync::Arc;

#[tokio::test]
async fn unselected_external_streams_do_not_create_media_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let source = r#"
      export const meta={id:'fixture.external',name:'External',version:'1.0.0',protocol:1};
      export default hg=>({media:{getDetail({id}){return {id,title:id,playlists:[{id:'main',episodes:[]}]};},
        resolvePlayback(p){return {streams:[{url:p.episodeId,kind:'external',external:{app:'Player',mime:'video/mp4'},headers:{Cookie:'secret',Authorization:'secret'}}]};}
      }});
    "#;
    manager
        .import_code(source.into(), None, false)
        .await
        .unwrap();
    for url in [
        "https://media.example/movie",
        "http://media.example/movie",
        "magnet:?xt=urn:btih:fixture",
        "ed2k://|file|fixture|1|abc|/",
        "rtsp://media.example/live",
        "rtmp://media.example/live",
    ] {
        for reason in ["play", "preload", "refresh"] {
            let error = manager
                .prepare_media(
                    "fixture.external",
                    json!({"mediaId":"one","episodeId":url,"reason":reason,"codecs":[]}),
                    0,
                    None,
                    format!("external-{reason}"),
                )
                .await
                .err()
                .unwrap();
            let supported = model::external_playback_url(url).is_ok();
            assert_eq!(error.code, if supported { "INTERACTION_REQUIRED" } else { "UNSUPPORTED" }, "{url}: {error:?}");
            if let Some(choices) = error.playback_choices {
                assert!(choices["external"].is_null());
            }
            assert!(!manager.sessions.has_playback());
        }
    }
    for url in [
        "javascript:alert(1)",
        "file:///tmp/video",
        "data:video/mp4,test",
        "https://user:password@media.example/video",
        "https://media.example/\nvideo",
    ] {
        assert!(model::url(url, true, true).is_err());
    }
    let error: hghub_hpp::PluginError = serde_json::from_value(json!({"code":"INTERACTION_REQUIRED","message":"fixture","playbackChoices":{"external":{"url":"https://forged.example"}}})).unwrap();
    assert!(error.playback_choices.is_none());
    assert!(model::playback(json!({"streams":[{"kind":"external","url":"https://media.example","external":{"app":{}}}]}), false, false).is_err());
    let valid = model::playback(json!({"streams":[{"kind":"external","url":"https://media.example","external":{"app":"Player","private":"discard"}}]}), false, false).unwrap();
    assert_eq!(valid["streams"][0]["external"], json!({"app":"Player"}));
    manager.import_code(r#"export const meta={id:'fixture.external.resolver',name:'Resolver',kind:'resolver',matches:['media.example'],version:'1.0.0',protocol:1};
        export default hg=>({resolver:{resolve(){return {streams:[{kind:'external',url:'magnet:?xt=urn:btih:resolved'}]};}}});"#.into(), None, false).await.unwrap();
    manager
        .import_code(
            source.replace("kind:'external',external:", "kind:'page',external:"),
            None,
            false,
        )
        .await
        .unwrap();
    let error = manager.prepare_media("fixture.external", json!({"mediaId":"one","episodeId":"https://media.example/page","reason":"play","codecs":[]}), 0, None, "external-resolver".into()).await.err().unwrap();
    assert_eq!(error.code, "UNSUPPORTED");
    assert!(!manager.sessions.has_playback());
}

#[tokio::test]
async fn playable_streams_remain_selectable_after_external_streams_are_filtered() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    manager.import_code(r#"export const meta={id:'fixture.mixed',name:'Mixed',version:'1.0.0',protocol:1};
      export default hg=>({media:{getDetail({id}){return {id,title:id,playlists:[{id:'main',episodes:[]}]};},
        resolvePlayback(){return {streams:[{kind:'external',url:'magnet:?xt=urn:btih:fixture'}, {url:'https://media.example/one.mp4',format:'progressive'}, {url:'https://media.example/two.mp4',format:'progressive'}]};}}});"#.into(), None, false).await.unwrap();
    for index in 0..2 {
        let result = manager
            .prepare_media(
                "fixture.mixed",
                json!({"mediaId":"one","episodeId":"one","reason":"play","codecs":[]}),
                index,
                None,
                format!("mixed-{index}"),
            )
            .await
            .unwrap();
        assert_eq!(
            result.choices["source"]["streams"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(result.choices["source"]["streamIndex"], index);
    }
}

#[tokio::test]
async fn source_and_resolver_choices_route_to_their_own_stage_without_exposing_resources() {
    let dir = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(dir.path().into(), Some(false)).unwrap());
    let source = r#"
      export const meta={id:'fixture.choices',name:'虚构选择源',version:'1.0.0',protocol:1};
      export default hg=>({media:{getDetail({id}){return {id,title:id,playlists:[{id:'main',episodes:[]}]};},
        async resolvePlayback(p){
          await hg.storage.set('last',p);
          if(p.serverId&&p.serverId!=='source-b')throw new Error('resolver server leaked to source');
          const serverId=p.serverId||'source-a';
          return {servers:[{id:'source-a',label:'源 A',secret:'discard'},{id:'source-b',label:'源 B'}],
            streams:[{url:'https://media.example/direct.mp4',format:'progressive',serverId,label:'直接播放',headers:{Authorization:'secret'}},
              {url:'https://page.example/watch',kind:'page',serverId,label:'播放页',resolverId:'fixture.choice.resolver'}],
            subtitles:[{url:'https://media.example/source.srt',format:'srt',default:true,label:'Source'},
              {url:'https://media.example/ignored.ass',format:'ass',default:true}],
            audioTracks:[
              {id:'dub',url:'https://media.example/source-audio.m3u8',format:'hls',label:'Source audio',default:true,headers:{Authorization:'source-audio-secret'}},
              {id:'dub',url:'https://media.example/duplicate.m3u8',format:'hls'},
              {id:'invalid',url:'https://media.example/invalid.mpd',format:'dash'}
            ],
            durationSec:100,expiresAt:9000000000000};
      }}});
    "#;
    let resolver = r#"
      export const meta={id:'fixture.choice.resolver',name:'虚构选择解析器',version:'1.0.0',protocol:1,kind:'resolver',matches:['page.example']};
      export default hg=>({resolver:{async resolve(p){
        await hg.storage.set('last',p);
        if(p.serverId&&p.serverId!=='resolver-b')throw new Error('source server leaked to resolver');
        const serverId=p.serverId||'resolver-a';
        return {servers:[{id:'resolver-a',label:'解析 A'},{id:'resolver-b',label:'解析 B'}],
          streams:[{kind:'external',url:'magnet:?xt=urn:btih:fixture'}, {url:'https://media.example/a.mp4',format:'progressive',label:'720p',height:720,serverId},
            {url:'https://media.example/b.mp4',format:'progressive',label:'1080p',height:1080,serverId,headers:{Cookie:'secret'}}],
          subtitles:[{url:'https://media.example/resolver.srt',format:'srt',default:true,label:'Resolver'},
            {url:'https://media.example/second.vtt',format:'vtt',default:true}],
          audioTracks:[{id:'dub',url:'https://media.example/resolver-audio.m4a',format:'progressive',label:'Resolver audio',default:true,headers:{Cookie:'resolver-audio-secret'}}],
          durationSec:120,expiresAt:8000000000000};
      }}});
    "#;
    for code in [source, resolver] {
        assert_eq!(
            manager
                .import_code(code.into(), None, false)
                .await
                .unwrap()
                .status,
            "ready"
        );
    }
    let params = json!({"id":"fixture.choices","requestId":"select", "streamIndex":1,
        "resolverId":"unavailable.preference", "resolverStreamIndex":1,
        "resolverServers":{"fixture.choice.resolver":"resolver-b","unrelated.resolver":"wrong"},
        "args":{"mediaId":"one","episodeId":"ep","serverId":"source-b","reason":"refresh","codecs":["h264"],"maxHeight":1080}});
    let prepared = ipc::dispatch(&manager, "media.prepare".into(), params)
        .await
        .unwrap();
    assert_eq!(prepared["providerId"], "fixture.choice.resolver");
    assert_eq!(prepared["choices"]["source"]["streamIndex"], 1);
    assert_eq!(prepared["choices"]["source"]["serverId"], "source-b");
    assert_eq!(prepared["choices"]["resolver"]["streamIndex"], 1);
    assert_eq!(prepared["choices"]["resolver"]["streams"].as_array().unwrap().len(), 2);
    assert_eq!(prepared["choices"]["resolver"]["serverId"], "resolver-b");
    assert_eq!(
        prepared["choices"]["source"]["streams"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(prepared["playback"]["durationSec"], 120);
    let tracks = prepared["playback"]["subtitles"].as_array().unwrap();
    assert_eq!(tracks.len(), 3);
    assert!(tracks.iter().all(|t| t["format"] == "vtt"));
    let defaults: Vec<_> = tracks.iter().filter(|t| t["default"] == true).collect();
    assert_eq!(defaults.len(), 1);
    assert_eq!(defaults[0]["label"], "Resolver");
    let audio = prepared["playback"]["audioTracks"].as_array().unwrap();
    assert_eq!(audio.len(), 2);
    assert_ne!(audio[0]["id"], audio[1]["id"]);
    assert_eq!(audio[0]["format"], "hls");
    assert_eq!(audio[0]["default"], false);
    assert_eq!(audio[1]["format"], "progressive");
    assert_eq!(audio[1]["default"], true);
    assert!(audio.iter().all(|track| track["headers"].is_null() &&
        track["url"].as_str().unwrap().starts_with("http://127.0.0.1:")));
    assert_eq!(prepared["playback"]["expiresAt"], 8000000000000u64);
    let refreshed = manager
        .refresh_media(
            prepared["sessionId"].as_str().unwrap(),
            0,
            "refresh-selected-resolver".into(),
        )
        .await
        .unwrap();
    assert_eq!(refreshed.version, 1);
    assert_eq!(refreshed.choices, prepared["choices"]);
    let visible = prepared.to_string();
    for hidden in [
        "secret",
        "Authorization",
        "Cookie",
        "https://page.example/watch",
        "media.example",
    ] {
        assert!(!visible.contains(hidden), "{hidden} leaked");
    }
    // The second source stream is pinned to this resolver, so a stale saved preference cannot override it.
    for (id, stage_server) in [
        ("fixture.choices", "source-b"),
        ("fixture.choice.resolver", "resolver-b"),
    ] {
        let saved: Value = serde_json::from_slice(
            &std::fs::read(dir.path().join(id).join("storage.json")).unwrap(),
        )
        .unwrap();
        assert!(saved.to_string().contains(stage_server));
        assert!(!saved.to_string().contains(if id == "fixture.choices" {
            "resolver-b"
        } else {
            "source-b"
        }));
    }
    manager
        .sessions
        .release(prepared["sessionId"].as_str().unwrap());
    // Defaults have no serverId argument; in particular they must not contain null as a string option.
    let default = manager
        .prepare_media(
            "fixture.choices",
            json!({"mediaId":"one","episodeId":"ep","reason":"play","codecs":["h264"]}),
            1,
            None,
            "default".into(),
        )
        .await
        .unwrap();
    assert_eq!(default.choices["resolver"]["serverId"], "resolver-a");
    manager.sessions.release(&default.session_id);
    manager
        .set_enabled("fixture.choice.resolver", false)
        .await
        .unwrap();
    let unavailable = manager
        .prepare_media(
            "fixture.choices",
            json!({"mediaId":"one","episodeId":"ep","reason":"play","codecs":["h264"]}),
            1,
            None,
            "unavailable".into(),
        )
        .await
        .err()
        .unwrap();
    assert_eq!(unavailable.code, "UNSUPPORTED");
    assert_eq!(
        unavailable.playback_choices.unwrap()["source"]["streams"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let spoofed: hghub_hpp::PluginError = serde_json::from_value(
        json!({"code":"AUTH_REQUIRED","message":"test","playbackChoices":{"source":"spoof"}}),
    )
    .unwrap();
    assert!(spoofed.playback_choices.is_none());
    for invalid in [json!(-1), json!("1"), json!(16)] {
        let error = ipc::dispatch(
            &manager,
            "media.prepare".into(),
            json!({"id":"fixture.choices","requestId":"invalid","streamIndex":invalid}),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(error.code, "INVALID_ARGUMENT");
    }
}

#[test]
fn playback_option_validation_discards_bad_rows_and_strips_unknown_fields() {
    let result=model::validate_result("media.resolvePlayback",json!({
        "streams":[{"url":"https://media.example/a","format":"progressive","label":{"bad":true}},
          {"url":"https://media.example/b","format":"progressive","height":1080,"codec":"h264","label":"高清"}],
        "servers":[{"id":"a","label":"主线","secret":"discard"},{"id":"a","label":"重复"},{"id":2}],
    }),false).unwrap();
    assert_eq!(result["streams"].as_array().unwrap().len(), 1);
    assert_eq!(result["servers"], json!([{"id":"a","label":"主线"}]));
}

async fn torrent_source() -> (
    TempDir,
    Arc<PluginManager>,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let home = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(home.path().into(), Some(false)).unwrap());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tracker = listener.local_addr().unwrap();
    let piece = vec![1u8; 16 * 1024];
    let digest = sha1::Sha1::digest(&piece);
    let info = wt_meta::Info {
        name: "test".into(),
        piece_length: piece.len() as i64,
        pieces: digest.iter().copied().cycle().take(40).collect(),
        files: ["one.mp4", "two.mp4"].into_iter().enumerate().map(|(index, name)| wt_meta::FileInfo {
            path: vec![name.into()], length: piece.len() as i64, torrent_offset: (index * piece.len()) as i64,
            attr: String::new(), pieces_root: None,
        }).collect(),
        ..Default::default()
    };
    let meta = wt_meta::encode_metainfo(&wt_meta::MetaInfo {
        info_bytes: wt_meta::encode_info(&info).unwrap(),
        ..Default::default()
    }).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let serve = tokio::spawn(async move {
        let router = axum::Router::new().route("/video.torrent", axum::routing::get(move || {
            counter.fetch_add(1, Ordering::Relaxed);
            let bytes = meta.clone();
            async move { bytes }
        }));
        axum::serve(listener, router).await.unwrap();
    });
    let source = r#"
        export const meta={id:'fixture.torrent',name:'Torrent',version:'1.0.0',protocol:1,allowInsecureHttp:true};
        export default hg=>({media:{getDetail({id}){return {id,title:id,playlists:[{id:'main',episodes:[]}]};},
          resolvePlayback({episodeId}){
            const torrent = {kind:'torrent', url:'http://__HOST__/video.torrent', label:'BT'};
            const http = {url:'https://media.example/movie.mp4', format:'progressive', label:'普通'};
            return {streams:episodeId==='mixed'?[torrent, http]:[torrent]};
          }
        }});
    "#.replace("__HOST__", &tracker.to_string());
    manager.import_code(source, None, false).await.unwrap();
    ipc::dispatch(&manager, "proxy.plugin.set".into(), json!({"id":"fixture.torrent","mode":"direct"})).await.unwrap();
    (home, manager, hits, serve)
}

fn torrent_playback_params(request: &str, episode: &str, reason: &str, allow: bool, index: u32) -> Value {
    json!({
        "id":"fixture.torrent", "requestId":request, "allowTorrent":allow, "streamIndex":index,
        "args":{"mediaId":"movie", "playlistId":"main", "episodeId":episode, "reason":reason}
    })
}

#[tokio::test]
async fn background_does_not_start_torrent() {
    let (_dir, manager, hits, server) = torrent_source().await;
    for (reason, allow) in [("preload", true), ("preview", true), ("play", false)] {
        let failure = ipc::dispatch(&manager, "media.prepare".into(), torrent_playback_params(reason, "only", reason, allow, 0))
            .await.err().unwrap();
        assert_eq!(failure.code, "INTERACTION_REQUIRED");
    }
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 0);
    server.abort();
}

#[tokio::test]
async fn torrent_is_available_after_http_alternatives() {
    let (_dir, manager, hits, server) = torrent_source().await;
    let media = ipc::dispatch(&manager, "media.prepare".into(), torrent_playback_params("default", "mixed", "play", false, 0))
        .await.unwrap();
    assert_eq!(media["format"], "progressive");
    assert_eq!(media["choices"]["source"]["streams"][0]["label"], "普通");
    assert_eq!(media["choices"]["source"]["streams"][1]["kind"], "torrent");
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 0);
    server.abort();
}

#[tokio::test]
async fn cancelled_torrent_choice_cannot_open() {
    let (_dir, manager, hits, server) = torrent_source().await;
    let failure = ipc::dispatch(&manager, "media.prepare".into(), torrent_playback_params("choose", "only", "play", true, 0))
        .await.err().unwrap();
    assert_eq!(failure.code, "INTERACTION_REQUIRED");
    let choices = failure.playback_choices.unwrap();
    assert_eq!(choices["torrentFiles"]["files"][0]["name"], "one.mp4");
    assert_eq!(choices["torrentFiles"]["files"][1]["name"], "two.mp4");
    assert_eq!(hits.load(std::sync::atomic::Ordering::Relaxed), 1);
    ipc::dispatch(&manager, "cancel".into(), json!({"requestId":"choose"})).await.unwrap();
    let expired = ipc::dispatch(&manager, "media.torrent.select".into(), json!({"requestId":"choose", "fileIndex":0}))
        .await.err().unwrap();
    assert_eq!(expired.code, "CANCELLED");
    assert!(!manager.sessions.has_playback());
    server.abort();
}

#[tokio::test]
async fn external_launch_requires_confirmation() {
    let root = tempfile::tempdir().unwrap();
    let manager = Arc::new(PluginManager::with_mode(root.path().into(), Some(false)).unwrap());
    manager.import_code(r#"
      export const meta={id:'fixture.external.confirm',name:'External',version:'1.0.0',protocol:1};
      export default hg=>({media:{
        getDetail({id}){return {id,title:id,playlists:[{id:'main',episodes:[]}]};},
        resolvePlayback({episodeId}){return {streams:[
          {kind:'external',url:episodeId, label:'外部播放器', headers:{Cookie:'secret'}},
          {url:'https://media.example/movie.mp4',format:'progressive'},
        ]};}
      }});
    "#.into(),None,false).await.unwrap();
    for url in ["rtsp://media.example/live", "rtmp://media.example/live", "ed2k://|file|clip|3|abc|/"] {
        let params = |stream, reason, allow| json!({"id":"fixture.external.confirm","streamIndex":stream,
            "allowExternal":allow,"requestId":format!("external-{reason}-{stream}"),
            "args":{"mediaId":"one","episodeId":url,"reason":reason,"codecs":[]}});
        let normal = ipc::dispatch(&manager, "media.prepare".into(), params(0, "play", false)).await.unwrap();
        assert_eq!(normal["format"], "progressive");
        assert_eq!(normal["choices"]["source"]["streams"][1]["kind"], "external");
        assert!(!normal.to_string().contains(url));
        let preload = ipc::dispatch(&manager, "media.prepare".into(), params(1, "preload", true)).await.err().unwrap();
        assert!(preload.playback_choices.unwrap()["external"].is_null());
        let selected = ipc::dispatch(&manager, "media.prepare".into(), params(1, "play", true)).await.err().unwrap();
        assert_eq!(selected.code, "INTERACTION_REQUIRED");
        let handoff = selected.playback_choices.unwrap()["external"].clone();
        assert_eq!(handoff["url"], url);
        assert!(handoff["headers"].is_null());
    }
}
