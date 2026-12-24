//! Loopback transport. Every resource retains its provider and request environment.
use crate::{
    diagnostics::{PlaybackDiagnosis, Stage},
    disk_cache::Kind as CacheKind,
    network::{self, Network},
    store::now,
    wire::Transfer,
    PluginError, PluginManager, Result,
};
use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{HeaderMap, Method, Response, StatusCode},
    routing::get,
    Router,
};
use base64::Engine;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, Weak,
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;

const MAX_RESOURCE: usize = 8 * 1024 * 1024;
pub(super) const STREAM_CHUNK_TIMEOUT: Duration = Duration::from_secs(20);
const SLOW_MEDIA_QUEUE_DELAY: Duration = Duration::from_secs(5);
const SLOW_MEDIA_PROXY_DELAY: Duration = Duration::from_secs(8);
pub(crate) static MEDIA_TRANSFERS: once_cell::sync::Lazy<Arc<tokio::sync::Semaphore>> =
    once_cell::sync::Lazy::new(|| Arc::new(tokio::sync::Semaphore::new(6)));
pub(super) static STREAM_PREFETCH_TRANSFERS: once_cell::sync::Lazy<Arc<tokio::sync::Semaphore>> =
    once_cell::sync::Lazy::new(|| Arc::new(tokio::sync::Semaphore::new(12)));
static IMAGE_TRANSFERS: once_cell::sync::Lazy<Arc<tokio::sync::Semaphore>> =
    once_cell::sync::Lazy::new(|| Arc::new(tokio::sync::Semaphore::new(2)));
mod preload;
mod disk;
mod export;
mod hls_prefetch;
mod playlists;
mod probe;
mod refresh;
mod stream_buffer;
mod subtitles;
pub mod torrent;
mod torrent_open;
pub(crate) mod input;
pub(crate) mod dash;
pub(crate) mod image;
use torrent_open::TorrentContext;
pub(crate) use export::{ArchiveFile, DownloadMedia, DownloadSource, DownloadTrackSelection};
pub(crate) use refresh::Input as RefreshInput;
pub(crate) use preload::content_range;
pub(crate) use dash::offline_mpd;
pub(crate) use playlists::parse as parse_hls;
pub(crate) use stream_buffer::cleanup_orphan_files as cleanup_stream_buffers;
pub struct MediaSessions {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    touch_seq: AtomicU64,
    base: tokio::sync::OnceCell<String>,
    shutdown: CancellationToken,
    preload_gate: tokio::sync::Mutex<()>,
    foreground: Arc<AtomicUsize>,
    refreshing: Mutex<HashMap<String, tokio::sync::watch::Sender<Option<Result<PreparedMedia>>>>>,
    refresh_waiters: Mutex<HashMap<String, CancellationToken>>,
    playlists: playlists::Cache,
    torrent_requests: torrent_open::TorrentRequests,
    stream_acceleration: Arc<AtomicBool>,
}
impl Default for MediaSessions {
    fn default() -> Self {
        Self {
            sessions: Default::default(),
            touch_seq: AtomicU64::new(0),
            base: tokio::sync::OnceCell::new(),
            shutdown: CancellationToken::new(),
            preload_gate: tokio::sync::Mutex::new(()),
            foreground: Arc::new(AtomicUsize::new(0)),
            refreshing: Default::default(),
            refresh_waiters: Default::default(),
            playlists: Default::default(),
            torrent_requests: Default::default(),
            stream_acceleration: Arc::new(AtomicBool::new(true)),
        }
    }
}
struct Foreground(Arc<AtomicUsize>);
impl Drop for Foreground {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}
struct Session {
    version: u64,
    refresh_input: Option<refresh::Input>,
    live: bool,
    vod: bool,
    prepared: Mutex<Option<PreparedMedia>>,
    playback: AtomicBool,
    // The low bit records playback activity. Higher bits order asynchronous transfers.
    background: AtomicU64,
    last_used: AtomicU64,
    refreshing: AtomicBool,
    providers: BTreeMap<String, (Arc<Network>, String)>,
    cancel: CancellationToken,
    resources: Mutex<Vec<Resource>>,
    local_media: Option<torrent::LocalMedia>,
    download_id: Option<String>,
    attached_download: Mutex<Option<crate::downloads::AttachedDownload>>,
    expires_at: Option<u64>,
    cache: preload::Cache,
    progressive_buffers: Mutex<HashMap<usize, Arc<stream_buffer::ProgressiveBuffer>>>,
    hls_prefetch: Arc<hls_prefetch::HlsPrefetcher>,
    accel_note: Mutex<Option<String>>,
    striped_egresses: Mutex<HashSet<String>>,
    multi_node_disabled: AtomicBool,
    stripe_seq: AtomicU64,
    egress: Mutex<BTreeMap<(String, String), network::Egress>>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MultiNodeStatusView {
    pub state: &'static str,
    pub ready: bool,
    pub enabled: bool,
    pub node_count: usize,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaAccelerationStatus {
    pub enabled: bool,
    pub active: bool,
    pub mode: &'static str,
    pub active_workers: usize,
    pub multi_node: MultiNodeStatusView,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
#[derive(Clone, PartialEq)]
struct Resource {
    provider: String,
    url: String,
    headers: Value,
    kind: String,
    subtitle_format: Option<String>,
    transforms: Value,
    credential_origin: String,
    disk_cache: Option<CacheKind>,
    public_lineage: bool,
    proxy_hint: Option<bool>,
    dash_template: Option<dash::Template>,
    fallbacks: Vec<Resource>,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedMedia {
    pub version: u64,
    pub session_id: String,
    pub url: String,
    pub format: String,
    pub provider_id: String,
    pub playback: Value,
    /// Display-only choices; never expose provider URLs, headers or transform keys.
    pub choices: Value,
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct PlaybackSelection {
    pub stream_index: usize,
    pub resolver_id: Option<String>,
    pub resolver_host: Option<String>,
    pub resolver_servers: BTreeMap<String, String>,
    pub resolver_stream_index: usize,
    pub allow_torrent: bool,
    pub allow_external: bool,
}
fn stream_choices(playback: &Value) -> Value {
    json!(playback["streams"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, stream)| {
            let mut item = json!({"index": index});
            for key in [
                "label", "height", "bitrate", "codec", "kind", "format", "serverId",
            ] {
                if let Some(value) = stream.get(key) {
                    item[key] = value.clone();
                }
            }
            item
        })
        .collect::<Vec<_>>())
}
fn order_supported_streams(playback: &mut Value) -> Result<()> {
    let streams = playback["streams"].as_array_mut().unwrap();
    streams.retain(|stream| stream["kind"] != "external"
        || stream["url"].as_str().is_some_and(|raw| crate::model::external_playback_url(raw).is_ok()));
    streams.sort_by_key(|stream| match stream["kind"].as_str() {
        Some("external") => 2,
        Some("torrent") => 1,
        _ => 0,
    });
    if streams.is_empty() {
        return Err(PluginError::new("UNSUPPORTED", "暂不支持外部播放流"));
    }
    Ok(())
}
impl MediaSessions {
    pub(crate) fn with_acceleration(stream_acceleration: Arc<AtomicBool>) -> Self {
        let mut sessions = Self::default();
        sessions.stream_acceleration = stream_acceleration;
        sessions
    }

    pub(crate) fn apply_acceleration_enabled(&self, enabled: bool) {
        let targets: Vec<(
            bool,
            Vec<Arc<stream_buffer::ProgressiveBuffer>>,
            Arc<hls_prefetch::HlsPrefetcher>,
        )> = self
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| !s.cancel.is_cancelled())
            .map(|s| {
                (
                    s.playback.load(Ordering::Acquire),
                    s.progressive_buffers
                        .lock()
                        .unwrap()
                        .values()
                        .cloned()
                        .collect(),
                    s.hls_prefetch.clone(),
                )
            })
            .collect();
        for (playing, buffers, hls) in targets {
            if !enabled {
                for buf in buffers {
                    buf.pause();
                }
                hls.pause();
            } else if playing {
                for buf in buffers {
                    buf.resume();
                }
                hls.resume();
            }
        }
    }

    pub(super) fn touch(&self) -> u64 {
        self.touch_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn is_evictable_parked(session: &Session) -> bool {
        session.cancel.is_cancelled()
            || (session.is_vod()
                && session.local_media.is_none()
                && !session.playback.load(Ordering::Acquire)
                && (session.background.load(Ordering::Acquire) & 1) == 0
                && !session.refreshing.load(Ordering::Acquire))
    }

    fn evict_parked_if_full(sessions: &mut HashMap<String, Arc<Session>>, limit: usize) {
        while sessions.len() >= limit {
            let victim = sessions
                .iter()
                .filter(|(_, s)| Self::is_evictable_parked(s))
                .min_by_key(|(_, s)| {
                    (
                        u8::from(!s.cancel.is_cancelled()),
                        s.last_used.load(Ordering::Acquire),
                    )
                })
                .map(|(id, _)| id.clone());
            let Some(victim_id) = victim else { break };
            if let Some(evicted) = sessions.remove(&victim_id) {
                evicted.close_buffers();
            }
        }
    }

    fn insert_session(&self, id: String, session: Session) -> Result<()> {
        let mut sessions = self.sessions.lock().unwrap();
        Self::evict_parked_if_full(&mut sessions, 64);
        if sessions.len() >= 64 {
            return Err(PluginError::new("RATE_LIMITED", "媒体会话数量超限，请关闭闲置播放"));
        }
        sessions.insert(id, Arc::new(session));
        Ok(())
    }

    pub fn has_playback(&self) -> bool {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .any(|s| !s.cancel.is_cancelled() &&
                (s.playback.load(Ordering::Acquire) || s.background.load(Ordering::Acquire) & 1 == 1))
    }
    pub fn has_plugin_playback(&self, id: &str) -> bool {
        self.sessions.lock().unwrap().values().any(|s| {
            !s.cancel.is_cancelled()
                && s.providers.contains_key(id)
                && (s.playback.load(Ordering::Acquire)
                    || s.background.load(Ordering::Acquire) & 1 == 1)
        })
    }
    pub fn prepared_session(&self, id: &str, version: u64) -> Result<PreparedMedia> {
        let all = self.sessions.lock().unwrap();
        let session = all.get(id).filter(|session| {
            session.version == version && !session.cancel.is_cancelled()
        }).ok_or_else(|| PluginError::cancelled())?;
        let prepared = session.prepared.lock().unwrap().clone()
            .ok_or_else(|| PluginError::invalid("会话没有可播放媒体"))?;
        Ok(prepared)
    }
    pub fn background_activity(&self, id: &str, version: u64, stamp: u64, playing: bool) {
        if let Some(session) = self.sessions.lock().unwrap().get(id).filter(|session| session.version == version) {
            session.background.fetch_max((stamp << 1) | u64::from(playing), Ordering::AcqRel);
            session.last_used.store(self.touch(), Ordering::Release);
        }
    }
    pub fn activity(&self, id: &str, playing: bool, version: Option<u64>) -> Result<()> {
        let (progressive, hls) = {
            let all = self.sessions.lock().unwrap();
            let session = all
                .get(id)
                .ok_or_else(|| PluginError::new("NOT_FOUND", "媒体会话已释放"))?;
            if playing {
                if session.cancel.is_cancelled() {
                    return Err(PluginError::cancelled());
                }
                if version.is_some_and(|v| v != session.version) {
                    return Err(PluginError::cancelled());
                }
                if session.expires_at.is_some_and(|t| t <= now() + 5000) {
                    return Err(PluginError::new("AUTH_EXPIRED", "播放地址已过期，请刷新播放"));
                }
            }
            if version.is_none_or(|v| v == session.version) {
                session.playback.store(playing, Ordering::Release);
                session.last_used.store(self.touch(), Ordering::Release);
                (
                    session
                        .progressive_buffers
                        .lock()
                        .unwrap()
                        .values()
                        .cloned()
                        .collect::<Vec<_>>(),
                    Some(session.hls_prefetch.clone()),
                )
            } else {
                (Vec::new(), None)
            }
        };
        if let Some(hls) = hls {
            let accel_on = self.stream_acceleration.load(Ordering::Acquire);
            if playing && accel_on {
                for buf in progressive {
                    buf.resume();
                }
                hls.resume();
            } else {
                for buf in progressive {
                    buf.pause();
                }
                hls.pause();
            }
        }
        Ok(())
    }
    pub fn release_torrents(&self) {
        self.torrent_requests.cancel_all();
        self.sessions.lock().unwrap().retain(|_, session| {
            if matches!(session.local_media, Some(torrent::LocalMedia::Torrent { .. })) {
                session.cancel.cancel();
                false
            } else {
                true
            }
        });
    }

    pub(crate) fn cancel_torrent_request(&self, id: &str) {
        self.torrent_requests.cancel(id);
    }
    pub fn cancel_preload(&self, id: &str) {
        if let Some(s) = self.sessions.lock().unwrap().get(id) {
            s.cache.cancel();
        }
    }
    pub fn release_plugin(&self, id: &str) {
        self.sessions.lock().unwrap().retain(|_, s| {
            if s.providers.contains_key(id) {
                s.close_buffers();
                false
            } else {
                true
            }
        });
    }
    pub fn release(&self, id: &str) {
        if let Some(s) = self.sessions.lock().unwrap().remove(id) {
            s.close_buffers();
        }
    }
    pub(crate) fn attach_download(
        &self,
        id: &str,
        version: u64,
        attached: crate::downloads::AttachedDownload,
    ) {
        if let Some(s) = self
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .filter(|s| s.version == version && !s.cancel.is_cancelled())
        {
            *s.attached_download.lock().unwrap() = Some(attached);
        }
    }
    pub(crate) fn attached_download_id(&self, id: &str, version: u64) -> Option<String> {
        let session = self
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .filter(|s| s.version == version && !s.cancel.is_cancelled())
            .cloned()?;
        if let Some(ref download_id) = session.download_id {
            return Some(download_id.clone());
        }
        let attached_id = session
            .attached_download
            .lock()
            .unwrap()
            .as_ref()
            .map(|attached| attached.job_id().to_owned());
        attached_id
    }
    pub(crate) fn release_download(&self, job_id: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.retain(|_, session| {
            if session.download_id.as_deref() == Some(job_id) {
                session.close_buffers();
                false
            } else {
                let mut attached = session.attached_download.lock().unwrap();
                if attached.as_ref().is_some_and(|item| item.job_id() == job_id) {
                    *attached = None;
                }
                true
            }
        });
    }
    pub(crate) fn remove_provider_cache(&self, id: &str) {
        self.playlists.remove_provider(id);
    }
    pub(crate) fn playlist_cache_bytes(&self, clear: bool) -> usize {
        self.playlists.bytes(clear)
    }
    pub async fn start(manager: &Arc<PluginManager>) -> Result<String> {
        let weak = Arc::downgrade(manager);
        let shutdown = manager.sessions.shutdown.clone();
        manager
            .sessions
            .base
            .get_or_try_init(|| async move {
                let listener =
                    tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
                let base = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
                let router = Router::new()
                    .route(
                        "/hpp/:session/:resource",
                        get(serve_resource).head(serve_resource).options(preflight),
                    )
                    .with_state(weak);
                tokio::spawn(async move {
                    let _ = axum::serve(listener, router)
                        .with_graceful_shutdown(shutdown.cancelled_owned())
                        .await;
                });
                Ok::<_, PluginError>(base)
            })
            .await
            .cloned()
    }
}
impl Drop for MediaSessions {
    fn drop(&mut self) {
        self.shutdown.cancel();
        for s in self.sessions.lock().unwrap().values() {
            s.close_buffers();
        }
    }
}
impl Session {
    fn close_buffers(&self) {
        self.cancel.cancel();
        let buffers: Vec<_> = self
            .progressive_buffers
            .lock()
            .unwrap()
            .drain()
            .map(|(_, buf)| buf)
            .collect();
        for buf in buffers {
            buf.close();
        }
        self.hls_prefetch.pause();
    }

    pub(super) fn is_vod(&self) -> bool {
        self.vod && !self.live && self.local_media.is_none()
    }

    pub(super) fn is_dash(&self) -> bool {
        self.prepared
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|p| p.format == "dash")
    }

    pub(super) fn set_accel_note(&self, note: Option<String>) {
        *self.accel_note.lock().unwrap() = note;
    }

    pub(super) fn record_striped_egress(&self, egress: Option<&network::Egress>) {
        let Some(path) = egress.and_then(|e| e.path.as_deref()) else {
            return;
        };
        let mut set = self.striped_egresses.lock().unwrap();
        if set.len() < 16 {
            set.insert(path.to_owned());
        }
    }

    pub(super) fn multi_node_allowed(&self) -> bool {
        crate::proxy::multi_node_media_enabled()
            && !self.multi_node_disabled.load(Ordering::Acquire)
    }

    pub(super) fn disable_multi_node(&self) {
        self.multi_node_disabled.store(true, Ordering::Release);
    }

    pub(super) fn next_stripe_slot(&self) -> u64 {
        self.stripe_seq.fetch_add(1, Ordering::AcqRel)
    }

    fn register(&self, resource: Resource) -> Result<usize> {
        let mut all = self.resources.lock().unwrap();
        let offset = usize::from(self.local_media.is_some());
        if let Some(i) = all.iter().position(|r| r == &resource) {
            return Ok(i + offset);
        }
        if all.len() >= 50_000 {
            return Err(PluginError::invalid("媒体会话资源数量超限"));
        }
        all.push(resource);
        Ok(all.len() - 1 + offset)
    }
}
impl PluginManager {
    pub fn media_acceleration_status(
        &self,
        session_id: Option<&str>,
        version: Option<u64>,
    ) -> MediaAccelerationStatus {
        let enabled = self.stream_acceleration_enabled();
        let (ready, multi_enabled) = crate::proxy::multi_node_runtime_info();
        let build_multi_node = |disabled: bool, node_count: usize| MultiNodeStatusView {
            state: if !ready {
                "unavailable"
            } else if !multi_enabled {
                "off"
            } else if disabled {
                "fallback"
            } else {
                "active"
            },
            ready,
            enabled: multi_enabled,
            node_count,
        };
        let Some(session_id) = session_id.filter(|s| !s.is_empty()) else {
            return MediaAccelerationStatus {
                enabled,
                active: false,
                mode: "none",
                active_workers: 0,
                multi_node: build_multi_node(false, 0),
                reason: (!enabled).then(|| "已关闭多连接加速".into()),
            };
        };
        let session = self
            .sessions
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .filter(|s| !s.cancel.is_cancelled() && version.is_none_or(|v| v == s.version))
            .cloned();
        let Some(session) = session else {
            return MediaAccelerationStatus {
                enabled,
                active: false,
                mode: "none",
                active_workers: 0,
                multi_node: build_multi_node(false, 0),
                reason: Some("当前无活动播放会话".into()),
            };
        };
        let disabled = session.multi_node_disabled.load(Ordering::Acquire);
        let node_count = session.striped_egresses.lock().unwrap().len();
        let multi_node = build_multi_node(disabled, node_count);
        if let Some(local) = session.local_media.as_ref() {
            return match local {
                torrent::LocalMedia::Torrent { .. } => MediaAccelerationStatus {
                    enabled,
                    active: false,
                    mode: "torrent",
                    active_workers: 0,
                    multi_node,
                    reason: Some("BT 流使用独立分片下载".into()),
                },
                torrent::LocalMedia::StreamingProgressive(handle) => MediaAccelerationStatus {
                    enabled,
                    active: enabled,
                    mode: "attachedDownload",
                    active_workers: handle.active_workers(),
                    multi_node,
                    reason: (!enabled).then(|| "已关闭多连接加速".into()),
                },
                torrent::LocalMedia::StreamingArchive(handle) => MediaAccelerationStatus {
                    enabled,
                    active: enabled,
                    mode: "attachedDownload",
                    active_workers: handle.active_workers(),
                    multi_node,
                    reason: (!enabled).then(|| "已关闭多连接加速".into()),
                },
                _ => MediaAccelerationStatus {
                    enabled,
                    active: false,
                    mode: "local",
                    active_workers: 0,
                    multi_node,
                    reason: Some("本地文件无需多连接加速".into()),
                },
            };
        }
        if let Some(attached) = session.attached_download.lock().unwrap().as_ref() {
            return MediaAccelerationStatus {
                enabled,
                active: enabled,
                mode: "attachedDownload",
                active_workers: attached.active_workers(),
                multi_node,
                reason: (!enabled).then(|| "已关闭多连接加速".into()),
            };
        }
        if !enabled {
            return MediaAccelerationStatus {
                enabled: false,
                active: false,
                mode: "none",
                active_workers: 0,
                multi_node,
                reason: Some("已关闭多连接加速".into()),
            };
        }
        if session.live {
            return MediaAccelerationStatus {
                enabled: true,
                active: false,
                mode: "none",
                active_workers: 0,
                multi_node,
                reason: Some("直播流未启用多连接加速".into()),
            };
        }
        let buffers: Vec<_> = session
            .progressive_buffers
            .lock()
            .unwrap()
            .values()
            .filter(|b| !b.is_closed())
            .cloned()
            .collect();
        if !buffers.is_empty() {
            let active_workers = buffers.iter().map(|b| b.active_workers()).sum();
            return MediaAccelerationStatus {
                enabled: true,
                active: true,
                mode: if session.is_dash() {
                    "dash"
                } else {
                    "progressive"
                },
                active_workers,
                multi_node,
                reason: None,
            };
        }
        let (kind, active_workers) = session.hls_prefetch.status_snapshot();
        if let Some(kind) = kind {
            let mode = match kind {
                hls_prefetch::PrefetchTrackKind::Hls => "hls",
                hls_prefetch::PrefetchTrackKind::HlsByterange => "hlsByterange",
                hls_prefetch::PrefetchTrackKind::Dash => "dash",
            };
            return MediaAccelerationStatus {
                enabled: true,
                active: true,
                mode,
                active_workers,
                multi_node,
                reason: None,
            };
        }
        let reason = session
            .accel_note
            .lock()
            .unwrap()
            .clone()
            .or_else(|| Some("等待媒体分片请求".into()));
        MediaAccelerationStatus {
            enabled: true,
            active: false,
            mode: "none",
            active_workers: 0,
            multi_node,
            reason,
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn resolver_matches_host_patterns() {
        assert!(super::matches(
            "api.example.com",
            "https://api.example.com:8443/a?x=1"
        ));
        assert!(super::matches("*.example.com", "https://a.b.example.com/a"));
        assert!(!super::matches("*.example.com", "https://example.com/a"));
        assert!(!super::matches(
            "example.com",
            "https://example.com.evil.test/"
        ));
        assert!(super::matches("*", "https://any.example/a"));
        assert!(super::matches(
            "API.Example.com",
            "https://api.example.com/a"
        ));
        assert!(!super::matches("*", "not a URL"));
        assert!(super::matches(
            "page.example",
            "https://PAGE.EXAMPLE./watch"
        ));
        assert!(super::matches("*.example", "https://page.example./watch"));
        assert!(super::matches("[::1]", "http://[::1]/watch"));
    }

    #[tokio::test]
    async fn timed_upstream_body_aborts_stalled_stream_and_logs_timeout() {
        use axum::{body::Body, http::Response, routing::get, Router};
        use futures_util::StreamExt;
        use std::{sync::{Arc, Mutex}, time::Duration};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/stalled",
            get(|| async {
                let stream = futures_util::stream::once(async {
                    Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"first"))
                })
                .chain(futures_util::stream::pending());
                Response::builder()
                    .header("content-length", "10")
                    .body(Body::from_stream(stream))
                    .unwrap()
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        crate::ensure_rustls_provider();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let upstream = client.get(format!("{base}/stalled")).send().await.unwrap();
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let logged = logs.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let body = super::timed_upstream_body(
            upstream,
            None,
            cancel,
            Duration::from_millis(80),
            None,
            Some(Arc::new(move |msg| logged.lock().unwrap().push(msg.to_owned()))),
            "kind=image provider=test".into(),
        );
        let mut data = body.into_data_stream();
        assert_eq!(data.next().await.unwrap().unwrap(), b"first".as_slice());
        let stalled = tokio::time::timeout(Duration::from_secs(1), data.next())
            .await
            .expect("stalled chunk must time out")
            .expect("stalled chunk must yield error");
        assert!(stalled.is_err());
        let recorded = logs.lock().unwrap();
        assert!(recorded.iter().any(|line| line.contains("[media:stream-err]") && line.contains("code=TIMEOUT")));
        server.abort();
    }

    #[tokio::test]
    async fn timed_upstream_body_ends_cleanly_on_cancel() {
        use axum::{body::Body, http::Response, routing::get, Router};
        use futures_util::StreamExt;
        use std::{sync::{Arc, Mutex}, time::Duration};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/stalled",
            get(|| async {
                let stream = futures_util::stream::once(async {
                    Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"first"))
                })
                .chain(futures_util::stream::pending());
                Response::new(Body::from_stream(stream))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        crate::ensure_rustls_provider();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let upstream = client.get(format!("{base}/stalled")).send().await.unwrap();
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let logged = logs.clone();
        let cancel = tokio_util::sync::CancellationToken::new();
        let body = super::timed_upstream_body(
            upstream,
            None,
            cancel.clone(),
            Duration::from_secs(5),
            None,
            Some(Arc::new(move |msg| logged.lock().unwrap().push(msg.to_owned()))),
            "kind=media provider=test".into(),
        );
        let mut data = body.into_data_stream();
        assert_eq!(data.next().await.unwrap().unwrap(), b"first".as_slice());
        cancel.cancel();
        let ended = tokio::time::timeout(Duration::from_secs(1), data.next())
            .await
            .expect("cancelled stream must end immediately");
        assert!(ended.is_none());
        assert!(logs.lock().unwrap().is_empty());
        server.abort();
    }
}

fn origin(raw: &str) -> Result<String> {
    Ok(url::Url::parse(raw)
        .map_err(|_| PluginError::invalid("媒体 URL 无效"))?
        .origin()
        .ascii_serialization())
}
fn effective_headers(meta: &crate::model::Meta, extra: &Value) -> Result<Value> {
    let mut h = network::headers(&json!(meta.default_headers))?;
    h.extend(network::headers(extra)?);
    Ok(json!(h
        .iter()
        .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
        .collect::<BTreeMap<_, _>>()))
}
fn non_credentials(headers: &Value) -> Value {
    let mut v = headers.clone();
    if let Some(o) = v.as_object_mut() {
        o.retain(|k, _| {
            !k.eq_ignore_ascii_case("cookie") && !k.eq_ignore_ascii_case("authorization")
        });
    }
    v
}
fn resource(provider: &str, stream: &Value, headers: Value, kind: &str) -> Result<Resource> {
    let url = stream["url"]
        .as_str()
        .ok_or_else(|| PluginError::invalid("资源缺少 URL"))?
        .to_string();
    Ok(Resource {
        provider: provider.into(),
        credential_origin: origin(&url)?,
        url,
        headers,
        kind: kind.into(),
        subtitle_format: (kind == "subtitle").then(|| stream["format"].as_str().unwrap().into()),
        transforms: stream["transforms"].clone(),
        disk_cache: None,
        public_lineage: true,
        proxy_hint: None,
        dash_template: None,
        fallbacks: Vec::new(),
    })
}
fn matches(pattern: &str, value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let Ok(host) = crate::resolver_preferences::hostname(host) else {
        return false;
    };
    if pattern == "*" {
        true
    } else if let Some(domain) = pattern.strip_prefix("*.") {
        let Ok(domain) = crate::resolver_preferences::hostname(domain) else {
            return false;
        };
        host.len() > domain.len() + 1 && host.ends_with(&format!(".{domain}"))
    } else {
        crate::resolver_preferences::hostname(pattern).is_ok_and(|pattern| host == pattern)
    }
}
impl PluginManager {
    pub async fn register_torrent_file(
        self: &Arc<Self>,
        transfer: torrent::TorrentTransfer,
        file_index: u32,
    ) -> Result<PreparedMedia> {
        self.register_torrent_context(transfer, file_index, None).await
    }

    async fn register_torrent_context(
        self: &Arc<Self>,
        transfer: torrent::TorrentTransfer,
        file_index: u32,
        context: Option<TorrentContext>,
    ) -> Result<PreparedMedia> {
        let file = transfer.files().into_iter().find(|file| file.index == file_index)
            .ok_or_else(|| PluginError::new("NOT_FOUND", "所选文件不能在播放器打开"))?;
        let context = context.unwrap_or_else(|| TorrentContext::local(json!({})));
        let mut context = context;
        if context.provider == torrent_open::LOCAL_PROVIDER {
            context.playback["local"] = json!({"id":transfer.file_identity(file_index),"title":file.name});
        }
        context.playback["downloadable"] = json!(true);
        self.register_local_media(torrent::LocalMedia::Torrent { transfer, file }, context).await
    }

    async fn register_local_media(self: &Arc<Self>, media: torrent::LocalMedia, context: TorrentContext) -> Result<PreparedMedia> {
        self.register_local_media_with_download(media, context, None).await
    }

    async fn register_local_media_with_download(
        self: &Arc<Self>,
        media: torrent::LocalMedia,
        context: TorrentContext,
        download_id: Option<String>,
    ) -> Result<PreparedMedia> {
        let base = MediaSessions::start(self).await?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let TorrentContext { provider, providers, mut playback, choices, subtitles, audio_tracks } = context;
        let expires_at = playback["expiresAt"].as_u64();
        let format = match &media {
            torrent::LocalMedia::Archive(archive) => archive.format.clone(),
            torrent::LocalMedia::StreamingArchive(handle) => handle.format.clone(),
            _ => "progressive".into(),
        };
        let session = Session {
            version: 0,
            refresh_input: None,
            live: false,
            vod: false,
            prepared: Mutex::new(None),
            playback: AtomicBool::new(true),
            background: AtomicU64::new(0),
            last_used: AtomicU64::new(self.sessions.touch()),
            refreshing: AtomicBool::new(false),
            providers,
            cancel: CancellationToken::new(),
            resources: Mutex::new(Vec::new()),
            local_media: Some(media),
            download_id,
            attached_download: Mutex::new(None),
            expires_at,
            cache: preload::Cache::default(),
            progressive_buffers: Default::default(),
            hls_prefetch: Arc::new(hls_prefetch::HlsPrefetcher::default()),
            accel_note: Mutex::new(None),
            striped_egresses: Default::default(),
            multi_node_disabled: AtomicBool::new(false),
            stripe_seq: AtomicU64::new(0),
            egress: Mutex::new(BTreeMap::new()),
        };
        if matches!(
            session.local_media,
            Some(torrent::LocalMedia::Archive(_) | torrent::LocalMedia::StreamingArchive(_))
        ) {
            for field in ["subtitles", "audioTracks"] {
                if let Some(tracks) = playback.get_mut(field).and_then(Value::as_array_mut) {
                    for track in tracks {
                        if let Some(slot) = track["url"].as_str() {
                            track["url"] = json!(format!("{base}/hpp/{id}/{slot}?v=0"));
                        }
                    }
                }
            }
        } else {
            self.register_subtitles(&session, &base, &id, &provider, &mut playback, subtitles).await?;
            self.register_audio_tracks(&session, &base, &id, &provider, &mut playback, audio_tracks).await?;
        }
        let prepared = PreparedMedia {
            version: 0,
            session_id: id.clone(),
            url: format!("{base}/hpp/{id}/0?v=0"),
            format,
            provider_id: provider,
            playback,
            choices,
        };
        *session.prepared.lock().unwrap() = Some(prepared.clone());
        self.sessions.insert_session(id, session)?;
        Ok(prepared)
    }

    async fn register_subtitles(
        &self,
        session: &Session,
        base: &str,
        id: &str,
        provider: &str,
        playback: &mut Value,
        mut subtitle_providers: Vec<(String, Value)>,
    ) -> Result<()> {
        if !self.supports_media_feature("subtitle.ass") {
            subtitle_providers.retain(|(_, track)| track["format"] != "ass");
        }
        let mut subtitles = vec![];
        let mut identities = HashMap::new();
        let default_track = subtitle_providers
            .iter()
            .position(|(owner, track)| {
                owner == provider && track["default"] == true
            })
            .or_else(|| {
                subtitle_providers
                    .iter()
                    .position(|(_, track)| track["default"] == true)
            });
        for (track_index, (owner, mut track)) in subtitle_providers.into_iter().enumerate() {
            let address = url::Url::parse(track["url"].as_str().unwrap()).unwrap();
            let identity = json!([owner, address.path(), track["format"], track["language"], track["label"]]).to_string();
            let occurrence = identities.entry(identity.clone()).or_insert(0);
            track["id"] = json!(crate::disk_cache::digest(&format!("{identity}:{occurrence}")));
            *occurrence += 1;
            let mut subtitle = resource(
                &owner,
                &track,
                effective_headers(&self.meta(&owner).await?, &track["headers"])?,
                "subtitle",
            )?;
            if session.expires_at.is_none() { subtitle.disk_cache = Some(CacheKind::Subtitles); }
            let index = session.register(subtitle)?;
            track["url"] = json!(format!("{base}/hpp/{id}/{index}?v={}", session.version));
            if track["format"] == "srt" {
                track["format"] = json!("vtt");
            }
            if track.get("default").is_some() {
                track["default"] = json!(default_track == Some(track_index));
            }
            if let Some(o) = track.as_object_mut() {
                o.remove("headers");
            }
            subtitles.push(track);
        }
        playback["subtitles"] = json!(subtitles);
        Ok(())
    }

    async fn register_audio_tracks(
        &self,
        session: &Session,
        base: &str,
        session_id: &str,
        provider: &str,
        playback: &mut Value,
        tracks: Vec<(String, Value)>,
    ) -> Result<()> {
        let default = tracks.iter().position(|(owner, track)| owner == provider && track["default"] == true)
            .or_else(|| tracks.iter().position(|(_, track)| track["default"] == true));
        let mut prepared = Vec::with_capacity(tracks.len());
        for (position, (owner, mut track)) in tracks.into_iter().enumerate() {
            let kind = if track["format"] == "hls" { "playlist" } else { "media" };
            let headers = effective_headers(&self.meta(&owner).await?, &track["headers"])?;
            let index = session.register(resource(&owner, &track, headers, kind)?)?;
            let track_id = track["id"].as_str().unwrap();
            track["id"] = json!(format!("{owner}:{track_id}"));
            track["url"] = json!(format!("{base}/hpp/{session_id}/{index}?v={}", session.version));
            track["default"] = json!(default == Some(position));
            track.as_object_mut().unwrap().remove("headers");
            prepared.push(track);
        }
        if !prepared.is_empty() {
            playback["audioTracks"] = json!(prepared);
        }
        Ok(())
    }

    pub async fn prepare_assets(
        self: &Arc<Self>,
        plugin_id: &str,
        assets: Vec<Value>,
    ) -> Result<Value> {
        self.prepare_asset_batch(plugin_id, assets, false).await
    }

    pub(crate) async fn prepare_asset_batch(
        self: &Arc<Self>,
        plugin_id: &str,
        assets: Vec<Value>,
        cache_artwork: bool,
    ) -> Result<Value> {
        if assets.len() > 200 {
            return Err(PluginError::invalid("图片批次过大"));
        }
        let base = MediaSessions::start(self).await?;
        self.with_asset_provider(plugin_id, |meta, network, revision, image_rules| {
            let session = Arc::new(Session {
                version: 0,
                refresh_input: None,
                live: false,
                vod: false,
                prepared: Mutex::new(None),
                playback: AtomicBool::new(false),
                background: AtomicU64::new(0),
                last_used: AtomicU64::new(self.sessions.touch()),
                refreshing: AtomicBool::new(false),
                providers: BTreeMap::from([(plugin_id.into(), (network, revision))]),
                cancel: CancellationToken::new(),
                resources: Mutex::new(vec![]),
                local_media: None,
                download_id: None,
                attached_download: Mutex::new(None),
                expires_at: None,
                egress: Default::default(),
                cache: Default::default(),
                progressive_buffers: Default::default(),
                hls_prefetch: Arc::new(hls_prefetch::HlsPrefetcher::default()),
                accel_note: Mutex::new(None),
                striped_egresses: Default::default(),
                multi_node_disabled: AtomicBool::new(false),
                stripe_seq: AtomicU64::new(0),
            });
            let id = uuid::Uuid::new_v4().to_string();
            let mut urls = vec![];
            for asset in assets {
                let asset = crate::model::resource(asset, meta.allow_insecure_http)?;
                let mut asset = if let Some(url) = asset.as_str() {
                    json!({ "url": url })
                } else {
                    asset
                };
                asset["headers"] = effective_headers(meta, &asset["headers"])?;
                if let Some(fallbacks) = asset.get_mut("fallbacks").and_then(Value::as_array_mut) {
                    for fb in fallbacks {
                        let mut obj = if let Some(url) = fb.as_str() {
                            json!({ "url": url })
                        } else {
                            fb.clone()
                        };
                        obj["headers"] = effective_headers(meta, &obj["headers"])?;
                        *fb = obj;
                    }
                }
                let mut asset = crate::repair::apply_rules_to_asset(image_rules, &asset);
                let fallback_items = asset
                    .as_object_mut()
                    .and_then(|obj| obj.remove("fallbacks"))
                    .and_then(|v| match v {
                        Value::Array(items) => Some(items),
                        _ => None,
                    })
                    .unwrap_or_default();
                let mut image = build_image_resource(plugin_id, asset, cache_artwork)?;
                for item in fallback_items {
                    let mut item = if let Some(url) = item.as_str() {
                        json!({ "url": url })
                    } else {
                        item
                    };
                    if !item.get("headers").is_some_and(Value::is_object) {
                        item["headers"] = effective_headers(meta, &Value::Null)?;
                    }
                    image.fallbacks.push(build_image_resource(
                        plugin_id,
                        item,
                        cache_artwork,
                    )?);
                }
                let index = session.register(image)?;
                urls.push(format!("{base}/hpp/{id}/{index}"));
            }
            let mut all = self.sessions.sessions.lock().unwrap();
            MediaSessions::evict_parked_if_full(&mut all, 64);
            if all.len() >= 64 {
                return Err(PluginError::new("RATE_LIMITED", "媒体会话数量超限"));
            }
            all.insert(id.clone(), session);
            Ok(json!({ "sessionId": id, "urls": urls }))
        })
        .await
    }
    pub async fn prepare_media(
        self: &Arc<Self>,
        plugin_id: &str,
        params: Value,
        stream_index: usize,
        resolver_id: Option<String>,
        request_id: String,
    ) -> Result<PreparedMedia> {
        self.prepare_media_selected(
            plugin_id,
            params,
            PlaybackSelection {
                stream_index,
                resolver_id,
                ..Default::default()
            },
            request_id,
        )
        .await
    }
    pub async fn prepare_media_selected(
        self: &Arc<Self>,
        plugin_id: &str,
        params: Value,
        selection: PlaybackSelection,
        request_id: String,
    ) -> Result<PreparedMedia> {
        self.prepare_content_selected(
            plugin_id,
            "media.resolvePlayback",
            params,
            selection,
            request_id,
        )
        .await
    }
    pub async fn prepare_content_selected(
        self: &Arc<Self>,
        plugin_id: &str,
        method: &str,
        params: Value,
        selection: PlaybackSelection,
        request_id: String,
    ) -> Result<PreparedMedia> {
        let mut diagnosis = PlaybackDiagnosis::new(&request_id);
        let report_failure = params["reason"] != "preload";
        let mut result = self.prepare_diagnosed(plugin_id, method, params, selection, &request_id, &mut diagnosis).await;
        match &mut result {
            Ok(media) => self.diagnostics.save(diagnosis, Some(media)),
            Err(error) if report_failure && error.code != "CANCELLED" => {
                error.diagnosis_id = Some(request_id);
                self.diagnostics.save(diagnosis, None);
            }
            Err(_) => {}
        }
        result
    }

    pub(crate) async fn prepare_diagnosed(
        self: &Arc<Self>,
        plugin_id: &str,
        method: &str,
        params: Value,
        selection: PlaybackSelection,
        request_id: &str,
        diagnosis: &mut PlaybackDiagnosis,
    ) -> Result<PreparedMedia> {
        let result = self.prepare_selected(plugin_id, method, params, selection, request_id, diagnosis).await;
        if let Err(error) = &result {
            diagnosis.fail_preparation(error);
        }
        result
    }

    async fn prepare_selected(
        self: &Arc<Self>,
        plugin_id: &str,
        method: &str,
        params: Value,
        selection: PlaybackSelection,
        request_id: &str,
        diagnosis: &mut PlaybackDiagnosis,
    ) -> Result<PreparedMedia> {
        let _playback = self.playback_gate.read().await;
        if !matches!(
            method,
            "media.resolvePlayback" | "live.resolve" | "articles.getDetail"
        ) {
            return Err(PluginError::invalid("未知播放能力"));
        }
        let budget = self
            .meta(plugin_id)
            .await?
            .budget(if method == "articles.getDetail" {
                "media.resolvePlayback"
            } else {
                method
            });
        let allow_torrent = selection.allow_torrent && method == "media.resolvePlayback" && params["reason"] == "play";
        let mut opening = allow_torrent.then(|| self.sessions.torrent_requests.begin(request_id)).transpose()?;
        let budget = if allow_torrent { budget + Duration::from_secs(50) } else { budget };
        let result = tokio::time::timeout(
            budget,
            self.prepare_inner(
                plugin_id,
                method,
                params,
                selection,
                request_id.to_owned(),
                None,
                diagnosis,
            ),
        )
        .await;
        if result.is_err() {
            self.cancel(request_id).await;
        } else if let (Some(opening), Ok(Err(error))) = (&mut opening, &result) {
            opening.keep = error.playback_choices.as_ref().is_some_and(|choices| choices["torrentFiles"].is_object());
        }
        result.unwrap_or_else(|_| Err(PluginError::timeout()))
    }
    async fn prepare_inner(
        self: &Arc<Self>,
        plugin_id: &str,
        method: &str,
        params: Value,
        selection: PlaybackSelection,
        request_id: String,
        replacement: Option<(String, Arc<Session>)>,
        diagnosis: &mut PlaybackDiagnosis,
    ) -> Result<PreparedMedia> {
        let mut refresh_input = refresh::Input {
            plugin_id: plugin_id.into(),
            method: method.into(),
            params: params.clone(),
            selection: selection.clone(),
        };
        let base = MediaSessions::start(self).await?;
        let mut providers = BTreeMap::new();
        providers.insert(
            plugin_id.to_string(),
            (
                self.network(plugin_id).await?,
                self.revision(plugin_id).await?,
            ),
        );
        let mut playback = self
            .call(
                plugin_id,
                method,
                if method == "articles.getDetail" {
                    json!({"id":params["articleId"]})
                } else {
                    params.clone()
                },
                request_id.clone(),
            )
            .await?;
        diagnosis.pass(Stage::Plugin, "插件已返回播放数据");
        if method == "articles.getDetail" {
            // Article metadata never becomes media-session transport configuration.
            playback = crate::model::playback(
                json!({"streams":playback["streams"]}),
                self.meta(plugin_id).await?.allow_insecure_http,
                false,
            )?;
        }
        order_supported_streams(&mut playback)?;
        let mut selected = playback["streams"]
            .get(selection.stream_index)
            .cloned()
            .ok_or_else(|| PluginError::invalid("播放流序号不存在"))?;
        let mut provider = plugin_id.to_string();
        let mut choices = json!({"source": {
            "pluginId": plugin_id, "servers": playback["servers"].as_array().cloned().unwrap_or_default(),
            "streams": stream_choices(&playback), "streamIndex": selection.stream_index,
            "serverId": selected.get("serverId").or_else(|| params.get("serverId"))
        }});
        let mut subtitle_providers = playback["subtitles"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|s| (provider.clone(), s))
            .collect::<Vec<_>>();
        let mut audio_tracks = playback["audioTracks"].as_array().into_iter().flatten()
            .map(|track| (provider.clone(), track.clone()))
            .collect::<Vec<_>>();
        if selected["kind"] == "page" {
            let url = selected["url"].as_str().unwrap();
            let host = crate::resolver_preferences::hostname(
                url::Url::parse(url).unwrap().host_str().unwrap(),
            )?;
            // An explicit provider declared by the stream takes precedence over a saved UI preference.
            let forced = selected["resolverId"].as_str().is_some();
            let wanted = selected["resolverId"]
                .as_str()
                .map(String::from)
                .or_else(|| {
                    selection
                        .resolver_id
                        .filter(|_| selection.resolver_host.as_ref().is_none_or(|h| h == &host))
                });
            let installed = self
                .list()
                .await
                .into_iter()
                .filter(|p| {
                    p.enabled
                        && p.meta.kind == "resolver"
                        && matches!(p.status.as_str(), "ready" | "unloaded")
                })
                .collect::<Vec<_>>();
            let matching = installed
                .iter()
                .filter(|p| p.meta.matches.iter().any(|m| matches(m, url)))
                .collect::<Vec<_>>();
            let offered = if matching.is_empty() {
                installed.iter().collect::<Vec<_>>()
            } else {
                matching.clone()
            };
            choices["resolverRoute"] = json!({"host":host,"forced":forced,
                "resolvers":offered.iter().map(|p|json!({"id":p.meta.id,"name":p.meta.name})).collect::<Vec<_>>()});
            let saved = self.resolver_preferences.get().get(&host).cloned();
            let resolver = if let Some(id) = wanted {
                installed.iter().find(|p| p.meta.id == id).ok_or_else(|| {
                    let mut e = PluginError::new("UNSUPPORTED", "指定解析器不可用");
                    e.playback_choices = Some(choices.clone());
                    e
                })?
            } else if let Some(saved) = matching.iter().find(|p| saved.as_ref() == Some(&p.meta.id))
            {
                saved
            } else if matching.len() == 1 {
                matching[0]
            } else {
                let mut e = PluginError::new(
                    "INTERACTION_REQUIRED",
                    if matching.is_empty() {
                        "该来源需要安装或手动选择解析器"
                    } else {
                        "请选择匹配的解析器"
                    },
                );
                e.details = Some(
                    json!({"resolverHost":host,"resolvers":offered.iter().map(|p|json!({"id":p.meta.id,"name":p.meta.name})).collect::<Vec<_>>()}),
                );
                e.playback_choices = Some(choices.clone());
                return Err(e);
            };
            provider = resolver.meta.id.clone();
            choices["resolverRoute"]["selectedId"] = json!(provider);
            providers.insert(
                provider.clone(),
                (
                    self.network(&provider).await?,
                    self.revision(&provider).await?,
                ),
            );
            let source_headers =
                effective_headers(&self.meta(plugin_id).await?, &selected["headers"])?;
            let resolver_server_id = selection.resolver_servers.get(&provider).cloned();
            let mut resolver_params = json!({"url":url,"headers":non_credentials(&source_headers),"reason":params["reason"],"codecs":params["codecs"]});
            if let Some(height) = params.get("maxHeight") {
                resolver_params["maxHeight"] = height.clone();
            }
            if let Some(server) = &resolver_server_id.as_ref().filter(|s| !s.is_empty()) {
                resolver_params["serverId"] = json!(server);
            }
            let mut resolved = self
                .call(&provider, "resolver.resolve", resolver_params, request_id.clone())
                .await
                .map_err(|mut e| {
                    e.playback_choices = Some(choices.clone());
                    e
                })?;
            order_supported_streams(&mut resolved)?;
            selected = resolved["streams"]
                .get(selection.resolver_stream_index)
                .cloned()
                .ok_or_else(|| PluginError::internal("解析器没有可播放流"))?;
            choices["resolver"] = json!({"pluginId":provider,"name":resolver.meta.name,
                "servers":resolved["servers"].as_array().cloned().unwrap_or_default(),
                "streams":stream_choices(&resolved),"streamIndex":selection.resolver_stream_index,
                "serverId":selected.get("serverId").cloned().or_else(|| resolver_server_id.filter(|s| !s.is_empty()).map(Value::String))
            });
            subtitle_providers.extend(
                resolved["subtitles"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| (provider.clone(), s)),
            );
            audio_tracks.extend(
                resolved["audioTracks"].as_array().into_iter().flatten()
                    .map(|track| (provider.clone(), track.clone())),
            );
            for key in ["durationSec", "resumeSec", "skip"] {
                if let Some(v) = resolved.get(key) {
                    playback[key] = v.clone();
                }
            }
            playback["expiresAt"] = json!([
                playback["expiresAt"].as_u64(),
                resolved["expiresAt"].as_u64()
            ]
            .into_iter()
            .flatten()
            .min());
            playback["streams"] = resolved["streams"].clone();
        }
        if selected["kind"] == "external" {
            let mut error = PluginError::new("INTERACTION_REQUIRED", "请选择外部线路并确认打开");
            if selection.allow_external && params["reason"] == "play" {
                if playback["expiresAt"].as_u64().is_some_and(|time| time <= now()) {
                    return Err(PluginError::new("AUTH_EXPIRED", "外部地址已过期，请刷新播放"));
                }
                choices["external"] = json!({
                    "url":selected["url"],
                    "app":selected["external"]["app"],
                    "mime":selected["external"]["mime"],
                    "expiresAt":playback["expiresAt"],
                });
            }
            error.playback_choices = Some(choices);
            return Err(error);
        }
        if selected["kind"] == "torrent" {
            diagnosis.pass(Stage::Resolve, "已选择 BT 线路");
            return self.prepare_torrent(&request_id, &selected, TorrentContext {
                provider, providers, playback, choices, subtitles: subtitle_providers, audio_tracks,
            }).await;
        }
        let format = selected["format"].as_str().unwrap_or("").to_string();
        if !matches!(format.as_str(), "hls" | "progressive" | "dash") {
            let mut e = PluginError::new("UNSUPPORTED", "当前播放器尚不支持该媒体格式");
            e.playback_choices = Some(choices);
            return Err(e);
        }
        diagnosis.pass(Stage::Resolve, if choices["resolver"].is_object() {
            "解析器已返回媒体"
        } else {
            "已选择直连媒体"
        });
        if format == "progressive"
            && selected["transforms"]
                .as_object()
                .is_some_and(|v| !v.is_empty())
        {
            return Err(PluginError::new(
                "UNSUPPORTED",
                "不支持对完整普通视频执行字节变换",
            ));
        }
        if let Some(server) = choices["source"]["serverId"].as_str() {
            refresh_input.params["serverId"] = json!(server);
        }
        if let Some(resolver) = choices["resolver"]["pluginId"].as_str() {
            refresh_input.selection.resolver_id = Some(resolver.into());
            refresh_input.selection.resolver_host =
                choices["resolverRoute"]["host"].as_str().map(String::from);
            if let Some(server) = choices["resolver"]["serverId"].as_str() {
                refresh_input
                    .selection
                    .resolver_servers
                    .insert(resolver.into(), server.into());
            }
        }
        let attached_download = if method == "media.resolvePlayback"
            && selected["live"] != true
            && params["reason"] != "refresh"
        {
            let mut input = refresh_input.clone();
            input.params["reason"] = json!("refresh");
            self.downloads
                .attached_for_source(&DownloadSource::Plugin { input }, &format)
        } else {
            None
        };
        let session = Arc::new(Session {
            version: replacement.as_ref().map_or(0, |(_, old)| old.version + 1),
            refresh_input: Some(refresh_input),
            live: method == "live.resolve" || selected["live"] == true,
            vod: method != "live.resolve" && selected["live"] != true,
            prepared: Mutex::new(None),
            playback: AtomicBool::new(params["reason"] != "preload"),
            background: AtomicU64::new(0),
            last_used: AtomicU64::new(self.sessions.touch()),
            refreshing: AtomicBool::new(false),
            providers,
            cancel: CancellationToken::new(),
            resources: Mutex::new(vec![]),
            local_media: None,
            download_id: None,
            attached_download: Mutex::new(attached_download),
            expires_at: playback["expiresAt"].as_u64(),
            egress: Default::default(),
            cache: Default::default(),
            progressive_buffers: Default::default(),
            hls_prefetch: Arc::new(hls_prefetch::HlsPrefetcher::default()),
            accel_note: Mutex::new(None),
            striped_egresses: Default::default(),
            multi_node_disabled: AtomicBool::new(false),
            stripe_seq: AtomicU64::new(0),
        });
        let mut primary = resource(
            &provider,
            &selected,
            effective_headers(&self.meta(&provider).await?, &selected["headers"])?,
            match format.as_str() { "hls" => "playlist", "dash" => "dash", _ => "media" },
        )?;
        if format == "progressive" && method == "media.resolvePlayback" && session.expires_at.is_none() && selected["live"] != true {
            primary.disk_cache = Some(CacheKind::Video);
        }
        let root = session.register(primary)?;
        let id = replacement
            .as_ref()
            .map_or_else(|| uuid::Uuid::new_v4().to_string(), |(id, _)| id.clone());
        self.register_subtitles(&session, &base, &id, &provider, &mut playback, subtitle_providers).await?;
        self.register_audio_tracks(&session, &base, &id, &provider, &mut playback, audio_tracks).await?;
        playback["downloadable"] = json!(method == "media.resolvePlayback" && selected["live"] != true);
        playback.as_object_mut().unwrap().remove("streams");
        let mut all = self.sessions.sessions.lock().unwrap();
        if replacement.is_none() {
            MediaSessions::evict_parked_if_full(&mut all, 64);
            if all.len() >= 64 {
                return Err(PluginError::new(
                    "RATE_LIMITED",
                    "媒体会话数量超限，请关闭闲置播放",
                ));
            }
        }
        if let Some((_, old)) = &replacement {
            if old.cancel.is_cancelled()
                || !all
                    .get(&id)
                    .is_some_and(|current| Arc::ptr_eq(current, old))
            {
                return Err(PluginError::cancelled());
            }
            session
                .playback
                .store(old.playback.load(Ordering::Acquire), Ordering::Release);
        }
        let prepared = PreparedMedia {
            version: session.version,
            session_id: id.clone(),
            url: format!("{base}/hpp/{id}/{root}?v={}", session.version),
            format,
            provider_id: provider,
            playback,
            choices,
        };
        *session.prepared.lock().unwrap() = Some(prepared.clone());
        all.insert(id, session);
        if let Some((_, old)) = replacement {
            old.close_buffers();
            old.cache.cancel();
        }
        Ok(prepared)
    }
}
async fn preflight() -> Response<Body> {
    cors(Response::builder().status(204).body(Body::empty()).unwrap())
}
fn cors(mut r: Response<Body>) -> Response<Body> {
    for (k, v) in [
        ("access-control-allow-origin", "*"),
        ("access-control-allow-methods", "GET, HEAD, OPTIONS"),
        ("access-control-allow-headers", "Range, If-Range"),
        (
            "access-control-expose-headers",
            "Content-Range, Accept-Ranges, Content-Length",
        ),
    ] {
        r.headers_mut()
            .insert(k, axum::http::HeaderValue::from_static(v));
    }
    r
}
async fn await_with_slow_log<F, T>(
    manager: &PluginManager,
    cancel: &CancellationToken,
    delay: Duration,
    label: &str,
    context: &str,
    fut: F,
) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    let started = std::time::Instant::now();
    tokio::pin!(fut);
    let mut warned = false;
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            out = &mut fut => return out,
            _ = tokio::time::sleep(delay), if !warned => {
                warned = true;
                manager.debug_log(&format!(
                    "[{label}] {context} elapsed_ms={} (still pending)",
                    started.elapsed().as_millis()
                ));
            }
        }
    }
}

async fn serve_resource(
    State(weak): State<Weak<PluginManager>>,
    Path((id, index)): Path<(String, usize)>,
    Query(query): Query<HashMap<String, String>>,
    method: Method,
    headers: HeaderMap,
) -> Response<Body> {
    let manager = weak.upgrade();
    let mut observed_session = None;
    let result = async {
        let manager = manager.as_ref().ok_or_else(PluginError::cancelled)?;
        let session = manager
            .sessions
            .sessions
            .lock()
            .unwrap()
            .get(&id)
            .cloned()
            .ok_or_else(|| PluginError::new("NOT_FOUND", "媒体会话已释放"))?;
        if session.cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let version = query.get("v").map(|v| v.parse::<u64>()).transpose().map_err(|_| PluginError::invalid("媒体版本无效"))?.unwrap_or(0);
        if version != session.version { return Err(PluginError::cancelled()); }
        session.last_used.store(manager.sessions.touch(), Ordering::Release);
        observed_session = (method == Method::GET).then(|| session.clone());
        let pending = manager.sessions.refreshing.lock().unwrap().get(&id).map(|task| task.subscribe());
        if let Some(mut pending) = pending {
            loop {
                if let Some(result) = pending.borrow().clone() {
                    result?;
                    return Err(PluginError::cancelled());
                }
                tokio::select! {
                    _ = session.cancel.cancelled() => return Err(PluginError::cancelled()),
                    changed = pending.changed() => changed.map_err(|_| PluginError::internal("媒体刷新缺少结果"))?,
                }
            }
        }
        for (owner, (_, revision)) in &session.providers {
            if !revision.is_empty() && !manager.revision(owner).await.is_ok_and(|v| v == *revision) {
                return Err(PluginError::cancelled());
            }
        }
        if session.expires_at.is_some_and(|t| t <= now()) {
            return Err(PluginError::new(
                "AUTH_EXPIRED",
                "播放地址已过期，请刷新播放",
            ));
        }
        match session.local_media.as_ref() {
            Some(torrent::LocalMedia::StreamingProgressive(handle)) => {
                return Box::pin(handle.serve_http(manager, method, &headers, session.cancel.clone()))
                    .await;
            }
            Some(torrent::LocalMedia::StreamingArchive(handle)) => {
                return Box::pin(handle.serve_slot(manager, index, method, &headers, session.cancel.clone()))
                    .await;
            }
            _ => {}
        }
        let local = match session.local_media.as_ref() {
            Some(torrent::LocalMedia::Archive(archive)) => Some(torrent::LocalMedia::File(archive.open(index)?)),
            Some(media) if index == 0 => Some(media.clone()),
            _ => None,
        };
        if let Some(media) = local {
            manager.sessions.foreground.fetch_add(1, Ordering::AcqRel);
            let foreground = Foreground(manager.sessions.foreground.clone());
            let permit = tokio::select! {
                _ = session.cancel.cancelled() => return Err(PluginError::cancelled()),
                value = MEDIA_TRANSFERS.clone().acquire_owned() => value.map_err(|_| PluginError::cancelled())?,
            };
            let response = media.response(method, &headers, session.cancel.clone(), permit);
            let (parts, body) = response.into_parts();
            let stream = body.into_data_stream().map(move |chunk| {
                let _keep = &foreground;
                chunk
            });
            return Ok(Response::from_parts(parts, Body::from_stream(stream)));
        }
        let resource_index = index - usize::from(session.local_media.is_some());
        let mut resource = session
            .resources
            .lock()
            .unwrap()
            .get(resource_index)
            .cloned()
            .ok_or_else(|| PluginError::new("NOT_FOUND", "媒体资源不存在"))?;
        if matches!(resource.kind.as_str(), "image" | "subtitle" | "audio") {
            observed_session = None;
        }
        let resolved_url = if let Some(template) = resource.dash_template.take() {
            let resolved = template.resolve(&resource.url, &query)?;
            resource.url = resolved.clone();
            Some(resolved)
        } else {
            None
        };
        let attached_route = {
            let attached = session.attached_download.lock().unwrap();
            match attached.as_ref() {
                Some(crate::downloads::AttachedDownload::Progressive(handle))
                    if resource.kind == "media" =>
                {
                    Some((Some(handle.clone()), None))
                }
                Some(crate::downloads::AttachedDownload::Segments(handle))
                    if !matches!(resource.kind.as_str(), "playlist" | "dash") =>
                {
                    handle
                        .slot_for_url(&resource.url)
                        .map(|slot| (None, Some((handle.clone(), slot))))
                }
                _ => None,
            }
        };
        if let Some((progressive, segment)) = attached_route {
            if let Some(handle) = progressive {
                return Box::pin(handle.serve_http(manager, method, &headers, session.cancel.clone()))
                    .await;
            }
            if let Some((handle, slot)) = segment {
                return Box::pin(handle.serve_slot(manager, slot, method, &headers, session.cancel.clone()))
                    .await;
            }
        }
        let (gate, foreground) = if resource.kind == "image" {
            (&*IMAGE_TRANSFERS, None)
        } else {
            // Foreground media can interrupt speculative I/O, not just jump a queue.
            let sessions = manager.sessions.sessions.lock().unwrap();
            manager.sessions.foreground.fetch_add(1, Ordering::AcqRel);
            for candidate in sessions.values() {
                candidate.cache.cancel();
            }
            (&*MEDIA_TRANSFERS, Some(Foreground(manager.sessions.foreground.clone())))
        };
        let log_context = format!("session={id} index={index} kind={} provider={}", resource.kind, resource.provider);
        let permit = await_with_slow_log(
            manager,
            &session.cancel,
            SLOW_MEDIA_QUEUE_DELAY,
            "media:queue-slow",
            &log_context,
            async {
                gate.clone()
                    .acquire_owned()
                    .await
                    .map_err(|_| PluginError::cancelled())
            },
        )
        .await?;
        let response = await_with_slow_log(
            manager,
            &session.cancel,
            SLOW_MEDIA_PROXY_DELAY,
            "media:proxy-slow",
            &log_context,
            proxy(
                manager,
                &session,
                &id,
                resource_index,
                resource,
                method,
                headers,
                resolved_url,
            ),
        )
        .await?;
        let (parts, body) = response.into_parts();
        // Keep the permit for the streamed body, not only until response headers.
        let stream = body.into_data_stream().map(move |chunk| {
            let _keep = (&permit, &foreground);
            chunk
        });
        Ok(Response::from_parts(parts, Body::from_stream(stream)))
    }
    .await;
    let result = match (manager, observed_session, result) {
        (Some(manager), Some(session), Ok(response)) if !session.cancel.is_cancelled() => {
            let version = session.version;
            let status = response.status();
            if !status.is_success() {
                let mut error = PluginError::new("UPSTREAM_ERROR", "媒体请求失败");
                error.details = Some(json!({"status": status.as_u16()}));
                manager.diagnostics.observe_read(&id, version, Err(error));
                return cors(response);
            }
            let (parts, body) = response.into_parts();
            let mut received = false;
            let cancel = session.cancel.clone();
            let manager = Arc::downgrade(&manager);
            let stream = body.into_data_stream().map(move |chunk| {
                if let Some(manager) = manager.upgrade().filter(|_| !cancel.is_cancelled()) {
                    match &chunk {
                        Ok(bytes) if !received && !bytes.is_empty() => {
                            received = true;
                            manager.diagnostics.observe_read(&id, version, Ok(()));
                        }
                        Err(_) => manager.diagnostics.observe_read(&id, version,
                            Err(PluginError::new("NETWORK", "媒体读取中断"))),
                        Ok(_) => {}
                    }
                }
                chunk
            });
            Ok(Response::from_parts(parts, Body::from_stream(stream)))
        }
        (Some(manager), Some(session), Err(error)) if !session.cancel.is_cancelled() => {
            if matches!(error.code.as_str(), "TIMEOUT" | "INTERNAL" | "NETWORK") {
                manager.debug_log(&format!(
                    "[media:error] session={id} index={index} code={}",
                    error.code
                ));
            }
            manager.diagnostics.observe_read(&id, session.version, Err(error.clone()));
            Err(error)
        }
        (Some(manager), None, Err(error)) if matches!(error.code.as_str(), "TIMEOUT" | "INTERNAL" | "NETWORK") => {
            manager.debug_log(&format!(
                "[media:error] session={id} index={index} code={}",
                error.code
            ));
            Err(error)
        }
        (_, _, result) => result,
    };
    cors(result.unwrap_or_else(|e| {
        Response::builder()
            .status(match e.code.as_str() {
                "NOT_FOUND" => 404,
                "CANCELLED" => 410,
                "AUTH_EXPIRED" => 401,
                "UNSUPPORTED" => 422,
                _ => 502,
            })
            .header("content-type", "text/plain; charset=utf-8")
            .body(Body::from(e.message))
            .unwrap()
    }))
}
async fn proxy(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    resource_index: usize,
    r: Resource,
    method: Method,
    incoming: HeaderMap,
    resolved_url: Option<String>,
) -> Result<Response<Body>> {
    proxy_striped(
        manager,
        session,
        id,
        resource_index,
        r,
        method,
        incoming,
        None,
        resolved_url,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn proxy_striped(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    resource_index: usize,
    mut r: Resource,
    method: Method,
    incoming: HeaderMap,
    stripe_slot: Option<u64>,
    resolved_url: Option<String>,
) -> Result<Response<Body>> {
    let route = session.providers[&r.provider].0.proxy_route();
    route.prefer_proxy(r.proxy_hint);
    if stripe_slot.is_some() {
        return proxy_upstream_striped(
            manager,
            session,
            id,
            Some(resource_index),
            r,
            &route,
            method,
            incoming,
            MAX_RESOURCE,
            stripe_slot,
        )
        .await;
    }
    if r.kind == "image" && !r.fallbacks.is_empty() {
        return proxy_image_with_fallbacks(manager, session, r, &route, method, incoming).await;
    }
    let accelerate = stream_buffer::can_accelerate(manager, session, &r, &method, &incoming);
    let active_buf = if r.kind == "media" && (accelerate || method == Method::HEAD) {
        session
            .progressive_buffers
            .lock()
            .unwrap()
            .get(&resource_index)
            .cloned()
    } else {
        None
    };
    if let Some(buf) = active_buf {
        let network = &session.providers[&r.provider].0;
        if let Ok(target) = network
            .target(&r.url)
            .and_then(|url| network.rewrite_url(url))
        {
            if let Some(route_key) = network.cache_route_key(&route, &target).await {
                if let Some(resp) = buf
                    .serve_active(&method, &incoming, &route_key, network.strict())
                    .await
                {
                    return Ok(resp);
                }
            }
        }
    }
    if accelerate {
        let network = &session.providers[&r.provider].0;
        if let Ok(target) = network
            .target(&r.url)
            .and_then(|url| network.rewrite_url(url))
        {
            if let Some(route_key) = network.cache_route_key(&route, &target).await {
                if let Some(resp) = stream_buffer::try_seed_from_cache(
                    manager,
                    session,
                    id,
                    resource_index,
                    &r,
                    &route_key,
                    network.strict(),
                    &incoming,
                ) {
                    return Ok(resp);
                }
            }
        }
    }
    let prefetch_key = hls_prefetch::match_managed(
        manager,
        session,
        &r,
        &method,
        &incoming,
        resource_index,
        resolved_url.as_deref(),
    );
    let hls_route_key = if prefetch_key.is_some() {
        let network = &session.providers[&r.provider].0;
        match network
            .target(&r.url)
            .and_then(|url| network.rewrite_url(url))
        {
            Ok(target) => network.cache_route_key(&route, &target).await,
            Err(_) => None,
        }
    } else {
        None
    };
    if let Some(response) = preload::cached(manager, session, id, resource_index, &r, &route, &method, &incoming).await? {
        if let Some(ref key) = prefetch_key {
            let strict = session.providers[&r.provider].0.strict();
            session.hls_prefetch.schedule_lookahead(
                manager,
                session,
                id,
                key,
                hls_route_key,
                strict,
            );
        }
        return Ok(response);
    }
    if let Some(ref key) = prefetch_key {
        if key.range.is_none() && key.resolved_url.is_none() {
            if let Some(response) = hls_prefetch::try_disk_cache_hit(manager, session, &r, &route).await? {
                let strict = session.providers[&r.provider].0.strict();
                session.hls_prefetch.schedule_lookahead(
                    manager,
                    session,
                    id,
                    key,
                    hls_route_key,
                    strict,
                );
                return Ok(preload::capture_foreground(
                    manager,
                    session,
                    id,
                    resource_index,
                    &r,
                    &incoming,
                    response,
                ));
            }
        }
        let strict = session.providers[&r.provider].0.strict();
        if let Some(response) = session
            .hls_prefetch
            .fetch_or_join(
                manager,
                session,
                id,
                key,
                &r,
                hls_route_key,
                strict,
            )
            .await?
        {
            return Ok(response);
        }
    }
    if method == Method::GET && r.kind == "playlist" && session.expires_at.is_none()
        && r.public_lineage && r.transforms.as_object().is_none_or(|transforms| transforms.is_empty())
    {
        if let Some(response) = playlists::proxy(manager, session, id, resource_index, &mut r, &route, &incoming).await? {
            return Ok(response);
        }
    }
    if let Some(kind) = r.disk_cache.filter(|_| method == Method::GET && !incoming.contains_key("if-range")) {
        let response = if r.kind == "media" {
            disk::progressive(manager, session, id, &r, &route, &incoming).await?
        } else if !incoming.contains_key("range") {
            disk::proxy(manager, session, &r, &route, kind).await?
        } else { None };
        if let Some(response) = response {
            if accelerate {
                if response.status() == StatusCode::PARTIAL_CONTENT {
                    let network = &session.providers[&r.provider].0;
                    let route_key = match network
                        .target(&r.url)
                        .and_then(|url| network.rewrite_url(url))
                    {
                        Ok(target) => network.cache_route_key(&route, &target).await,
                        Err(_) => None,
                    };
                    let total = response
                        .headers()
                        .get("content-range")
                        .and_then(|v| v.to_str().ok())
                        .and_then(preload::content_range)
                        .map(|(_, _, total)| total);
                    if total.is_some_and(|t| t >= stream_buffer::MIN_ACCELERATE_TOTAL)
                        && response.extensions().get::<url::Url>().is_some()
                    {
                        session.set_accel_note(None);
                        return Ok(stream_buffer::maybe_start_from_response(
                            manager,
                            session,
                            id,
                            resource_index,
                            &r,
                            route_key,
                            network.strict(),
                            response,
                        ));
                    } else if total.is_some_and(|t| t < stream_buffer::MIN_ACCELERATE_TOTAL) {
                        session.set_accel_note(Some("文件小于 4 MiB，未启用并发分片".into()));
                    }
                } else if response.status() == StatusCode::OK {
                    session.set_accel_note(Some("来源不支持 Range 分片请求".into()));
                }
            }
            return Ok(preload::capture_foreground(
                manager,
                session,
                id,
                resource_index,
                &r,
                &incoming,
                response,
            ));
        }
    }
    let response = proxy_upstream(
        manager,
        session,
        id,
        Some(resource_index),
        r.clone(),
        &route,
        method.clone(),
        incoming.clone(),
        MAX_RESOURCE,
    )
    .await?;
    if accelerate {
        if response.status() == StatusCode::PARTIAL_CONTENT {
            let network = &session.providers[&r.provider].0;
            let route_key = match network
                .target(&r.url)
                .and_then(|url| network.rewrite_url(url))
            {
                Ok(target) => network.cache_route_key(&route, &target).await,
                Err(_) => None,
            };
            let total = response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(preload::content_range)
                .map(|(_, _, total)| total);
            if total.is_some_and(|t| t >= stream_buffer::MIN_ACCELERATE_TOTAL)
                && response.extensions().get::<url::Url>().is_some()
            {
                session.set_accel_note(None);
                return Ok(stream_buffer::maybe_start_from_response(
                    manager,
                    session,
                    id,
                    resource_index,
                    &r,
                    route_key,
                    network.strict(),
                    response,
                ));
            } else if total.is_some_and(|t| t < stream_buffer::MIN_ACCELERATE_TOTAL) {
                session.set_accel_note(Some("文件小于 4 MiB，未启用并发分片".into()));
            }
        } else if response.status() == StatusCode::OK {
            session.set_accel_note(Some("来源不支持 Range 分片请求".into()));
        }
    }
    Ok(if method == Method::GET {
        preload::capture_foreground(
            manager,
            session,
            id,
            resource_index,
            &r,
            &incoming,
            response,
        )
    } else {
        response
    })
}

fn build_image_resource(
    plugin_id: &str,
    item: Value,
    cache_artwork: bool,
) -> Result<Resource> {
    let mut item = if let Some(url) = item.as_str() {
        json!({ "url": url })
    } else {
        item
    };
    item["transforms"] = json!({ "image": item["transform"] });
    let headers = item
        .get("headers")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut image = resource(plugin_id, &item, headers, "image")?;
    let cacheable_transform = image.transforms["image"].is_null()
        || image.transforms["image"]["type"].as_str() == Some("aes-cbc");
    if cache_artwork && cacheable_transform {
        image.disk_cache = Some(CacheKind::Images);
    }
    Ok(image)
}

pub(super) fn issue_kind_for_status(status: StatusCode) -> crate::repair::ImageIssueKind {
    match status.as_u16() {
        401 | 403 => crate::repair::ImageIssueKind::Forbidden,
        404 | 410 => crate::repair::ImageIssueKind::NotFound,
        _ => crate::repair::ImageIssueKind::UpstreamError,
    }
}

pub(super) async fn next_upstream_chunk(
    upstream: &mut reqwest::Response,
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<Option<axum::body::Bytes>> {
    tokio::select! {
        _ = cancel.cancelled() => Err(PluginError::cancelled()),
        v = tokio::time::timeout(timeout, upstream.chunk()) => {
            v.map_err(|_| PluginError::timeout())?
                .map_err(|_| PluginError::new("NETWORK", "媒体读取失败"))
        }
    }
}

pub(super) fn timed_upstream_body(
    upstream: reqwest::Response,
    first_chunk: Option<axum::body::Bytes>,
    cancel: CancellationToken,
    timeout: Duration,
    active_route: Option<crate::proxy::Route>,
    logger: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    log_context: String,
) -> Body {
    Body::from_stream(futures_util::stream::try_unfold(
        (upstream, first_chunk, cancel, timeout, active_route, logger, log_context),
        |(mut upstream, mut first, cancel, timeout, active_route, logger, log_context)| async move {
            if let Some(chunk) = first.take() {
                return Ok::<_, PluginError>(Some((
                    chunk,
                    (upstream, first, cancel, timeout, active_route, logger, log_context),
                )));
            }
            match next_upstream_chunk(&mut upstream, &cancel, timeout).await {
                Ok(Some(chunk)) => Ok(Some((
                    chunk,
                    (upstream, first, cancel, timeout, active_route, logger, log_context),
                ))),
                Ok(None) => Ok(None),
                Err(err) if err.code == "CANCELLED" => Ok(None),
                Err(err) => {
                    if let Some(logger) = &logger {
                        logger(&format!("[media:stream-err] {log_context} code={}", err.code));
                    }
                    Err(err)
                }
            }
        },
    ))
}

pub(super) async fn read_first_non_empty_chunk(
    upstream: &mut reqwest::Response,
    cancel: &CancellationToken,
) -> Result<Option<axum::body::Bytes>> {
    loop {
        match next_upstream_chunk(upstream, cancel, STREAM_CHUNK_TIMEOUT).await? {
            Some(bytes) if bytes.is_empty() => continue,
            other => return Ok(other),
        }
    }
}

async fn apply_plugin_image_transform(
    manager: &Arc<PluginManager>,
    session: &Session,
    r: &Resource,
    t: &Value,
    final_url: &str,
    data: Vec<u8>,
    mut content_type: String,
) -> Result<(Vec<u8>, String)> {
    let params = Transfer::Object(BTreeMap::from([
        ("url".into(), Transfer::String(final_url.to_owned())),
        ("kind".into(), Transfer::String(r.kind.clone())),
        ("name".into(), Transfer::from_json(t["name"].clone())),
        ("state".into(), Transfer::from_json(t["state"].clone())),
        ("data".into(), Transfer::Bytes(data)),
        ("contentType".into(), Transfer::String(content_type.clone())),
    ]));
    let call = manager.call_transfer(
        &r.provider,
        "transformResource",
        params,
        uuid::Uuid::new_v4().to_string(),
    );
    let result = tokio::select! {
        _ = session.cancel.cancelled() => return Err(PluginError::cancelled()),
        v = call => v?
    };
    let out = result
        .field("data")
        .ok_or_else(|| PluginError::internal("变换缺少 data"))?
        .bytes()?;
    if let Some(v) = result.json()["contentType"].as_str() {
        content_type = v.into();
    }
    if image::is_generic_binary_mime(&content_type) {
        if let Some(mime) = image::sniff_image_mime(&out) {
            content_type = mime.into();
        }
    }
    Ok((out, content_type))
}

async fn fetch_uncached_image_candidate(
    manager: &Arc<PluginManager>,
    session: &Session,
    cand: &Resource,
    route: &crate::proxy::Route,
    method: &Method,
    incoming: &HeaderMap,
) -> Result<disk::CandidateFetch> {
    let network = &session.providers[&cand.provider].0;
    let transform = cand.transforms.get(&cand.kind).filter(|v| !v.is_null());
    let mut headers = network::headers(&cand.headers)?;
    if origin(&cand.url)? != cand.credential_origin {
        headers.remove("authorization");
        headers.remove("cookie");
    }
    route.prefer_proxy(cand.proxy_hint);
    let upstream_res = tokio::time::timeout(
        Duration::from_secs(20),
        network.request_with_validator(
            route,
            &cand.url,
            Method::GET,
            headers,
            None,
            true,
            true,
            network::Queue::Media,
            &session.cancel,
            None,
        ),
    )
    .await;
    let mut upstream = match upstream_res {
        Ok(Ok(res)) => res,
        Ok(Err(err)) => {
            if err.code == "CANCELLED" {
                return Err(err);
            }
            let sample = crate::repair::make_failure_sample(
                crate::repair::ImageIssueKind::Network,
                &cand.url,
                None,
                None,
                None,
            );
            return Ok(disk::CandidateFetch::Failed(sample, Err(err)));
        }
        Err(_) => {
            let sample = crate::repair::make_failure_sample(
                crate::repair::ImageIssueKind::Network,
                &cand.url,
                None,
                None,
                None,
            );
            return Ok(disk::CandidateFetch::Failed(
                sample,
                Err(PluginError::timeout()),
            ));
        }
    };
    let status = upstream.status();
    let final_url = upstream.url().to_string();
    let upstream_ct = upstream
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    if !status.is_success() {
        let sample = crate::repair::make_failure_sample(
            issue_kind_for_status(status),
            &final_url,
            Some(status.as_u16()),
            (!upstream_ct.is_empty()).then_some(upstream_ct.as_str()),
            None,
        );
        return Ok(disk::CandidateFetch::Failed(
            sample,
            Ok(Response::builder()
                .status(status)
                .body(Body::empty())
                .unwrap()),
        ));
    }
    let data = read_upstream(&mut upstream, &session.cancel, MAX_RESOURCE).await?;
    let (plain, norm_ct) = match transform.and_then(|t| t["type"].as_str()) {
        Some("aes-cbc") => {
            let head = data[..data.len().min(16)].to_vec();
            match image::decrypt_aes_cbc_image(transform.unwrap(), &upstream_ct, data) {
                Ok((plain, norm_ct, _)) => (plain, norm_ct),
                Err(err) => {
                    let sample = crate::repair::make_failure_sample(
                        crate::repair::ImageIssueKind::DecryptFailed,
                        &final_url,
                        Some(status.as_u16()),
                        (!upstream_ct.is_empty()).then_some(upstream_ct.as_str()),
                        Some(&head),
                    );
                    return Ok(disk::CandidateFetch::Failed(
                        sample,
                        Err(PluginError::new("UNSUPPORTED", err.message)),
                    ));
                }
            }
        }
        Some("plugin") => {
            let head = data[..data.len().min(16)].to_vec();
            match apply_plugin_image_transform(
                manager,
                session,
                cand,
                transform.unwrap(),
                &final_url,
                data,
                if upstream_ct.is_empty() {
                    "application/octet-stream".into()
                } else {
                    upstream_ct.clone()
                },
            )
            .await
            {
                Ok((out, ct)) if image::is_valid_fallback_candidate(&ct, &out) => (out, ct),
                Ok((out, ct)) => {
                    let issue = image::classify_non_image(&ct, &out)
                        .unwrap_or(crate::repair::ImageIssueKind::DecryptFailed);
                    let sample = crate::repair::make_failure_sample(
                        issue,
                        &final_url,
                        Some(status.as_u16()),
                        (!ct.is_empty()).then_some(ct.as_str()),
                        Some(&out),
                    );
                    return Ok(disk::CandidateFetch::Failed(
                        sample,
                        Err(PluginError::new("UNSUPPORTED", "候选图片变换输出无效")),
                    ));
                }
                Err(err) if err.code == "CANCELLED" => return Err(err),
                Err(err) => {
                    let sample = crate::repair::make_failure_sample(
                        crate::repair::ImageIssueKind::DecryptFailed,
                        &final_url,
                        Some(status.as_u16()),
                        (!upstream_ct.is_empty()).then_some(upstream_ct.as_str()),
                        Some(&head),
                    );
                    return Ok(disk::CandidateFetch::Failed(
                        sample,
                        Err(PluginError::new("UNSUPPORTED", err.message)),
                    ));
                }
            }
        }
        Some(_) => {
            return Err(PluginError::new("UNSUPPORTED", "未知资源变换"));
        }
        None => {
            if !image::is_valid_fallback_candidate(&upstream_ct, &data) {
                let issue = image::classify_non_image(&upstream_ct, &data)
                    .unwrap_or(crate::repair::ImageIssueKind::EncryptedOrNonImage);
                let sample = crate::repair::make_failure_sample(
                    issue,
                    &final_url,
                    Some(status.as_u16()),
                    (!upstream_ct.is_empty()).then_some(upstream_ct.as_str()),
                    Some(&data),
                );
                return Ok(disk::CandidateFetch::Failed(
                    sample,
                    Err(PluginError::new("UNSUPPORTED", "候选图片返回非图片数据")),
                ));
            }
            let ct = if image::is_image_mime(&upstream_ct) {
                upstream_ct
            } else {
                image::sniff_image_mime(&data)
                    .unwrap_or(&upstream_ct)
                    .to_owned()
            };
            (data, ct)
        }
    };
    Ok(disk::CandidateFetch::Hit(bounded_response(
        plain,
        &norm_ct,
        method.clone(),
        incoming,
    )?))
}

async fn proxy_image_with_fallbacks(
    manager: &Arc<PluginManager>,
    session: &Session,
    r: Resource,
    route: &crate::proxy::Route,
    method: Method,
    incoming: HeaderMap,
) -> Result<Response<Body>> {
    let provider = r.provider.clone();
    let mut primary = r;
    let fallbacks = std::mem::take(&mut primary.fallbacks);
    let mut last_failure: Option<(crate::repair::ImageFailureSample, Result<Response<Body>>)> = None;
    for mut cand in std::iter::once(primary).chain(fallbacks) {
        cand.fallbacks.clear();
        if method == Method::GET
            && !incoming.contains_key("if-range")
            && !incoming.contains_key("range")
        {
            if let Some(kind) = cand.disk_cache {
                match disk::proxy_buffered_image(manager, session, &cand, route, kind).await? {
                    disk::CandidateFetch::Hit(resp) => {
                        manager.image_diagnostics.record_ok(&provider);
                        return Ok(resp);
                    }
                    disk::CandidateFetch::Failed(sample, outcome) => {
                        last_failure = Some((sample, outcome));
                        continue;
                    }
                    disk::CandidateFetch::Uncacheable => {}
                }
            }
        }
        match fetch_uncached_image_candidate(manager, session, &cand, route, &method, &incoming)
            .await?
        {
            disk::CandidateFetch::Hit(resp) => {
                manager.image_diagnostics.record_ok(&provider);
                return Ok(resp);
            }
            disk::CandidateFetch::Failed(sample, outcome) => {
                last_failure = Some((sample, outcome));
            }
            disk::CandidateFetch::Uncacheable => unreachable!(),
        }
    }
    if let Some((sample, outcome)) = last_failure {
        manager.image_diagnostics.record_failure(&provider, sample);
        return outcome;
    }
    Err(PluginError::new("UPSTREAM_ERROR", "所有图片候选地址均失败"))
}
fn check_session_egress(
    session: &Session,
    r: &Resource,
    route: &crate::proxy::Route,
    final_url: &url::Url,
    status: StatusCode,
    egress: Option<&network::Egress>,
) -> Result<()> {
    if !route.stable()
        && session.playback.load(Ordering::Acquire)
        && !matches!(r.kind.as_str(), "image" | "subtitle")
        && (status.is_success() || status == StatusCode::NOT_MODIFIED)
    {
        if let Some(egress) = egress.filter(|egress| egress.path.is_some()) {
            let key = (r.provider.clone(), final_url.origin().ascii_serialization());
            // The player already refreshes this session version on a transport
            // error. Do not mix bytes fetched through a new exit into the old stream.
            let mut routes = session.egress.lock().unwrap();
            let previous = routes.entry(key).or_insert_with(|| egress.clone());
            if previous.path != egress.path {
                return Err(PluginError::new("NETWORK", "代理出口已切换，请刷新播放地址"));
            }
        }
    }
    Ok(())
}

async fn proxy_upstream(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    resource_index: Option<usize>,
    r: Resource,
    route: &crate::proxy::Route,
    method: Method,
    incoming: HeaderMap,
    buffer_limit: usize,
) -> Result<Response<Body>> {
    proxy_upstream_striped(
        manager,
        session,
        id,
        resource_index,
        r,
        route,
        method,
        incoming,
        buffer_limit,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn proxy_upstream_striped(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    id: &str,
    resource_index: Option<usize>,
    mut r: Resource,
    route: &crate::proxy::Route,
    method: Method,
    incoming: HeaderMap,
    buffer_limit: usize,
    stripe_slot: Option<u64>,
) -> Result<Response<Body>> {
    let network = &session.providers[&r.provider].0;
    let transform = r.transforms.get(&r.kind).filter(|v| !v.is_null());
    let buffered =
        matches!(r.kind.as_str(), "playlist" | "dash") || matches!(r.subtitle_format.as_deref(), Some("srt" | "ass")) || transform.is_some();
    let mut headers = network::headers(&r.headers)?;
    if origin(&r.url)? != r.credential_origin {
        headers.remove("authorization");
        headers.remove("cookie");
    }
    if !buffered {
        for k in ["range", "if-range"] {
            if let Some(v) = incoming.get(k) {
                headers.insert(k, v.clone());
            }
        }
    }
    route.prefer_proxy(r.proxy_hint);
    let upstream_res = tokio::time::timeout(
        Duration::from_secs(20),
        network.request_with_validator_and_stripe(
            route,
            &r.url,
            if buffered {
                Method::GET
            } else {
                method.clone()
            },
            headers,
            None,
            true,
            true,
            network::Queue::Media,
            &session.cancel,
            None,
            stripe_slot,
        ),
    )
    .await;
    let mut upstream = match upstream_res {
        Ok(Ok(res)) => res,
        Ok(Err(err)) => {
            if r.kind == "image" && err.code != "CANCELLED" {
                manager.image_diagnostics.record_failure(
                    &r.provider,
                    crate::repair::make_failure_sample(
                        crate::repair::ImageIssueKind::Network,
                        &r.url,
                        None,
                        None,
                        None,
                    ),
                );
            }
            return Err(err);
        }
        Err(_) => {
            if r.kind == "image" {
                manager.image_diagnostics.record_failure(
                    &r.provider,
                    crate::repair::make_failure_sample(
                        crate::repair::ImageIssueKind::Network,
                        &r.url,
                        None,
                        None,
                        None,
                    ),
                );
            }
            return Err(PluginError::timeout());
        }
    };
    let status = upstream.status();
    let upstream_headers = upstream.headers().clone();
    let final_url = upstream.url().clone();
    let egress = upstream.extensions().get::<network::Egress>().cloned();
    let striped = upstream.extensions().get::<network::StripedEgress>().copied();
    if !(striped.is_some() && session.multi_node_allowed()) {
        check_session_egress(session, &r, route, &final_url, status, egress.as_ref())?;
    }
    if matches!(r.kind.as_str(), "playlist" | "dash") && status.is_success() {
        r.proxy_hint = egress.as_ref().map(|egress| egress.via_proxy).or(r.proxy_hint);
    }
    if r.kind == "image" && method == Method::GET && !status.is_success() {
        let ct = upstream_headers
            .get("content-type")
            .and_then(|v| v.to_str().ok());
        manager.image_diagnostics.record_failure(
            &r.provider,
            crate::repair::make_failure_sample(
                issue_kind_for_status(status),
                final_url.as_str(),
                Some(status.as_u16()),
                ct,
                None,
            ),
        );
    }
    if buffered && !status.is_success() {
        return Ok(Response::builder()
            .status(status)
            .body(Body::empty())
            .unwrap());
    }
    if !buffered {
        let mut override_ct: Option<&'static str> = None;
        let mut first_chunk = None;
        if r.kind == "image" && status.is_success() && method == Method::GET {
            let upstream_ct = upstream_headers
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            first_chunk = read_first_non_empty_chunk(&mut upstream, &session.cancel).await?;
            let sniffed = first_chunk.as_deref().and_then(image::sniff_image_mime);
            if let Some(mime) = sniffed.filter(|_| !image::is_image_mime(upstream_ct)) {
                override_ct = Some(mime);
                manager.image_diagnostics.record_ok(&r.provider);
            } else if let Some(bytes) = first_chunk.as_deref() {
                if let Some(kind) = image::classify_non_image(upstream_ct, bytes) {
                    manager.image_diagnostics.record_failure(
                        &r.provider,
                        crate::repair::make_failure_sample(
                            kind,
                            final_url.as_str(),
                            Some(status.as_u16()),
                            (!upstream_ct.is_empty()).then_some(upstream_ct),
                            Some(bytes),
                        ),
                    );
                } else {
                    manager.image_diagnostics.record_ok(&r.provider);
                }
            } else {
                manager.image_diagnostics.record_failure(
                    &r.provider,
                    crate::repair::make_failure_sample(
                        crate::repair::ImageIssueKind::EncryptedOrNonImage,
                        final_url.as_str(),
                        Some(status.as_u16()),
                        (!upstream_ct.is_empty()).then_some(upstream_ct),
                        None,
                    ),
                );
            }
        }
        let mut response = Response::builder().status(status).extension(final_url);
        if let Some(egress) = egress {
            response = response.extension(egress);
        }
        if let Some(striped) = striped {
            response = response.extension(striped);
        }
        for k in [
            "content-type",
            "content-length",
            "content-range",
            "accept-ranges",
            "etag",
            "last-modified",
        ] {
            if k == "content-type" && override_ct.is_some() {
                continue;
            }
            if let Some(v) = upstream_headers.get(k) {
                response = response.header(k, v);
            }
        }
        if let Some(ct) = override_ct {
            response = response.header("content-type", ct);
        }
        let cancel = session.cancel.clone();
        let active_route = route.clone();
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            timed_upstream_body(
                upstream,
                first_chunk,
                cancel,
                STREAM_CHUNK_TIMEOUT,
                Some(active_route),
                manager.debug_logger_clone(),
                format!("session={id} kind={} provider={}", r.kind, r.provider),
            )
        };
        return Ok(response.body(body).unwrap());
    }
    let mut upstream = upstream;
    let mut data = read_upstream(&mut upstream, &session.cancel, buffer_limit).await?;
    let mut content_type = upstream_headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    if let Some(t) = transform {
        match t["type"].as_str() {
            Some("aes-cbc") => {
                if r.kind == "image" {
                    let head = data[..data.len().min(16)].to_vec();
                    match image::decrypt_aes_cbc_image(t, &content_type, data) {
                        Ok((plain, norm_ct, _)) => {
                            manager.image_diagnostics.record_ok(&r.provider);
                            data = plain;
                            content_type = norm_ct;
                        }
                        Err(err) => {
                            manager.image_diagnostics.record_failure(
                                &r.provider,
                                crate::repair::make_failure_sample(
                                    crate::repair::ImageIssueKind::DecryptFailed,
                                    final_url.as_str(),
                                    Some(status.as_u16()),
                                    Some(&content_type),
                                    Some(&head),
                                ),
                            );
                            return Err(err);
                        }
                    }
                } else {
                    let b64 = |key: &str| {
                        base64::engine::general_purpose::STANDARD
                            .decode(t[key].as_str().unwrap_or(""))
                            .map_err(|_| PluginError::invalid("AES 资源参数需要 Base64"))
                    };
                    data = crate::native::aes_transform(
                        &json!({"mode":"cbc","padding":t["padding"].as_str().unwrap_or("pkcs7")}),
                        b64("key")?,
                        b64("iv")?,
                        data,
                        vec![],
                        false,
                    )?;
                }
            }
            Some("plugin") => {
                let head = if r.kind == "image" {
                    Some(data[..data.len().min(16)].to_vec())
                } else {
                    None
                };
                match apply_plugin_image_transform(
                    manager,
                    session,
                    &r,
                    t,
                    final_url.as_str(),
                    data,
                    content_type.clone(),
                )
                .await
                {
                    Ok((out, ct)) => {
                        if r.kind == "image" {
                            if let Some(kind) = image::classify_non_image(&ct, &out) {
                                manager.image_diagnostics.record_failure(
                                    &r.provider,
                                    crate::repair::make_failure_sample(
                                        kind,
                                        final_url.as_str(),
                                        Some(status.as_u16()),
                                        Some(&ct),
                                        Some(&out),
                                    ),
                                );
                            } else {
                                manager.image_diagnostics.record_ok(&r.provider);
                            }
                        }
                        data = out;
                        content_type = ct;
                    }
                    Err(err) => {
                        if r.kind == "image" && err.code != "CANCELLED" {
                            manager.image_diagnostics.record_failure(
                                &r.provider,
                                crate::repair::make_failure_sample(
                                    crate::repair::ImageIssueKind::DecryptFailed,
                                    final_url.as_str(),
                                    Some(status.as_u16()),
                                    Some(&content_type),
                                    head.as_deref(),
                                ),
                            );
                        }
                        return Err(err);
                    }
                }
            }
            _ => return Err(PluginError::new("UNSUPPORTED", "未知资源变换")),
        }
    }
    if r.kind == "playlist" {
        let text = playlists::parse(&data)?;
        let static_playlist = !text.contains("#EXTINF:") || text.contains("#EXT-X-ENDLIST");
        data = playlists::rewrite(
            manager,
            session,
            id,
            resource_index.unwrap_or(0),
            &r,
            text,
            &final_url,
            false,
        )?;
        content_type = "application/vnd.apple.mpegurl".into();
        if method == Method::GET && static_playlist {
            if let (Some(resource_index), Some(rk)) =
                (resource_index, egress.as_ref().and_then(|e| e.path.as_deref()))
            {
                preload::record_playlist(manager, session, id, resource_index, &r, rk, &data);
            }
        }
    }
    if r.kind == "dash" {
        let base = manager.sessions.base.get().expect("active media session has a loopback address");
        data = dash::rewrite_mpd(&data, &final_url, session, &r, &format!("{base}/hpp/{id}/"))?;
        content_type = "application/dash+xml".into();
    }
    if r.subtitle_format.as_deref() == Some("srt") {
        data = subtitles::srt_to_vtt(&data, &content_type)?;
        content_type = "text/vtt; charset=utf-8".into();
    } else if r.subtitle_format.as_deref() == Some("ass") {
        data = subtitles::decode(&data, &content_type, "ASS")?.into_owned().into_bytes();
        content_type = "text/x-ssa; charset=utf-8".into();
    }
    let mut out = bounded_response(data, &content_type, method, &incoming)?;
    if let Some(egress) = egress {
        out.extensions_mut().insert(egress);
    }
    if let Some(striped) = striped {
        out.extensions_mut().insert(striped);
    }
    Ok(out)
}
async fn read_upstream(
    upstream: &mut reqwest::Response,
    cancel: &CancellationToken,
    buffer_limit: usize,
) -> Result<Vec<u8>> {
    let mut data = vec![];
    loop {
        let Some(chunk) = next_upstream_chunk(upstream, cancel, STREAM_CHUNK_TIMEOUT).await? else {
            break;
        };
        if data.len() + chunk.len() > buffer_limit {
            return Err(PluginError::invalid("媒体资源超过缓冲预算"));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}
fn bounded_response(
    data: Vec<u8>,
    content_type: &str,
    method: Method,
    headers: &HeaderMap,
) -> Result<Response<Body>> {
    let size = data.len();
    let mut response = Response::builder()
        .header("content-type", content_type)
        .header("accept-ranges", "bytes");
    let range = headers.get("range").and_then(|v| v.to_str().ok());
    let (start, end, status) = if let Some(range) = range {
        let parsed = (|| {
            let (start, end) = range.strip_prefix("bytes=")?.split_once('-')?;
            if start.is_empty() {
                let suffix = end.parse::<usize>().ok()?;
                if suffix == 0 {
                    return None;
                }
                Some((size.saturating_sub(suffix), size.checked_sub(1)?))
            } else {
                let start = start.parse::<usize>().ok()?;
                let end = if end.is_empty() {
                    size.checked_sub(1)?
                } else {
                    end.parse::<usize>().ok()?.min(size.checked_sub(1)?)
                };
                if start > end {
                    return None;
                }
                Some((start, end))
            }
        })();
        let Some((s, e)) = parsed else {
            return Ok(response
                .status(416)
                .header("content-range", format!("bytes */{size}"))
                .body(Body::empty())
                .unwrap());
        };
        response = response.header("content-range", format!("bytes {s}-{e}/{size}"));
        (s, e + 1, StatusCode::PARTIAL_CONTENT)
    } else {
        (0, size, StatusCode::OK)
    };
    Ok(response
        .status(status)
        .header("content-length", end - start)
        .body(if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from(data[start..end].to_vec())
        })
        .unwrap())
}
pub(crate) fn rewrite_hls(
    text: &str,
    mut rewrite: impl FnMut(&str, &str) -> Result<String>,
) -> Result<String> {
    let uri = regex::Regex::new(r#"URI="([^"]*)""#).unwrap();
    let mut output = String::new();
    let mut next_playlist = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let kind = if trimmed.starts_with("#EXT-X-KEY:")
                || trimmed.starts_with("#EXT-X-SESSION-KEY:")
            {
                "key"
            } else if trimmed.starts_with("#EXT-X-MEDIA:")
                || trimmed.starts_with("#EXT-X-I-FRAME-STREAM-INF:")
                || trimmed.starts_with("#EXT-X-RENDITION-REPORT:")
            {
                "playlist"
            } else {
                "segment"
            };
            let mut last = 0;
            for c in uri.captures_iter(line) {
                let m = c.get(1).unwrap();
                output.push_str(&line[last..m.start()]);
                output.push_str(&rewrite(m.as_str(), kind)?);
                last = m.end();
            }
            output.push_str(&line[last..]);
            if trimmed.starts_with("#EXT-X-STREAM-INF:") {
                next_playlist = true;
            }
        } else if !trimmed.is_empty() {
            output.push_str(&rewrite(
                trimmed,
                if next_playlist { "playlist" } else { "segment" },
            )?);
            next_playlist = false;
        } else {
            output.push_str(line);
        }
        output.push('\n');
    }
    Ok(output)
}
