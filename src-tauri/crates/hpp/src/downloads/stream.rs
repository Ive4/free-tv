//! Shared stream-and-download handles so playback and background downloading fetch each byte once.
use super::{http, ranges::RangeSet, Job};
use crate::{
    media::{content_range, input::FileMedia, torrent::LocalMedia, ArchiveFile, DownloadMedia, STREAM_CHUNK_TIMEOUT},
    PluginError, PluginManager, Result,
};
use axum::{
    body::{Body, Bytes},
    http::{header, HeaderMap, Method, Response, StatusCode},
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    fs,
    future::Future,
    io::{self, Read, Seek, SeekFrom},
    path::PathBuf,
    pin::Pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    fs::OpenOptions,
    io::{AsyncSeekExt, AsyncWriteExt},
    sync::{watch, Notify},
};
use tokio_util::sync::CancellationToken;

pub(super) const FIRST_CHUNK: u64 = 256 * 1024;
pub(super) const RANGE_CHUNK: u64 = 1024 * 1024;
pub(super) const LARGE_RANGE_CHUNK: u64 = 2 * 1024 * 1024;
pub(super) const LARGE_FILE_THRESHOLD: u64 = 64 * 1024 * 1024;
pub(super) const ON_DEMAND_CHUNK: u64 = 512 * 1024;
pub(super) const READ_BLOCK: usize = 256 * 1024;
pub(super) const STREAM_WRITE_SLICE: usize = 128 * 1024;
const SPEED_WINDOW: Duration = Duration::from_secs(2);
const SEQUENTIAL_WAIT_AHEAD: u64 = 2 * 1024 * 1024;
const BATCH_SYNC_BYTES: u64 = 4 * 1024 * 1024;
const BATCH_SYNC_INTERVAL: Duration = Duration::from_secs(2);
const SEEK_JUMP_THRESHOLD: u64 = 2 * 1024 * 1024;
const PREEMPT_DISTANCE: u64 = 4 * 1024 * 1024;
const RESCUE_STALL_TIMEOUT: Duration = Duration::from_secs(4);
const RESCUE_SLOW_MIN_AGE: Duration = Duration::from_secs(3);
const RESCUE_SLOW_MIN_AVG: u64 = 512 * 1024;
const RESCUE_SLOW_MAX_SPEED: u64 = 256 * 1024;
const RESCUE_MIN_REMAINING: u64 = 128 * 1024;
const SEGMENT_MAX_RETRIES: usize = 2;

#[derive(Default)]
pub(super) struct SpeedTracker {
    samples: VecDeque<(Instant, u64)>,
}

impl SpeedTracker {
    pub(super) fn record(&mut self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let now = Instant::now();
        self.prune(now);
        self.samples.push_back((now, bytes));
    }

    pub(super) fn bytes_per_sec(&mut self) -> u64 {
        let now = Instant::now();
        self.prune(now);
        let Some(&(oldest, _)) = self.samples.front() else {
            return 0;
        };
        let total: u64 = self.samples.iter().map(|&(_, n)| n).sum();
        let elapsed = now.saturating_duration_since(oldest).as_secs_f64();
        if elapsed <= 0.1 {
            total
        } else {
            (total as f64 / elapsed) as u64
        }
    }

    pub(super) fn clear(&mut self) {
        self.samples.clear();
    }

    fn prune(&mut self, now: Instant) {
        while let Some(&(at, _)) = self.samples.front() {
            if now.saturating_duration_since(at) > SPEED_WINDOW {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }
}

pub(crate) enum AttachedDownload {
    Progressive(Arc<ProgressiveHandle>),
    Segments(Arc<SegmentArchiveHandle>),
}

impl AttachedDownload {
    pub(crate) fn job_id(&self) -> &str {
        match self {
            Self::Progressive(handle) => &handle.job_id,
            Self::Segments(handle) => &handle.job_id,
        }
    }

    pub(crate) fn active_workers(&self) -> usize {
        match self {
            Self::Progressive(handle) => handle.active_workers(),
            Self::Segments(handle) => handle.active_workers(),
        }
    }
}

struct ViewerGuard(Arc<AtomicUsize>);

impl ViewerGuard {
    fn acquire(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        Self(counter.clone())
    }
}

impl Drop for ViewerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone)]
struct InFlightRange {
    id: u64,
    start: u64,
    end: u64,
    written_end: u64,
    started_at: Instant,
    last_progress_at: Instant,
    bytes_received: u64,
    rescued: bool,
    cancel: CancellationToken,
}

pub(super) struct InFlightGuard {
    handle: Arc<ProgressiveHandle>,
    id: u64,
}

impl InFlightGuard {
    pub(super) fn record_progress(&self, written_end: u64, added: u64) {
        let mut state = self.handle.state.lock().unwrap();
        if let Some(item) = state.in_flight.iter_mut().find(|item| item.id == self.id) {
            item.written_end = item.written_end.max(written_end);
            item.bytes_received = item.bytes_received.saturating_add(added);
            item.last_progress_at = Instant::now();
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut state = self.handle.state.lock().unwrap();
        state.in_flight.retain(|item| item.id != self.id);
        drop(state);
        self.handle.notify.notify_waiters();
    }
}

pub(super) enum WriteOutcome {
    Written {
        bytes: u64,
        total: Option<u64>,
        etag: Option<String>,
        checkpoint_uri: Option<String>,
        ranges: RangeSet,
        completed: bool,
    },
    EntityMismatch,
}

pub(super) struct ProgressiveState {
    pub(super) total: Option<u64>,
    pub(super) etag: Option<String>,
    pub(super) checkpoint_uri: Option<String>,
    pub(super) content_type: Option<String>,
    pub(super) accepts_ranges: Option<bool>,
    pub(super) sequential_only: bool,
    pub(super) ranges: RangeSet,
    in_flight: Vec<InFlightRange>,
    pub(super) read_cursor: u64,
    pub(super) completed: bool,
    pub(super) stopped: bool,
    pub(super) error: Option<String>,
    pub(super) generation: u64,
    next_flight_id: u64,
    last_sync_at: Instant,
    unsynced_bytes: u64,
    has_synced_chunk: bool,
}

pub(crate) struct ProgressiveHandle {
    pub(crate) job_id: String,
    pub(crate) path: PathBuf,
    pub(crate) name: String,
    pub(super) state: Mutex<ProgressiveState>,
    media: Mutex<Option<DownloadMedia>>,
    pub(crate) active_viewers: Arc<AtomicUsize>,
    pub(super) notify: Arc<Notify>,
    write_lock: tokio::sync::Mutex<()>,
    writer: tokio::sync::Mutex<Option<tokio::fs::File>>,
    pub(super) speed: Mutex<SpeedTracker>,
}

impl ProgressiveHandle {
    pub(super) fn from_job(job: &Job, path: PathBuf) -> Self {
        let mut ranges = job.ranges.clone();
        if ranges.is_empty() && job.item.bytes > 0 {
            ranges = RangeSet::single_prefix(job.item.bytes);
        }
        let disk_len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        ranges.clamp_to_len(disk_len);
        let completed = matches!(job.item.state, super::State::Complete)
            && job.item.total_bytes.is_some_and(|t| t > 0 && disk_len == t);
        let etag = if ranges.is_empty() { None } else { job.etag.clone() };
        let checkpoint_uri = if ranges.is_empty() { None } else { job.checkpoint_uri.clone() };
        let total = if ranges.is_empty() && !completed {
            None
        } else {
            job.item.total_bytes
        };
        let has_synced_chunk = !ranges.is_empty();
        Self {
            job_id: job.item.id.clone(),
            path,
            name: job.name.clone(),
            state: Mutex::new(ProgressiveState {
                total,
                etag,
                checkpoint_uri,
                content_type: None,
                accepts_ranges: None,
                sequential_only: false,
                ranges,
                in_flight: Vec::new(),
                read_cursor: 0,
                completed,
                stopped: true,
                error: job.item.error.clone(),
                generation: 0,
                next_flight_id: 1,
                last_sync_at: Instant::now(),
                unsynced_bytes: 0,
                has_synced_chunk,
            }),
            media: Mutex::new(None),
            active_viewers: Arc::new(AtomicUsize::new(0)),
            notify: Arc::new(Notify::new()),
            write_lock: tokio::sync::Mutex::new(()),
            writer: tokio::sync::Mutex::new(None),
            speed: Mutex::new(SpeedTracker::default()),
        }
    }

    pub(crate) fn is_streaming(&self) -> bool {
        self.active_viewers.load(Ordering::Acquire) > 0
    }

    pub(crate) fn active_workers(&self) -> usize {
        self.state.lock().unwrap().in_flight.len()
    }

    pub(super) fn speed_bytes_per_sec(&self) -> u64 {
        self.speed.lock().unwrap().bytes_per_sec()
    }

    pub(super) fn set_media(&self, media: Option<DownloadMedia>) {
        let attached = media.map(|m| m.with_streaming_flag(self.active_viewers.clone()));
        *self.media.lock().unwrap() = attached;
    }

    pub(super) fn mark_running(&self) {
        let mut state = self.state.lock().unwrap();
        state.stopped = false;
        state.error = None;
        drop(state);
        self.notify.notify_waiters();
    }

    pub(super) fn mark_stopped(&self, completed: bool, error: Option<String>) {
        if let Ok(mut writer) = self.writer.try_lock() {
            if let Some(file) = writer.take() {
                if let Ok(std_file) = file.try_into_std() {
                    let _ = std_file.sync_data();
                }
            }
        }
        let mut state = self.state.lock().unwrap();
        state.stopped = true;
        state.unsynced_bytes = 0;
        state.last_sync_at = Instant::now();
        if completed {
            state.completed = true;
            state.error = None;
        } else if let Some(err) = error {
            state.error = Some(err);
        }
        drop(state);
        self.speed.lock().unwrap().clear();
        self.notify.notify_waiters();
    }

    pub(super) fn register_in_flight(
        self: &Arc<Self>,
        start: u64,
        end: u64,
        parent_cancel: &CancellationToken,
    ) -> (InFlightGuard, CancellationToken) {
        let mut state = self.state.lock().unwrap();
        let id = state.next_flight_id;
        state.next_flight_id += 1;
        let now = Instant::now();
        let cancel = parent_cancel.child_token();
        state.in_flight.push(InFlightRange {
            id,
            start,
            end,
            written_end: start,
            started_at: now,
            last_progress_at: now,
            bytes_received: 0,
            rescued: false,
            cancel: cancel.clone(),
        });
        (
            InFlightGuard {
                handle: self.clone(),
                id,
            },
            cancel,
        )
    }

    pub(super) fn claim_next_download_range(
        self: &Arc<Self>,
        chunk_size: u64,
        parent_cancel: &CancellationToken,
    ) -> Option<(u64, u64, InFlightGuard, CancellationToken)> {
        let mut state = self.state.lock().unwrap();
        if state.completed {
            return None;
        }
        let (start, end) = match state.total {
            None => {
                let covered = state.in_flight.iter().any(|f| f.start == 0);
                if covered {
                    return None;
                }
                (0, FIRST_CHUNK)
            }
            Some(total) => {
                if state.ranges.is_complete(total) {
                    return None;
                }
                let mut occupied = state.ranges.clone();
                for f in &state.in_flight {
                    occupied.add(f.start, f.end);
                }
                let (start, gap_end) = occupied.next_gap(state.read_cursor, total)?;
                let end = gap_end.min(start.saturating_add(chunk_size));
                if start >= end {
                    return None;
                }
                (start, end)
            }
        };
        let id = state.next_flight_id;
        state.next_flight_id += 1;
        let now = Instant::now();
        let cancel = parent_cancel.child_token();
        state.in_flight.push(InFlightRange {
            id,
            start,
            end,
            written_end: start,
            started_at: now,
            last_progress_at: now,
            bytes_received: 0,
            rescued: false,
            cancel: cancel.clone(),
        });
        Some((
            start,
            end,
            InFlightGuard {
                handle: self.clone(),
                id,
            },
            cancel,
        ))
    }

    pub(super) fn find_rescue_range(
        self: &Arc<Self>,
        parent_cancel: &CancellationToken,
    ) -> Option<(u64, CancellationToken, u64, u64, InFlightGuard, CancellationToken)> {
        let avg_speed = self.speed_bytes_per_sec();
        let mut state = self.state.lock().unwrap();
        if state.completed {
            return None;
        }
        let now = Instant::now();
        let read_cursor = state.read_cursor;
        let candidate_idx = state
            .in_flight
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                if f.rescued || f.cancel.is_cancelled() {
                    return false;
                }
                let resume_start = f.written_end.max(f.start);
                let remaining = f.end.saturating_sub(resume_start);
                if remaining == 0 || state.ranges.is_range_covered(resume_start, f.end) {
                    return false;
                }
                let stalled = now.saturating_duration_since(f.last_progress_at) >= RESCUE_STALL_TIMEOUT;
                let age = now.saturating_duration_since(f.started_at);
                let slow = age >= RESCUE_SLOW_MIN_AGE
                    && avg_speed >= RESCUE_SLOW_MIN_AVG
                    && remaining >= RESCUE_MIN_REMAINING
                    && {
                        let speed = (f.bytes_received as f64 / age.as_secs_f64()) as u64;
                        speed < RESCUE_SLOW_MAX_SPEED && speed.saturating_mul(4) < avg_speed
                    };
                stalled || slow
            })
            .min_by_key(|(_, f)| {
                let covers = f.start <= read_cursor && read_cursor < f.end;
                let tier = if covers { 0u8 } else { 1u8 };
                let dist = if covers { 0 } else { f.start.abs_diff(read_cursor) };
                (tier, dist, f.started_at)
            })
            .map(|(idx, _)| idx)?;

        let victim = &mut state.in_flight[candidate_idx];
        victim.rescued = true;
        let victim_id = victim.id;
        let victim_cancel = victim.cancel.clone();
        let resume_start = victim.written_end.max(victim.start);
        let end_exclusive = victim.end;

        let id = state.next_flight_id;
        state.next_flight_id += 1;
        let rescue_cancel = parent_cancel.child_token();
        state.in_flight.push(InFlightRange {
            id,
            start: resume_start,
            end: end_exclusive,
            written_end: resume_start,
            started_at: now,
            last_progress_at: now,
            bytes_received: 0,
            rescued: true,
            cancel: rescue_cancel.clone(),
        });
        Some((
            victim_id,
            victim_cancel,
            resume_start,
            end_exclusive,
            InFlightGuard {
                handle: self.clone(),
                id,
            },
            rescue_cancel,
        ))
    }

    pub(super) fn overtake_victim(&self, victim_id: u64, rescue_written_end: u64, finished: bool) {
        let cancel = {
            let state = self.state.lock().unwrap();
            state.in_flight.iter().find(|f| f.id == victim_id).and_then(|victim| {
                if finished || rescue_written_end > victim.written_end.max(victim.start) {
                    Some(victim.cancel.clone())
                } else {
                    None
                }
            })
        };
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
    }

    pub(super) fn generation(&self) -> u64 {
        self.state.lock().unwrap().generation
    }

    pub(super) async fn reset_file(&self) -> Result<u64> {
        let _guard = self.write_lock.lock().await;
        let mut writer = self.writer.lock().await;
        if let Some(mut file) = writer.take() {
            let _ = file.flush().await;
            let _ = file.sync_data().await;
        }
        if let Some(parent) = self.path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.path)
            .await?;
        file.set_len(0).await?;
        file.sync_data().await?;
        drop(file);
        drop(writer);
        let generation = {
            let mut state = self.state.lock().unwrap();
            state.total = None;
            state.etag = None;
            state.checkpoint_uri = None;
            state.sequential_only = false;
            state.ranges.clear();
            state.completed = false;
            state.last_sync_at = Instant::now();
            state.unsynced_bytes = 0;
            state.has_synced_chunk = false;
            state.generation = state.generation.wrapping_add(1);
            state.generation
        };
        self.notify.notify_waiters();
        Ok(generation)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn write_range(
        &self,
        expected_generation: u64,
        offset: u64,
        data: &[u8],
        total: Option<u64>,
        etag: Option<String>,
        checkpoint_uri: Option<String>,
        content_type: Option<String>,
        accepts_ranges: Option<bool>,
        sync: bool,
    ) -> Result<WriteOutcome> {
        let _guard = self.write_lock.lock().await;
        {
            let state = self.state.lock().unwrap();
            if state.generation != expected_generation {
                return Ok(WriteOutcome::EntityMismatch);
            }
            if !state.ranges.is_empty() && !state.sequential_only {
                let mismatch = total != state.total
                    || etag != state.etag
                    || checkpoint_uri != state.checkpoint_uri;
                if mismatch {
                    return Ok(WriteOutcome::EntityMismatch);
                }
            }
        }
        let mut writer = self.writer.lock().await;
        if writer.is_none() {
            if let Some(parent) = self.path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&self.path)
                .await?;
            *writer = Some(file);
        }
        let file = writer.as_mut().unwrap();
        if !data.is_empty() {
            file.seek(SeekFrom::Start(offset)).await?;
            file.write_all(data).await?;
        }
        if sync {
            file.sync_data().await?;
        }
        drop(writer);
        let end = offset.saturating_add(data.len() as u64);
        let outcome = {
            let mut state = self.state.lock().unwrap();
            if state.generation != expected_generation {
                return Ok(WriteOutcome::EntityMismatch);
            }
            if state.total.is_none() {
                state.total = total;
            }
            if state.etag.is_none() {
                state.etag = etag.clone();
            }
            if state.checkpoint_uri.is_none() {
                state.checkpoint_uri = checkpoint_uri.clone();
            }
            if content_type.is_some() {
                state.content_type = content_type;
            }
            if accepts_ranges.is_some() {
                state.accepts_ranges = accepts_ranges;
            }
            let prev_total = state.ranges.total_bytes();
            state.ranges.add(offset, end);
            let new_total = state.ranges.total_bytes();
            let added = new_total.saturating_sub(prev_total);
            if added > 0 {
                self.speed.lock().unwrap().record(added);
            }
            if sync {
                state.unsynced_bytes = 0;
                state.last_sync_at = Instant::now();
                if !state.ranges.is_empty() {
                    state.has_synced_chunk = true;
                }
            } else if added > 0 {
                state.unsynced_bytes = state.unsynced_bytes.saturating_add(added);
            }
            let completed = state.total.is_some_and(|t| state.ranges.is_complete(t));
            if completed {
                state.completed = true;
            }
            WriteOutcome::Written {
                bytes: new_total,
                total: state.total,
                etag: state.etag.clone(),
                checkpoint_uri: state.checkpoint_uri.clone(),
                ranges: state.ranges.clone(),
                completed,
            }
        };
        self.notify.notify_waiters();
        Ok(outcome)
    }

    pub(super) async fn sync_checkpoint(&self, host: &PluginManager, force: bool) -> Result<()> {
        let _guard = self.write_lock.lock().await;
        let (should_sync, should_persist) = {
            let state = self.state.lock().unwrap();
            let first_chunk = !state.has_synced_chunk && !state.ranges.is_empty();
            let batch_due = state.unsynced_bytes >= BATCH_SYNC_BYTES
                || (state.unsynced_bytes > 0
                    && state.last_sync_at.elapsed() >= BATCH_SYNC_INTERVAL);
            let complete_dirty = state.completed && state.unsynced_bytes > 0;
            let need = force || first_chunk || complete_dirty || batch_due;
            let persist = need && (!state.ranges.is_empty() || state.completed);
            (need, persist)
        };
        if !should_sync {
            return Ok(());
        }
        let mut writer = self.writer.lock().await;
        if let Some(file) = writer.as_mut() {
            file.sync_data().await?;
        }
        drop(writer);
        let outcome = {
            let mut state = self.state.lock().unwrap();
            state.unsynced_bytes = 0;
            state.last_sync_at = Instant::now();
            if !state.ranges.is_empty() {
                state.has_synced_chunk = true;
            }
            WriteOutcome::Written {
                bytes: state.ranges.total_bytes(),
                total: state.total,
                etag: state.etag.clone(),
                checkpoint_uri: state.checkpoint_uri.clone(),
                ranges: state.ranges.clone(),
                completed: state.completed,
            }
        };
        if should_persist {
            self.persist_checkpoint(host, &outcome).await?;
        }
        Ok(())
    }

    pub(super) async fn persist_checkpoint(
        &self,
        host: &PluginManager,
        outcome: &WriteOutcome,
    ) -> Result<()> {
        let WriteOutcome::Written {
            bytes,
            total,
            etag,
            checkpoint_uri,
            ranges,
            completed,
            ..
        } = outcome
        else {
            return Ok(());
        };
        host.downloads.update(&self.job_id, |job| {
            job.item.bytes = *bytes;
            job.item.total_bytes = *total;
            job.etag = etag.clone();
            job.checkpoint_uri = checkpoint_uri.clone();
            job.ranges = ranges.clone();
            if *completed {
                job.item.state = super::State::Complete;
                job.item.error = None;
            }
        })?;
        Ok(())
    }

    pub(super) async fn read_disk(&self, offset: u64, size: usize, cancel: CancellationToken) -> io::Result<Vec<u8>> {
        let path = self.path.clone();
        let read = tokio::task::spawn_blocking(move || {
            let mut file = fs::File::open(path)?;
            file.seek(SeekFrom::Start(offset))?;
            let mut buf = vec![0u8; size];
            file.read_exact(&mut buf)?;
            Ok(buf)
        });
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(io::Error::from(io::ErrorKind::Interrupted)),
            result = read => result.map_err(io::Error::other)?,
        }
    }

    async fn ensure_media(&self, host: &Arc<PluginManager>, cancel: CancellationToken, force_refresh: bool) -> Result<DownloadMedia> {
        if !force_refresh {
            if let Some(media) = self.media.lock().unwrap().clone() {
                return Ok(media.with_cancel(cancel).with_streaming_flag(self.active_viewers.clone()));
            }
        }
        let job = host.downloads.get(&self.job_id)?;
        let media = Box::pin(host.restore_download_media(
            &job.source,
            &host.downloads.torrent_metadata(&self.job_id),
            job.track_selection.as_ref(),
            cancel,
        ))
        .await?
        .with_streaming_flag(self.active_viewers.clone());
        *self.media.lock().unwrap() = Some(media.clone());
        Ok(media)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn stream_partial_body(
        self: &Arc<Self>,
        host: &PluginManager,
        gen: u64,
        offset: u64,
        expected_len: u64,
        total: u64,
        etag: Option<String>,
        checkpoint_uri: Option<String>,
        content_type: Option<String>,
        body: Body,
        flight: &InFlightGuard,
        cancel: &CancellationToken,
        victim_id: Option<u64>,
    ) -> Result<bool> {
        let mut stream = body.into_data_stream();
        let mut cursor = offset;
        let mut written = 0u64;
        while let Some(chunk) = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            item = stream.next() => item.transpose().map_err(|_| PluginError::new("NETWORK", "下载字节范围读取失败"))?,
        } {
            if written.saturating_add(chunk.len() as u64) > expected_len {
                return Err(PluginError::new("NETWORK", "下载长度与字节范围不一致"));
            }
            for slice in chunk.chunks(STREAM_WRITE_SLICE) {
                if cancel.is_cancelled() {
                    return Err(PluginError::cancelled());
                }
                let outcome = self
                    .write_range(
                        gen,
                        cursor,
                        slice,
                        Some(total),
                        etag.clone(),
                        checkpoint_uri.clone(),
                        content_type.clone(),
                        Some(true),
                        false,
                    )
                    .await?;
                if matches!(outcome, WriteOutcome::EntityMismatch) {
                    return Ok(false);
                }
                cursor = cursor.saturating_add(slice.len() as u64);
                written = written.saturating_add(slice.len() as u64);
                flight.record_progress(cursor, slice.len() as u64);
                if let Some(vid) = victim_id {
                    self.overtake_victim(vid, cursor, false);
                }
            }
        }
        if written != expected_len {
            return Err(PluginError::new("NETWORK", "下载长度与字节范围不一致"));
        }
        if let Some(vid) = victim_id {
            self.overtake_victim(vid, cursor, true);
        }
        self.sync_checkpoint(host, false).await?;
        Ok(true)
    }

    async fn fetch_and_store_range(
        self: &Arc<Self>,
        host: &Arc<PluginManager>,
        start: u64,
        end_inclusive: u64,
        cancel: CancellationToken,
    ) -> Result<()> {
        let (flight, flight_cancel) =
            self.register_in_flight(start, end_inclusive.saturating_add(1), &cancel);
        let mut refreshed = false;
        loop {
            let media = self.ensure_media(host, flight_cancel.clone(), refreshed).await?;
            let (gen, expected_etag) = {
                let state = self.state.lock().unwrap();
                (state.generation, state.etag.clone())
            };
            let mut headers = HeaderMap::new();
            headers.insert(
                header::RANGE,
                format!("bytes={start}-{end_inclusive}").parse().unwrap(),
            );
            if let Some(etag) = &expected_etag {
                headers.insert(header::IF_RANGE, etag.parse().unwrap());
            }
            let response = media.request(host, headers).await?;
            if response.status() == StatusCode::OK {
                if start == 0 {
                    let expected_total = response
                        .headers()
                        .get(header::CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
                    let content_type = response
                        .headers()
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let accepts_ranges = response
                        .headers()
                        .get(header::ACCEPT_RANGES)
                        .and_then(|v| v.to_str().ok())
                        .map(|v| !v.eq_ignore_ascii_case("none"));
                    {
                        let mut state = self.state.lock().unwrap();
                        state.sequential_only = true;
                        if state.total.is_none() {
                            state.total = expected_total;
                        }
                        if content_type.is_some() {
                            state.content_type = content_type;
                        }
                        if accepts_ranges.is_some() {
                            state.accepts_ranges = accepts_ranges;
                        }
                    }
                    self.notify.notify_waiters();
                    let mut stream = response.into_body().into_data_stream();
                    let mut offset = 0u64;
                    let mut first_synced = false;
                    while let Some(chunk) = tokio::select! {
                        biased;
                        _ = flight_cancel.cancelled() => return Err(PluginError::cancelled()),
                        item = stream.next() => item.transpose().map_err(|_| PluginError::new("NETWORK", "下载连接已中断"))?,
                    } {
                        for slice in chunk.chunks(STREAM_WRITE_SLICE) {
                            let outcome = self
                                .write_range(
                                    gen,
                                    offset,
                                    slice,
                                    expected_total,
                                    None,
                                    None,
                                    None,
                                    accepts_ranges,
                                    false,
                                )
                                .await?;
                            if matches!(outcome, WriteOutcome::EntityMismatch) {
                                return Err(PluginError::new("UPSTREAM_CHANGED", "下载期间媒体内容已变化"));
                            }
                            offset = offset.saturating_add(slice.len() as u64);
                            flight.record_progress(offset, slice.len() as u64);
                        }
                        if !first_synced && offset >= FIRST_CHUNK {
                            self.sync_checkpoint(host, true).await?;
                            first_synced = true;
                        } else {
                            self.sync_checkpoint(host, false).await?;
                        }
                    }
                    if offset == 0 || expected_total.is_some_and(|total| total != offset) {
                        return Err(PluginError::new("NETWORK", "下载长度与响应不一致"));
                    }
                    let outcome = self
                        .write_range(gen, offset, &[], Some(offset), None, None, None, accepts_ranges, false)
                        .await?;
                    if matches!(outcome, WriteOutcome::EntityMismatch) {
                        return Err(PluginError::new("UPSTREAM_CHANGED", "下载期间媒体内容已变化"));
                    }
                    self.sync_checkpoint(host, true).await?;
                    return Ok(());
                }
                let mut state = self.state.lock().unwrap();
                state.accepts_ranges = Some(false);
                state.sequential_only = true;
                drop(state);
                self.notify.notify_waiters();
                return Ok(());
            }
            if matches!(response.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) && !refreshed {
                let job = host.downloads.get(&self.job_id)?;
                if matches!(job.source, crate::media::DownloadSource::Plugin { .. }) {
                    refreshed = true;
                    continue;
                }
            }
            if response.status() != StatusCode::PARTIAL_CONTENT {
                return Err(http::status_error(response.status()));
            }
            let (offset, last, total) = response
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| content_range(v.to_str().ok()?))
                .filter(|(offset, last, _)| *offset == start && *last <= end_inclusive)
                .ok_or_else(|| PluginError::new("NETWORK", "下载服务器返回了无效的字节范围"))?;
            let etag = http::strong_etag(response.headers()).map(str::to_owned);
            let checkpoint_uri = response
                .extensions()
                .get::<url::Url>()
                .map(|uri| crate::disk_cache::digest(uri.as_str()));
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let expected_len = last - offset + 1;
            let written = self
                .stream_partial_body(
                    host,
                    gen,
                    offset,
                    expected_len,
                    total,
                    etag,
                    checkpoint_uri,
                    content_type,
                    response.into_body(),
                    &flight,
                    &flight_cancel,
                    None,
                )
                .await?;
            if written {
                return Ok(());
            }
            return Err(PluginError::new("UPSTREAM_CHANGED", "下载期间媒体内容已变化"));
        }
    }

    pub(crate) fn serve_http<'a>(
        self: &'a Arc<Self>,
        host: &'a Arc<PluginManager>,
        method: Method,
        incoming: &'a HeaderMap,
        cancel: CancellationToken,
    ) -> futures_util::future::BoxFuture<'a, Result<Response<Body>>> {
        Box::pin(async move {
        let viewer = ViewerGuard::acquire(&self.active_viewers);
        // Ensure we have total length (and content-type) before committing response headers.
        let (total, content_type) = loop {
            if cancel.is_cancelled() {
                return Err(PluginError::cancelled());
            }
            let (total, content_type, stopped, error, covered) = {
                let state = self.state.lock().unwrap();
                let covered = state.in_flight.iter().any(|f| f.start == 0);
                (state.total, state.content_type.clone(), state.stopped, state.error.clone(), covered)
            };
            if let Some(total) = total.filter(|&t| t > 0) {
                break (total, content_type);
            }
            if !stopped && covered {
                let notified = self.notify.notified();
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                    res = tokio::time::timeout(STREAM_CHUNK_TIMEOUT, notified) => {
                        if res.is_err() {
                            return Err(PluginError::timeout());
                        }
                    }
                }
                continue;
            }
            if stopped {
                if let Some(err) = error {
                    return Err(PluginError::new("NETWORK", err));
                }
            }
            self.fetch_and_store_range(host, 0, FIRST_CHUNK - 1, cancel.clone())
                .await?;
        };

        let Some((req_start, req_end, partial)) = crate::media::torrent::range(incoming, total) else {
            return Ok(Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header("accept-ranges", "bytes")
                .header("content-range", format!("bytes */{total}"))
                .body(Body::empty())
                .unwrap());
        };
        let mime = content_type
            .as_deref()
            .unwrap_or_else(|| crate::media::torrent::content_type(&self.name));
        let mut response = Response::builder()
            .status(if partial {
                StatusCode::PARTIAL_CONTENT
            } else {
                StatusCode::OK
            })
            .header("accept-ranges", "bytes")
            .header("content-length", req_end - req_start + 1)
            .header("content-type", mime);
        if partial {
            response = response.header("content-range", format!("bytes {req_start}-{req_end}/{total}"));
        }
        if method == Method::HEAD {
            return Ok(response.body(Body::empty()).unwrap());
        }

        // Seek preemption: cancel far-away background workers that are < 60% complete.
        {
            let mut st = self.state.lock().unwrap();
            if req_start.abs_diff(st.read_cursor) > SEEK_JUMP_THRESHOLD {
                st.read_cursor = req_start;
                for f in &st.in_flight {
                    let len = f.end.saturating_sub(f.start);
                    if len > 0
                        && f.start.abs_diff(req_start) > PREEMPT_DISTANCE
                        && f.bytes_received.saturating_mul(100) < len.saturating_mul(60)
                    {
                        f.cancel.cancel();
                    }
                }
            }
        }

        let state = StreamCursor {
            handle: self.clone(),
            host: host.clone(),
            cursor: req_start,
            end: req_end,
            cancel,
            _viewer: viewer,
            direct_stream: None,
        };
        let stream = futures_util::stream::try_unfold(state, |mut s| {
            Box::pin(async move {
            loop {
                if s.cursor > s.end {
                    return Ok::<_, io::Error>(None);
                }
                if s.cancel.is_cancelled() {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                if let Some(mut direct) = s.direct_stream.take() {
                    match tokio::select! {
                        biased;
                        _ = s.cancel.cancelled() => return Err(io::Error::from(io::ErrorKind::Interrupted)),
                        next = direct.next() => next,
                    } {
                        Some(Ok(chunk)) => {
                            let len = chunk.len() as u64;
                            s.cursor = s.cursor.saturating_add(len);
                            s.direct_stream = Some(direct);
                            return Ok(Some((chunk, s)));
                        }
                        Some(Err(err)) => return Err(io::Error::other(err)),
                        None => continue,
                    }
                }
                let action = {
                    let mut st = s.handle.state.lock().unwrap();
                    if let Some(avail_end) = st.ranges.available_from(s.cursor) {
                        let chunk_end = avail_end.min(s.end + 1);
                        let size = (chunk_end - s.cursor).min(READ_BLOCK as u64) as usize;
                        st.read_cursor = s.cursor.saturating_add(size as u64);
                        StreamAction::ReadDisk(size)
                    } else if st.in_flight.iter().any(|f| f.start <= s.cursor && s.cursor < f.end) {
                        StreamAction::Wait
                    } else if st.sequential_only {
                        let frontier = st.ranges.max_end();
                        if !st.stopped && s.cursor <= frontier.saturating_add(SEQUENTIAL_WAIT_AHEAD) {
                            StreamAction::Wait
                        } else if !st.stopped && st.accepts_ranges != Some(false) {
                            StreamAction::DirectPassthrough
                        } else if !st.stopped {
                            StreamAction::Wait
                        } else {
                            StreamAction::Fail(st.error.clone().unwrap_or_else(|| "下载已暂停".into()))
                        }
                    } else if st.etag.is_some() {
                        st.read_cursor = s.cursor;
                        StreamAction::FetchRange
                    } else if !st.stopped {
                        StreamAction::Wait
                    } else {
                        StreamAction::Fail(st.error.clone().unwrap_or_else(|| "下载已暂停".into()))
                    }
                };
                match action {
                    StreamAction::ReadDisk(size) => {
                        let bytes = s.handle.read_disk(s.cursor, size, s.cancel.clone()).await?;
                        s.cursor = s.cursor.saturating_add(bytes.len() as u64);
                        return Ok(Some((Bytes::from(bytes), s)));
                    }
                    StreamAction::Wait => {
                        let notified = s.handle.notify.notified();
                        tokio::select! {
                            biased;
                            _ = s.cancel.cancelled() => return Err(io::Error::from(io::ErrorKind::Interrupted)),
                            res = tokio::time::timeout(STREAM_CHUNK_TIMEOUT, notified) => {
                                if res.is_err() {
                                    return Err(io::Error::new(io::ErrorKind::TimedOut, "等待下载数据超时"));
                                }
                            }
                        }
                    }
                    StreamAction::FetchRange => {
                        let chunk_end = s.cursor.saturating_add(ON_DEMAND_CHUNK - 1).min(s.end);
                        s.handle
                            .fetch_and_store_range(&s.host, s.cursor, chunk_end, s.cancel.clone())
                            .await
                            .map_err(|e| io::Error::other(e.message))?;
                    }
                    StreamAction::DirectPassthrough => {
                        let media = s
                            .handle
                            .ensure_media(&s.host, s.cancel.clone(), false)
                            .await
                            .map_err(|e| io::Error::other(e.message))?;
                        let mut headers = HeaderMap::new();
                        headers.insert(
                            header::RANGE,
                            format!("bytes={}-{}", s.cursor, s.end).parse().unwrap(),
                        );
                        let resp = media
                            .request(&s.host, headers)
                            .await
                            .map_err(|e| io::Error::other(e.message))?;
                        if resp.status() == StatusCode::PARTIAL_CONTENT {
                            s.direct_stream = Some(resp.into_body().into_data_stream());
                        } else {
                            let mut st = s.handle.state.lock().unwrap();
                            st.accepts_ranges = Some(false);
                        }
                    }
                    StreamAction::Fail(msg) => return Err(io::Error::other(msg)),
                }
            }
        })
        });
        Ok(response.body(Body::from_stream(stream)).unwrap())
        })
    }
}

struct RemoveOnDrop(Option<PathBuf>);

impl RemoveOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

enum SegmentAttempt {
    Done(ArchiveFile, PathBuf),
    AuthExpired,
    Retryable(PluginError),
    Fatal(PluginError),
}

enum StreamAction {
    ReadDisk(usize),
    Wait,
    FetchRange,
    DirectPassthrough,
    Fail(String),
}

struct StreamCursor {
    handle: Arc<ProgressiveHandle>,
    host: Arc<PluginManager>,
    cursor: u64,
    end: u64,
    cancel: CancellationToken,
    _viewer: ViewerGuard,
    direct_stream: Option<axum::body::BodyDataStream>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct SavedSlot {
    pub(super) origin_url: String,
    pub(super) kind: String,
    pub(super) file: Option<ArchiveFile>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct SavedPlan {
    pub(super) format: String,
    pub(super) slots: Vec<SavedSlot>,
    pub(super) tracks: Value,
}

#[derive(Clone)]
pub(super) struct RuntimeSlot {
    pub(super) origin_url: String,
    pub(super) session_url: Option<String>,
    pub(super) kind: String,
    pub(super) allow_stripe: bool,
    pub(super) file: Option<ArchiveFile>,
}

struct SlotFlightGuard {
    handle: Arc<SegmentArchiveHandle>,
    slot: usize,
    sender: watch::Sender<Option<Result<ArchiveFile>>>,
    sent: bool,
}

impl Drop for SlotFlightGuard {
    fn drop(&mut self) {
        if !self.sent {
            self.sender.send_replace(Some(Err(PluginError::cancelled())));
        }
        let mut state = self.handle.state.lock().unwrap();
        state.in_flight.remove(&self.slot);
    }
}

pub(super) struct SegmentState {
    pub(super) ready: bool,
    pub(super) slots: Vec<RuntimeSlot>,
    pub(super) url_to_slot: HashMap<String, usize>,
    pub(super) tracks: Value,
    in_flight: HashMap<usize, watch::Sender<Option<Result<ArchiveFile>>>>,
    pub(super) priority_slot: usize,
    pub(super) completed_media_slots: u32,
    pub(super) total_media_slots: u32,
    pub(super) total_bytes: u64,
    pub(super) stopped: bool,
    pub(super) error: Option<String>,
}

impl SegmentState {
    pub(super) fn recount(&mut self) {
        let mut done = 0u32;
        let mut total = 0u32;
        let mut bytes = 0u64;
        for (idx, slot) in self.slots.iter().enumerate() {
            if let Some(file) = &slot.file {
                bytes = bytes.saturating_add(file.length);
            }
            if idx > 0 && slot.kind == "bytes" {
                total += 1;
                if slot.file.is_some() {
                    done += 1;
                }
            }
        }
        self.completed_media_slots = done;
        self.total_media_slots = total;
        self.total_bytes = bytes;
    }

    pub(super) fn to_saved_plan(&self, format: &str) -> SavedPlan {
        SavedPlan {
            format: format.to_owned(),
            slots: self
                .slots
                .iter()
                .map(|slot| SavedSlot {
                    origin_url: slot.origin_url.clone(),
                    kind: slot.kind.clone(),
                    file: slot.file.clone(),
                })
                .collect(),
            tracks: self.tracks.clone(),
        }
    }
}

pub(crate) struct SegmentArchiveHandle {
    pub(crate) job_id: String,
    pub(crate) format: String,
    pub(crate) archive_dir: PathBuf,
    pub(super) plan_path: PathBuf,
    pub(super) state: Mutex<SegmentState>,
    media: Mutex<Option<DownloadMedia>>,
    pub(crate) active_viewers: Arc<AtomicUsize>,
    pub(super) ready_notify: Arc<Notify>,
    pub(super) speed: Mutex<SpeedTracker>,
    seed_bytes: Mutex<HashMap<String, (Bytes, String)>>,
    pub(super) preferred_variants: Mutex<Vec<String>>,
    plan_lock: tokio::sync::Mutex<()>,
}

impl SegmentArchiveHandle {
    pub(super) fn new(job_id: String, format: String, archive_dir: PathBuf, plan_path: PathBuf) -> Self {
        Self {
            job_id,
            format,
            archive_dir,
            plan_path,
            state: Mutex::new(SegmentState {
                ready: false,
                slots: Vec::new(),
                url_to_slot: HashMap::new(),
                tracks: Value::Null,
                in_flight: HashMap::new(),
                priority_slot: 1,
                completed_media_slots: 0,
                total_media_slots: 0,
                total_bytes: 0,
                stopped: true,
                error: None,
            }),
            media: Mutex::new(None),
            active_viewers: Arc::new(AtomicUsize::new(0)),
            ready_notify: Arc::new(Notify::new()),
            speed: Mutex::new(SpeedTracker::default()),
            seed_bytes: Mutex::new(HashMap::new()),
            preferred_variants: Mutex::new(Vec::new()),
            plan_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) fn is_streaming(&self) -> bool {
        self.active_viewers.load(Ordering::Acquire) > 0
    }

    pub(crate) fn active_workers(&self) -> usize {
        self.state.lock().unwrap().in_flight.len()
    }

    pub(super) fn speed_bytes_per_sec(&self) -> u64 {
        self.speed.lock().unwrap().bytes_per_sec()
    }

    pub(super) fn progress(&self) -> (Option<u32>, Option<u32>, u64) {
        let state = self.state.lock().unwrap();
        if state.ready {
            (Some(state.completed_media_slots), Some(state.total_media_slots), state.total_bytes)
        } else {
            (None, None, state.total_bytes)
        }
    }

    pub(super) fn set_media(&self, media: Option<DownloadMedia>) {
        let attached = media.map(|m| m.with_streaming_flag(self.active_viewers.clone()));
        *self.media.lock().unwrap() = attached;
    }

    pub(super) fn set_seeds(&self, seeds: HashMap<String, (Bytes, String)>, preferred_variants: Vec<String>) {
        *self.seed_bytes.lock().unwrap() = seeds;
        *self.preferred_variants.lock().unwrap() = preferred_variants;
    }

    pub(super) fn mark_running(&self) {
        let mut state = self.state.lock().unwrap();
        state.stopped = false;
        state.error = None;
    }

    pub(super) fn mark_stopped(&self, error: Option<String>) {
        let mut state = self.state.lock().unwrap();
        state.stopped = true;
        if let Some(err) = error {
            state.error = Some(err);
        }
        drop(state);
        self.speed.lock().unwrap().clear();
        self.ready_notify.notify_waiters();
    }

    pub(crate) fn slot_for_url(&self, origin_url: &str) -> Option<usize> {
        let state = self.state.lock().unwrap();
        state.url_to_slot.get(origin_url).copied()
    }

    pub(super) fn next_pending_slot(&self) -> Option<usize> {
        let state = self.state.lock().unwrap();
        let len = state.slots.len();
        if len == 0 {
            return None;
        }
        let start = state.priority_slot.min(len);
        for offset in 0..len {
            let idx = (start + offset) % len;
            let slot = &state.slots[idx];
            if slot.file.is_none() && !state.in_flight.contains_key(&idx) {
                return Some(idx);
            }
        }
        None
    }

    pub(super) async fn save_plan(&self) -> Result<()> {
        let _guard = self.plan_lock.lock().await;
        let plan = self.state.lock().unwrap().to_saved_plan(&self.format);
        let bytes = serde_json::to_vec(&plan).unwrap();
        let path = self.plan_path.clone();
        tokio::task::spawn_blocking(move || crate::store::atomic_write(&path, &bytes))
            .await
            .map_err(|_| PluginError::internal("保存下载清单失败"))??;
        Ok(())
    }

    pub(super) fn load_saved_plan(&self) -> Option<SavedPlan> {
        let bytes = fs::read(&self.plan_path).ok()?;
        let mut plan: SavedPlan = serde_json::from_slice(&bytes).ok()?;
        if plan.format != self.format || plan.slots.is_empty() {
            return None;
        }
        for (idx, slot) in plan.slots.iter_mut().enumerate() {
            if let Some(entry) = &slot.file {
                let valid = fs::metadata(self.archive_dir.join(idx.to_string()))
                    .is_ok_and(|meta| meta.is_file() && meta.len() == entry.length);
                if !valid {
                    slot.file = None;
                }
            }
        }
        Some(plan)
    }

    pub(super) async fn wait_ready(&self, cancel: &CancellationToken) -> Result<(Value, Vec<ArchiveFile>)> {
        loop {
            if cancel.is_cancelled() {
                return Err(PluginError::cancelled());
            }
            let (ready, tracks, stopped, error) = {
                let state = self.state.lock().unwrap();
                (state.ready, state.tracks.clone(), state.stopped, state.error.clone())
            };
            if ready {
                return Ok((tracks, Vec::new()));
            }
            if stopped {
                if let Some(err) = error {
                    return Err(PluginError::new("NETWORK", err));
                }
            }
            let notified = self.ready_notify.notified();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                res = tokio::time::timeout(Duration::from_secs(30), notified) => {
                    if res.is_err() {
                        return Err(PluginError::new("TIMEOUT", "等待离线清单就绪超时"));
                    }
                }
            }
        }
    }

    pub(super) async fn ensure_slot(
        self: &Arc<Self>,
        host: &Arc<PluginManager>,
        slot: usize,
        cancel: &CancellationToken,
    ) -> Result<ArchiveFile> {
        let (mut receiver, guard, origin_url, session_url, allow_stripe) = {
            let mut state = self.state.lock().unwrap();
            let (origin_url, session_url, allow_stripe, existing_file) = {
                let Some(entry) = state.slots.get(slot) else {
                    return Err(PluginError::new("NOT_FOUND", "离线资源槽位不存在"));
                };
                (
                    entry.origin_url.clone(),
                    entry.session_url.clone(),
                    entry.allow_stripe,
                    entry.file.clone(),
                )
            };
            if let Some(file) = existing_file {
                let valid = fs::metadata(self.archive_dir.join(slot.to_string()))
                    .is_ok_and(|meta| meta.is_file() && meta.len() == file.length);
                if valid {
                    return Ok(file);
                }
            }
            if let Some(tx) = state.in_flight.get(&slot) {
                (Some(tx.subscribe()), None, String::new(), None, false)
            } else {
                let (tx, _rx) = watch::channel(None);
                state.in_flight.insert(slot, tx.clone());
                let guard = SlotFlightGuard {
                    handle: self.clone(),
                    slot,
                    sender: tx,
                    sent: false,
                };
                (None, Some(guard), origin_url, session_url, allow_stripe)
            }
        };
        if let Some(ref mut rx) = receiver {
            loop {
                if cancel.is_cancelled() {
                    return Err(PluginError::cancelled());
                }
                if let Some(result) = rx.borrow().clone() {
                    return result;
                }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                    changed = rx.changed() => {
                        changed.map_err(|_| PluginError::cancelled())?;
                    }
                }
            }
        }
        let mut guard = guard.unwrap();
        let result = self
            .download_slot(host, slot, &origin_url, session_url, allow_stripe, cancel)
            .await;
        guard.sent = true;
        guard.sender.send_replace(Some(result.clone()));
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_segment_once(
        &self,
        host: &Arc<PluginManager>,
        media: &DownloadMedia,
        origin_url: &str,
        session_url: Option<&str>,
        allow_stripe: bool,
        part_path: PathBuf,
        cancel: &CancellationToken,
        refreshed: bool,
        progress: &watch::Sender<(u64, Instant)>,
    ) -> SegmentAttempt {
        let mut use_stripe = allow_stripe && media.multi_node_allowed();
        let mut retried_single = false;
        let response = loop {
            let stripe_slot =
                (use_stripe && media.multi_node_allowed()).then(|| media.next_stripe_slot());
            let scoped = media
                .clone()
                .with_cancel(cancel.clone())
                .with_streaming_flag(self.active_viewers.clone());
            let res = if let Some(target) = session_url {
                scoped
                    .request_resource_striped(host, Some(target), HeaderMap::new(), stripe_slot)
                    .await
            } else {
                scoped
                    .request_url_striped(host, origin_url, HeaderMap::new(), stripe_slot)
                    .await
            };
            let resp = match res {
                Ok(resp) => resp,
                Err(err) => {
                    if cancel.is_cancelled() || err.code == "CANCELLED" {
                        return SegmentAttempt::Fatal(PluginError::cancelled());
                    }
                    if matches!(err.code.as_str(), "NETWORK" | "TIMEOUT") {
                        return SegmentAttempt::Retryable(err);
                    }
                    return SegmentAttempt::Fatal(err);
                }
            };
            let was_striped = resp
                .extensions()
                .get::<crate::network::StripedEgress>()
                .is_some();
            let status = resp.status();
            if was_striped
                && !retried_single
                && matches!(
                    status,
                    StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::GONE
                )
            {
                media.disable_multi_node();
                use_stripe = false;
                retried_single = true;
                continue;
            }
            break resp;
        };
        let status = response.status();
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            if !refreshed {
                return SegmentAttempt::AuthExpired;
            }
            return SegmentAttempt::Fatal(http::status_error(status));
        }
        if status.is_server_error() {
            return SegmentAttempt::Retryable(http::status_error(status));
        }
        if !status.is_success() {
            return SegmentAttempt::Fatal(http::status_error(status));
        }
        let mime = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream")
            .to_owned();
        let expected = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
        progress.send_replace((0, Instant::now()));

        // Drop `file` before `cleanup` so Windows releases the handle before unlinking.
        let mut cleanup = RemoveOnDrop(Some(part_path.clone()));
        let mut file = match tokio::fs::File::create(&part_path).await {
            Ok(file) => file,
            Err(err) => return SegmentAttempt::Fatal(err.into()),
        };
        let mut stream = response.into_body().into_data_stream();
        let mut length = 0u64;
        loop {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => return SegmentAttempt::Fatal(PluginError::cancelled()),
                item = stream.next() => match item.transpose() {
                    Ok(v) => v,
                    Err(_) => return SegmentAttempt::Retryable(PluginError::new("NETWORK", "离线分段读取中断")),
                },
            };
            let Some(chunk) = chunk else { break };
            if let Err(err) = file.write_all(&chunk).await {
                return SegmentAttempt::Fatal(err.into());
            }
            length = length.saturating_add(chunk.len() as u64);
            progress.send_replace((length, Instant::now()));
        }
        if length == 0 || expected.is_some_and(|exp| exp != length) {
            return SegmentAttempt::Retryable(PluginError::new("NETWORK", "离线分段长度不一致"));
        }
        if let Err(err) = file.sync_data().await {
            return SegmentAttempt::Fatal(err.into());
        }
        drop(file);
        cleanup.disarm();
        SegmentAttempt::Done(ArchiveFile { length, mime }, part_path)
    }

    #[allow(clippy::too_many_arguments)]
    async fn fetch_segment_hedged(
        &self,
        host: &Arc<PluginManager>,
        media: &DownloadMedia,
        slot: usize,
        origin_url: &str,
        session_url: Option<&str>,
        allow_stripe: bool,
        attempt: usize,
        cancel: &CancellationToken,
        refreshed: bool,
    ) -> SegmentAttempt {
        let started_at = Instant::now();
        let (p_tx, p_rx) = watch::channel((0u64, started_at));
        let (h_tx, _h_rx) = watch::channel((0u64, started_at));
        let p_cancel = cancel.child_token();
        let h_cancel = cancel.child_token();
        let p_part = self.archive_dir.join(format!("{slot}.part.{attempt}.a"));
        let h_part = self.archive_dir.join(format!("{slot}.part.{attempt}.b"));

        let primary = self.fetch_segment_once(
            host,
            media,
            origin_url,
            session_url,
            allow_stripe,
            p_part,
            &p_cancel,
            refreshed,
            &p_tx,
        );
        tokio::pin!(primary);
        let mut primary_err: Option<PluginError> = None;
        let mut hedge: Option<Pin<Box<dyn Future<Output = SegmentAttempt> + Send + '_>>> = None;
        let mut hedge_started = false;
        let mut hedge_err: Option<PluginError> = None;
        let sleep = tokio::time::sleep(Duration::from_millis(250));
        tokio::pin!(sleep);

        loop {
            if !hedge_started && primary_err.is_none() {
                let (bytes, last_at) = *p_rx.borrow();
                let stalled = last_at.elapsed() >= RESCUE_STALL_TIMEOUT;
                let avg_speed = self.speed_bytes_per_sec();
                let age = started_at.elapsed();
                let slow = age >= RESCUE_SLOW_MIN_AGE
                    && avg_speed >= RESCUE_SLOW_MIN_AVG
                    && {
                        let speed = (bytes as f64 / age.as_secs_f64()) as u64;
                        speed < RESCUE_SLOW_MAX_SPEED && speed.saturating_mul(4) < avg_speed
                    };
                if stalled || slow {
                    hedge = Some(Box::pin(self.fetch_segment_once(
                        host,
                        media,
                        origin_url,
                        session_url,
                        allow_stripe,
                        h_part.clone(),
                        &h_cancel,
                        refreshed,
                        &h_tx,
                    )));
                    hedge_started = true;
                }
            }

            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    p_cancel.cancel();
                    h_cancel.cancel();
                    return SegmentAttempt::Fatal(PluginError::cancelled());
                }
                res = &mut primary, if primary_err.is_none() => {
                    match res {
                        SegmentAttempt::Done(entry, path) => {
                            h_cancel.cancel();
                            drop(hedge);
                            return SegmentAttempt::Done(entry, path);
                        }
                        SegmentAttempt::AuthExpired => {
                            h_cancel.cancel();
                            drop(hedge);
                            return SegmentAttempt::AuthExpired;
                        }
                        SegmentAttempt::Fatal(err) => {
                            h_cancel.cancel();
                            drop(hedge);
                            return SegmentAttempt::Fatal(err);
                        }
                        SegmentAttempt::Retryable(err) => {
                            if hedge.is_some() {
                                primary_err = Some(err);
                            } else {
                                return SegmentAttempt::Retryable(hedge_err.take().unwrap_or(err));
                            }
                        }
                    }
                }
                res = async { hedge.as_mut().unwrap().await }, if hedge.is_some() => {
                    hedge = None;
                    match res {
                        SegmentAttempt::Done(entry, path) => {
                            p_cancel.cancel();
                            return SegmentAttempt::Done(entry, path);
                        }
                        SegmentAttempt::AuthExpired => {
                            p_cancel.cancel();
                            return SegmentAttempt::AuthExpired;
                        }
                        SegmentAttempt::Fatal(err) => {
                            p_cancel.cancel();
                            return SegmentAttempt::Fatal(err);
                        }
                        SegmentAttempt::Retryable(err) => {
                            if let Some(prev) = primary_err.take() {
                                return SegmentAttempt::Retryable(prev);
                            }
                            hedge_err = Some(err);
                        }
                    }
                }
                _ = &mut sleep, if !hedge_started && primary_err.is_none() => {
                    sleep.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(250));
                }
            }
        }
    }

    async fn download_slot(
        &self,
        host: &Arc<PluginManager>,
        slot: usize,
        origin_url: &str,
        session_url: Option<String>,
        allow_stripe: bool,
        cancel: &CancellationToken,
    ) -> Result<ArchiveFile> {
        let dest = self.archive_dir.join(slot.to_string());
        let part = self.archive_dir.join(format!("{slot}.part"));
        let seed = self.seed_bytes.lock().unwrap().remove(origin_url);
        let entry = if let Some((bytes, mime)) = seed {
            let mut file = tokio::fs::File::create(&part).await?;
            file.write_all(&bytes).await?;
            file.sync_data().await?;
            drop(file);
            tokio::fs::rename(&part, &dest).await?;
            ArchiveFile {
                length: bytes.len() as u64,
                mime,
            }
        } else {
            let mut refreshed = false;
            let mut retries = 0usize;
            loop {
                if cancel.is_cancelled() {
                    return Err(PluginError::cancelled());
                }
                let media = {
                    let cached = (!refreshed).then(|| self.media.lock().unwrap().clone()).flatten();
                    match cached {
                        Some(m) => m.with_cancel(cancel.clone()).with_streaming_flag(self.active_viewers.clone()),
                        None => {
                            let job = host.downloads.get(&self.job_id)?;
                            let restored = Box::pin(host.restore_download_media(
                                &job.source,
                                &host.downloads.torrent_metadata(&self.job_id),
                                job.track_selection.as_ref(),
                                cancel.clone(),
                            ))
                            .await?
                            .with_streaming_flag(self.active_viewers.clone());
                            *self.media.lock().unwrap() = Some(restored.clone());
                            restored
                        }
                    }
                };
                match self
                    .fetch_segment_hedged(
                        host,
                        &media,
                        slot,
                        origin_url,
                        session_url.as_deref(),
                        allow_stripe,
                        retries,
                        cancel,
                        refreshed,
                    )
                    .await
                {
                    SegmentAttempt::Done(entry, winner_part) => {
                        if let Err(err) = tokio::fs::rename(&winner_part, &dest).await {
                            let _ = tokio::fs::remove_file(&winner_part).await;
                            return Err(err.into());
                        }
                        break entry;
                    }
                    SegmentAttempt::AuthExpired => {
                        let job = host.downloads.get(&self.job_id)?;
                        if !refreshed && matches!(job.source, crate::media::DownloadSource::Plugin { .. }) {
                            refreshed = true;
                            continue;
                        }
                        return Err(http::status_error(StatusCode::FORBIDDEN));
                    }
                    SegmentAttempt::Fatal(err) => return Err(err),
                    SegmentAttempt::Retryable(err) => {
                        if cancel.is_cancelled() || err.code == "CANCELLED" {
                            return Err(PluginError::cancelled());
                        }
                        if retries >= SEGMENT_MAX_RETRIES {
                            return Err(err);
                        }
                        retries += 1;
                        let backoff = Duration::from_millis(150 * retries as u64);
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                            _ = tokio::time::sleep(backoff) => {}
                        }
                    }
                }
            }
        };
        let (done, total, total_bytes) = {
            let mut state = self.state.lock().unwrap();
            if let Some(s) = state.slots.get_mut(slot) {
                s.file = Some(entry.clone());
            }
            state.recount();
            (state.completed_media_slots, state.total_media_slots, state.total_bytes)
        };
        self.speed.lock().unwrap().record(entry.length);
        let _ = host.downloads.update(&self.job_id, |job| {
            job.item.bytes = total_bytes;
            job.item.completed_segments = Some(done);
            job.item.total_segments = Some(total);
        });
        Ok(entry)
    }

    pub(crate) fn serve_slot<'a>(
        self: &'a Arc<Self>,
        host: &'a Arc<PluginManager>,
        slot: usize,
        method: Method,
        incoming: &'a HeaderMap,
        cancel: CancellationToken,
    ) -> futures_util::future::BoxFuture<'a, Result<Response<Body>>> {
        Box::pin(async move {
        let viewer = ViewerGuard::acquire(&self.active_viewers);
        {
            let mut state = self.state.lock().unwrap();
            if slot > 0 && state.slots.get(slot).is_some_and(|s| s.kind == "bytes") {
                state.priority_slot = (slot + 1).min(state.slots.len());
            }
        }
        let entry = self.ensure_slot(host, slot, &cancel).await?;
        let file = fs::File::open(self.archive_dir.join(slot.to_string()))?;
        if file.metadata()?.len() != entry.length {
            return Err(PluginError::invalid("离线资源长度不一致"));
        }
        let permit = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            value = crate::media::MEDIA_TRANSFERS.clone().acquire_owned() => value.map_err(|_| PluginError::cancelled())?,
        };
        let mut media = FileMedia::saved(file, "离线媒体".into(), entry.length);
        media.mime = Some(entry.mime);
        let response = LocalMedia::File(media).response(method, incoming, cancel, permit);
        let (parts, body) = response.into_parts();
        let wrapped = body.into_data_stream().map(move |chunk| {
            let _keep = &viewer;
            chunk
        });
        Ok(Response::from_parts(parts, Body::from_stream(wrapped)))
        })
    }
}
