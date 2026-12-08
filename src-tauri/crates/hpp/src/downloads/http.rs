use super::*;
use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, Response, StatusCode},
};
use futures_util::StreamExt;
use tokio::{
    fs::{File, OpenOptions},
    io::{AsyncSeekExt, AsyncWriteExt},
};

const CHUNK: u64 = 256 * 1024;

fn strong_etag(headers: &HeaderMap) -> Option<&str> {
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
    })
}

async fn write_complete(
    downloads: &Downloads,
    job: &Job,
    file: &mut File,
    response: Response<Body>,
    cancel: &CancellationToken,
) -> Result<()> {
    if response.status() != StatusCode::OK {
        return Err(status_error(response.status()));
    }
    reset(downloads, job, file).await?;
    let expected = response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    let mut body = response.into_body().into_data_stream();
    let mut offset = 0;
    let mut published = 0;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            response = body.next() => response.transpose().map_err(|_| PluginError::new("NETWORK", "下载连接已中断"))?,
        };
        let Some(chunk) = chunk else { break };
        file.write_all(&chunk).await?;
        offset += chunk.len() as u64;
        if offset >= published + CHUNK {
            file.sync_data().await?;
            downloads.update(&job.item.id, |job| {
                job.item.bytes = offset;
                job.item.total_bytes = expected;
            })?;
            published = offset;
        }
    }
    if offset == 0 || expected.is_some_and(|total| total != offset) {
        return Err(PluginError::new("NETWORK", "下载长度与响应不一致"));
    }
    file.sync_data().await?;
    downloads.update(&job.item.id, |job| {
        job.item.bytes = offset;
        job.item.total_bytes = Some(offset);
    })?;
    Ok(())
}

pub(super) async fn transfer(
    host: &Arc<PluginManager>,
    mut job: Job,
    media: DownloadMedia,
    cancel: &CancellationToken,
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
    let length = file.metadata().await?.len();
    if length < job.item.bytes || (job.item.bytes > 0 && (job.etag.is_none() || job.checkpoint_uri.is_none())) {
        job = reset(downloads, &job, &mut file).await?;
    } else {
        file.set_len(job.item.bytes).await?;
        file.seek(std::io::SeekFrom::Start(job.item.bytes)).await?;
    }
    let mut restarted = false;
    while job.item.total_bytes != Some(job.item.bytes) {
        let start = job.item.bytes;
        let end = start.saturating_add(CHUNK - 1);
        let mut request = HeaderMap::new();
        request.insert(
            header::RANGE,
            format!("bytes={start}-{end}").parse().unwrap(),
        );
        if let Some(etag) = &job.etag {
            request.insert(header::IF_RANGE, etag.parse().unwrap());
        }
        let response = media.request(host, request).await?;
        if response.status() == StatusCode::OK {
            return write_complete(downloads, &job, &mut file, response, cancel).await;
        }
        if response.status() == StatusCode::RANGE_NOT_SATISFIABLE && start > 0 && !restarted {
            job = reset(downloads, &job, &mut file).await?;
            restarted = true;
            continue;
        }
        if response.status() != StatusCode::PARTIAL_CONTENT {
            return Err(status_error(response.status()));
        }
        let (offset, last, total) = response
            .headers()
            .get(header::CONTENT_RANGE)
            .and_then(|value| crate::media::content_range(value.to_str().ok()?))
            .filter(|(offset, last, _)| *offset == start && *last <= end)
            .ok_or_else(|| PluginError::new("NETWORK", "下载服务器返回了无效的字节范围"))?;
        let etag = strong_etag(response.headers()).map(str::to_owned);
        let checkpoint_uri = response.extensions().get::<url::Url>()
            .map(|uri| crate::disk_cache::digest(uri.as_str()))
            .ok_or_else(|| PluginError::internal("媒体响应缺少资源地址"))?;
        if start > 0 && (etag != job.etag || Some(total) != job.item.total_bytes
            || job.checkpoint_uri.as_deref() != Some(checkpoint_uri.as_str()))
        {
            if restarted {
                return Err(PluginError::new("NETWORK", "下载期间媒体内容持续变化"));
            }
            job = reset(downloads, &job, &mut file).await?;
            restarted = true;
            continue;
        }
        if etag.is_none() && last + 1 < total {
            drop(response);
            let whole = media.request(host, HeaderMap::new()).await?;
            return write_complete(downloads, &job, &mut file, whole, cancel).await;
        }
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            body = to_bytes(response.into_body(), CHUNK as usize) => body.map_err(|_| PluginError::new("NETWORK", "下载字节范围读取失败"))?,
        };
        if chunk.len() as u64 != last - offset + 1 {
            return Err(PluginError::new("NETWORK", "下载长度与字节范围不一致"));
        }
        file.write_all(&chunk).await?;
        file.sync_data().await?;
        job = downloads.update(&job.item.id, |job| {
            job.item.bytes = last + 1;
            job.item.total_bytes = Some(total);
            job.etag = etag;
            job.checkpoint_uri = Some(checkpoint_uri);
        })?;
    }
    Ok(())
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
        let size = (total - start).min(CHUNK) as usize;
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
