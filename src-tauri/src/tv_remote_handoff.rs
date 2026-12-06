use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PlaybackHandoffTarget {
    pub plugin_id: String,
    pub media_id: String,
    pub playlist_id: String,
    pub episode_id: String,
    pub position_sec: f64,
}

impl PlaybackHandoffTarget {
    pub(crate) fn is_valid(&self) -> bool {
        let id = self.plugin_id.as_bytes();
        let alphanumeric = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        let stem = self.plugin_id.split('.').next().unwrap_or_default();
        let reserved = matches!(stem, "con" | "prn" | "aux" | "nul")
            || (stem.len() == 4 && (stem.starts_with("com") || stem.starts_with("lpt"))
                && stem.as_bytes()[3].is_ascii_digit());
        id.len() <= 64
            && id.first().is_some_and(alphanumeric)
            && id.iter().all(|b| alphanumeric(b) || b"._-".contains(b))
            && !reserved
            && [&self.media_id, &self.playlist_id, &self.episode_id]
                .iter()
                .all(|id| (1..=256).contains(&id.len()))
            && self.position_sec.is_finite()
            && self.position_sec >= 0.0
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Cancellation { Declined, Cancelled, TimedOut }

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Failure {
    Busy, SourceMissing, SourceUnavailable, EpisodeUnavailable, PositionUnavailable,
    LoginRequired, ResolverRequired, PlaybackFailed,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum PlaybackHandoffEvent {
    Confirm,
    Start,
    Playing,
    Cancel { reason: Cancellation },
    Fail { reason: Failure },
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(tag = "phase", rename_all = "camelCase")]
pub enum PlaybackHandoffPhase {
    Resolving,
    Confirming,
    Starting,
    Playing,
    Cancelled { reason: Cancellation },
    Failed { reason: Failure },
}

impl PlaybackHandoffPhase {
    pub(crate) fn active(self) -> bool {
        matches!(self, Self::Resolving | Self::Confirming | Self::Starting)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackHandoffReceipt {
    pub request_id: u32,
    #[serde(flatten)]
    pub phase: PlaybackHandoffPhase,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivePlaybackHandoff {
    pub connection_id: Uuid,
    #[serde(flatten)]
    pub receipt: PlaybackHandoffReceipt,
}

pub(crate) struct Handoff {
    pub(crate) phase: PlaybackHandoffPhase,
    deadline: Instant,
    confirmation_deadline: Option<Instant>,
}

impl Handoff {
    pub(crate) fn new(now: Instant) -> Self {
        Self { phase: PlaybackHandoffPhase::Resolving, deadline: now + Duration::from_secs(120), confirmation_deadline: None }
    }

    pub(crate) fn expire(&mut self, now: Instant) {
        if now >= self.deadline || self.confirmation_deadline.is_some_and(|deadline| now >= deadline) {
            self.update(PlaybackHandoffEvent::Cancel { reason: Cancellation::TimedOut }, now);
        }
    }

    pub(crate) fn update(&mut self, event: PlaybackHandoffEvent, now: Instant) -> bool {
        use PlaybackHandoffEvent as Event;
        use PlaybackHandoffPhase as Phase;
        if !self.phase.active() { return false; }
        self.phase = match (self.phase, event) {
            (Phase::Resolving, Event::Confirm) => {
                self.confirmation_deadline = Some(now + Duration::from_secs(30));
                Phase::Confirming
            }
            (Phase::Resolving | Phase::Confirming, Event::Start) => {
                self.confirmation_deadline = None;
                Phase::Starting
            },
            (Phase::Starting, Event::Playing) => Phase::Playing,
            (_, Event::Cancel { reason }) => Phase::Cancelled { reason },
            (_, Event::Fail { reason }) => Phase::Failed { reason },
            _ => return false,
        };
        true
    }
}
