//! Ephemeral multi-connection play-while-downloading buffer for VOD progressive media.
use super::*;
use axum::body::Bytes;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Instant,
};
use tokio::sync::Notify;

pub(super) const MIN_ACCELERATE_TOTAL: u64 = 4 * 1024 * 1024;
const LOOKAHEAD_WINDOW: u64 = 32 * 1024 * 1024;
const MAX_BUFFER_BYTES: u64 = 256 * 1024 * 1024;
const MOOV_TAIL_SIZE: u64 = 512 * 1024;
const LARGE_FILE_THRESHOLD: u64 = 128 * 1024 * 1024;
const CHUNK_SMALL: u64 = 1024 * 1024;
const CHUNK_LARGE: u64 = 2 * 1024 * 1024;
const MAX_WORKERS: usize = 6;
const SEEK_BACK_TOLERANCE: u64 = 2 * 1024 * 1024;
const SEEK_FWD_TOLERANCE: u64 = 8 * 1024 * 1024;
const HEDGE_STALL_TIMEOUT: Duration = Duration::from_millis(3000);
const HEDGE_SLOW_ELAPSED: Duration = Duration::from_millis(2500);
const HEDGE_MIN_BASELINE_BPS: f64 = 400.0 * 1024.0;
const HEDGE_MAX_SLOW_BPS: f64 = 200.0 * 1024.0;
const HEDGE_CANCEL_RATIO: f64 = 0.70;
const SEED_EXPORT_LIMIT: usize = 16 * 1024 * 1024;
const READ_SLICE: usize = 64 * 1024;
const MAX_CHUNK_RETRIES: u32 = 3;
const SCHEDULER_TICK: Duration = Duration::from_millis(200);

#[derive(Default)]
struct ByteRanges {
    intervals: Vec<(u64, u64)>,
}

impl ByteRanges {
    fn add(&mut self, start: u64, end: u64) {
        if start > end {
            return;
        }
        let mut s = start;
        let mut e = end;
        let mut next = Vec::with_capacity(self.intervals.len() + 1);
        let mut inserted = false;
        for &(a, b) in &self.intervals {
            if b.saturating_add(1) < s {
                next.push((a, b));
            } else if e.saturating_add(1) < a {
                if !inserted {
                    next.push((s, e));
                    inserted = true;
                }
                next.push((a, b));
            } else {
                s = s.min(a);
                e = e.max(b);
            }
        }
        if !inserted {
            next.push((s, e));
        }
        self.intervals = next;
    }

    fn len(&self) -> u64 {
        self.intervals
            .iter()
            .map(|(a, b)| b - a + 1)
            .fold(0u64, u64::saturating_add)
    }

    fn contiguous_end(&self, offset: u64) -> Option<u64> {
        self.intervals
            .iter()
            .find(|&&(a, b)| a <= offset && offset <= b)
            .map(|&(_, b)| b)
    }

    fn prefix_len(&self) -> u64 {
        match self.intervals.first() {
            Some(&(0, end)) => end + 1,
            _ => 0,
        }
    }

    fn covers(&self, start: u64, end: u64) -> bool {
        self.contiguous_end(start).is_some_and(|b| b >= end)
    }

    fn next_gap(&self, start: u64, end: u64, exclude: &[(u64, u64)], max_len: u64) -> Option<(u64, u64)> {
        if start > end || max_len == 0 {
            return None;
        }
        let mut occupied: Vec<(u64, u64)> = self
            .intervals
            .iter()
            .copied()
            .chain(exclude.iter().copied())
            .filter(|&(a, b)| b >= start && a <= end)
            .collect();
        occupied.sort_unstable_by_key(|&(a, b)| (a, b));
        let mut cursor = start;
        for (a, b) in occupied {
            if a > cursor {
                let gap_end = (a - 1).min(end).min(cursor.saturating_add(max_len - 1));
                return Some((cursor, gap_end));
            }
            if b >= cursor {
                match b.checked_add(1) {
                    Some(next) => cursor = next,
                    None => return None,
                }
                if cursor > end {
                    return None;
                }
            }
        }
        if cursor <= end {
            let gap_end = end.min(cursor.saturating_add(max_len - 1));
            Some((cursor, gap_end))
        } else {
            None
        }
    }
}

struct InFlightChunk {
    id: u64,
    start: u64,
    end: u64,
    written_up_to: u64,
    started: Instant,
    last_byte_at: Instant,
    bytes_received: u64,
    active_attempts: usize,
    hedged: bool,
    is_worker0: bool,
    cancel: CancellationToken,
}

struct BufferState {
    ranges: ByteRanges,
    in_flight: Vec<InFlightChunk>,
    next_chunk_id: u64,
    read_cursor: u64,
    reader_gen: u64,
    ewma_bps: Option<f64>,
    paused: bool,
    closed: bool,
    scheduler_running: bool,
    pause_cancel: CancellationToken,
    chunk_retries: HashMap<u64, u32>,
    fatal_error: Option<PluginError>,
    active_readers: usize,
}

pub(super) struct ProgressiveBuffer {
    manager: Weak<PluginManager>,
    session: Weak<Session>,
    resource: Resource,
    path: PathBuf,
    file: Mutex<Option<File>>,
    total: u64,
    chunk_size: u64,
    final_url: String,
    etag: Option<String>,
    last_modified: Option<String>,
    content_type: String,
    policy: (String, bool),
    egress_path: Option<String>,
    via_proxy: bool,
    session_cancel: CancellationToken,
    state: Mutex<BufferState>,
    notify: Notify,
}

impl Drop for ProgressiveBuffer {
    fn drop(&mut self) {
        self.file.lock().unwrap().take();
        let _ = std::fs::remove_file(&self.path);
    }
}

fn chunk_size_for(total: u64) -> u64 {
    if total >= LARGE_FILE_THRESHOLD {
        CHUNK_LARGE
    } else {
        CHUNK_SMALL
    }
}

fn parse_request_range(headers: &HeaderMap, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let raw = headers.get("range")?.to_str().ok()?;
    let (start, end) = raw.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let count: u64 = end.parse().ok()?;
        return (count > 0).then_some((total.saturating_sub(count), total - 1));
    }
    let start: u64 = start.parse().ok()?;
    let end = if end.is_empty() {
        total - 1
    } else {
        end.parse::<u64>().ok()?.min(total - 1)
    };
    (start <= end && start < total).then_some((start, end))
}

fn header_string(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

fn strong_etag(tag: &str) -> bool {
    tag.len() >= 2 && tag.starts_with('"') && tag.ends_with('"')
}

fn build_partial_headers(
    content_type: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
    start: u64,
    end: u64,
    total: u64,
    partial: bool,
    egress_path: Option<&str>,
    via_proxy: bool,
) -> axum::http::response::Builder {
    let mut out = Response::builder()
        .status(if partial {
            StatusCode::PARTIAL_CONTENT
        } else {
            StatusCode::OK
        })
        .header("content-length", end - start + 1)
        .header("accept-ranges", "bytes");
    if !content_type.is_empty() {
        out = out.header("content-type", content_type);
    }
    if let Some(etag) = etag {
        out = out.header("etag", etag);
    }
    if let Some(lm) = last_modified {
        out = out.header("last-modified", lm);
    }
    if partial {
        out = out.header("content-range", format!("bytes {start}-{end}/{total}"));
    }
    if let Some(path) = egress_path {
        out = out.extension(network::Egress {
            path: Some(path.to_owned()),
            via_proxy,
        });
    }
    out
}

pub(crate) fn cleanup_orphan_files(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("bin") {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

pub(super) fn can_accelerate(
    manager: &PluginManager,
    session: &Session,
    resource: &Resource,
    method: &Method,
    incoming: &HeaderMap,
) -> bool {
    manager.stream_acceleration_enabled()
        && session.is_vod()
        && resource.kind == "media"
        && *method == Method::GET
        && resource
            .transforms
            .get(&resource.kind)
            .is_none_or(Value::is_null)
        && session.attached_download.lock().unwrap().is_none()
        && incoming
            .get("cache-control")
            .is_none_or(|v| v != "no-cache")
        && !incoming.contains_key("if-range")
        && incoming.contains_key("range")
}

struct ActiveReaderGuard {
    buf: Arc<ProgressiveBuffer>,
}

impl Drop for ActiveReaderGuard {
    fn drop(&mut self) {
        let mut state = self.buf.state.lock().unwrap();
        state.active_readers = state.active_readers.saturating_sub(1);
    }
}

impl ProgressiveBuffer {
    fn create(
        manager: &Arc<PluginManager>,
        session: &Arc<Session>,
        session_id: &str,
        resource_index: usize,
        resource: Resource,
        total: u64,
        final_url: String,
        headers: &HeaderMap,
        policy: (String, bool),
        egress_path: Option<String>,
        via_proxy: bool,
        read_cursor: u64,
    ) -> Result<Arc<Self>> {
        let dir = &manager.stream_buffer_dir;
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{session_id}-{resource_index}.bin"));
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .read(true)
            .truncate(true)
            .open(&path)?;
        let pause_cancel = session.cancel.child_token();
        Ok(Arc::new(Self {
            manager: Arc::downgrade(manager),
            session: Arc::downgrade(session),
            resource,
            path,
            file: Mutex::new(Some(file)),
            total,
            chunk_size: chunk_size_for(total),
            final_url,
            etag: header_string(headers, "etag"),
            last_modified: header_string(headers, "last-modified"),
            content_type: header_string(headers, "content-type").unwrap_or_default(),
            policy,
            egress_path,
            via_proxy,
            session_cancel: session.cancel.clone(),
            state: Mutex::new(BufferState {
                ranges: ByteRanges::default(),
                in_flight: Vec::new(),
                next_chunk_id: 1,
                read_cursor,
                reader_gen: 1,
                ewma_bps: None,
                paused: false,
                closed: false,
                scheduler_running: false,
                pause_cancel,
                chunk_retries: HashMap::new(),
                fatal_error: None,
                active_readers: 0,
            }),
            notify: Notify::new(),
        }))
    }

    pub(super) fn pause(&self) {
        let mut state = self.state.lock().unwrap();
        if state.closed || state.paused {
            return;
        }
        state.paused = true;
        state.pause_cancel.cancel();
        for chunk in &state.in_flight {
            if !chunk.is_worker0 {
                chunk.cancel.cancel();
            }
        }
        self.notify.notify_waiters();
    }

    pub(super) fn resume(self: &Arc<Self>) {
        let start_sched = {
            let mut state = self.state.lock().unwrap();
            if state.closed || !state.paused {
                return;
            }
            state.paused = false;
            state.pause_cancel = self.session_cancel.child_token();
            if !state.scheduler_running {
                state.scheduler_running = true;
                true
            } else {
                false
            }
        };
        if start_sched {
            Self::spawn_scheduler(self.clone());
        } else {
            self.notify.notify_waiters();
        }
    }

    pub(super) fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        state.pause_cancel.cancel();
        for chunk in &state.in_flight {
            chunk.cancel.cancel();
        }
        state.in_flight.clear();
        drop(state);
        self.file.lock().unwrap().take();
        let _ = std::fs::remove_file(&self.path);
        self.notify.notify_waiters();
    }

    pub(super) fn matches_policy(&self, route_key: &str, strict: bool) -> bool {
        self.policy.0 == route_key && self.policy.1 == strict
    }

    pub(super) fn active_workers(&self) -> usize {
        self.state.lock().unwrap().in_flight.len()
    }

    pub(super) fn has_active_readers(&self) -> bool {
        self.state.lock().unwrap().active_readers > 0
    }

    pub(super) fn is_closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    pub(super) fn export_seeds(&self) -> Vec<preload::ProgressiveSeed> {
        let Some(etag) = self.etag.as_deref().filter(|t| strong_etag(t)) else {
            return Vec::new();
        };
        let prefix = {
            let state = self.state.lock().unwrap();
            if state.closed {
                return Vec::new();
            }
            state.ranges.prefix_len().min(SEED_EXPORT_LIMIT as u64) as usize
        };
        if prefix == 0 {
            return Vec::new();
        }
        let Some(data) = self.read_exact(0, prefix) else {
            return Vec::new();
        };
        vec![preload::ProgressiveSeed {
            start: 0,
            total: self.total,
            data: Bytes::from(data),
            etag: etag.to_owned(),
            final_url: self.final_url.clone(),
            content_type: (!self.content_type.is_empty()).then(|| self.content_type.clone()),
        }]
    }

    fn write_at(&self, offset: u64, data: &[u8]) -> bool {
        let mut guard = self.file.lock().unwrap();
        let Some(file) = guard.as_mut() else {
            return false;
        };
        file.seek(SeekFrom::Start(offset)).is_ok() && file.write_all(data).is_ok()
    }

    fn read_exact(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let mut guard = self.file.lock().unwrap();
        let file = guard.as_mut()?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        let mut buf = vec![0u8; len];
        file.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    fn record_bytes(&self, chunk_id: u64, offset: u64, data: &[u8], elapsed_secs: f64) -> bool {
        if data.is_empty() || !self.write_at(offset, data) {
            return false;
        }
        let now = Instant::now();
        let end = offset + data.len() as u64 - 1;
        let sample_bps = data.len() as f64 / elapsed_secs.max(0.001);
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return false;
        }
        state.ranges.add(offset, end);
        state.ewma_bps = Some(match state.ewma_bps {
            Some(prev) => prev * 0.7 + sample_bps * 0.3,
            None => sample_bps,
        });
        if let Some(pos) = state.in_flight.iter().position(|c| c.id == chunk_id) {
            let (start, end) = {
                let chunk = &mut state.in_flight[pos];
                chunk.last_byte_at = now;
                chunk.bytes_received = chunk.bytes_received.saturating_add(data.len() as u64);
                (chunk.start, chunk.end)
            };
            if let Some(contig) = state.ranges.contiguous_end(start) {
                state.in_flight[pos].written_up_to =
                    state.in_flight[pos].written_up_to.max(contig.saturating_add(1));
                if contig >= end {
                    let done = state.in_flight.remove(pos);
                    done.cancel.cancel();
                }
            }
        }
        self.notify.notify_waiters();
        true
    }

    fn ensure_scheduler(self: &Arc<Self>) {
        let start = {
            let mut state = self.state.lock().unwrap();
            if state.closed || state.scheduler_running {
                false
            } else {
                state.scheduler_running = true;
                true
            }
        };
        if start {
            Self::spawn_scheduler(self.clone());
        } else {
            self.notify.notify_waiters();
        }
    }

    fn spawn_moov_if_needed(self: &Arc<Self>) {
        if self.session.upgrade().is_none_or(|s| s.is_dash()) {
            return;
        }
        let job = {
            let mut state = self.state.lock().unwrap();
            if state.closed || state.paused || self.total <= MOOV_TAIL_SIZE {
                return;
            }
            let moov_start = self.total - MOOV_TAIL_SIZE;
            let moov_end = self.total - 1;
            if state.ranges.covers(moov_start, moov_end) {
                return;
            }
            let overlaps = state
                .in_flight
                .iter()
                .any(|c| c.start <= moov_end && c.end >= moov_start);
            if overlaps {
                return;
            }
            let id = state.next_chunk_id;
            state.next_chunk_id += 1;
            let cancel = state.pause_cancel.child_token();
            state.in_flight.push(InFlightChunk {
                id,
                start: moov_start,
                end: moov_end,
                written_up_to: moov_start,
                started: Instant::now(),
                last_byte_at: Instant::now(),
                bytes_received: 0,
                active_attempts: 1,
                hedged: false,
                is_worker0: false,
                cancel: cancel.clone(),
            });
            (id, moov_start, moov_end, cancel)
        };
        Self::spawn_worker(self.clone(), job.0, job.1, job.2, job.3, false);
    }

    fn spawn_scheduler(buf: Arc<Self>) {
        tokio::spawn(async move {
            loop {
                let mut to_spawn: Vec<(u64, u64, u64, CancellationToken, bool)> = Vec::new();
                let has_in_flight;
                let mut stop = false;
                {
                    let mut state = buf.state.lock().unwrap();
                    if state.closed || buf.session_cancel.is_cancelled() {
                        state.scheduler_running = false;
                        return;
                    }
                    let now = Instant::now();
                    let read_cursor = state.read_cursor;
                    let baseline = state.ewma_bps;
                    let accel_on = buf
                        .manager
                        .upgrade()
                        .is_some_and(|m| m.stream_acceleration_enabled());

                    // Check slow/stalled chunk covering or nearest read_cursor for hedged rescue.
                    let hedge_idx = if accel_on {
                        state
                            .in_flight
                            .iter()
                            .position(|c| c.start <= read_cursor && read_cursor <= c.end && !c.hedged)
                            .or_else(|| {
                                state
                                    .in_flight
                                    .iter()
                                    .enumerate()
                                    .filter(|(_, c)| c.end >= read_cursor && !c.hedged)
                                    .min_by_key(|(_, c)| c.start)
                                    .map(|(i, _)| i)
                            })
                    } else {
                        None
                    };
                    if let Some(idx) = hedge_idx {
                        let c = &state.in_flight[idx];
                        let stalled = now.duration_since(c.last_byte_at) >= HEDGE_STALL_TIMEOUT;
                        let elapsed = now.duration_since(c.started);
                        let slow = elapsed >= HEDGE_SLOW_ELAPSED
                            && baseline.is_some_and(|b| b >= HEDGE_MIN_BASELINE_BPS)
                            && {
                                let bps = c.bytes_received as f64 / elapsed.as_secs_f64().max(0.001);
                                bps < HEDGE_MAX_SLOW_BPS
                                    && baseline.is_some_and(|b| bps < 0.25 * b)
                            };
                        if (stalled || slow) && c.written_up_to <= c.end {
                            let hedge_start = c.written_up_to;
                            let hedge_end = c.end;
                            let id = c.id;
                            let cancel = c.cancel.clone();
                            let chunk = &mut state.in_flight[idx];
                            chunk.hedged = true;
                            chunk.active_attempts += 1;
                            to_spawn.push((id, hedge_start, hedge_end, cancel, true));
                        }
                    }

                    if state.fatal_error.is_none() {
                        let buffered = state.ranges.len();
                        let cursor_missing = read_cursor < buf.total
                            && state.ranges.contiguous_end(read_cursor).is_none();
                        let allow_lookahead =
                            accel_on && !state.paused && buffered < MAX_BUFFER_BYTES;
                        let allow_urgent = cursor_missing && state.active_readers > 0;
                        let max_workers = if allow_lookahead { MAX_WORKERS } else { 1 };
                        if allow_lookahead || allow_urgent {
                            let win_end = if allow_lookahead {
                                (read_cursor.saturating_add(LOOKAHEAD_WINDOW - 1))
                                    .min(buf.total - 1)
                            } else {
                                (read_cursor.saturating_add(buf.chunk_size - 1)).min(buf.total - 1)
                            };
                            while state.in_flight.len() < max_workers {
                                let occupied: Vec<(u64, u64)> =
                                    state.in_flight.iter().map(|c| (c.start, c.end)).collect();
                                let Some((gap_start, gap_end)) = state.ranges.next_gap(
                                    read_cursor,
                                    win_end,
                                    &occupied,
                                    buf.chunk_size,
                                ) else {
                                    break;
                                };
                                if state.chunk_retries.get(&gap_start).copied().unwrap_or(0)
                                    >= MAX_CHUNK_RETRIES
                                {
                                    state.fatal_error =
                                        Some(PluginError::new("NETWORK", "媒体分片多次重试失败"));
                                    buf.notify.notify_waiters();
                                    break;
                                }
                                let id = state.next_chunk_id;
                                state.next_chunk_id += 1;
                                let cancel = if allow_lookahead {
                                    state.pause_cancel.child_token()
                                } else {
                                    buf.session_cancel.child_token()
                                };
                                state.in_flight.push(InFlightChunk {
                                    id,
                                    start: gap_start,
                                    end: gap_end,
                                    written_up_to: gap_start,
                                    started: now,
                                    last_byte_at: now,
                                    bytes_received: 0,
                                    active_attempts: 1,
                                    hedged: false,
                                    is_worker0: false,
                                    cancel: cancel.clone(),
                                });
                                to_spawn.push((id, gap_start, gap_end, cancel, false));
                                if !allow_lookahead {
                                    break;
                                }
                            }
                        }
                    }

                    has_in_flight = !state.in_flight.is_empty();
                    if to_spawn.is_empty()
                        && !has_in_flight
                        && (!accel_on || state.paused || state.active_readers == 0)
                    {
                        state.scheduler_running = false;
                        stop = true;
                    }
                }
                for (id, start, end, cancel, is_hedge) in to_spawn {
                    Self::spawn_worker(buf.clone(), id, start, end, cancel, is_hedge);
                }
                if stop {
                    return;
                }
                if has_in_flight {
                    tokio::select! {
                        _ = buf.session_cancel.cancelled() => {
                            buf.state.lock().unwrap().scheduler_running = false;
                            return;
                        }
                        _ = buf.notify.notified() => {}
                        _ = tokio::time::sleep(SCHEDULER_TICK) => {}
                    }
                } else {
                    tokio::select! {
                        _ = buf.session_cancel.cancelled() => {
                            buf.state.lock().unwrap().scheduler_running = false;
                            return;
                        }
                        _ = buf.notify.notified() => {}
                    }
                }
            }
        });
    }

    fn spawn_worker(
        buf: Arc<Self>,
        chunk_id: u64,
        req_start: u64,
        req_end: u64,
        cancel: CancellationToken,
        is_hedge: bool,
    ) {
        tokio::spawn(async move {
            let result = buf
                .run_worker(chunk_id, req_start, req_end, &cancel, is_hedge)
                .await;
            let mut wake = false;
            {
                let mut state = buf.state.lock().unwrap();
                if let Err(err) = result {
                    if !cancel.is_cancelled() && !buf.session_cancel.is_cancelled() {
                        if matches!(err.code.as_str(), "UPSTREAM_CHANGED" | "AUTH_EXPIRED")
                            || err.message.contains("代理出口已切换")
                        {
                            state.fatal_error = Some(err);
                            state.pause_cancel.cancel();
                            for c in &state.in_flight {
                                c.cancel.cancel();
                            }
                            state.in_flight.clear();
                            buf.notify.notify_waiters();
                            return;
                        }
                    }
                }
                if let Some(pos) = state.in_flight.iter().position(|c| c.id == chunk_id) {
                    let (finished, start, end, cancelled) = {
                        let chunk = &mut state.in_flight[pos];
                        chunk.active_attempts = chunk.active_attempts.saturating_sub(1);
                        (
                            chunk.active_attempts == 0,
                            chunk.start,
                            chunk.end,
                            chunk.cancel.is_cancelled(),
                        )
                    };
                    if finished {
                        let complete = state.ranges.covers(start, end);
                        state.in_flight.remove(pos);
                        if !complete && !cancelled && !state.paused && !state.closed {
                            let retries = state.chunk_retries.entry(start).or_insert(0);
                            *retries += 1;
                            if *retries >= MAX_CHUNK_RETRIES {
                                state.fatal_error =
                                    Some(PluginError::new("NETWORK", "媒体分片读取失败"));
                            }
                        }
                        wake = true;
                    }
                } else {
                    wake = true;
                }
            }
            if wake {
                buf.notify.notify_waiters();
            }
        });
    }

    async fn run_worker(
        &self,
        chunk_id: u64,
        req_start: u64,
        req_end: u64,
        cancel: &CancellationToken,
        is_hedge: bool,
    ) -> Result<()> {
        if cancel.is_cancelled() || self.session_cancel.is_cancelled() {
            return Ok(());
        }
        let permit = tokio::select! {
            _ = cancel.cancelled() => return Ok(()),
            _ = self.session_cancel.cancelled() => return Ok(()),
            p = STREAM_PREFETCH_TRANSFERS.clone().acquire_owned() => p.map_err(|_| PluginError::cancelled())?,
        };
        let _permit = permit;
        let (network, route) = {
            let Some(session) = self.session.upgrade() else {
                return Ok(());
            };
            let Some((network, _)) = session.providers.get(&self.resource.provider) else {
                return Ok(());
            };
            let network = network.clone();
            let route = network.proxy_route();
            route.prefer_proxy(self.resource.proxy_hint);
            (network, route)
        };
        let mut headers = network::headers(&self.resource.headers)?;
        if origin(&self.resource.url)? != self.resource.credential_origin {
            headers.remove("authorization");
            headers.remove("cookie");
        }
        headers.insert(
            "range",
            format!("bytes={req_start}-{req_end}").parse().unwrap(),
        );
        // On a hedge retry we skip the manager lock and only upgrade Weak briefly.
        let started = Instant::now();
        let mut retried_single = false;
        let mut next_stripe = self
            .session
            .upgrade()
            .and_then(|s| s.multi_node_allowed().then(|| s.next_stripe_slot()));
        let (mut upstream, resp_start, resp_end) = loop {
            let upstream = tokio::time::timeout(
                Duration::from_secs(20),
                network.request_with_validator_and_stripe(
                    &route,
                    &self.resource.url,
                    Method::GET,
                    headers.clone(),
                    None,
                    true,
                    true,
                    network::Queue::Media,
                    cancel,
                    None,
                    next_stripe,
                ),
            )
            .await
            .map_err(|_| PluginError::timeout())??;

            let status = upstream.status();
            let egress = upstream.extensions().get::<network::Egress>().cloned();
            let is_striped = upstream.extensions().get::<network::StripedEgress>().is_some();
            let parsed_cr = upstream
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(preload::content_range);
            {
                let Some(session) = self.session.upgrade() else {
                    return Ok(());
                };
                if !(is_striped && session.multi_node_allowed()) {
                    check_session_egress(
                        &session,
                        &self.resource,
                        &route,
                        upstream.url(),
                        status,
                        egress.as_ref(),
                    )?;
                }
                if is_striped && !retried_single {
                    let bad_status = matches!(status.as_u16(), 401 | 403 | 410 | 412 | 416);
                    let bad_total = status == StatusCode::PARTIAL_CONTENT
                        && parsed_cr.is_some_and(|(_, _, resp_total)| resp_total != self.total);
                    let bad_strong_etag = self
                        .etag
                        .as_deref()
                        .filter(|t| strong_etag(t))
                        .is_some_and(|expected| {
                            upstream.headers().get("etag").and_then(|v| v.to_str().ok())
                                != Some(expected)
                        });
                    if bad_status || bad_total || bad_strong_etag {
                        session.disable_multi_node();
                        retried_single = true;
                        next_stripe = None;
                        continue;
                    }
                }
            }
            if status != StatusCode::PARTIAL_CONTENT {
                return Err(PluginError::new(
                    "UPSTREAM_CHANGED",
                    "媒体来源未返回预期分段",
                ));
            }
            let Some((resp_start, resp_end, resp_total)) = parsed_cr else {
                return Err(PluginError::new("UPSTREAM_CHANGED", "媒体分段范围无效"));
            };
            if resp_total != self.total || resp_start != req_start || resp_end > req_end {
                return Err(PluginError::new("UPSTREAM_CHANGED", "媒体文件大小已变化"));
            }
            if let Some(expected) = self.etag.as_deref() {
                let actual = upstream
                    .headers()
                    .get("etag")
                    .and_then(|v| v.to_str().ok());
                if actual != Some(expected) {
                    return Err(PluginError::new("UPSTREAM_CHANGED", "媒体内容版本已变化"));
                }
            } else if let Some(expected) = self.last_modified.as_deref() {
                let actual = upstream
                    .headers()
                    .get("last-modified")
                    .and_then(|v| v.to_str().ok());
                if actual != Some(expected) {
                    return Err(PluginError::new("UPSTREAM_CHANGED", "媒体内容时间已变化"));
                }
            }
            if is_striped {
                if let Some(session) = self.session.upgrade() {
                    session.record_striped_egress(egress.as_ref());
                }
            }
            break (upstream, resp_start, resp_end);
        };
        let _ = (is_hedge, resp_start);
        let _ = self.manager.upgrade();
        let mut cursor = req_start;
        let mut last_tick = started;
        while cursor <= resp_end {
            let Some(chunk) = next_upstream_chunk(&mut upstream, cancel, STREAM_CHUNK_TIMEOUT).await? else {
                break;
            };
            if chunk.is_empty() {
                continue;
            }
            let remaining = (resp_end - cursor + 1) as usize;
            let take = chunk.len().min(remaining);
            let now = Instant::now();
            let elapsed = now.duration_since(last_tick).as_secs_f64();
            last_tick = now;
            if !self.record_bytes(chunk_id, cursor, &chunk[..take], elapsed) {
                return Ok(());
            }
            cursor += take as u64;
        }
        Ok(())
    }

    fn apply_seek(self: &Arc<Self>, target: u64) -> u64 {
        let mut state = self.state.lock().unwrap();
        let low = state.read_cursor.saturating_sub(SEEK_BACK_TOLERANCE);
        let high = state.read_cursor.saturating_add(SEEK_FWD_TOLERANCE);
        let outside = target < low || target > high;
        state.reader_gen = state.reader_gen.wrapping_add(1);
        let my_gen = state.reader_gen;
        if outside {
            state.read_cursor = target;
            let win_end = (target.saturating_add(LOOKAHEAD_WINDOW - 1)).min(self.total - 1);
            for chunk in &state.in_flight {
                let overlaps = chunk.end >= target && chunk.start <= win_end;
                let total_len = (chunk.end - chunk.start + 1) as f64;
                let done = chunk.written_up_to.saturating_sub(chunk.start) as f64;
                if !overlaps && done / total_len < HEDGE_CANCEL_RATIO {
                    chunk.cancel.cancel();
                }
            }
        }
        state.active_readers += 1;
        my_gen
    }

    fn stream_from_buffer(
        self: &Arc<Self>,
        start: u64,
        end: u64,
        my_gen: u64,
        worker0: Option<(u64, u64, axum::body::BodyDataStream, CancellationToken)>,
    ) -> Body {
        struct StreamState {
            buf: Arc<ProgressiveBuffer>,
            _guard: ActiveReaderGuard,
            cursor: u64,
            end: u64,
            my_gen: u64,
            worker0: Option<(u64, u64, axum::body::BodyDataStream, CancellationToken)>,
            last_tick: Instant,
            wait_started: Option<Instant>,
        }
        let st = StreamState {
            buf: self.clone(),
            _guard: ActiveReaderGuard { buf: self.clone() },
            cursor: start,
            end,
            my_gen,
            worker0,
            last_tick: Instant::now(),
            wait_started: None,
        };
        Body::from_stream(futures_util::stream::try_unfold(st, |mut st| async move {
            if st.cursor > st.end || st.buf.session_cancel.is_cancelled() {
                if let Some((w0_id, _, _, _)) = st.worker0.take() {
                    let mut state = st.buf.state.lock().unwrap();
                    if let Some(pos) = state.in_flight.iter().position(|c| c.id == w0_id) {
                        let done = state.in_flight.remove(pos);
                        done.cancel.cancel();
                    }
                }
                return Ok::<_, PluginError>(None);
            }

            // Phase 1: stream Worker 0 straight to caller AND into the temp file.
            if let Some((w0_id, w0_end, mut stream, w0_cancel)) = st.worker0.take() {
                if st.cursor <= w0_end {
                    let next = tokio::select! {
                        _ = st.buf.session_cancel.cancelled() => return Ok(None),
                        _ = w0_cancel.cancelled() => None,
                        item = tokio::time::timeout(HEDGE_STALL_TIMEOUT, stream.next()) => {
                            match item {
                                Ok(Some(Ok(bytes))) => Some(bytes),
                                _ => None,
                            }
                        }
                    };
                    if let Some(bytes) = next {
                        if !bytes.is_empty() {
                            let cap = (w0_end - st.cursor + 1).min(st.end - st.cursor + 1) as usize;
                            let take = bytes.len().min(cap);
                            let now = Instant::now();
                            let elapsed = now.duration_since(st.last_tick).as_secs_f64();
                            st.last_tick = now;
                            if !st.buf.record_bytes(w0_id, st.cursor, &bytes[..take], elapsed) {
                                return Ok(None);
                            }
                            st.cursor += take as u64;
                            {
                                let mut state = st.buf.state.lock().unwrap();
                                if state.reader_gen == st.my_gen && st.cursor > state.read_cursor {
                                    state.read_cursor = st.cursor;
                                }
                            }
                            let out = if take == bytes.len() {
                                bytes
                            } else {
                                bytes.slice(..take)
                            };
                            if st.cursor <= w0_end {
                                st.worker0 = Some((w0_id, w0_end, stream, w0_cancel));
                            } else {
                                let mut state = st.buf.state.lock().unwrap();
                                if let Some(pos) = state.in_flight.iter().position(|c| c.id == w0_id) {
                                    let done = state.in_flight.remove(pos);
                                    done.cancel.cancel();
                                }
                                st.buf.notify.notify_waiters();
                            }
                            return Ok(Some((out, st)));
                        }
                        st.worker0 = Some((w0_id, w0_end, stream, w0_cancel));
                        return Ok(Some((Bytes::new(), st)));
                    }
                    // Worker 0 finished/stalled/errored/cancelled; drop it and seamlessly continue from buffer.
                    {
                        let mut state = st.buf.state.lock().unwrap();
                        if let Some(pos) = state.in_flight.iter().position(|c| c.id == w0_id) {
                            let chunk = &mut state.in_flight[pos];
                            chunk.active_attempts = chunk.active_attempts.saturating_sub(1);
                            if chunk.active_attempts == 0 {
                                state.in_flight.remove(pos);
                            }
                        }
                    }
                    st.buf.ensure_scheduler();
                } else {
                    let mut state = st.buf.state.lock().unwrap();
                    if let Some(pos) = state.in_flight.iter().position(|c| c.id == w0_id) {
                        let done = state.in_flight.remove(pos);
                        done.cancel.cancel();
                    }
                    st.buf.notify.notify_waiters();
                }
            }

            // Phase 2: read from ProgressiveBuffer backed by parallel workers.
            loop {
                let (avail_end, fatal, closed) = {
                    let state = st.buf.state.lock().unwrap();
                    (
                        state.ranges.contiguous_end(st.cursor),
                        state.fatal_error.clone(),
                        state.closed,
                    )
                };
                if let Some(contig_end) = avail_end {
                    st.wait_started = None;
                    let slice_end = contig_end.min(st.end);
                    let len = ((slice_end - st.cursor + 1) as usize).min(READ_SLICE);
                    let Some(data) = st.buf.read_exact(st.cursor, len) else {
                        return Err(PluginError::new("NETWORK", "媒体缓冲读取失败"));
                    };
                    st.cursor += len as u64;
                    {
                        let mut state = st.buf.state.lock().unwrap();
                        if state.reader_gen == st.my_gen && st.cursor > state.read_cursor {
                            state.read_cursor = st.cursor;
                        }
                    }
                    st.buf.notify.notify_waiters();
                    return Ok(Some((Bytes::from(data), st)));
                }
                if closed || st.buf.session_cancel.is_cancelled() {
                    return Ok(None);
                }
                if let Some(err) = fatal {
                    return Err(err);
                }
                let wait_started = *st.wait_started.get_or_insert_with(Instant::now);
                let elapsed = wait_started.elapsed();
                if elapsed >= STREAM_CHUNK_TIMEOUT {
                    return Err(PluginError::timeout());
                }
                let remain = STREAM_CHUNK_TIMEOUT - elapsed;
                st.buf.ensure_scheduler();
                tokio::select! {
                    _ = st.buf.session_cancel.cancelled() => return Ok(None),
                    _ = st.buf.notify.notified() => {}
                    _ = tokio::time::sleep(remain.min(Duration::from_millis(250))) => {}
                }
            }
        }))
    }

    pub(super) async fn serve_active(
        self: &Arc<Self>,
        method: &Method,
        incoming: &HeaderMap,
        route_key: &str,
        strict: bool,
    ) -> Option<Response<Body>> {
        if incoming
            .get("cache-control")
            .is_some_and(|v| v == "no-cache")
            || incoming.contains_key("if-range")
            || !self.matches_policy(route_key, strict)
        {
            return None;
        }
        let partial = incoming.contains_key("range");
        let (start, end) = if partial {
            match parse_request_range(incoming, self.total) {
                Some(range) => range,
                None => {
                    return Some(
                        Response::builder()
                            .status(StatusCode::RANGE_NOT_SATISFIABLE)
                            .header("content-range", format!("bytes */{}", self.total))
                            .body(Body::empty())
                            .unwrap(),
                    );
                }
            }
        } else {
            (0, self.total - 1)
        };
        let out = build_partial_headers(
            &self.content_type,
            self.etag.as_deref(),
            self.last_modified.as_deref(),
            start,
            end,
            self.total,
            partial,
            self.egress_path.as_deref(),
            self.via_proxy,
        );
        if *method == Method::HEAD {
            return Some(out.body(Body::empty()).unwrap());
        }
        let my_gen = self.apply_seek(start);
        self.ensure_scheduler();
        Some(out.body(self.stream_from_buffer(start, end, my_gen, None)).unwrap())
    }
}

fn insert_progressive_buffer(
    session: &Session,
    resource_index: usize,
    buf: Arc<ProgressiveBuffer>,
) -> bool {
    let mut buffers = session.progressive_buffers.lock().unwrap();
    if let Some(old) = buffers.insert(resource_index, buf) {
        old.close();
        return true;
    }
    buffers.retain(|_, existing| !existing.is_closed());
    if buffers.len() <= 4 {
        return true;
    }
    let evict_key = buffers
        .iter()
        .find(|(&k, existing)| k != resource_index && !existing.has_active_readers())
        .map(|(&k, _)| k);
    if let Some(k) = evict_key {
        if let Some(old) = buffers.remove(&k) {
            old.close();
        }
        true
    } else {
        if let Some(new_buf) = buffers.remove(&resource_index) {
            new_buf.close();
        }
        false
    }
}

pub(super) fn try_seed_from_cache(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    session_id: &str,
    resource_index: usize,
    resource: &Resource,
    route_key: &str,
    strict: bool,
    incoming: &HeaderMap,
) -> Option<Response<Body>> {
    let entries = preload::matching_media_entries(session, resource_index, route_key, strict);
    let primary = entries
        .iter()
        .find(|e| e.total >= MIN_ACCELERATE_TOTAL && e.start == 0)?;
    let primary_total = primary.total;
    let (req_start, req_end) = parse_request_range(incoming, primary_total)?;
    let final_url = primary
        .final_url
        .clone()
        .unwrap_or_else(|| resource.url.clone());
    let via_proxy = route_key != "direct";
    let buf = ProgressiveBuffer::create(
        manager,
        session,
        session_id,
        resource_index,
        resource.clone(),
        primary_total,
        final_url,
        &primary.headers,
        (route_key.to_owned(), strict),
        Some(route_key.to_owned()),
        via_proxy,
        req_start,
    )
    .ok()?;
    for entry in entries {
        if entry.total == primary_total && !entry.data.is_empty() {
            if buf.write_at(entry.start, &entry.data) {
                buf.state
                    .lock()
                    .unwrap()
                    .ranges
                    .add(entry.start, entry.start + entry.data.len() as u64 - 1);
            }
        }
    }
    if !insert_progressive_buffer(session, resource_index, buf.clone()) {
        return None;
    }
    if req_start == 0 {
        buf.spawn_moov_if_needed();
    }
    let my_gen = buf.apply_seek(req_start);
    buf.ensure_scheduler();
    let out = build_partial_headers(
        &buf.content_type,
        buf.etag.as_deref(),
        buf.last_modified.as_deref(),
        req_start,
        req_end,
        buf.total,
        true,
        buf.egress_path.as_deref(),
        buf.via_proxy,
    );
    Some(out.body(buf.stream_from_buffer(req_start, req_end, my_gen, None)).unwrap())
}

pub(super) fn maybe_start_from_response(
    manager: &Arc<PluginManager>,
    session: &Arc<Session>,
    session_id: &str,
    resource_index: usize,
    resource: &Resource,
    route_key: Option<String>,
    strict: bool,
    response: Response<Body>,
) -> Response<Body> {
    if response.status() != StatusCode::PARTIAL_CONTENT {
        return response;
    }
    let Some(final_url) = response
        .extensions()
        .get::<url::Url>()
        .map(|u| u.as_str().to_owned())
    else {
        return response;
    };
    let Some((req_start, req_end, total)) = response
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .and_then(preload::content_range)
    else {
        return response;
    };
    if total < MIN_ACCELERATE_TOTAL {
        return response;
    }
    let egress = response.extensions().get::<network::Egress>().cloned();
    let effective_route_key = egress
        .as_ref()
        .and_then(|e| e.path.clone())
        .or(route_key);
    let Some(policy_route) = effective_route_key.clone() else {
        return response;
    };
    let via_proxy = egress.as_ref().is_some_and(|e| e.via_proxy);
    let Ok(buf) = ProgressiveBuffer::create(
        manager,
        session,
        session_id,
        resource_index,
        resource.clone(),
        total,
        final_url,
        response.headers(),
        (policy_route, strict),
        effective_route_key,
        via_proxy,
        req_start,
    ) else {
        return response;
    };

    if !insert_progressive_buffer(session, resource_index, buf.clone()) {
        return response;
    }
    let worker0_end = req_start
        .saturating_add(buf.chunk_size - 1)
        .min(req_end);
    let (w0_id, w0_cancel, my_gen) = {
        let mut state = buf.state.lock().unwrap();
        let id = state.next_chunk_id;
        state.next_chunk_id += 1;
        let cancel = buf.session_cancel.child_token();
        state.in_flight.push(InFlightChunk {
            id,
            start: req_start,
            end: worker0_end,
            written_up_to: req_start,
            started: Instant::now(),
            last_byte_at: Instant::now(),
            bytes_received: 0,
            active_attempts: 1,
            hedged: false,
            is_worker0: true,
            cancel: cancel.clone(),
        });
        state.active_readers += 1;
        (id, cancel, state.reader_gen)
    };
    if req_start == 0 {
        buf.spawn_moov_if_needed();
    }
    buf.ensure_scheduler();
    let (parts, body) = response.into_parts();
    let body = buf.stream_from_buffer(
        req_start,
        req_end,
        my_gen,
        Some((w0_id, worker0_end, body.into_data_stream(), w0_cancel)),
    );
    Response::from_parts(parts, body)
}
