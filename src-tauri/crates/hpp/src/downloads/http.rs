use super::{
    stream::{ProgressiveHandle, WriteOutcome, FIRST_CHUNK},
    Downloads, Job,
};
use crate::{media::{content_range, DownloadMedia}, PluginError, PluginManager, Result};
use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, Response, StatusCode},
};
use futures_util::StreamExt;
use std::sync::Arc;
use tokio::{
    fs::{File, OpenOptions},
    io::{AsyncSeekExt, AsyncWriteExt},
};
use tokio_util::sync::CancellationToken;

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
    host.downloads.update(&handle.job_id, |job| {
        job.item.bytes = 0;
        job.item.total_bytes = expected;
        job.etag = None;
        job.checkpoint_uri = None;
        job.ranges.clear();
    })?;
    let mut body = response.into_body().into_data_stream();
    let mut offset = 0u64;
    let mut published = 0u64;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            response = body.next() => response.transpose().map_err(|_| PluginError::new("NETWORK", "下载连接已中断"))?,
        };
        let Some(chunk) = chunk else { break };
        let next = offset.saturating_add(chunk.len() as u64);
        let sync = next >= published + FIRST_CHUNK;
        let outcome = handle
            .write_range(gen, offset, &chunk, expected, None, None, None, accepts_ranges, sync)
            .await?;
        offset = next;
        if sync {
            handle.persist_checkpoint(host, &outcome).await?;
            published = offset;
        }
    }
    if offset == 0 || expected.is_some_and(|total| total != offset) {
        return Err(PluginError::new("NETWORK", "下载长度与响应不一致"));
    }
    let outcome = handle
        .write_range(gen, offset, &[], Some(offset), None, None, None, accepts_ranges, true)
        .await?;
    handle.persist_checkpoint(host, &outcome).await?;
    Ok(())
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
        downloads.update(&job.item.id, |job| {
            job.item.bytes = 0;
            job.item.total_bytes = None;
            job.etag = None;
            job.checkpoint_uri = None;
            job.ranges.clear();
        })?;
    }
    handle.set_media(Some(media.clone()));
    handle.mark_running();

    let mut restarted = false;
    loop {
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let next = handle.next_download_range();
        let Some((start, end_exclusive)) = next else {
            let (done, in_flight) = {
                let state = handle.state.lock().unwrap();
                let complete = state
                    .total
                    .is_some_and(|total| state.ranges.is_complete(total));
                (complete, !state.ranges.is_empty())
            };
            if done {
                return Ok(());
            }
            if !in_flight {
                // Another task (e.g. player on-demand fetch) currently owns the only gap.
                let notified = handle.notify.notified();
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                    _ = notified => continue,
                }
            }
            let notified = handle.notify.notified();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                _ = notified => continue,
            }
        };
        let end = end_exclusive.saturating_sub(1);
        let _flight = handle.register_in_flight(start, end_exclusive);
        let (gen, saved_etag, saved_total, saved_uri) = {
            let state = handle.state.lock().unwrap();
            (
                state.generation,
                state.etag.clone(),
                state.total,
                state.checkpoint_uri.clone(),
            )
        };
        let mut request = HeaderMap::new();
        request.insert(
            header::RANGE,
            format!("bytes={start}-{end}").parse().unwrap(),
        );
        if let Some(etag) = &saved_etag {
            request.insert(header::IF_RANGE, etag.parse().unwrap());
        }
        let response = media.request(host, request).await?;
        if response.status() == StatusCode::OK {
            return write_complete(host, &handle, response, cancel).await;
        }
        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE && start > 0 && !restarted {
            drop(_flight);
            handle.reset_file().await?;
            downloads.update(&job.item.id, |job| {
                job.item.bytes = 0;
                job.item.total_bytes = None;
                job.etag = None;
                job.checkpoint_uri = None;
                job.ranges.clear();
            })?;
            restarted = true;
            continue;
        }
        if response.status() != StatusCode::PARTIAL_CONTENT {
            return Err(status_error(response.status()));
        }
        let (offset, last, total) = response
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|value| content_range(value.to_str().ok()?))
            .filter(|(offset, last, _)| *offset == start && *last <= end)
            .ok_or_else(|| PluginError::new("NETWORK", "下载服务器返回了无效的字节范围"))?;
        let etag = strong_etag(response.headers()).map(str::to_owned);
        let checkpoint_uri = response
            .extensions()
            .get::<url::Url>()
            .map(|uri| crate::disk_cache::digest(uri.as_str()))
            .ok_or_else(|| PluginError::internal("媒体响应缺少资源地址"))?;
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let has_existing = saved_total.is_some();
        if has_existing
            && (etag != saved_etag
                || Some(total) != saved_total
                || saved_uri.as_deref() != Some(checkpoint_uri.as_str()))
        {
            if restarted {
                return Err(PluginError::new("NETWORK", "下载期间媒体内容持续变化"));
            }
            drop(_flight);
            handle.reset_file().await?;
            downloads.update(&job.item.id, |job| {
                job.item.bytes = 0;
                job.item.total_bytes = None;
                job.etag = None;
                job.checkpoint_uri = None;
                job.ranges.clear();
            })?;
            restarted = true;
            continue;
        }
        if etag.is_none() && last + 1 < total {
            drop(response);
            let whole = media.request(host, HeaderMap::new()).await?;
            return write_complete(host, &handle, whole, cancel).await;
        }
        let expected_len = (last - offset + 1) as usize;
        if expected_len as u64 <= FIRST_CHUNK {
            let chunk = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                body = to_bytes(response.into_body(), expected_len) => body.map_err(|_| PluginError::new("NETWORK", "下载字节范围读取失败"))?,
            };
            if chunk.len() != expected_len {
                return Err(PluginError::new("NETWORK", "下载长度与字节范围不一致"));
            }
            let outcome = handle
                .write_range(
                    gen,
                    offset,
                    &chunk,
                    Some(total),
                    etag,
                    Some(checkpoint_uri),
                    content_type,
                    Some(true),
                    true,
                )
                .await?;
            if matches!(outcome, WriteOutcome::EntityMismatch) {
                if restarted {
                    return Err(PluginError::new("NETWORK", "下载期间媒体内容持续变化"));
                }
                drop(_flight);
                handle.reset_file().await?;
                restarted = true;
                continue;
            }
            handle.persist_checkpoint(host, &outcome).await?;
        } else {
            let mut body = response.into_body().into_data_stream();
            let mut cursor = offset;
            let mut written = 0u64;
            let mut published = 0u64;
            let mut mismatch = false;
            while let Some(chunk) = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                item = body.next() => item.transpose().map_err(|_| PluginError::new("NETWORK", "下载字节范围读取失败"))?,
            } {
                let next_written = written.saturating_add(chunk.len() as u64);
                let sync = next_written >= published + FIRST_CHUNK || next_written == expected_len as u64;
                let outcome = handle
                    .write_range(
                        gen,
                        cursor,
                        &chunk,
                        Some(total),
                        etag.clone(),
                        Some(checkpoint_uri.clone()),
                        content_type.clone(),
                        Some(true),
                        sync,
                    )
                    .await?;
                if matches!(outcome, WriteOutcome::EntityMismatch) {
                    mismatch = true;
                    break;
                }
                cursor = cursor.saturating_add(chunk.len() as u64);
                written = next_written;
                if sync {
                    handle.persist_checkpoint(host, &outcome).await?;
                    published = written;
                }
            }
            if mismatch {
                if restarted {
                    return Err(PluginError::new("NETWORK", "下载期间媒体内容持续变化"));
                }
                drop(_flight);
                handle.reset_file().await?;
                restarted = true;
                continue;
            }
            if written != expected_len as u64 {
                return Err(PluginError::new("NETWORK", "下载长度与字节范围不一致"));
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
