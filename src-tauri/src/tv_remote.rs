use crate::tv_remote_handoff::{ActivePlaybackHandoff, Cancellation, Handoff,
    PlaybackHandoffEvent, PlaybackHandoffReceipt, PlaybackHandoffTarget};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use uuid::Uuid;

pub const CODE_TTL: Duration = Duration::from_secs(90);
const SESSION_IDLE: Duration = Duration::from_secs(45);
const ACTION_TTL: Duration = Duration::from_secs(5);
const HISTORY_LIMIT: usize = 32;
pub const PLUGIN_TRANSFER_BYTES: usize = 16 * 1024 * 1024;
pub const PLAYBACK_RATES: [f64; 6] = [0.5, 0.75, 1.0, 1.25, 1.5, 2.0];

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum Action {
    Search {
        query: String,
    },
    ResumeHistory {
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    Fill {
        field: String,
        value: String,
        public: bool,
    },
    PrepareImport {
        locations: Vec<String>,
        public: bool,
    },
    #[serde(skip_deserializing)]
    ReviewPlugins {
        preview: serde_json::Value,
    },
    Move {
        direction: Direction,
    },
    Confirm,
    Back,
    Pause,
    Resume,
    Seek {
        seconds: i32,
    },
    SeekTo { seconds: u32 },
    Restart,
    Episode {
        direction: EpisodeDirection,
        #[serde(skip_serializing_if = "Option::is_none")]
        playback: Option<Uuid>,
    },
    SelectEpisode { playback: Uuid, index: u32 },
    JumpEpisode {
        episode: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        season: Option<u32>,
    },
    LoadEpisodes { playback: Uuid },
    Episodes,
    Sources,
    SetRate {
        rate: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        playback: Option<Uuid>,
    },
    SetMuted { muted: bool },
    SetSubtitle { mode: SubtitleChoice },
    SkipIntro,
    SetAutoNext { enabled: bool },
    PlaybackStatus { query: PlaybackQuery },
    Favorite,
    Track,
    StartPlaybackHandoff { target: PlaybackHandoffTarget },
    CancelPlaybackHandoff { #[serde(rename = "requestId")] request_id: u32 },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SubtitleChoice {
    Off,
    On,
    Zh,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PlaybackQuery {
    Episode,
    Remaining,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum EpisodeDirection {
    Previous,
    Next,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteError {
    CodeExpired,
    Occupied(Uuid),
    Disconnected,
    Unsupported,
    Invalid,
    Busy,
}

impl RemoteError {
    pub fn message(self) -> &'static str {
        match self {
            Self::CodeExpired => "二维码已过期或已使用，请在电视刷新后再扫。",
            Self::Occupied(_) => "电视已有客户端连接。是否断开对方并连接？",
            Self::Disconnected => "电视已断开，请重新连接。",
            Self::Unsupported => "当前连接不支持该操作。敏感内容请使用已配对的手机 App。",
            Self::Invalid => "操作参数无效。",
            Self::Busy => "电视正在处理，请稍后重试。",
        }
    }
}

pub fn validate_action(action: &Action, encrypted: bool) -> Result<(), RemoteError> {
    match action {
        Action::Search { query } if !query.trim().is_empty() && query.len() <= 1024 => Ok(()),
        Action::Fill {
            field,
            value,
            public,
        } if !field.is_empty() && field.len() <= 64 && value.len() <= 16_384 => {
            if value.trim().is_empty() {
                return Err(RemoteError::Invalid);
            }
            if !encrypted && (!public || !is_public_text(value)) {
                return Err(RemoteError::Unsupported);
            }
            Ok(())
        }
        Action::PrepareImport { locations, public } => {
            let bytes = locations.iter().map(|location| location.len() + 1).sum::<usize>();
            if locations.is_empty() || locations.len() > 500 || bytes > 16_384 {
                return Err(RemoteError::Invalid);
            }
            if !public {
                return Err(RemoteError::Unsupported);
            }
            for location in locations {
                let address = url::Url::parse(location).map_err(|_| RemoteError::Invalid)?;
                if location.trim() != location
                    || location.chars().any(char::is_control)
                    || !matches!(address.scheme(), "http" | "https")
                    || !address.has_host()
                {
                    return Err(RemoteError::Invalid);
                }
                if !is_public_address(&address) {
                    return Err(RemoteError::Unsupported);
                }
            }
            Ok(())
        }
        Action::Move { .. } | Action::Confirm | Action::Back => Ok(()),
        Action::Seek { seconds }
            if encrypted && *seconds != 0 && (-3600..=3600).contains(seconds) =>
        {
            Ok(())
        }
        Action::Pause
        | Action::Resume
        | Action::SeekTo { .. }
        | Action::Restart
        | Action::Episode { .. }
        | Action::LoadEpisodes { .. }
        | Action::Episodes
        | Action::Sources
        | Action::SetMuted { .. }
        | Action::SetSubtitle { .. }
        | Action::SkipIntro
        | Action::SetAutoNext { .. }
        | Action::PlaybackStatus { .. }
        | Action::Favorite
        | Action::Track
            if encrypted =>
        {
            Ok(())
        }
        Action::SelectEpisode { index, .. } if encrypted => {
            if *index > 0 { Ok(()) } else { Err(RemoteError::Invalid) }
        }
        Action::ResumeHistory { title } if encrypted => {
            if title.as_ref().is_none_or(|title| !title.trim().is_empty() && title.len() <= 1024) {
                Ok(())
            } else {
                Err(RemoteError::Invalid)
            }
        }
        Action::JumpEpisode { episode, .. } if encrypted => {
            if episode.is_finite() && *episode >= 0.0 { Ok(()) } else { Err(RemoteError::Invalid) }
        }
        Action::SetRate { rate, .. } if encrypted => {
            if PLAYBACK_RATES.contains(rate) { Ok(()) } else { Err(RemoteError::Invalid) }
        }
        Action::StartPlaybackHandoff { target } if encrypted => {
            if target.is_valid() { Ok(()) } else { Err(RemoteError::Invalid) }
        }
        Action::CancelPlaybackHandoff { .. } if encrypted => Ok(()),
        Action::Search { .. } | Action::Fill { .. } => Err(RemoteError::Invalid),
        _ => Err(RemoteError::Unsupported),
    }
}

fn is_public_text(value: &str) -> bool {
    let value = value.trim();
    let Ok(address) = url::Url::parse(value) else {
        return true;
    };
    if !address.has_host()
        && !value
            .split_once(':')
            .is_some_and(|(_, tail)| tail.starts_with("//"))
    {
        return true;
    }
    matches!(address.scheme(), "http" | "https") && is_public_address(&address)
}

fn is_public_address(address: &url::Url) -> bool {
    address.username().is_empty()
        && address.password().is_none()
        && !address.query_pairs().any(|(key, _)| {
            matches!(
                key.to_ascii_lowercase().as_str(),
                "token"
                    | "access_token"
                    | "password"
                    | "secret"
                    | "apikey"
                    | "api_key"
                    | "signature"
                    | "sig"
                    | "auth"
                    | "x-amz-signature"
            )
        })
}

#[derive(Debug, Serialize)]
pub struct Pending {
    pub ticket: Uuid,
    #[serde(rename = "requestId")]
    pub request_id: u32,
    pub action: Action,
}

#[derive(Default)]
pub struct RemoteSessions {
    code: Option<(String, Instant)>,
    session: Option<Session>,
}

struct Session {
    id: Uuid,
    token: String,
    started_at: u64,
    last_seen: Instant,
    last_id: u32,
    requests: VecDeque<Request>,
    peer: Peer,
}

#[derive(Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Peer {
    Browser,
    App { install: String, name: String },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    pub id: Uuid,
    #[serde(flatten)]
    pub peer: Peer,
    pub started_at: u64,
}

struct Request {
    id: u32,
    ticket: Uuid,
    expires: Instant,
    queued: Option<Action>,
    handoff: Option<Handoff>,
    result: watch::Sender<Option<String>>,
}

fn matches_secret(expected: &str, actual: &str) -> bool {
    expected.as_bytes().ct_eq(actual.as_bytes()).into()
}

pub fn connect_context(code: &str, takeover: Option<Uuid>) -> String {
    match takeover {
        Some(id) => format!("{code}\0{id}"),
        None => code.to_owned(),
    }
}

impl Session {
    fn expire_handoffs(&mut self, now: Instant) {
        for request in &mut self.requests {
            if let Some(handoff) = request.handoff.as_mut() {
                handoff.expire(now);
                if now >= request.expires && request.queued.is_some() {
                    handoff.update(PlaybackHandoffEvent::Cancel { reason: Cancellation::TimedOut }, now);
                }
            }
        }
    }
}

impl RemoteSessions {
    pub fn handoff_status(&mut self, id: u32, now: Instant) -> Option<PlaybackHandoffReceipt> {
        self.connected(now);
        let session = self.session.as_mut()?;
        session.expire_handoffs(now);
        let request = session.requests.iter().find(|request| request.id == id)?;
        Some(PlaybackHandoffReceipt { request_id: id, phase: request.handoff.as_ref()?.phase })
    }

    pub fn active_handoff(&mut self, now: Instant) -> Option<ActivePlaybackHandoff> {
        self.connected(now);
        let session = self.session.as_mut()?;
        session.expire_handoffs(now);
        session.requests.iter().find_map(|request| {
            let phase = request.handoff.as_ref()?.phase;
            phase.active().then_some(ActivePlaybackHandoff {
                connection_id: session.id,
                receipt: PlaybackHandoffReceipt { request_id: request.id, phase },
            })
        })
    }

    pub fn update_handoff(&mut self, connection: Uuid, id: u32, event: PlaybackHandoffEvent, now: Instant) -> bool {
        self.connected(now);
        let Some(session) = self.session.as_mut().filter(|session| session.id == connection) else {
            return false;
        };
        session.expire_handoffs(now);
        session.requests.iter_mut()
            .find(|request| request.id == id && request.queued.is_none())
            .and_then(|request| request.handoff.as_mut())
            .is_some_and(|handoff| handoff.update(event, now))
    }

    pub fn new_code(&mut self, now: Instant) -> String {
        let code = Uuid::new_v4().simple().to_string();
        self.code = Some((code.clone(), now + CODE_TTL));
        code
    }

    pub fn clear_code(&mut self) {
        self.code = None;
    }

    pub fn connected(&mut self, now: Instant) -> bool {
        if self
            .session
            .as_ref()
            .is_some_and(|session| now >= session.last_seen + SESSION_IDLE)
        {
            self.disconnect();
        }
        self.session.is_some()
    }

    pub fn redeem(
        &mut self,
        code: &str,
        takeover: Option<Uuid>,
        now: Instant,
    ) -> Result<String, RemoteError> {
        self.check_code(code, now)?;
        self.check_slot(&Peer::Browser, takeover, now)?;
        Ok(self.start(Peer::Browser, now))
    }

    pub fn check_code(&self, code: &str, now: Instant) -> Result<(), RemoteError> {
        if !self
            .code
            .as_ref()
            .is_some_and(|(expected, expires)| now < *expires && matches_secret(expected, code))
        {
            return Err(RemoteError::CodeExpired);
        }
        Ok(())
    }

    pub fn consume_code(&mut self, code: &str, now: Instant) -> Result<(), RemoteError> {
        self.check_code(code, now)?;
        self.clear_code();
        Ok(())
    }

    pub fn check_slot(
        &mut self,
        peer: &Peer,
        takeover: Option<Uuid>,
        now: Instant,
    ) -> Result<(), RemoteError> {
        self.connected(now);
        if let Some(session) = &self.session {
            match (&session.peer, peer, takeover) {
                (_, _, Some(expected)) if expected == session.id => {}
                (Peer::App { install: old, .. }, Peer::App { install: next, .. }, None)
                    if old == next => {}
                _ => return Err(RemoteError::Occupied(session.id)),
            }
        }
        Ok(())
    }

    pub fn start(&mut self, peer: Peer, now: Instant) -> String {
        self.disconnect();
        self.clear_code();
        let token = Uuid::new_v4().simple().to_string();
        self.session = Some(Session {
            id: Uuid::new_v4(),
            token: token.clone(),
            started_at: crate::tv_pairing::unix_seconds(),
            last_seen: now,
            last_id: 0,
            requests: VecDeque::new(),
            peer,
        });
        token
    }

    pub fn connection(&mut self, now: Instant) -> Option<Connection> {
        self.connected(now);
        self.session.as_ref().map(|session| Connection {
            id: session.id,
            peer: session.peer.clone(),
            started_at: session.started_at,
        })
    }

    pub fn revoke(&mut self, install: &str) {
        if matches!(&self.session, Some(Session { peer: Peer::App { install: id, .. }, .. }) if id == install)
        {
            self.disconnect();
        }
    }

    pub fn check_transport(
        &mut self,
        token: &str,
        encrypted: bool,
        now: Instant,
    ) -> Result<(), RemoteError> {
        self.connected(now);
        if !self
            .session
            .as_ref()
            .is_some_and(|session| encrypted == matches!(session.peer, Peer::App { .. }))
        {
            return Err(RemoteError::Disconnected);
        }
        self.check(token, now)
    }

    pub fn check(&mut self, token: &str, now: Instant) -> Result<(), RemoteError> {
        self.connected(now);
        let session = self
            .session
            .as_mut()
            .filter(|session| matches_secret(&session.token, token))
            .ok_or(RemoteError::Disconnected)?;
        session.last_seen = now;
        Ok(())
    }

    pub fn disconnect(&mut self) {
        if let Some(session) = self.session.take() {
            for request in session.requests {
                if request.result.borrow().is_none() {
                    request
                        .result
                        .send_replace(Some(RemoteError::Disconnected.message().into()));
                }
            }
        }
    }

    pub fn submit(
        &mut self,
        token: &str,
        id: u32,
        action: Action,
        now: Instant,
    ) -> Result<watch::Receiver<Option<String>>, RemoteError> {
        self.submit_with(token, id, now, || action)
    }

    pub fn submit_with(
        &mut self,
        token: &str,
        id: u32,
        now: Instant,
        action: impl FnOnce() -> Action,
    ) -> Result<watch::Receiver<Option<String>>, RemoteError> {
        self.check(token, now)?;
        let session = self
            .session
            .as_mut()
            .expect("check requires an active session");
        if let Some(retry) = session.requests.iter().find(|request| request.id == id) {
            return Ok(retry.result.subscribe());
        }
        if id <= session.last_id {
            return Err(RemoteError::Invalid);
        }
        session.expire_handoffs(now);
        let evict = if session.requests.len() == HISTORY_LIMIT {
            Some(session.requests.iter().position(|request|
                request.result.borrow().is_some()
                    && !request.handoff.as_ref().is_some_and(|state| state.phase.active())
            ).ok_or(RemoteError::Busy)?)
        } else {
            None
        };
        let action = action();
        let handoff = if matches!(action, Action::StartPlaybackHandoff { .. }) {
            if session.requests.iter().any(|request| request.handoff.as_ref().is_some_and(|state| state.phase.active())) {
                return Err(RemoteError::Busy);
            }
            Some(Handoff::new(now))
        } else {
            None
        };
        if let Some(index) = evict {
            session.requests.remove(index);
        }
        let (queued, message) = if let Action::CancelPlaybackHandoff { request_id } = action {
            if let Some(request) = session.requests.iter_mut().find(|request| request.id == request_id) {
                if let Some(state) = &mut request.handoff {
                    if state.update(PlaybackHandoffEvent::Cancel { reason: Cancellation::Cancelled }, now) {
                        request.queued = None;
                        if request.result.borrow().is_none() {
                            request.result.send_replace(Some("已取消接力。".into()));
                        }
                    }
                }
            }
            (None, Some("已取消接力。".into()))
        } else {
            (Some(action), None)
        };
        session.last_id = id;
        let (result, receiver) = watch::channel(message);
        session.requests.push_back(Request {
            id,
            ticket: Uuid::new_v4(),
            expires: now + ACTION_TTL,
            queued,
            handoff,
            result,
        });
        Ok(receiver)
    }

    pub fn take(&mut self, now: Instant) -> Option<Pending> {
        self.connected(now);
        let session = self.session.as_mut()?;
        session.expire_handoffs(now);
        for request in &mut session.requests {
            if now >= request.expires && request.result.borrow().is_none() {
                request.queued = None;
                request
                    .result
                    .send_replace(Some("电视未确认操作结果。".into()));
            }
            if request.handoff.as_ref().is_some_and(|state| !state.phase.active()) {
                request.queued = None;
            }
            if let Some(action) = request.queued.take() {
                return Some(Pending {
                    request_id: request.id,
                    ticket: request.ticket,
                    action,
                });
            }
        }
        None
    }

    pub fn finish(&mut self, ticket: Uuid, message: String) {
        if let Some(request) = self.session.as_mut().and_then(|session| {
            session
                .requests
                .iter_mut()
                .find(|request| request.ticket == ticket)
        }) {
            if request.result.borrow().is_none() {
                request.result.send_replace(Some(message));
            }
        }
    }
}
