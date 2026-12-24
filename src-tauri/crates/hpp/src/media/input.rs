use super::{
    torrent::{LocalMedia, TorrentInput, METAINFO_LIMIT},
    MediaSessions, PreparedMedia, Session,
};
use crate::{m3u, network::Queue, PluginError, PluginManager, Result};
use reqwest::{
    header::{HeaderMap, CONTENT_TYPE, RANGE},
    Method,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    sync::{atomic::{AtomicBool, AtomicU64}, Arc, Mutex},
};
use tokio_util::sync::CancellationToken;

const INPUT_PREFIX: usize = 64 * 1024;
const MAX_COPY: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone)]
pub(crate) struct FileMedia {
    file: Arc<Mutex<File>>,
    pub name: String,
    pub length: u64,
    pub(crate) mime: Option<String>,
    pub(super) source_path: Option<String>,
}

impl FileMedia {
    pub(super) fn signature(&self) -> io::Result<String> {
        let info = self.file.lock().unwrap().metadata()?;
        let modified = info.modified().ok().and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|time| time.as_nanos());
        Ok(format!("{:?}:{}", modified, info.len()))
    }

    pub(crate) fn saved(file: File, name: String, length: u64) -> Self {
        Self { file: Arc::new(Mutex::new(file)), name, length, mime: None, source_path: None }
    }

    pub async fn read(
        &self,
        offset: u64,
        size: usize,
        cancel: CancellationToken,
    ) -> io::Result<Vec<u8>> {
        let file = self.file.clone();
        let bytes = tokio::task::spawn_blocking(move || {
            let mut file = file.lock().unwrap();
            file.seek(SeekFrom::Start(offset))?;
            let mut bytes = vec![0; size];
            file.read_exact(&mut bytes)?;
            Ok(bytes)
        });
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(io::Error::from(io::ErrorKind::Interrupted)),
            result = bytes => result.map_err(io::Error::other)?,
        }
    }
}

enum PickedMedia {
    Torrent(Vec<u8>),
    Video(FileMedia, String),
}

fn classify_file(
    mut file: File,
    mut name: String,
    cancel: &CancellationToken,
) -> Result<PickedMedia> {
    let length = match file.seek(SeekFrom::End(0)) {
        Ok(length) => length,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotSeekable | io::ErrorKind::Unsupported
            ) =>
        {
            let mut temporary = tempfile::tempfile()?;
            let mut copied = 0u64;
            let mut buffer = vec![0u8; INPUT_PREFIX];
            loop {
                if cancel.is_cancelled() {
                    return Err(PluginError::cancelled());
                }
                let size = file.read(&mut buffer)?;
                if size == 0 {
                    break;
                }
                copied += size as u64;
                if copied > MAX_COPY {
                    return Err(PluginError::new(
                        "STORAGE_FULL",
                        "无法随机读取的文件超过 2 GiB",
                    ));
                }
                temporary.write_all(&buffer[..size])?;
            }
            file = temporary;
            copied
        }
        Err(error) => return Err(error.into()),
    };
    file.seek(SeekFrom::Start(0))?;
    let mut prefix = Vec::new();
    (&mut file)
        .take(INPUT_PREFIX as u64)
        .read_to_end(&mut prefix)?;
    if name.to_ascii_lowercase().ends_with(".torrent") || prefix.starts_with(b"d") {
        if length > METAINFO_LIMIT as u64 {
            return Err(PluginError::invalid("种子文件超过 4 MiB"));
        }
        file.take((METAINFO_LIMIT + 1 - prefix.len()) as u64)
            .read_to_end(&mut prefix)?;
        if prefix.len() > METAINFO_LIMIT {
            return Err(PluginError::invalid("种子文件超过 4 MiB"));
        }
        return Ok(PickedMedia::Torrent(prefix));
    }
    if length == 0 {
        return Err(PluginError::invalid("文件为空"));
    }
    if super::torrent::content_type(&name) == "application/octet-stream" {
        let suffix = if prefix.get(4..8) == Some(b"ftyp") {
            "mp4"
        } else if prefix.starts_with(b"\x1a\x45\xdf\xa3") {
            "mkv"
        } else if prefix.get(8..12) == Some(b"AVI ") {
            "avi"
        } else {
            return Err(PluginError::new("UNSUPPORTED", "无法识别所选视频的格式"));
        };
        name = format!("本地视频.{suffix}");
    }
    let mut identity = Sha256::new();
    identity.update(length.to_be_bytes());
    identity.update(prefix);
    if length > INPUT_PREFIX as u64 {
        file.seek(SeekFrom::End(-(INPUT_PREFIX as i64)))?;
        let mut tail = Vec::new();
        file.read_to_end(&mut tail)?;
        identity.update(tail);
    }
    let id = format!("file:{:x}", identity.finalize());
    Ok(PickedMedia::Video(
        FileMedia {
            file: Arc::new(Mutex::new(file)),
            name,
            length,
            mime: None,
            source_path: None,
        },
        id,
    ))
}

impl PluginManager {
    pub async fn open_picked_media(
        self: &Arc<Self>,
        file: File,
        name: String,
        request_id: &str,
    ) -> Result<PreparedMedia> {
        self.open_picked_media_with_path(file, name, None, request_id).await
    }

    pub async fn open_picked_media_with_path(
        self: &Arc<Self>,
        file: File,
        name: String,
        source_path: Option<String>,
        request_id: &str,
    ) -> Result<PreparedMedia> {
        let mut opening = self.sessions.torrent_requests.begin(request_id)?;
        let cancel = opening.cancel();
        let read_cancel = cancel.clone();
        let read = tokio::task::spawn_blocking(move || classify_file(file, name, &read_cancel));
        let input = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            result = read => result.map_err(|_| PluginError::internal("本地文件读取已中断"))??,
        };
        let result = match input {
            PickedMedia::Video(mut file, id) => {
                file.source_path = source_path;
                let playback = json!({"local":{"id":id,"title":file.name},"downloadable":true});
                self.register_local_media(
                    LocalMedia::File(file),
                    super::torrent_open::TorrentContext::local(playback),
                )
                .await
            }
            PickedMedia::Torrent(bytes) => {
                let route = self.torrent_route(&self.distribution_network);
                let transfer = self
                    .torrent_transfers
                    .open(TorrentInput::Metainfo(bytes), route, cancel.clone())
                    .await?;
                self.offer_torrent(
                    request_id,
                    transfer,
                    None,
                    super::torrent_open::TorrentContext::local(json!({})),
                )
                .await
            }
        };
        opening.retain_choice(&result);
        result
    }

    pub(crate) async fn open_media_input(
        self: &Arc<Self>,
        raw: &str,
        request_id: &str,
    ) -> Result<PreparedMedia> {
        let raw = raw.trim();
        let mut opening = self.sessions.torrent_requests.begin(request_id)?;
        let cancel = opening.cancel();
        let address = url::Url::parse(raw).map_err(|_| PluginError::invalid("媒体地址无效"))?;
        if address.scheme() == "magnet" || address.path().to_ascii_lowercase().ends_with(".torrent")
        {
            let network = &self.distribution_network;
            let transfer = self
                .open_torrent_url(network, raw, json!({}), cancel)
                .await?;
            let result = self
                .offer_torrent(
                    request_id,
                    transfer,
                    None,
                    super::torrent_open::TorrentContext::local(json!({})),
                )
                .await;
            opening.retain_choice(&result);
            return result;
        }
        let target = self.distribution_network.target(raw)?;
        let mut headers = HeaderMap::new();
        headers.insert(RANGE, "bytes=0-65535".parse().unwrap());
        let mut response = self
            .distribution_network
            .request(
                target.as_str(),
                Method::GET,
                headers,
                None,
                false,
                true,
                Queue::Media,
                &cancel,
            )
            .await?;
        if !response.status().is_success() {
            return Err(PluginError::new(
                "NETWORK",
                format!("媒体服务器返回 HTTP {}", response.status().as_u16()),
            ));
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        let final_url = response.url().clone();
        let mut prefix = Vec::new();
        while prefix.len() < INPUT_PREFIX {
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                result = response.chunk() => result.map_err(|_| PluginError::new("NETWORK", "无法读取媒体文件头"))?,
            };
            let Some(chunk) = chunk else {
                break;
            };
            prefix.extend_from_slice(&chunk[..chunk.len().min(INPUT_PREFIX - prefix.len())]);
        }
        drop(response);
        let list = std::str::from_utf8(&prefix).unwrap_or_default();
        let format = if m3u::is_playlist(list) {
            if !m3u::is_hls(list) {
                return Err(PluginError::new(
                    "UNSUPPORTED",
                    "请在插件中心导入 M3U 直播列表",
                ));
            }
            "hls"
        } else if content_type.starts_with("video/") || prefix.get(4..8) == Some(b"ftyp") {
            "progressive"
        } else if content_type.contains("dash+xml") || list.contains("<MPD") {
            "dash"
        } else {
            return Err(PluginError::new(
                "UNSUPPORTED",
                "此地址未返回可播放的视频或 HLS 清单",
            ));
        };
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let name = final_url
            .path_segments()
            .and_then(Iterator::last)
            .filter(|name| !name.is_empty())
            .unwrap_or("网络视频");
        let playback = json!({"local":{"id":format!("url:{:x}", Sha256::digest(target.as_str().as_bytes())), "title":name}, "downloadable":true});
        let base = MediaSessions::start(self).await?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let prepared = PreparedMedia {
            version: 0,
            session_id: id.clone(),
            url: format!("{base}/hpp/{id}/0?v=0"),
            format: format.into(),
            provider_id: super::torrent_open::LOCAL_PROVIDER.into(),
            playback,
            choices: json!({}),
        };
        let provider = super::torrent_open::LOCAL_PROVIDER.to_string();
        let session = Session {
            version: 0,
            refresh_input: None,
            live: false,
            vod: true,
            prepared: Mutex::new(Some(prepared.clone())),
            playback: AtomicBool::new(true),
            background: AtomicU64::new(0),
            last_used: AtomicU64::new(self.sessions.touch()),
            refreshing: AtomicBool::new(false),
            providers: [(
                provider.clone(),
                (self.distribution_network.clone(), String::new()),
            )]
            .into(),
            cancel: CancellationToken::new(),
            resources: Mutex::default(),
            local_media: None,
            download_id: None,
            attached_download: Mutex::new(None),
            expires_at: None,
            cache: Default::default(),
            progressive_buffers: Default::default(),
            hls_prefetch: Arc::new(super::hls_prefetch::HlsPrefetcher::default()),
            accel_note: Mutex::new(None),
            striped_egresses: Mutex::new(std::collections::HashSet::new()),
            multi_node_disabled: AtomicBool::new(false),
            stripe_seq: AtomicU64::new(0),
            egress: Default::default(),
        };
        let stream = json!({"url":target.as_str()});
        session.register(super::resource(
            &provider,
            &stream,
            json!({}),
            match format {
                "hls" => "playlist",
                "dash" => "dash",
                _ => "media",
            },
        )?)?;
        self.sessions.insert_session(id, session)?;
        Ok(prepared)
    }
}
