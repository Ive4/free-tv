use crate::{
    plugins::PluginHost,
    remote_platform::TvEndpoint,
    tv_pairing::{Decision, PairError, PairRequest, Pairings, PhoneRecord, Prompt},
    tv_remote::{
        connect_context, validate_action, Action, Connection, Peer, Pending, RemoteError,
        RemoteSessions, CODE_TTL, PLAYBACK_RATES, PLUGIN_TRANSFER_BYTES,
    },
    tv_remote_tls::{self as tls, Proof, TlsBinding},
};
use axum::{
    body::to_bytes,
    extract::{DefaultBodyLimit, RawQuery, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use hghub_hpp::{manager::PluginTransferFile, PluginError, PluginManager};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::net::SocketAddr;
#[cfg(not(target_os = "android"))]
use std::net::{IpAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Duration, Instant};
use tokio::{
    net::TcpListener,
    sync::{Mutex, Notify},
    task::JoinHandle,
};
use uuid::Uuid;

use hghub_remote_core::{CSS, JS, WEB};

#[derive(Default)]
pub struct TvRemote(Mutex<RemoteService>);

#[derive(Default)]
struct RemoteService {
    enabled: bool,
    server: Option<Server>,
}

struct Server {
    state: Arc<HttpState>,
    endpoint: TvEndpoint,
    task: JoinHandle<()>,
    app_task: JoinHandle<()>,
    advertisement: Option<crate::remote_platform::Advertisement>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.state.stopped.store(true, Ordering::Release);
        {
            let mut control = self.state.control();
            control.sessions.disconnect();
            control.bump_revision();
        }
        self.state.notify_changed();
        self.task.abort();
        self.app_task.abort();
    }
}

const IDLE_POLL_WAIT: Duration = Duration::from_secs(20);
const ACTIVE_POLL_WAIT: Duration = Duration::from_millis(500);

struct HttpState {
    authority: String,
    origin: String,
    app_address: SocketAddr,
    tv_id: String,
    plugins: Arc<PluginManager>,
    plugin_transfer: Mutex<()>,
    changed: Notify,
    stopped: AtomicBool,
    poll_generation: AtomicU64,
    inner: SyncMutex<Control>,
}

impl HttpState {
    fn control(&self) -> std::sync::MutexGuard<'_, Control> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn notify_changed(&self) {
        self.changed.notify_waiters();
    }
}

struct Control {
    handoff_ready: bool,
    sessions: RemoteSessions,
    pairings: Pairings,
    field: Option<Field>,
    playback: Option<Playback>,
    revision: u64,
}

impl Control {
    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Field {
    id: String,
    label: String,
    #[serde(default)]
    app_only: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Playback {
    id: Uuid,
    title: String,
    episode_label: String,
    current_index: Option<u32>,
    previous: bool,
    next: bool,
    selectable: bool,
    more: bool,
    rate: Option<f64>,
    episodes: Vec<RemoteEpisode>,
}

const EPISODES_PER_PAGE: usize = 50;

impl Playback {
    fn page(&self, requested: Option<usize>) -> serde_json::Value {
        let pages = self.episodes.len().div_ceil(EPISODES_PER_PAGE);
        let current = self.episodes.iter().position(|episode| Some(episode.index) == self.current_index);
        let page = requested.unwrap_or_else(|| current.unwrap_or_default() / EPISODES_PER_PAGE)
            .min(pages.saturating_sub(1));
        let start = page * EPISODES_PER_PAGE;
        let end = (start + EPISODES_PER_PAGE).min(self.episodes.len());
        json!({
            "id": self.id, "title": self.title, "episodeLabel": self.episode_label,
            "currentIndex": self.current_index, "previous": self.previous, "next": self.next,
            "selectable": self.selectable, "more": self.more,
            "rate": self.rate, "rates": PLAYBACK_RATES,
            "page": page, "total": self.episodes.len(), "pageSize": EPISODES_PER_PAGE,
            "episodes": &self.episodes[start..end],
        })
    }
}

#[derive(Deserialize, Serialize)]
struct RemoteEpisode {
    index: u32,
    label: String,
    locked: bool,
}

#[derive(Deserialize)]
pub struct PlaybackUpdate {
    current: Option<Playback>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairCode {
    url: String,
    svg: String,
    valid_for_ms: u64,
}

#[derive(Serialize)]
pub struct PollReply {
    #[serde(rename = "activeHandoff")]
    active_handoff: Option<hghub_remote_core::tv_remote_handoff::ActivePlaybackHandoff>,
    connection: Option<Connection>,
    approval: Option<Prompt>,
    phones: Vec<PhoneRecord>,
    pending: Option<Pending>,
    #[serde(rename = "playbackId")]
    playback_id: Option<Uuid>,
    revision: u64,
}

#[cfg(not(target_os = "android"))]
fn tv_address() -> Result<IpAddr, String> {
    #[cfg(target_os = "windows")]
    if let Some(address) = crate::remote_platform::windows_lan_address().map_err(|err| err.to_string())? {
        return Ok(address);
    }
    // A UDP route lookup only, without sending a packet.
    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|err| err.to_string())?;
    socket
        .connect("192.0.2.1:9")
        .map_err(|_| "请先让电视连接局域网。")?;
    let ip = socket.local_addr().map_err(|err| err.to_string())?.ip();
    match ip {
        IpAddr::V4(v4) if v4.is_private() || v4.is_link_local() => Ok(ip),
        _ => Err("请先让电视连接局域网。".into()),
    }
}

#[tauri::command]
pub async fn tv_remote_start(
    app: tauri::AppHandle,
    remote: tauri::State<'_, TvRemote>,
    host: tauri::State<'_, PluginHost>,
    refresh: Option<bool>,
) -> Result<Option<String>, String> {
    let mut service = remote.0.lock().await;
    if refresh == Some(true) && !service.enabled {
        return Ok(None);
    }
    service.enabled = true;
    #[cfg(target_os = "android")]
    let address = crate::remote_platform::tv_address(&app).await;
    #[cfg(not(target_os = "android"))]
    let address = tv_address().map(|address| TvEndpoint {
        address,
        network: None,
    });
    let endpoint = match address {
        Ok(endpoint) => endpoint,
        Err(error) => {
            if service.server.take().is_some() {
                crate::remote_platform::stop_advertising(&app).await?;
            }
            return Err(error);
        }
    };
    if let Some(server) = service.server.as_mut().filter(|server| {
        !server.task.is_finished() && !server.app_task.is_finished() && server.endpoint == endpoint
    }) {
        if server.advertisement.is_some() {
            return Ok(None);
        }
        return Ok(server.advertise(&app).await);
    }
    let listener = TcpListener::bind(SocketAddr::new(endpoint.address, 0))
        .await
        .map_err(|error| error.to_string())?;
    let address = listener.local_addr().map_err(|err| err.to_string())?;
    let app_listener = TcpListener::bind(SocketAddr::new(endpoint.address, 0))
        .await
        .map_err(|error| error.to_string())?;
    let app_address = app_listener.local_addr().map_err(|err| err.to_string())?;
    let dir = crate::remote_platform::storage(&app).await?;
    let (tv_id, config) = tls::identity(&dir.join("tv-identity.json"))?;
    let pairings =
        Pairings::load(dir.join("tv-pairings.json")).map_err(|err| err.message().to_string())?;
    let state = Arc::new(HttpState {
        authority: address.to_string(),
        origin: format!("http://{address}"),
        app_address,
        tv_id,
        plugins: host.manager(&app).await.map_err(|error| error.message)?.clone(),
        plugin_transfer: Mutex::new(()),
        changed: Notify::new(),
        stopped: AtomicBool::new(false),
        poll_generation: AtomicU64::new(0),
        inner: SyncMutex::new(Control {
            handoff_ready: false,
            sessions: RemoteSessions::default(),
            field: None,
            playback: None,
            pairings,
            revision: 1,
        }),
    });
    let router = router(state.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let routes = app_router(state.clone());
    let app_task = tokio::spawn(async move {
        let _ = tls::serve(app_listener, config, routes).await;
    });
    service.server.take();
    let mut server = Server {
        state,
        endpoint,
        task,
        app_task,
        advertisement: None,
    };
    let warning = server.advertise(&app).await;
    service.server = Some(server);
    Ok(warning)
}

impl Server {
    async fn advertise(&mut self, app: &tauri::AppHandle) -> Option<String> {
        match tokio::time::timeout(
            Duration::from_secs(3),
            crate::remote_platform::advertise(app, &self.state.tv_id, self.state.app_address.port(), &self.endpoint),
        ).await {
            Ok(Ok(advertisement)) => {
                self.advertisement = Some(advertisement);
                None
            }
            Ok(Err(err)) => Some(err),
            Err(_) => Some("局域网广播超时，可通过电视二维码连接。".into()),
        }
    }
}

#[tauri::command]
pub async fn tv_remote_stop(
    app: tauri::AppHandle,
    remote: tauri::State<'_, TvRemote>,
) -> Result<(), String> {
    let mut service = remote.0.lock().await;
    service.enabled = false;
    service.server.take();
    crate::remote_platform::stop_advertising(&app).await
}

#[tauri::command]
pub async fn tv_remote_disconnect(remote: tauri::State<'_, TvRemote>) -> Result<(), String> {
    let state = {
        let guard = remote.0.lock().await;
        guard.server.as_ref().map(|server| Arc::clone(&server.state))
    };
    if let Some(state) = state {
        {
            let mut control = state.control();
            control.sessions.disconnect();
            control.sessions.clear_code();
            control.bump_revision();
        }
        state.notify_changed();
    }
    Ok(())
}

#[tauri::command]
pub async fn tv_remote_code(
    remote: tauri::State<'_, TvRemote>,
    visible: bool,
) -> Result<Option<PairCode>, String> {
    let guard = remote.0.lock().await;
    if !visible {
        if let Some(server) = guard.server.as_ref() {
            server.state.control().sessions.clear_code();
        }
        return Ok(None);
    }
    let server = guard.server.as_ref().ok_or("手机遥控服务未开启。")?;
    let mut control = server.state.control();
    let now = Instant::now();
    let code = control.sessions.new_code(now);
    let url = format!(
        "{}/#{}.{}.{}",
        server.state.origin,
        code,
        server.state.app_address.port(),
        server.state.tv_id
    );
    let svg = qrcode::QrCode::new(url.as_bytes())
        .map_err(|err| err.to_string())?
        .render::<qrcode::render::svg::Color<'_>>()
        .min_dimensions(220, 220)
        .build();
    let valid_for_ms = u64::try_from(CODE_TTL.saturating_sub(now.elapsed()).as_millis())
        .unwrap_or(u64::MAX);
    Ok(Some(PairCode {
        url,
        svg,
        valid_for_ms,
    }))
}

fn build_poll_reply(control: &mut Control, now: Instant, superseded: bool) -> PollReply {
    let connection = control.sessions.connection(now);
    let approval = control.pairings.pending(now);
    let phones = control.pairings.records();
    let pending = if superseded {
        None
    } else {
        control.sessions.take(now)
    };
    PollReply {
        connection,
        approval,
        phones,
        pending,
        active_handoff: control.sessions.active_handoff(now),
        playback_id: control.playback.as_ref().map(|playing| playing.id),
        revision: control.revision,
    }
}

async fn poll_state(
    state: Arc<HttpState>,
    field: Option<Field>,
    playback: Option<PlaybackUpdate>,
    handoff_ready: Option<bool>,
    after_revision: Option<u64>,
    idle_wait: Duration,
    active_wait: Duration,
) -> Result<PollReply, String> {
    let generation = state
        .poll_generation
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    state.notify_changed();

    let notified = state.changed.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();

    let wait = {
        let mut control = state.control();
        if state.stopped.load(Ordering::Acquire) {
            return Err("手机遥控服务未开启。".into());
        }
        control.field = field;
        control.handoff_ready = handoff_ready.unwrap_or_default();
        if let Some(update) = playback {
            control.playback = update.current;
        }
        let now = Instant::now();
        let superseded = state.poll_generation.load(Ordering::Acquire) != generation;
        let reply = build_poll_reply(&mut control, now, superseded);
        if superseded || reply.pending.is_some() || after_revision != Some(reply.revision) {
            return Ok(reply);
        }
        if reply.connection.is_some() || reply.approval.is_some() {
            active_wait
        } else {
            idle_wait
        }
    };

    let _ = tokio::time::timeout(wait, notified).await;
    if state.stopped.load(Ordering::Acquire) {
        return Err("手机遥控服务未开启。".into());
    }
    let mut control = state.control();
    let now = Instant::now();
    let superseded = state.poll_generation.load(Ordering::Acquire) != generation;
    Ok(build_poll_reply(&mut control, now, superseded))
}

#[tauri::command]
pub async fn tv_remote_poll(
    remote: tauri::State<'_, TvRemote>,
    field: Option<Field>,
    playback: Option<PlaybackUpdate>,
    handoff_ready: Option<bool>,
    after_revision: Option<u64>,
) -> Result<PollReply, String> {
    let state = {
        let guard = remote.0.lock().await;
        let server = guard.server.as_ref().ok_or("手机遥控服务未开启。")?;
        Arc::clone(&server.state)
    };
    poll_state(
        state,
        field,
        playback,
        handoff_ready,
        after_revision,
        IDLE_POLL_WAIT,
        ACTIVE_POLL_WAIT,
    )
    .await
}

#[tauri::command]
pub async fn tv_remote_handoff_update(
    remote: tauri::State<'_, TvRemote>,
    connection_id: Uuid,
    request_id: u32,
    event: hghub_remote_core::tv_remote_handoff::PlaybackHandoffEvent,
) -> Result<bool, String> {
    let state = {
        let guard = remote.0.lock().await;
        let server = guard.server.as_ref().ok_or("手机遥控服务未开启。")?;
        Arc::clone(&server.state)
    };
    let result = {
        let mut control = state.control();
        let result = control.sessions.update_handoff(
            connection_id, request_id, event, Instant::now(),
        );
        if result {
            control.bump_revision();
        }
        result
    };
    if result {
        state.notify_changed();
    }
    Ok(result)
}

#[tauri::command]
pub async fn tv_remote_decide(
    remote: tauri::State<'_, TvRemote>,
    id: Uuid,
    decision: Decision,
) -> Result<(), String> {
    let state = {
        let guard = remote.0.lock().await;
        let server = guard.server.as_ref().ok_or("手机遥控服务未开启。")?;
        Arc::clone(&server.state)
    };
    {
        let mut control = state.control();
        control
            .pairings
            .decide(id, decision, Instant::now())
            .map_err(|err| err.message().to_owned())?;
        control.bump_revision();
    }
    state.notify_changed();
    Ok(())
}

#[tauri::command]
pub async fn tv_remote_devices(
    app: tauri::AppHandle,
    remote: tauri::State<'_, TvRemote>,
) -> Result<Vec<PhoneRecord>, String> {
    let guard = remote.0.lock().await;
    if let Some(server) = guard.server.as_ref() {
        return Ok(server.state.control().pairings.records());
    }
    let dir = crate::remote_platform::storage(&app).await?;
    let pairings =
        Pairings::load(dir.join("tv-pairings.json")).map_err(|err| err.message().to_owned())?;
    Ok(pairings.records())
}

#[tauri::command]
pub async fn tv_remote_manage(
    app: tauri::AppHandle,
    remote: tauri::State<'_, TvRemote>,
    install: String,
    blocked: bool,
) -> Result<(), String> {
    let guard = remote.0.lock().await;
    if let Some(server) = guard.server.as_ref() {
        {
            let mut control = server.state.control();
            control
                .pairings
                .remove(&install, blocked)
                .map_err(|err| err.message().to_owned())?;
            if !blocked {
                control.sessions.revoke(&install);
            }
            control.bump_revision();
        }
        server.state.notify_changed();
    } else {
        let dir = crate::remote_platform::storage(&app).await?;
        let mut pairings =
            Pairings::load(dir.join("tv-pairings.json")).map_err(|err| err.message().to_owned())?;
        pairings
            .remove(&install, blocked)
            .map_err(|err| err.message().to_owned())?;
    }
    Ok(())
}

#[tauri::command]
pub async fn tv_remote_finish(
    remote: tauri::State<'_, TvRemote>,
    ticket: Uuid,
    message: String,
) -> Result<(), String> {
    if let Some(server) = remote.0.lock().await.server.as_ref() {
        server.state.control().sessions.finish(ticket, message);
    }
    Ok(())
}

fn router(state: Arc<HttpState>) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/remote.js", get(javascript))
        .route("/remote.css", get(styles))
        .route("/v1/redeem", post(redeem))
        .route("/v1/state", get(snapshot))
        .route("/v1/action", post(action))
        .route("/v1/disconnect", post(disconnect))
        .layer(DefaultBodyLimit::max(24_576))
        .with_state(state)
}

fn app_router(state: Arc<HttpState>) -> Router {
    Router::new()
        .route("/", get(page))
        .route("/remote.js", get(javascript))
        .route("/remote.css", get(styles))
        .route("/v1/pair", post(pair))
        .route("/v1/pair/status", post(pair_status))
        .route("/v1/pair/cancel", post(pair_cancel))
        .route("/v1/connect", post(app_connect))
        .route("/v1/check", post(app_check))
        .route("/v1/forget", post(app_forget))
        .route("/v1/state", get(snapshot))
        .route("/v1/action", post(action))
        .route("/v1/plugin-transfer", post(plugin_transfer))
        .route("/v1/disconnect", post(disconnect))
        .layer(DefaultBodyLimit::max(24_576))
        .with_state(state)
}

#[derive(Deserialize)]
struct PairInput {
    #[serde(flatten)]
    proof: Proof,
    id: Uuid,
    name: String,
    code: Option<String>,
}

async fn pair(
    State(state): State<Arc<HttpState>>,
    Extension(binding): Extension<TlsBinding>,
    Json(input): Json<PairInput>,
) -> Result<impl IntoResponse, HttpError> {
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 60 || name.chars().any(char::is_control) {
        return Err(RemoteError::Invalid.into());
    }
    let code = input.code.as_deref().unwrap_or_default();
    let context = format!("{}\0{code}\0{name}", input.id);
    let (install, credential) = verified(&input.proof, binding, "pair", &context)?;
    let now = Instant::now();
    let prompt = {
        let mut control = state.control();
        control.pairings.can_request(&install, now)?;
        if !code.is_empty() {
            control.sessions.consume_code(code, now)?;
        }
        let comparison = if code.is_empty() {
            binding.comparison()
        } else {
            String::new()
        };
        let prompt = control.pairings.request(
            PairRequest {
                id: input.id,
                install,
                name: name.into(),
                credential,
                comparison,
            },
            now,
        )?;
        control.bump_revision();
        prompt
    };
    state.notify_changed();
    Ok(no_store(json!({ "id": prompt.id })))
}

#[derive(Deserialize)]
struct AttemptInput {
    #[serde(flatten)]
    proof: Proof,
    id: Uuid,
}

async fn pair_status(
    State(state): State<Arc<HttpState>>,
    Extension(binding): Extension<TlsBinding>,
    Json(input): Json<AttemptInput>,
) -> Result<impl IntoResponse, HttpError> {
    let (install, credential) = verified(&input.proof, binding, "status", &input.id.to_string())?;
    let status = state.control().pairings.status(
        input.id,
        &install,
        &credential,
        Instant::now(),
    );
    Ok(no_store(json!({ "status": status })))
}

async fn pair_cancel(
    State(state): State<Arc<HttpState>>,
    Extension(binding): Extension<TlsBinding>,
    Json(input): Json<AttemptInput>,
) -> Result<StatusCode, HttpError> {
    let (install, credential) = verified(&input.proof, binding, "cancel", &input.id.to_string())?;
    {
        let mut control = state.control();
        control
            .pairings
            .cancel(input.id, &install, &credential, Instant::now())?;
        control.bump_revision();
    }
    state.notify_changed();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ConnectInput {
    #[serde(flatten)]
    proof: Proof,
    code: Option<String>,
    takeover: Option<Uuid>,
}

async fn app_connect(
    State(state): State<Arc<HttpState>>,
    Extension(binding): Extension<TlsBinding>,
    Json(input): Json<ConnectInput>,
) -> Result<impl IntoResponse, HttpError> {
    let code = input.code.as_deref().unwrap_or_default();
    let context = connect_context(code, input.takeover);
    let (install, credential) = verified(&input.proof, binding, "connect", &context)?;
    let token = {
        let mut control = state.control();
        let name = control.pairings.check(&install, &credential)?.to_owned();
        let now = Instant::now();
        if control.pairings.pending(now).is_some() {
            return Err(PairError::Pending.into());
        }
        if !code.is_empty() {
            control.sessions.check_code(code, now)?;
        }
        let peer = Peer::App {
            install: install.clone(),
            name,
        };
        control.sessions.check_slot(&peer, input.takeover, now)?;
        control.pairings.connected(&install)?;
        let token = control.sessions.start(peer, now);
        control.bump_revision();
        token
    };
    state.notify_changed();
    Ok(no_store(json!({ "token": token, "version": 1 })))
}

async fn app_forget(
    State(state): State<Arc<HttpState>>,
    Extension(binding): Extension<TlsBinding>,
    Json(proof): Json<Proof>,
) -> Result<StatusCode, HttpError> {
    let (install, credential) = verified(&proof, binding, "forget", "")?;
    let changed = {
        let mut control = state.control();
        match control.pairings.check(&install, &credential) {
            Ok(_) => {
                control.pairings.remove(&install, false)?;
                control.sessions.revoke(&install);
                control.bump_revision();
                true
            }
            Err(PairError::NeedsApproval | PairError::Blocked) => false,
            Err(err) => return Err(err.into()),
        }
    };
    if changed {
        state.notify_changed();
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn app_check(
    State(state): State<Arc<HttpState>>,
    Extension(binding): Extension<TlsBinding>,
    Json(proof): Json<Proof>,
) -> Result<StatusCode, HttpError> {
    let (install, credential) = verified(&proof, binding, "check", "")?;
    state
        .control()
        .pairings
        .check(&install, &credential)?;
    Ok(StatusCode::NO_CONTENT)
}

fn verified(
    proof: &Proof,
    binding: TlsBinding,
    operation: &str,
    context: &str,
) -> Result<(String, [u8; 32]), HttpError> {
    tls::verify_proof(proof, binding, operation, context).ok_or(HttpError::BadProof)
}

fn no_store(body: serde_json::Value) -> impl IntoResponse {
    ([(header::CACHE_CONTROL, "no-store")], Json(body))
}

fn expected_host(headers: &HeaderMap, state: &HttpState) -> Result<(), HttpError> {
    if headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        != Some(&state.authority)
    {
        return Err(HttpError::Origin);
    }
    Ok(())
}

fn expected_origin(headers: &HeaderMap, state: &HttpState) -> Result<(), HttpError> {
    expected_host(headers, state)?;
    if headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        != Some(&state.origin)
    {
        return Err(HttpError::Origin);
    }
    Ok(())
}

fn token(headers: &HeaderMap) -> Result<&str, HttpError> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(HttpError::Remote(RemoteError::Disconnected))
}

fn authorize_asset(
    state: &HttpState,
    headers: &HeaderMap,
    encrypted: bool,
) -> Result<(), HttpError> {
    if encrypted {
        state.control().sessions.check_transport(
            token(headers)?,
            true,
            Instant::now(),
        )?;
        Ok(())
    } else {
        expected_host(headers, state)
    }
}

async fn page(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    binding: Option<Extension<TlsBinding>>,
) -> Result<Response, HttpError> {
    authorize_asset(&state, &headers, binding.is_some())?;
    Ok(([
        (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; form-action 'none'; frame-ancestors 'none'; base-uri 'none'"),
        (header::CACHE_CONTROL, "no-store"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ], Html(WEB)).into_response())
}

async fn javascript(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    binding: Option<Extension<TlsBinding>>,
) -> Result<impl IntoResponse, HttpError> {
    authorize_asset(&state, &headers, binding.is_some())?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        JS,
    ))
}

async fn styles(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    binding: Option<Extension<TlsBinding>>,
) -> Result<impl IntoResponse, HttpError> {
    authorize_asset(&state, &headers, binding.is_some())?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        CSS,
    ))
}

#[derive(Deserialize)]
struct Redeem {
    code: String,
    takeover: Option<Uuid>,
}

async fn redeem(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(input): Json<Redeem>,
) -> Result<impl IntoResponse, HttpError> {
    expected_origin(&headers, &state)?;
    let token = {
        let mut control = state.control();
        let now = Instant::now();
        if control.pairings.pending(now).is_some() {
            return Err(PairError::Pending.into());
        }
        let token = control.sessions.redeem(&input.code, input.takeover, now)?;
        control.bump_revision();
        token
    };
    state.notify_changed();
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"token": token})),
    ))
}

async fn snapshot(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    binding: Option<Extension<TlsBinding>>,
    RawQuery(query): RawQuery,
) -> Result<impl IntoResponse, HttpError> {
    let encrypted = binding.is_some();
    if !encrypted {
        expected_host(&headers, &state)?;
    }
    let mut control = state.control();
    control
        .sessions
        .check_transport(token(&headers)?, encrypted, Instant::now())?;
    let mut reply = json!({"field": &control.field, "version": 1, "pluginTransfer": encrypted});
    if encrypted {
        if control.handoff_ready {
            reply["playbackHandoff"] = json!(true);
        }
        let mut known = None;
        let mut page = None;
        for (name, value) in url::form_urlencoded::parse(query.as_deref().unwrap_or("").as_bytes()) {
            match name.as_ref() {
                "playback" => known = value.parse::<Uuid>().ok(),
                "page" => page = value.parse::<usize>().ok(),
                "handoff" => {
                    if let Ok(id) = value.parse::<u32>() {
                        reply["handoff"] = json!(control.sessions.handoff_status(id, Instant::now()));
                    }
                }
                _ => {}
            }
        }
        if let Some(known) = known {
            if control.playback.as_ref().map(|playing| playing.id) != Some(known) {
                reply["playback"] = control.playback.as_ref()
                    .map_or(serde_json::Value::Null, |playing| playing.page(page));
            }
        }
    }
    Ok(no_store(reply))
}

#[derive(Deserialize)]
struct ActionRequest {
    id: u32,
    action: Action,
}

async fn action(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    binding: Option<Extension<TlsBinding>>,
    Json(input): Json<ActionRequest>,
) -> Result<impl IntoResponse, HttpError> {
    let encrypted = binding.is_some();
    if !encrypted {
        expected_origin(&headers, &state)?;
    }
    validate_action(&input.action, encrypted)?;
    let now = Instant::now();
    let result = {
        let mut control = state.control();
        let token = token(&headers)?;
        control.sessions.check_transport(token, encrypted, now)?;
        if matches!(&input.action, Action::StartPlaybackHandoff { .. }) && !control.handoff_ready {
            return Err(RemoteError::Unsupported.into());
        }
        if let Action::Fill { field, .. } = &input.action {
            if !encrypted
                && control
                    .field
                    .as_ref()
                    .is_some_and(|target| target.app_only && target.id == *field)
            {
                return Err(RemoteError::Unsupported.into());
            }
        }
        let result = control
            .sessions
            .submit(token, input.id, input.action, now)?;
        control.bump_revision();
        result
    };
    state.notify_changed();
    Ok(action_receipt(result).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PluginTransferRequest {
    id: u32,
    plugins: Vec<PluginTransferFile>,
}

async fn plugin_transfer(
    State(state): State<Arc<HttpState>>,
    Extension(_binding): Extension<TlsBinding>,
    request: Request,
) -> Result<impl IntoResponse, HttpError> {
    let token = token(request.headers())?.to_owned();
    state.control().sessions.check_transport(
        &token, true, Instant::now(),
    )?;
    let transfer = state.plugin_transfer.try_lock().map_err(|_| RemoteError::Busy)?;
    let bytes = to_bytes(request.into_body(), PLUGIN_TRANSFER_BYTES)
        .await
        .map_err(|_| {
            HttpError::PluginTransfer(Box::new(PluginError::invalid(
                "无法读取插件包，请每次发送不超过 16 MiB 的插件",
            )))
        })?;
    let input: PluginTransferRequest = serde_json::from_slice(&bytes)
        .map_err(|_| RemoteError::Invalid)?;
    drop(bytes);
    let create_preview = state.plugins.prepare_plugin_transfer(input.plugins)
        .await
        .map_err(|error| HttpError::PluginTransfer(Box::new(error)))?;
    let result = {
        let now = Instant::now();
        let mut control = state.control();
        control.sessions.check_transport(&token, true, now)?;
        let result = control.sessions.submit_with(&token, input.id, now, || Action::ReviewPlugins {
            preview: json!(create_preview()),
        })?;
        control.bump_revision();
        result
    };
    state.notify_changed();
    drop(transfer);
    Ok(action_receipt(result).await)
}

async fn action_receipt(mut result: tokio::sync::watch::Receiver<Option<String>>) -> impl IntoResponse {
    let received = tokio::time::timeout(
        Duration::from_secs(5),
        result.wait_for(|value| value.is_some()),
    )
    .await;
    let message = match received {
        Ok(Ok(value)) => value
            .as_deref()
            .unwrap_or("电视未确认操作结果。")
            .to_owned(),
        _ => "电视未确认操作结果。".into(),
    };
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"message": message})),
    )
}

async fn disconnect(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    binding: Option<Extension<TlsBinding>>,
) -> Result<StatusCode, HttpError> {
    let encrypted = binding.is_some();
    if !encrypted {
        expected_origin(&headers, &state)?;
    }
    {
        let mut control = state.control();
        control
            .sessions
            .check_transport(token(&headers)?, encrypted, Instant::now())?;
        control.sessions.disconnect();
        control.bump_revision();
    }
    state.notify_changed();
    Ok(StatusCode::NO_CONTENT)
}

enum HttpError {
    Origin,
    BadProof,
    Pair(PairError),
    Remote(RemoteError),
    PluginTransfer(Box<PluginError>),
}

impl From<PairError> for HttpError {
    fn from(value: PairError) -> Self {
        Self::Pair(value)
    }
}

impl From<RemoteError> for HttpError {
    fn from(value: RemoteError) -> Self {
        Self::Remote(value)
    }
}

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        let (status, message, code) = match &self {
            Self::Origin => (StatusCode::FORBIDDEN, "请从电视扫码打开遥控页。", "origin"),
            Self::BadProof => (
                StatusCode::UNAUTHORIZED,
                "手机身份校验失败。",
                "invalidProof",
            ),
            Self::PluginTransfer(error) => (StatusCode::BAD_REQUEST, error.message.as_str(), "pluginTransfer"),
            Self::Pair(error) => {
                let (status, code) = match error {
                    PairError::NeedsApproval => (StatusCode::FORBIDDEN, "needsApproval"),
                    PairError::Blocked => (StatusCode::FORBIDDEN, "blocked"),
                    PairError::Pending => (StatusCode::CONFLICT, "pending"),
                    PairError::Expired => (StatusCode::GONE, "expired"),
                    PairError::Storage(_) => (StatusCode::INTERNAL_SERVER_ERROR, "storage"),
                };
                (status, error.message(), code)
            }
            Self::Remote(error) => {
                let status = match error {
                    RemoteError::Disconnected => StatusCode::UNAUTHORIZED,
                    RemoteError::CodeExpired => StatusCode::GONE,
                    RemoteError::Occupied(_) | RemoteError::Busy => StatusCode::CONFLICT,
                    RemoteError::Unsupported => StatusCode::FORBIDDEN,
                    RemoteError::Invalid => StatusCode::BAD_REQUEST,
                };
                let code = match error {
                    RemoteError::Disconnected => "disconnected",
                    RemoteError::Occupied(_) => "occupied",
                    _ => "remote",
                };
                (status, error.message(), code)
            }
        };
        let body = match self {
            Self::Remote(RemoteError::Occupied(takeover)) => {
                json!({"message": message, "code": code, "takeover": takeover})
            }
            _ => json!({"message": message, "code": code}),
        };
        (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Bytes, http::Method};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use ring::{
        rand::SystemRandom,
        signature::{self, KeyPair},
    };

    fn sample_playback() -> Playback {
        Playback {
            id: Uuid::new_v4(),
            title: "虚构剧集".into(),
            episode_label: "第 51 集".into(),
            current_index: Some(51),
            previous: true,
            next: true,
            selectable: true,
            more: false,
            rate: Some(1.5),
            episodes: (1..=53).map(|index| RemoteEpisode {
                index,
                label: format!("第 {index} 集"),
                locked: false,
            }).collect(),
        }
    }

    #[tokio::test]
    async fn app_pairing_is_bound_to_the_authenticated_tls_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let app_address = listener.local_addr().unwrap();
        let storage = tempfile::tempdir().unwrap();
        let (tv_id, config) = tls::identity(&storage.path().join("identity.json")).unwrap();
        let state = Arc::new(HttpState {
            authority: String::new(),
            origin: String::new(),
            app_address,
            tv_id: tv_id.clone(),
            plugins: Arc::new(PluginManager::open(storage.path().join("hpp")).unwrap()),
            plugin_transfer: Mutex::new(()),
            changed: Notify::new(),
            stopped: AtomicBool::new(false),
            poll_generation: AtomicU64::new(0),
            inner: SyncMutex::new(Control {
                handoff_ready: false,
                sessions: RemoteSessions::default(),
                field: None,
                playback: None,
                pairings: Pairings::load(storage.path().join("devices.json")).unwrap(),
                revision: 1,
            }),
        });
        let server = tokio::spawn(tls::serve(listener, config, app_router(state.clone())));
        let random = SystemRandom::new();
        let der = signature::EcdsaKeyPair::generate_pkcs8(
            &signature::ECDSA_P256_SHA256_ASN1_SIGNING,
            &random,
        )
        .unwrap();
        let phone = signature::EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_ASN1_SIGNING,
            der.as_ref(),
            &random,
        )
        .unwrap();
        let credential = tls::new_credential().unwrap();
        let payload = |binding: TlsBinding, operation: &str, context: &str| {
            let bytes = binding.proof_bytes(operation, &credential, context);
            json!({
                "public_key": URL_SAFE_NO_PAD.encode(phone.public_key().as_ref()),
                "signature": URL_SAFE_NO_PAD.encode(phone.sign(&random, &bytes).unwrap()),
                "credential": credential
            })
        };
        let other_tv = tls::id_for(b"other television");
        assert!(matches!(
            tls::request(app_address, &other_tv, Method::GET, "/", None, |_| Ok(
                Bytes::new()
            ))
            .await,
            Err(tls::RequestError {
                submitted: false,
                ..
            })
        ));
        let unauthenticated = tls::request(app_address, &tv_id, Method::GET, "/", None, |_| {
            Ok(Bytes::new())
        })
        .await
        .unwrap();
        assert_eq!(unauthenticated.status, StatusCode::UNAUTHORIZED);

        let browser_token = {
            let mut control = state.inner.lock().unwrap();
            let now = Instant::now();
            let code = control.sessions.new_code(now);
            control.sessions.redeem(&code, None, now).unwrap()
        };

        let mut original_pair = None;
        let pair_id = Uuid::new_v4();
        let pairing = tls::request(
            app_address,
            &tv_id,
            Method::POST,
            "/v1/pair",
            None,
            |binding| {
                let mut input = payload(binding, "pair", &format!("{pair_id}\0\0Test phone"));
                input["name"] = json!("Test phone");
                input["id"] = json!(pair_id);
                let bytes = Bytes::from(input.to_string());
                original_pair = Some(bytes.clone());
                Ok(bytes)
            },
        )
        .await
        .unwrap();
        assert_eq!(pairing.status, StatusCode::OK, "{:?}", pairing.body);
        let prompt = state
            .inner
            .lock()
            .unwrap()
            .pairings
            .pending(Instant::now())
            .unwrap();
        assert_eq!(pairing.comparison, prompt.code);
        let replay = tls::request(app_address, &tv_id, Method::POST, "/v1/pair", None, |_| {
            Ok(original_pair.unwrap())
        })
        .await
        .unwrap();
        assert_eq!(replay.status, StatusCode::UNAUTHORIZED);
        let connect = |takeover| {
            tls::request(
                app_address,
                &tv_id,
                Method::POST,
                "/v1/connect",
                None,
                move |binding| {
                    let mut request = payload(binding, "connect", &connect_context("", takeover));
                    request["takeover"] = json!(takeover);
                    Ok(Bytes::from(request.to_string()))
                },
            )
        };
        assert_eq!(connect(None).await.unwrap().status, StatusCode::FORBIDDEN);
        state
            .inner
            .lock()
            .unwrap()
            .pairings
            .decide(prompt.id, Decision::Allow, Instant::now())
            .unwrap();
        let conflict = connect(None).await.unwrap();
        assert_eq!(conflict.status, StatusCode::CONFLICT);
        let conflict: serde_json::Value = serde_json::from_slice(&conflict.body).unwrap();
        let takeover = serde_json::from_value(conflict["takeover"].clone()).unwrap();
        assert_eq!(
            state.inner.lock().unwrap().sessions.check(&browser_token, Instant::now()),
            Ok(())
        );
        let session = connect(Some(takeover)).await.unwrap();
        assert_eq!(session.status, StatusCode::OK, "{:?}", session.body);
        let session: serde_json::Value = serde_json::from_slice(&session.body).unwrap();
        let token = session["token"].as_str().unwrap();
        assert_eq!(
            state.inner.lock().unwrap().sessions.check(&browser_token, Instant::now()),
            Err(RemoteError::Disconnected)
        );
        let playback = sample_playback();
        let playback_id = playback.id;
        state.inner.lock().unwrap().playback = Some(playback);
        let read_state = async |path: String| -> serde_json::Value {
            let reply = tls::request(app_address, &tv_id, Method::GET, &path, Some(token), |_| Ok(Bytes::new()))
                .await.unwrap();
            assert_eq!(reply.status, StatusCode::OK);
            serde_json::from_slice(&reply.body).unwrap()
        };
        let current = read_state(format!("/v1/state?playback={}", Uuid::nil())).await;
        assert_eq!(current["playback"]["title"], "虚构剧集");
        assert_eq!(current["playback"]["rate"], 1.5);
        assert_eq!(current["playback"]["rates"], json!(PLAYBACK_RATES));
        assert_eq!(current["playback"]["page"], 1);
        assert_eq!(current["playback"]["episodes"][0]["index"], 51);
        let previous = read_state(format!("/v1/state?playback={}&page=0", Uuid::nil())).await;
        assert_eq!(previous["playback"]["episodes"].as_array().unwrap().len(), 50);
        let unchanged = read_state(format!("/v1/state?playback={playback_id}")).await;
        assert!(unchanged.get("playback").is_none());
        let page = tls::request(app_address, &tv_id, Method::GET, "/", Some(token), |_| {
            Ok(Bytes::new())
        })
        .await
        .unwrap();
        assert!(std::str::from_utf8(&page.body)
            .unwrap()
            .contains("给电视填字"));

        let address = "https://example.org/资源?token=example%2F%2B";
        let send = tls::request(
            app_address,
            &tv_id,
            Method::POST,
            "/v1/action",
            Some(token),
            |_| {
                Ok(Bytes::from(json!({"id": 1,"action":{"kind":"fill","field":"source","value":address,"public":false}}).to_string()))
            },
        );
        let tv = async {
            let pending = tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if let Some(pending) = state.inner.lock().unwrap().sessions.take(Instant::now())
                    {
                        break pending;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(matches!(&pending.action, Action::Fill { value, .. } if value == address));
            state
                .inner
                .lock()
                .unwrap()
                .sessions
                .finish(pending.ticket, "已填入".into());
        };
        let (receipt, ()) = tokio::join!(send, tv);
        assert_eq!(receipt.unwrap().status, StatusCode::OK);
        let sender = PluginManager::open(storage.path().join("phone-hpp")).unwrap();
        let plugin = include_str!("../../examples/plugin-hello.js");
        let local_path = storage.path().join("phone-only.js");
        std::fs::write(&local_path, plugin).unwrap();
        sender.import_code(plugin.into(), Some(local_path.to_string_lossy().into_owned()), false).await.unwrap();
        let exported = sender.export_plugin_files(&["example.hello".into()]).await.unwrap();
        let files = serde_json::to_value(exported).unwrap();
        assert_eq!(files[0], json!({"id":"example.hello", "name":"虚构示例", "version":"1.0.0", "code":plugin}));
        let transfer = |token| {
            tls::request(app_address, &tv_id, Method::POST, "/v1/plugin-transfer", token, |_| {
                Ok(Bytes::from(json!({"id":2,"plugins":files}).to_string()))
            })
        };
        assert_eq!(transfer(None).await.unwrap().status, StatusCode::UNAUTHORIZED);
        let tv = async {
            let pending = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(pending) = state.inner.lock().unwrap().sessions.take(Instant::now()) {
                        break pending;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            let action = serde_json::to_value(&pending.action).unwrap();
            assert_eq!(action["kind"], "reviewPlugins");
            assert_eq!(action["preview"]["items"][0]["id"], "example.hello");
            assert!(action["preview"]["items"][0].get("code").is_none());
            state.inner.lock().unwrap().sessions.finish(pending.ticket, "请在电视上确认导入。".into());
            action["preview"].clone()
        };
        let (first, preview) = tokio::join!(transfer(Some(token)), tv);
        let first = first.unwrap();
        assert_eq!(first.status, StatusCode::OK);
        assert_eq!(transfer(Some(token)).await.unwrap().body, first.body);
        assert!(state.inner.lock().unwrap().sessions.take(Instant::now()).is_none());
        assert!(state.plugins.list().await.is_empty());
        let applied = state.plugins.apply_import(
            preview["token"].as_str().unwrap(),
            vec![preview["items"][0]["key"].as_str().unwrap().into()],
            false, false, "apply-phone-plugins",
        ).await.unwrap();
        assert_eq!(applied.items[0].plugin.as_ref().unwrap().meta.id, "example.hello");
        state.inner.lock().unwrap().handoff_ready = true;
        assert_eq!(read_state("/v1/state".into()).await["playbackHandoff"], true);
        let send = tls::request(app_address, &tv_id, Method::POST, "/v1/action", Some(token), |_| {
            Ok(Bytes::from(json!({"id":3,"action":{"kind":"startPlaybackHandoff","target":{
                "pluginId":"example.hello","mediaId":"one","playlistId":"main",
                "episodeId":"progressive","positionSec":1450.0
            }}}).to_string()))
        });
        let tv = async {
            let pending = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(pending) = state.inner.lock().unwrap().sessions.take(Instant::now()) {
                        break pending;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            assert_eq!(pending.request_id, 3);
            assert_eq!(serde_json::to_value(&pending.action).unwrap()["target"]["positionSec"], 1450.0);
            state.inner.lock().unwrap().sessions.finish(pending.ticket, "已收到接力".into());
        };
        let (received, ()) = tokio::join!(send, tv);
        assert_eq!(received.unwrap().status, StatusCode::OK);
        assert_eq!(read_state("/v1/state?handoff=3".into()).await["handoff"],
            json!({"requestId":3,"phase":"resolving"}));
        let forgotten = tls::request(
            app_address,
            &tv_id,
            Method::POST,
            "/v1/forget",
            None,
            |binding| Ok(Bytes::from(payload(binding, "forget", "").to_string())),
        )
        .await
        .unwrap();
        assert_eq!(forgotten.status, StatusCode::NO_CONTENT);
        let state_reply = tls::request(
            app_address,
            &tv_id,
            Method::GET,
            "/v1/state",
            Some(token),
            |_| Ok(Bytes::new()),
        )
        .await
        .unwrap();
        assert_eq!(state_reply.status, StatusCode::UNAUTHORIZED);
        assert_eq!(connect(None).await.unwrap().status, StatusCode::FORBIDDEN);
        server.abort();
    }

    #[tokio::test]
    async fn browser_controls_run_through_live_http() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let authority = listener.local_addr().unwrap().to_string();
        let origin = format!("http://{authority}");
        let storage = tempfile::tempdir().unwrap();
        let state = Arc::new(HttpState {
            authority,
            origin: origin.clone(),
            app_address: "127.0.0.1:1".parse().unwrap(),
            tv_id: String::new(),
            plugins: Arc::new(PluginManager::open(storage.path().join("hpp")).unwrap()),
            plugin_transfer: Mutex::new(()),
            changed: Notify::new(),
            stopped: AtomicBool::new(false),
            poll_generation: AtomicU64::new(0),
            inner: SyncMutex::new(Control {
                handoff_ready: false,
                sessions: RemoteSessions::default(),
                field: None,
                playback: None,
                pairings: Pairings::load(storage.path().join("devices.json")).unwrap(),
                revision: 1,
            }),
        });
        let code = state
            .inner
            .lock()
            .unwrap()
            .sessions
            .new_code(Instant::now());
        let routes = router(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let client = reqwest::Client::new();
        let page = client.get(&origin).send().await.unwrap();
        assert!(page.status().is_success());
        assert!(page.text().await.unwrap().contains("给电视填字"));

        let redeem = || {
            client
                .post(format!("{origin}/v1/redeem"))
                .json(&json!({ "code": code }))
        };
        assert_eq!(
            redeem()
                .header(header::ORIGIN, "http://example.org")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let session: serde_json::Value = redeem()
            .header(header::ORIGIN, &origin)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let token = session["token"].as_str().unwrap();
        assert_eq!(
            redeem()
                .header(header::ORIGIN, &origin)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::GONE
        );

        let action = |id, payload| {
            client
                .post(format!("{origin}/v1/action"))
                .header(header::ORIGIN, &origin)
                .bearer_auth(token)
                .json(&json!({ "id": id, "action": payload }))
        };
        let playback = sample_playback();
        let playback_id = playback.id;
        state.inner.lock().unwrap().playback = Some(playback);
        let browser_state: serde_json::Value = client
            .get(format!("{origin}/v1/state?playback={}", Uuid::nil()))
            .bearer_auth(token).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        assert!(browser_state.get("playback").is_none());
        let handoff = json!({"kind":"startPlaybackHandoff","target":{"pluginId":"fixture.local",
            "mediaId":"one","playlistId":"main","episodeId":"progressive","positionSec":1450.0}});
        assert_eq!(action(1, handoff).send().await.unwrap().status(), StatusCode::FORBIDDEN);
        assert!(browser_state.get("playbackHandoff").is_none());
        assert!(browser_state.get("handoff").is_none());
        let select_episode = json!({"kind": "selectEpisode", "playback": playback_id, "index": 1});
        assert_eq!(action(1, select_episode).send().await.unwrap().status(), StatusCode::FORBIDDEN);
        let links = ["https://example.org/资源/A.js?Name=%2F", "https://example.org/list"];
        let addresses = json!({"kind":"prepareImport","locations":links,"public":true});
        let contains_private = json!({"kind":"prepareImport","locations":[links[0],"https://example.org/?TOKEN=private"],"public":true});
        assert_eq!(action(1, contains_private).send().await.unwrap().status(), StatusCode::FORBIDDEN);
        let private = json!({"kind":"fill","field":"source","value":"https://example.org/?token=private","public":true});
        assert_eq!(
            action(1, private).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        state.inner.lock().unwrap().field = Some(Field {
            id: "password".into(),
            label: "密码".into(),
            app_only: true,
        });
        let password = json!({"kind":"fill","field":"password","value":"test only","public":true});
        assert_eq!(
            action(1, password).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let search = json!({"kind":"search","query":"火影忍者"});
        let exchange = action(1, search.clone()).send();
        let tv = async {
            let pending = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(pending) = state.inner.lock().unwrap().sessions.take(Instant::now())
                    {
                        break pending;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(matches!(pending.action, Action::Search { query } if query == "火影忍者"));
            state
                .inner
                .lock()
                .unwrap()
                .sessions
                .finish(pending.ticket, "电视已接受搜索。".into());
        };
        let (first, ()) = tokio::join!(exchange, tv);
        let first = first
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        let retried = action(1, search.clone())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(retried, first);
        assert!(state
            .inner
            .lock()
            .unwrap()
            .sessions
            .take(Instant::now())
            .is_none());
        let tv = async {
            let pending = tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if let Some(pending) = state.inner.lock().unwrap().sessions.take(Instant::now()) {
                        break pending;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            assert_eq!(serde_json::to_value(&pending.action).unwrap(), addresses);
            state.inner.lock().unwrap().sessions.finish(pending.ticket, "请在电视上读取。".into());
        };
        let (receipt, ()) = tokio::join!(action(2, addresses.clone()).send(), tv);
        assert_eq!(receipt.unwrap().status(), StatusCode::OK);
        let next_code = state
            .inner
            .lock()
            .unwrap()
            .sessions
            .new_code(Instant::now());
        let connect_next = |takeover| {
            client
                .post(format!("{origin}/v1/redeem"))
                .header(header::ORIGIN, &origin)
                .json(&json!({ "code": next_code, "takeover": takeover }))
        };
        let conflict = connect_next(None::<&str>).send().await.unwrap();
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        let conflict: serde_json::Value = conflict.json().await.unwrap();
        assert_eq!(conflict["code"], "occupied");
        let takeover = conflict["takeover"].as_str().unwrap();
        let pending = {
            let mut control = state.inner.lock().unwrap();
            control
                .sessions
                .submit(token, 3, Action::Back, Instant::now())
                .unwrap()
        };
        let replacement: serde_json::Value = connect_next(Some(takeover))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let new_token = replacement["token"].as_str().unwrap();
        assert_ne!(new_token, token);
        assert_eq!(pending.borrow().as_deref(), Some(RemoteError::Disconnected.message()));
        assert!(state.inner.lock().unwrap().sessions.take(Instant::now()).is_none());
        assert_eq!(
            client
                .get(format!("{origin}/v1/state"))
                .bearer_auth(new_token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            action(4, search).send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        server.abort();
    }

    fn test_http_state(storage: &std::path::Path) -> Arc<HttpState> {
        Arc::new(HttpState {
            authority: String::new(),
            origin: String::new(),
            app_address: "127.0.0.1:1".parse().unwrap(),
            tv_id: String::new(),
            plugins: Arc::new(PluginManager::open(storage.join("hpp")).unwrap()),
            plugin_transfer: Mutex::new(()),
            changed: Notify::new(),
            stopped: AtomicBool::new(false),
            poll_generation: AtomicU64::new(0),
            inner: SyncMutex::new(Control {
                handoff_ready: false,
                sessions: RemoteSessions::default(),
                field: None,
                playback: None,
                pairings: Pairings::load(storage.join("devices.json")).unwrap(),
                revision: 1,
            }),
        })
    }

    #[tokio::test]
    async fn tv_remote_poll_wakes_immediately_on_remote_change() {
        let storage = tempfile::tempdir().unwrap();
        let state = test_http_state(storage.path());

        let initial = poll_state(
            Arc::clone(&state),
            None,
            None,
            None,
            None,
            Duration::from_secs(10),
            Duration::from_millis(500),
        )
        .await
        .unwrap();
        assert_eq!(initial.revision, 1);

        let token = {
            let mut control = state.control();
            let now = Instant::now();
            let code = control.sessions.new_code(now);
            let token = control.sessions.redeem(&code, None, now).unwrap();
            control.bump_revision();
            token
        };
        let connected = poll_state(
            Arc::clone(&state),
            None,
            None,
            None,
            Some(initial.revision),
            Duration::from_secs(10),
            Duration::from_millis(500),
        )
        .await
        .unwrap();
        assert!(connected.connection.is_some());
        assert_eq!(connected.revision, 2);

        let waiter_state = Arc::clone(&state);
        let started = Instant::now();
        let waiter = tokio::spawn(async move {
            poll_state(
                waiter_state,
                None,
                None,
                None,
                Some(connected.revision),
                Duration::from_secs(10),
                Duration::from_secs(10),
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(30)).await;
        let _receipt = {
            let mut control = state.control();
            let receipt = control
                .sessions
                .submit(&token, 1, Action::Back, Instant::now())
                .unwrap();
            control.bump_revision();
            receipt
        };
        state.notify_changed();

        let reply = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("poll did not wake within 1s")
            .unwrap()
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(reply.pending.is_some());
        assert_eq!(reply.revision, 3);
    }

    #[tokio::test]
    async fn tv_remote_poll_wakes_immediately_when_stopped() {
        let storage = tempfile::tempdir().unwrap();
        let state = test_http_state(storage.path());

        let waiter_state = Arc::clone(&state);
        let waiter = tokio::spawn(async move {
            poll_state(
                waiter_state,
                None,
                None,
                None,
                Some(1),
                Duration::from_secs(10),
                Duration::from_secs(10),
            )
            .await
        });

        tokio::time::sleep(Duration::from_millis(30)).await;
        state.stopped.store(true, Ordering::Release);
        state.notify_changed();

        let result = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("poll did not wake on stop")
            .unwrap();
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn newer_tv_remote_poll_supersedes_stale_waiter_without_stealing_pending() {
        let storage = tempfile::tempdir().unwrap();
        let state = test_http_state(storage.path());

        let token = {
            let mut control = state.control();
            let now = Instant::now();
            let code = control.sessions.new_code(now);
            control.sessions.redeem(&code, None, now).unwrap()
        };

        let stale_state = Arc::clone(&state);
        let stale = tokio::spawn(async move {
            poll_state(
                stale_state,
                None,
                None,
                None,
                Some(1),
                Duration::from_secs(10),
                Duration::from_secs(10),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;

        let fresh_state = Arc::clone(&state);
        let fresh = tokio::spawn(async move {
            poll_state(
                fresh_state,
                None,
                None,
                None,
                Some(1),
                Duration::from_secs(10),
                Duration::from_secs(10),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;

        let _receipt = {
            let mut control = state.control();
            let receipt = control
                .sessions
                .submit(&token, 2, Action::Back, Instant::now())
                .unwrap();
            control.bump_revision();
            receipt
        };
        state.notify_changed();

        let stale_reply = tokio::time::timeout(Duration::from_secs(1), stale)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let fresh_reply = tokio::time::timeout(Duration::from_secs(1), fresh)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(stale_reply.pending.is_none());
        assert!(fresh_reply.pending.is_some());
    }
}
