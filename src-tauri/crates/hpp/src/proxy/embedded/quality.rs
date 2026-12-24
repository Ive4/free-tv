use concord_common::{
    stream_buffer::{BufferRequirements, ReadBufferOptions, StreamBuffer},
    BoxStream, Stream,
};
use std::{
    collections::HashMap,
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

const CIRCUIT_FAILURE_THRESHOLD: u32 = 3;
const CIRCUIT_WINDOW: Duration = Duration::from_secs(60);
const CIRCUIT_BASE_COOLDOWN: Duration = Duration::from_secs(15);
const CIRCUIT_MAX_COOLDOWN: Duration = Duration::from_secs(120);
const PENALTY_HALF_LIFE_SECS: f64 = 20.0;
const DEFAULT_HEDGE_DELAY: Duration = Duration::from_millis(350);
const MIN_HEDGE_DELAY_MS: u64 = 150;
const MAX_HEDGE_DELAY_MS: u64 = 1_200;
const UNTESTED_BASE_COST_MS: f64 = 10_000.0;

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub(super) enum FailureKind {
    TtfbStall,
    DialError,
    StreamError,
    SlowHedgeLoss,
}

#[derive(Default)]
struct MemberState {
    ewma_ms: Option<f64>,
    penalty_ms: f64,
    last_penalty_at: Option<Instant>,
    recent_failures: u32,
    window_started_at: Option<Instant>,
    open_until: Option<Instant>,
    cooldown_level: u32,
}

impl MemberState {
    fn decayed_penalty(&self, now: Instant) -> f64 {
        let Some(at) = self.last_penalty_at else {
            return 0.0;
        };
        let elapsed = now.saturating_duration_since(at).as_secs_f64();
        let factor = 0.5_f64.powf(elapsed / PENALTY_HALF_LIFE_SECS);
        let value = self.penalty_ms * factor;
        if value < 1.0 { 0.0 } else { value }
    }

    fn add_penalty(&mut self, now: Instant, delta_ms: f64) {
        let current = self.decayed_penalty(now);
        self.penalty_ms = (current + delta_ms).min(15_000.0);
        self.last_penalty_at = Some(now);
    }

    fn update_ewma(&mut self, sample_ms: f64) {
        let clamped = sample_ms.clamp(1.0, 30_000.0);
        self.ewma_ms = Some(match self.ewma_ms {
            Some(prev) => prev * 0.7 + clamped * 0.3,
            None => clamped,
        });
    }

    fn trip_circuit_now(&mut self, now: Instant) {
        let mult = 1u32 << self.cooldown_level.min(3);
        let cooldown = (CIRCUIT_BASE_COOLDOWN * mult).min(CIRCUIT_MAX_COOLDOWN);
        self.open_until = Some(now + cooldown);
        self.cooldown_level = self.cooldown_level.saturating_add(1);
        self.recent_failures = 0;
        self.window_started_at = None;
    }

    fn record_failure(&mut self, now: Instant, trip_circuit: bool, penalty_ms: f64) {
        self.add_penalty(now, penalty_ms);
        if !trip_circuit {
            return;
        }
        let reset = self
            .window_started_at
            .is_none_or(|start| now.saturating_duration_since(start) > CIRCUIT_WINDOW);
        if reset {
            self.window_started_at = Some(now);
            self.recent_failures = 1;
        } else {
            self.recent_failures = self.recent_failures.saturating_add(1);
        }
        if self.recent_failures >= CIRCUIT_FAILURE_THRESHOLD {
            self.trip_circuit_now(now);
        }
    }

    fn record_success(&mut self, now: Instant) {
        self.penalty_ms = self.decayed_penalty(now) * 0.5;
        self.last_penalty_at = (self.penalty_ms >= 1.0).then_some(now);
        self.recent_failures = 0;
        self.window_started_at = None;
        self.open_until = None;
        self.cooldown_level = 0;
    }
}

#[derive(Default)]
pub(super) struct MemberQualityStore {
    members: Mutex<HashMap<String, MemberState>>,
}

impl MemberQualityStore {
    pub(super) fn is_available_at(&self, member: &str, now: Instant) -> bool {
        let guard = self.members.lock().unwrap();
        let Some(state) = guard.get(member) else {
            return true;
        };
        state.open_until.is_none_or(|until| now >= until)
    }

    pub(super) fn effective_cost_ms_at(
        &self,
        member: &str,
        last_delay: u16,
        now: Instant,
    ) -> Option<f64> {
        let guard = self.members.lock().unwrap();
        let state = guard.get(member);
        let penalty = state.map_or(0.0, |s| s.decayed_penalty(now));
        let ewma = state.and_then(|s| s.ewma_ms);
        let probe = (last_delay > 0 && last_delay != u16::MAX).then_some(f64::from(last_delay));
        let base = ewma.or(probe).unwrap_or(UNTESTED_BASE_COST_MS);
        Some(base + penalty)
    }

    pub(super) fn hedge_delay(
        &self,
        member: &str,
        override_ms: Option<u64>,
        last_delay: u16,
    ) -> Duration {
        if let Some(ms) = override_ms {
            return Duration::from_millis(ms.clamp(50, 2_000));
        }
        let guard = self.members.lock().unwrap();
        let ewma = guard.get(member).and_then(|s| s.ewma_ms);
        let probe = (last_delay > 0 && last_delay != u16::MAX).then_some(f64::from(last_delay));
        let Some(rtt) = ewma.or(probe) else {
            return DEFAULT_HEDGE_DELAY;
        };
        let ms = (rtt * 1.5).round() as u64;
        Duration::from_millis(ms.clamp(MIN_HEDGE_DELAY_MS, MAX_HEDGE_DELAY_MS))
    }

    pub(super) fn record_dial_success(&self, member: &str) {
        let now = Instant::now();
        let mut guard = self.members.lock().unwrap();
        guard.entry(member.to_owned()).or_default().record_success(now);
    }

    pub(super) fn record_dial_failure(&self, member: &str, err: &io::Error) {
        let now = Instant::now();
        let hard_refusal = matches!(
            err.kind(),
            io::ErrorKind::ConnectionRefused
                | io::ErrorKind::AddrNotAvailable
                | io::ErrorKind::NetworkUnreachable
                | io::ErrorKind::HostUnreachable
        );
        let trip = !matches!(
            err.kind(),
            io::ErrorKind::InvalidInput | io::ErrorKind::PermissionDenied
        );
        let mut guard = self.members.lock().unwrap();
        let state = guard.entry(member.to_owned()).or_default();
        if hard_refusal {
            state.add_penalty(now, 600.0);
            state.trip_circuit_now(now);
        } else {
            state.record_failure(now, trip, 600.0);
        }
    }

    pub(super) fn record_soft_fault(&self, member: &str, kind: FailureKind) {
        let now = Instant::now();
        let (trip, penalty) = match kind {
            FailureKind::TtfbStall => (true, 800.0),
            FailureKind::SlowHedgeLoss => (false, 350.0),
            FailureKind::DialError => (true, 600.0),
            FailureKind::StreamError => (true, 500.0),
        };
        let mut guard = self.members.lock().unwrap();
        guard
            .entry(member.to_owned())
            .or_default()
            .record_failure(now, trip, penalty);
    }

    pub(super) fn record_slow_hedge_loss(&self, member: &str, elapsed: Duration) {
        let now = Instant::now();
        let mut guard = self.members.lock().unwrap();
        let state = guard.entry(member.to_owned()).or_default();
        state.update_ewma(elapsed.as_secs_f64() * 1_000.0);
        state.record_failure(now, false, 350.0);
    }

    fn record_conn_result(
        &self,
        member: &str,
        read_bytes: u64,
        elapsed: Duration,
        failed: bool,
    ) {
        let now = Instant::now();
        let mut guard = self.members.lock().unwrap();
        let state = guard.entry(member.to_owned()).or_default();
        if failed {
            state.record_failure(now, true, 500.0);
        } else if read_bytes > 0 {
            let ms = elapsed.as_secs_f64() * 1_000.0;
            if ms <= 5_000.0 {
                state.update_ewma(ms);
            }
            state.record_success(now);
        }
    }
}

pub(super) struct ObservedConn {
    inner: BoxStream,
    store: Arc<MemberQualityStore>,
    member: Arc<str>,
    started: Instant,
    read_bytes: u64,
    failed: bool,
    reported: bool,
}

impl ObservedConn {
    pub(super) fn wrap(
        inner: BoxStream,
        store: Arc<MemberQualityStore>,
        member: Arc<str>,
    ) -> BoxStream {
        Box::new(Self {
            inner,
            store,
            member,
            started: Instant::now(),
            read_bytes: 0,
            failed: false,
            reported: false,
        })
    }
}

impl Drop for ObservedConn {
    fn drop(&mut self) {
        if !self.reported {
            self.reported = true;
            self.store.record_conn_result(
                &self.member,
                self.read_bytes,
                self.started.elapsed(),
                self.failed,
            );
        }
    }
}

impl AsyncRead for ObservedConn {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let delta = buf.filled().len().saturating_sub(before) as u64;
                self.read_bytes = self.read_bytes.saturating_add(delta);
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(err)) => {
                self.failed = true;
                Poll::Ready(Err(err))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl AsyncWrite for ObservedConn {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match Pin::new(&mut self.inner).poll_write(cx, buf) {
            Poll::Ready(Err(err)) => {
                self.failed = true;
                Poll::Ready(Err(err))
            }
            other => other,
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_flush(cx) {
            Poll::Ready(Err(err)) => {
                self.failed = true;
                Poll::Ready(Err(err))
            }
            other => other,
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match Pin::new(&mut self.inner).poll_shutdown(cx) {
            Poll::Ready(Err(err)) => {
                self.failed = true;
                Poll::Ready(Err(err))
            }
            other => other,
        }
    }
}

impl Stream for ObservedConn {
    fn read_requirements(&self) -> BufferRequirements {
        (*self.inner).read_requirements()
    }

    fn write_requirements(&self) -> BufferRequirements {
        (*self.inner).write_requirements()
    }

    fn poll_read_buffer(
        &mut self,
        cx: &mut Context<'_>,
        options: ReadBufferOptions,
    ) -> Poll<io::Result<StreamBuffer>> {
        match concord_common::stream_buffer::poll_read_buffer(self, cx, options) {
            Poll::Ready(Err(err)) => {
                self.failed = true;
                Poll::Ready(Err(err))
            }
            other => other,
        }
    }

    fn poll_write_buffer(
        &mut self,
        cx: &mut Context<'_>,
        buffer: &mut StreamBuffer,
    ) -> Poll<io::Result<usize>> {
        match concord_common::stream_buffer::poll_write_buffer(self, cx, buffer) {
            Poll::Ready(Err(err)) => {
                self.failed = true;
                Poll::Ready(Err(err))
            }
            other => other,
        }
    }

    fn peer_addr(&self) -> Option<std::net::SocketAddr> {
        (*self.inner).peer_addr()
    }

    fn needs_handshake(&self) -> bool {
        (*self.inner).needs_handshake()
    }
}
