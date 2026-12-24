use super::{
    stream::{
        InFlightGuard, ProgressiveHandle, WriteOutcome, FIRST_CHUNK, LARGE_FILE_THRESHOLD,
        LARGE_RANGE_CHUNK, RANGE_CHUNK, STREAM_WRITE_SLICE,
    },
    Downloads, Job,
};
use crate::{
    media::{content_range, DownloadMedia},
    PluginError, PluginManager, Result,
};
use axum::{
    body::Body,
    http::{header, HeaderMap, Response, StatusCode},
};
use futures_util::StreamExt;
use std::{sync::Arc, time::Duration};
use tokio::{
    fs::{File, OpenOptions},
    io::{AsyncSeekExt, AsyncWriteExt},
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

const DEFAULT_RANGE_CONCURRENCY: usize = 4;
const STREAMING_RANGE_CONCURRENCY: usize = 6;
const MAX_ACTIVE_RESCUES: usize = 2;
const RESCUE_POLL_INTERVAL: Duration = Duration::from_millis(250);

pub(super) fn strong_etag(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::ETAG)?
        .to_str()
        .ok()
        .filter(|tag| tag.len() >= 2 && tag.starts_with('"') && tag.ends_with('"'))
}

pub(super) fn status_error(status: StatusCode) -> PluginError {
    PluginError::new(
        if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
            "AUTH_EXPIRED"
        } else {
            "NETWORK"
        },
        format!("下载服务器返回 HTTP {}", status.as_u16()),
    )
}

async fn reset(downloads: &Downloads, job: &Job, file: &mut File) -> Result<Job> {
    file.set_len(0).await?;
    file.rewind().await?;
    downloads.update(&job.item.id, |job| {
        job.item.bytes = 0;
        job.item.total_bytes = None;
        job.etag = None;
        job.checkpoint_uri = None;
        job.ranges.clear();
    })
}

fn clear_job_checkpoint(downloads: &Downloads, job_id: &str) -> Result<()> {
    downloads.update(job_id, |job| {
        job.item.bytes = 0;
        job.item.total_bytes = None;
        job.etag = None;
        job.checkpoint_uri = None;
        job.ranges.clear();
    })?;
    Ok(())
}

async fn write_complete(
    host: &PluginManager,
    handle: &Arc<ProgressiveHandle>,
    response: Response<Body>,
    cancel: &CancellationToken,
) -> Result<()> {
    if response.status() != StatusCode::OK {
        return Err(status_error(response.status()));
    }
    let gen = handle.reset_file().await?;
    let expected = response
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
        let mut state = handle.state.lock().unwrap();
        state.sequential_only = true;
        state.total = expected;
        if content_type.is_some() {
            state.content_type = content_type;
        }
        if accepts_ranges.is_some() {
            state.accepts_ranges = accepts_ranges;
        }
    }
    handle.notify.notify_waiters();
    clear_job_checkpoint(&host.downloads, &handle.job_id)?;
    host.downloads.update(&handle.job_id, |job| {
        job.item.total_bytes = expected;
    })?;
    let mut body = response.into_body().into_data_stream();
    let mut offset = 0u64;
    let mut first_synced = false;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = handle.sync_checkpoint(host, true).await;
                return Err(PluginError::cancelled());
            }
            response = body.next() => response.transpose().map_err(|_| PluginError::new("NETWORK", "下载连接已中断"))?,
        };
        let Some(chunk) = chunk else { break };
        for slice in chunk.chunks(STREAM_WRITE_SLICE) {
            let outcome = handle
                .write_range(gen, offset, slice, expected, None, None, None, accepts_ranges, false)
                .await?;
            if matches!(outcome, WriteOutcome::EntityMismatch) {
                return Err(PluginError::new("UPSTREAM_CHANGED", "下载期间媒体内容已变化"));
            }
            offset = offset.saturating_add(slice.len() as u64);
        }
        if !first_synced && offset >= FIRST_CHUNK {
            handle.sync_checkpoint(host, true).await?;
            first_synced = true;
        } else {
            handle.sync_checkpoint(host, false).await?;
        }
    }
    if offset == 0 || expected.is_some_and(|total| total != offset) {
        let _ = handle.sync_checkpoint(host, true).await;
        return Err(PluginError::new("NETWORK", "下载长度与响应不一致"));
    }
    let outcome = handle
        .write_range(gen, offset, &[], Some(offset), None, None, None, accepts_ranges, false)
        .await?;
    if matches!(outcome, WriteOutcome::EntityMismatch) {
        return Err(PluginError::new("UPSTREAM_CHANGED", "下载期间媒体内容已变化"));
    }
    handle.sync_checkpoint(host, true).await?;
    Ok(())
}

enum WorkerOutcome {
    Done,
    Cancelled,
    FullResponse(Response<Body>),
    NeedsFullFallback,
    RangeNotSatisfiable,
    EntityMismatch,
    Error(PluginError),
}

#[allow(clippy::too_many_arguments)]
async fn fetch_chunk_worker(
    host: Arc<PluginManager>,
    media: DownloadMedia,
    handle: Arc<ProgressiveHandle>,
    start: u64,
    end_exclusive: u64,
    flight: InFlightGuard,
    flight_cancel: CancellationToken,
    gen: u64,
    saved_etag: Option<String>,
    saved_total: Option<u64>,
    saved_uri: Option<String>,
    victim_id: Option<u64>,
    allow_stripe: bool,
) -> WorkerOutcome {
    let _flight = flight;
    if flight_cancel.is_cancelled() {
        return WorkerOutcome::Cancelled;
    }
    let end = end_exclusive.saturating_sub(1);
    let mut request = HeaderMap::new();
    request.insert(
        header::RANGE,
        format!("bytes={start}-{end}").parse().unwrap(),
    );
    if let Some(etag) = &saved_etag {
        request.insert(header::IF_RANGE, etag.parse().unwrap());
    }
    let mut use_stripe = allow_stripe && media.multi_node_allowed();
    let mut retried_single = false;
    loop {
        let stripe_slot = (use_stripe && media.multi_node_allowed()).then(|| media.next_stripe_slot());
        let response = match media
            .clone()
            .with_cancel(flight_cancel.clone())
            .request_resource_striped(&host, None, request.clone(), stripe_slot)
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                return if flight_cancel.is_cancelled() || err.code == "CANCELLED" {
                    WorkerOutcome::Cancelled
                } else {
                    WorkerOutcome::Error(err)
                };
            }
        };
        let was_striped = response
            .extensions()
            .get::<crate::network::StripedEgress>()
            .is_some();
        let status = response.status();
        if was_striped
            && !retried_single
            && matches!(
                status,
                StatusCode::UNAUTHORIZED
                    | StatusCode::FORBIDDEN
                    | StatusCode::GONE
                    | StatusCode::PRECONDITION_FAILED
                    | StatusCode::RANGE_NOT_SATISFIABLE
            )
        {
            media.disable_multi_node();
            use_stripe = false;
            retried_single = true;
            continue;
        }
        if status == StatusCode::OK {
            return WorkerOutcome::FullResponse(response);
        }
        if status == StatusCode::RANGE_NOT_SATISFIABLE && start > 0 {
            return WorkerOutcome::RangeNotSatisfiable;
        }
        if status != StatusCode::PARTIAL_CONTENT {
            return WorkerOutcome::Error(status_error(status));
        }
        let Some((offset, last, total)) = response
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|value| content_range(value.to_str().ok()?))
            .filter(|(offset, last, _)| *offset == start && *last <= end)
        else {
            return WorkerOutcome::Error(PluginError::new("NETWORK", "下载服务器返回了无效的字节范围"));
        };
        let etag = strong_etag(response.headers()).map(str::to_owned);
        let Some(checkpoint_uri) = response
            .extensions()
            .get::<url::Url>()
            .map(|uri| crate::disk_cache::digest(uri.as_str()))
        else {
            return WorkerOutcome::Error(PluginError::internal("媒体响应缺少资源地址"));
        };
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        if saved_total.is_some()
            && (etag != saved_etag
                || Some(total) != saved_total
                || saved_uri.as_deref() != Some(checkpoint_uri.as_str()))
        {
            if was_striped && !retried_single {
                media.disable_multi_node();
                use_stripe = false;
                retried_single = true;
                continue;
            }
            return WorkerOutcome::EntityMismatch;
        }
        if etag.is_none() && last + 1 < total {
            return WorkerOutcome::NeedsFullFallback;
        }
        let expected_len = last - offset + 1;
        match handle
            .stream_partial_body(
                &host,
                gen,
                offset,
                expected_len,
                total,
                etag,
                Some(checkpoint_uri),
                content_type,
                response.into_body(),
                &_flight,
                &flight_cancel,
                victim_id,
            )
            .await
        {
            Ok(true) => return WorkerOutcome::Done,
            Ok(false) => {
                if was_striped && !retried_single {
                    media.disable_multi_node();
                    use_stripe = false;
                    retried_single = true;
                    continue;
                }
                return WorkerOutcome::EntityMismatch;
            }
            Err(err) if flight_cancel.is_cancelled() || err.code == "CANCELLED" => {
                return WorkerOutcome::Cancelled;
            }
            Err(err) => return WorkerOutcome::Error(err),
        }
    }
}

async fn drain_workers(
    join_set: &mut JoinSet<(bool, WorkerOutcome)>,
    round_cancel: &CancellationToken,
) {
    round_cancel.cancel();
    while join_set.join_next().await.is_some() {}
}

pub(super) async fn transfer(
    host: &Arc<PluginManager>,
    job: Job,
    media: DownloadMedia,
    handle: Arc<ProgressiveHandle>,
    cancel: &CancellationToken,
) -> Result<()> {
    let downloads = &host.downloads;
    let path = downloads.payload(&job.item.id);
    tokio::fs::create_dir_all(path.parent().unwrap()).await?;
    let disk_len = tokio::fs::metadata(&path).await.map(|m| m.len()).unwrap_or(0);
    let invalid_checkpoint = {
        let state = handle.state.lock().unwrap();
        let max_end = state.ranges.max_end();
        disk_len < max_end
            || (!state.ranges.is_empty()
                && (state.etag.is_none() || state.checkpoint_uri.is_none()))
    };
    if invalid_checkpoint {
        handle.reset_file().await?;
        clear_job_checkpoint(downloads, &job.item.id)?;
    }
    handle.set_media(Some(media.clone()));
    handle.mark_running();

    let mut restarted = false;
    loop {
        if cancel.is_cancelled() {
            let _ = handle.sync_checkpoint(host, true).await;
            return Err(PluginError::cancelled());
        }
        let (total, has_etag, sequential_only, complete) = {
            let state = handle.state.lock().unwrap();
            let complete = state
                .total
                .is_some_and(|total| state.ranges.is_complete(total));
            (
                state.total,
                state.etag.is_some(),
                state.sequential_only,
                complete,
            )
        };
        if complete {
            handle.sync_checkpoint(host, true).await?;
            return Ok(());
        }
        if sequential_only || (total.is_some() && !has_etag) {
            let whole = media
                .clone()
                .with_cancel(cancel.clone())
                .request(host, HeaderMap::new())
                .await?;
            return write_complete(host, &handle, whole, cancel).await;
        }

        // Phase 1 bootstrap: probe 0..(FIRST_CHUNK - 1) with a single request while total is unknown.
        let Some(total) = total else {
            let round_cancel = cancel.child_token();
            let Some((start, end_exclusive, flight, flight_cancel)) =
                handle.claim_next_download_range(FIRST_CHUNK, &round_cancel)
            else {
                let notified = handle.notify.notified();
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        let _ = handle.sync_checkpoint(host, true).await;
                        return Err(PluginError::cancelled());
                    }
                    _ = notified => continue,
                }
            };
            let (gen, saved_etag, saved_total, saved_uri) = {
                let state = handle.state.lock().unwrap();
                (
                    state.generation,
                    state.etag.clone(),
                    state.total,
                    state.checkpoint_uri.clone(),
                )
            };
            match fetch_chunk_worker(
                host.clone(),
                media.clone(),
                handle.clone(),
                start,
                end_exclusive,
                flight,
                flight_cancel,
                gen,
                saved_etag,
                saved_total,
                saved_uri,
                None,
                false,
            )
            .await
            {
                WorkerOutcome::Done => continue,
                WorkerOutcome::Cancelled => {
                    if cancel.is_cancelled() {
                        let _ = handle.sync_checkpoint(host, true).await;
                        return Err(PluginError::cancelled());
                    }
                    continue;
                }
                WorkerOutcome::FullResponse(response) => {
                    return write_complete(host, &handle, response, cancel).await;
                }
                WorkerOutcome::NeedsFullFallback => {
                    let whole = media
                        .clone()
                        .with_cancel(cancel.clone())
                        .request(host, HeaderMap::new())
                        .await?;
                    return write_complete(host, &handle, whole, cancel).await;
                }
                WorkerOutcome::RangeNotSatisfiable | WorkerOutcome::EntityMismatch => {
                    if restarted {
                        return Err(PluginError::new("NETWORK", "下载期间媒体内容持续变化"));
                    }
                    handle.reset_file().await?;
                    clear_job_checkpoint(downloads, &job.item.id)?;
                    restarted = true;
                    continue;
                }
                WorkerOutcome::Error(err) => {
                    let _ = handle.sync_checkpoint(host, true).await;
                    return Err(err);
                }
            }
        };

        // Phase 2: concurrent Range workers with atomic claiming and slow-chunk rescue.
        let chunk_size = if total >= LARGE_FILE_THRESHOLD {
            LARGE_RANGE_CHUNK
        } else {
            RANGE_CHUNK
        };
        let round_cancel = cancel.child_token();
        let mut join_set: JoinSet<(bool, WorkerOutcome)> = JoinSet::new();
        let mut active_rescues = 0usize;

        loop {
            if cancel.is_cancelled() {
                drain_workers(&mut join_set, &round_cancel).await;
                let _ = handle.sync_checkpoint(host, true).await;
                return Err(PluginError::cancelled());
            }
            let (complete, switched_sequential) = {
                let state = handle.state.lock().unwrap();
                let complete = state
                    .total
                    .is_some_and(|t| state.ranges.is_complete(t));
                (complete, state.sequential_only || state.etag.is_none())
            };
            if switched_sequential {
                drain_workers(&mut join_set, &round_cancel).await;
                break;
            }
            if complete && join_set.is_empty() {
                handle.sync_checkpoint(host, true).await?;
                return Ok(());
            }

            let accel = host.stream_acceleration_enabled();
            let target_concurrency = if !accel {
                1
            } else if handle.is_streaming() {
                STREAMING_RANGE_CONCURRENCY
            } else {
                DEFAULT_RANGE_CONCURRENCY
            };
            while !complete && join_set.len().saturating_sub(active_rescues) < target_concurrency {
                let Some((start, end_exclusive, flight, flight_cancel)) =
                    handle.claim_next_download_range(chunk_size, &round_cancel)
                else {
                    break;
                };
                let (gen, saved_etag, saved_total, saved_uri) = {
                    let state = handle.state.lock().unwrap();
                    (
                        state.generation,
                        state.etag.clone(),
                        state.total,
                        state.checkpoint_uri.clone(),
                    )
                };
                let host = host.clone();
                let media = media.clone();
                let handle = handle.clone();
                join_set.spawn(async move {
                    let outcome = fetch_chunk_worker(
                        host,
                        media,
                        handle,
                        start,
                        end_exclusive,
                        flight,
                        flight_cancel,
                        gen,
                        saved_etag,
                        saved_total,
                        saved_uri,
                        None,
                        true,
                    )
                    .await;
                    (false, outcome)
                });
            }

            while accel && !complete && active_rescues < MAX_ACTIVE_RESCUES {
                let Some((victim_id, _victim_cancel, resume_start, end_exclusive, flight, rescue_cancel)) =
                    handle.find_rescue_range(&round_cancel)
                else {
                    break;
                };
                let (gen, saved_etag, saved_total, saved_uri) = {
                    let state = handle.state.lock().unwrap();
                    (
                        state.generation,
                        state.etag.clone(),
                        state.total,
                        state.checkpoint_uri.clone(),
                    )
                };
                active_rescues += 1;
                let host = host.clone();
                let media = media.clone();
                let handle = handle.clone();
                join_set.spawn(async move {
                    let outcome = fetch_chunk_worker(
                        host,
                        media,
                        handle,
                        resume_start,
                        end_exclusive,
                        flight,
                        rescue_cancel,
                        gen,
                        saved_etag,
                        saved_total,
                        saved_uri,
                        Some(victim_id),
                        true,
                    )
                    .await;
                    (true, outcome)
                });
            }

            if join_set.is_empty() {
                if complete {
                    handle.sync_checkpoint(host, true).await?;
                    return Ok(());
                }
                let notified = handle.notify.notified();
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        let _ = handle.sync_checkpoint(host, true).await;
                        return Err(PluginError::cancelled());
                    }
                    _ = notified => continue,
                }
            }

            let joined = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    drain_workers(&mut join_set, &round_cancel).await;
                    let _ = handle.sync_checkpoint(host, true).await;
                    return Err(PluginError::cancelled());
                }
                next = join_set.join_next() => next,
                _ = tokio::time::sleep(RESCUE_POLL_INTERVAL) => continue,
            };
            let Some(joined) = joined else {
                continue;
            };
            let (is_rescue, outcome) = match joined {
                Ok(pair) => pair,
                Err(_) => {
                    drain_workers(&mut join_set, &round_cancel).await;
                    let _ = handle.sync_checkpoint(host, true).await;
                    return Err(PluginError::internal("下载任务意外中断"));
                }
            };
            if is_rescue {
                active_rescues = active_rescues.saturating_sub(1);
            }
            match outcome {
                WorkerOutcome::Done | WorkerOutcome::Cancelled => continue,
                WorkerOutcome::FullResponse(response) => {
                    drain_workers(&mut join_set, &round_cancel).await;
                    return write_complete(host, &handle, response, cancel).await;
                }
                WorkerOutcome::NeedsFullFallback => {
                    drain_workers(&mut join_set, &round_cancel).await;
                    let whole = media
                        .clone()
                        .with_cancel(cancel.clone())
                        .request(host, HeaderMap::new())
                        .await?;
                    return write_complete(host, &handle, whole, cancel).await;
                }
                WorkerOutcome::RangeNotSatisfiable | WorkerOutcome::EntityMismatch => {
                    drain_workers(&mut join_set, &round_cancel).await;
                    if restarted {
                        return Err(PluginError::new("NETWORK", "下载期间媒体内容持续变化"));
                    }
                    handle.reset_file().await?;
                    clear_job_checkpoint(downloads, &job.item.id)?;
                    restarted = true;
                    break;
                }
                WorkerOutcome::Error(err) => {
                    drain_workers(&mut join_set, &round_cancel).await;
                    let _ = handle.sync_checkpoint(host, true).await;
                    return Err(err);
                }
            }
        }
    }
}

pub(super) async fn copy_file(
    host: &Arc<PluginManager>,
    mut job: Job,
    media: &DownloadMedia,
    total: u64,
) -> Result<()> {
    let downloads = &host.downloads;
    let path = downloads.payload(&job.item.id);
    tokio::fs::create_dir_all(path.parent().unwrap()).await?;
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .await?;
    let signature = media.file_signature()?;
    if file.metadata().await?.len() < job.item.bytes
        || job.etag.as_deref() != Some(signature.as_str())
        || job.item.total_bytes != Some(total)
    {
        job = reset(downloads, &job, &mut file).await?;
    } else {
        file.set_len(job.item.bytes).await?;
        file.seek(std::io::SeekFrom::Start(job.item.bytes)).await?;
    }
    while job.item.bytes < total {
        let start = job.item.bytes;
        let size = (total - start).min(FIRST_CHUNK) as usize;
        let bytes = media.read_file(host, start, size).await?;
        file.write_all(&bytes).await?;
        file.sync_data().await?;
        job = downloads.update(&job.item.id, |job| {
            job.item.bytes = start + size as u64;
            job.item.total_bytes = Some(total);
            job.etag = Some(signature.clone());
        })?;
    }
    if media.file_signature()? != signature {
        return Err(PluginError::new("UPSTREAM_CHANGED", "复制期间源文件已变化"));
    }
    Ok(())
}
