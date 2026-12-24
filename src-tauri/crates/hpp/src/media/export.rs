use super::*;
use serde::Deserialize;
use std::{
    fs::File,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum DownloadSource {
    Plugin {
        input: refresh::Input,
    },
    Url {
        url: String,
    },
    File {
        identity: String,
        path: Option<String>,
        name: String,
    },
    Torrent {
        identity: String,
        provider: String,
        index: u32,
        magnet: Option<String>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ArchiveFile {
    pub(crate) length: u64,
    pub(crate) mime: String,
}

pub(crate) struct OfflineArchive {
    pub(super) format: String,
    path: PathBuf,
    entries: Vec<ArchiveFile>,
}

impl OfflineArchive {
    pub(super) fn open(&self, slot: usize) -> Result<input::FileMedia> {
        let entry = self
            .entries
            .get(slot)
            .ok_or_else(|| PluginError::new("NOT_FOUND", "离线资源不存在"))?;
        let file = File::open(self.path.join(slot.to_string()))?;
        if file.metadata()?.len() != entry.length {
            return Err(PluginError::invalid("离线资源长度不一致"));
        }
        let mut file = input::FileMedia::saved(file, "离线媒体".into(), entry.length);
        file.mime = Some(entry.mime.clone());
        Ok(file)
    }
}

fn detached(session: &Session, cancel: CancellationToken) -> Arc<Session> {
    Arc::new(Session {
        version: 0,
        refresh_input: None,
        live: false,
        vod: false,
        prepared: Mutex::new(None),
        playback: AtomicBool::new(true),
        background: AtomicU64::new(0),
        last_used: AtomicU64::new(0),
        refreshing: AtomicBool::new(false),
        providers: session.providers.clone(),
        cancel,
        resources: Mutex::new(session.resources.lock().unwrap().clone()),
        local_media: session.local_media.clone(),
        download_id: None,
        attached_download: Mutex::new(None),
        expires_at: session.expires_at,
        cache: Default::default(),
        progressive_buffers: Default::default(),
        hls_prefetch: Arc::new(hls_prefetch::HlsPrefetcher::default()),
        accel_note: Mutex::new(None),
        striped_egresses: Mutex::new(std::collections::HashSet::new()),
        multi_node_disabled: AtomicBool::new(false),
        stripe_seq: AtomicU64::new(0),
        egress: Default::default(),
    })
}

#[derive(Clone)]
pub(crate) struct DownloadMedia {
    pub(crate) source: DownloadSource,
    pub(crate) title: String,
    pub(crate) name: String,
    pub(crate) format: String,
    pub(crate) tracks: Value,
    id: String,
    session: Arc<Session>,
    streaming_flag: Option<Arc<AtomicUsize>>,
}

impl DownloadMedia {
    pub(crate) fn multi_node_allowed(&self) -> bool {
        self.session.multi_node_allowed()
    }

    pub(crate) fn disable_multi_node(&self) {
        self.session.disable_multi_node();
    }

    pub(crate) fn next_stripe_slot(&self) -> u64 {
        self.session.next_stripe_slot()
    }

    pub(crate) fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.session = detached(&self.session, cancel);
        self
    }

    pub(crate) fn with_streaming_flag(mut self, flag: Arc<AtomicUsize>) -> Self {
        self.streaming_flag = Some(flag);
        self
    }

    pub(crate) fn source_resource_url(&self, location: Option<&str>) -> Option<String> {
        let slot = if let Some(location) = location {
            let base = self.session.prepared.lock().unwrap().as_ref().map(|p| p.url.clone());
            let _ = base;
            let relative = location
                .strip_prefix("http://")
                .and_then(|rest| rest.split_once('/').map(|(_, tail)| tail))
                .and_then(|tail| tail.strip_prefix("hpp/"))
                .and_then(|tail| tail.split_once('/').map(|(_, rest)| rest))
                .unwrap_or(location);
            let slot_str = relative.split('?').next().unwrap_or(relative);
            slot_str.parse::<usize>().ok()?
        } else {
            0
        };
        self.session
            .resources
            .lock()
            .unwrap()
            .get(slot)
            .map(|resource| resource.url.clone())
    }

    pub(crate) fn file_length(&self) -> Option<u64> {
        match self.session.local_media.as_ref() {
            Some(torrent::LocalMedia::File(file)) => Some(file.length),
            Some(torrent::LocalMedia::Torrent { file, .. }) => Some(file.length),
            _ => None,
        }
    }

    pub(crate) async fn read_file(
        &self,
        host: &Arc<PluginManager>,
        offset: u64,
        size: usize,
    ) -> Result<Vec<u8>> {
        let cancel = self.session.cancel.clone();
        match self.session.local_media.as_ref() {
            Some(torrent::LocalMedia::File(file)) => Ok(file.read(offset, size, cancel).await?),
            Some(torrent::LocalMedia::Torrent { file, transfer }) => {
                self.wait_for_playback(host).await?;
                let DownloadSource::Torrent { provider, .. } = &self.source else {
                    unreachable!()
                };
                let network = self
                    .session
                    .providers
                    .get(provider)
                    .map_or(&host.distribution_network, |(network, _)| network);
                if host.torrent_route(network) != transfer.route() {
                    return Err(PluginError::new(
                        "UNSUPPORTED",
                        "BT 网络路线已变化，请重新继续下载",
                    ));
                }
                transfer.read_range(file.index, offset, size, cancel).await
            }
            _ => Err(PluginError::invalid("离线复制缺少源文件")),
        }
    }

    pub(crate) fn file_signature(&self) -> Result<String> {
        match self.session.local_media.as_ref() {
            Some(torrent::LocalMedia::File(file)) => Ok(file.signature()?),
            Some(torrent::LocalMedia::Torrent { file, transfer }) => {
                Ok(transfer.file_identity(file.index))
            }
            _ => Err(PluginError::invalid("离线复制缺少源文件")),
        }
    }

    pub(crate) fn torrent_metadata(&self) -> Option<&[u8]> {
        let Some(torrent::LocalMedia::Torrent { transfer, .. }) = self.session.local_media.as_ref()
        else {
            return None;
        };
        match transfer.input() {
            torrent::TorrentInput::Metainfo(bytes) => Some(bytes),
            torrent::TorrentInput::Magnet(_) => None,
        }
    }

    pub(crate) async fn request(
        &self,
        host: &Arc<PluginManager>,
        headers: HeaderMap,
    ) -> Result<Response<Body>> {
        self.request_resource(host, None, headers).await
    }

    async fn wait_for_playback(&self, host: &Arc<PluginManager>) -> Result<()> {
        for (owner, (_, revision)) in &self.session.providers {
            if !revision.is_empty() && host.revision(owner).await? != *revision {
                return Err(PluginError::cancelled());
            }
        }
        if self.session.expires_at.is_some_and(|time| time <= now()) {
            return Err(PluginError::new("AUTH_EXPIRED", "下载地址已过期"));
        }
        let cancel = &self.session.cancel;
        let active_streaming = self
            .streaming_flag
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire) > 0);
        while !active_streaming && host.sessions.foreground.load(Ordering::Acquire) > 0 {
            tokio::select! {
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                _ = tokio::time::sleep(Duration::from_millis(50)) => (),
            }
        }
        Ok(())
    }

    pub(crate) async fn request_url_striped(
        &self,
        host: &Arc<PluginManager>,
        origin_url: &str,
        headers: HeaderMap,
        stripe_slot: Option<u64>,
    ) -> Result<Response<Body>> {
        self.wait_for_playback(host).await?;
        let cancel = &self.session.cancel;
        let permit = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            permit = STREAM_PREFETCH_TRANSFERS.clone().acquire_owned() => permit.map_err(|_| PluginError::cancelled())?,
        };
        let (slot, mut resource) = {
            let resources = self.session.resources.lock().unwrap();
            if let Some((idx, existing)) = resources
                .iter()
                .enumerate()
                .find(|(_, r)| r.url == origin_url)
            {
                (idx, existing.clone())
            } else {
                let mut base = resources
                    .first()
                    .cloned()
                    .ok_or_else(|| PluginError::invalid("离线资源缺少来源环境"))?;
                base.url = origin_url.to_owned();
                base.kind = "segment".into();
                base.dash_template = None;
                (0, base)
            }
        };
        resource.disk_cache = None;
        let response = proxy_striped(
            host,
            &self.session,
            &self.id,
            slot,
            resource,
            Method::GET,
            headers,
            stripe_slot,
            None,
        )
        .await?;
        let (parts, body) = response.into_parts();
        let stream = body.into_data_stream().map(move |chunk| {
            let _hold = &permit;
            chunk
        });
        Ok(Response::from_parts(parts, Body::from_stream(stream)))
    }

    pub(crate) async fn request_resource(
        &self,
        host: &Arc<PluginManager>,
        location: Option<&str>,
        headers: HeaderMap,
    ) -> Result<Response<Body>> {
        self.request_resource_striped(host, location, headers, None)
            .await
    }

    pub(crate) async fn request_resource_striped(
        &self,
        host: &Arc<PluginManager>,
        location: Option<&str>,
        headers: HeaderMap,
        stripe_slot: Option<u64>,
    ) -> Result<Response<Body>> {
        self.wait_for_playback(host).await?;
        let cancel = &self.session.cancel;
        let permit = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            permit = STREAM_PREFETCH_TRANSFERS.clone().acquire_owned() => permit.map_err(|_| PluginError::cancelled())?,
        };
        let mut query = HashMap::new();
        let slot = if let Some(location) = location {
            let base = host.sessions.base.get().unwrap();
            let prefix = format!("{base}/hpp/{}/", self.id);
            let relative = location
                .strip_prefix(&prefix)
                .ok_or_else(|| PluginError::invalid("离线清单引用了会话之外的资源"))?;
            let (slot, params) = relative.split_once('?').unwrap_or((relative, ""));
            query = url::form_urlencoded::parse(params.as_bytes())
                .into_owned()
                .collect();
            slot.parse::<usize>()
                .map_err(|_| PluginError::invalid("离线资源索引无效"))?
        } else {
            0
        };
        let mut resource = self
            .session
            .resources
            .lock()
            .unwrap()
            .get(slot)
            .cloned()
            .ok_or_else(|| PluginError::invalid("离线资源不存在"))?;
        resource.disk_cache = None;
        if let Some(template) = resource.dash_template.take() {
            resource.url = template.resolve(&resource.url, &query)?;
        }
        let response = proxy_striped(
            host,
            &self.session,
            &self.id,
            slot,
            resource,
            Method::GET,
            headers,
            stripe_slot,
            None,
        )
        .await?;
        let (parts, body) = response.into_parts();
        let stream = body.into_data_stream().map(move |chunk| {
            let _hold = &permit;
            chunk
        });
        Ok(Response::from_parts(parts, Body::from_stream(stream)))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DownloadTrackSelection {
    subtitle: Option<String>,
    audio: Option<String>,
}

impl PluginManager {
    pub(crate) fn download_media(
        &self,
        id: &str,
        version: u64,
        track_selection: Option<&DownloadTrackSelection>,
        cancel: CancellationToken,
    ) -> Result<DownloadMedia> {
        let session = self
            .sessions
            .sessions
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| PluginError::new("NOT_FOUND", "播放会话已释放"))?;
        if session.version != version || session.cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let prepared = session
            .prepared
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| PluginError::invalid("该媒体会话无法保存"))?;
        if prepared.playback["downloadable"] != true {
            return Err(PluginError::new("UNSUPPORTED", "该播放格式暂不能离线保存"));
        }
        let address = session
            .resources
            .lock()
            .unwrap()
            .first()
            .map(|resource| resource.url.clone());
        let source = match session.local_media.as_ref() {
            Some(torrent::LocalMedia::File(file)) => DownloadSource::File {
                identity: prepared.playback["local"]["id"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                path: file.source_path.clone(),
                name: file.name.clone(),
            },
            Some(torrent::LocalMedia::Torrent { file, transfer }) => DownloadSource::Torrent {
                identity: transfer.file_identity(file.index),
                provider: prepared.provider_id.clone(),
                index: file.index,
                magnet: match transfer.input() {
                    torrent::TorrentInput::Magnet(magnet) => Some(magnet.clone()),
                    torrent::TorrentInput::Metainfo(_) => None,
                },
            },
            _ => match session.refresh_input.clone() {
                Some(mut input) if input.method == "media.resolvePlayback" => {
                    input.params["reason"] = json!("refresh");
                    DownloadSource::Plugin { input }
                }
                Some(_) => return Err(PluginError::new("UNSUPPORTED", "该播放内容不能离线保存")),
                None => DownloadSource::Url {
                    url: address.clone().unwrap(),
                },
            },
        };
        let url = address.map(|address| url::Url::parse(&address).unwrap());
        let candidate = match (session.local_media.as_ref(), &url) {
            (Some(torrent::LocalMedia::File(file)), _) => file.name.as_str(),
            (Some(torrent::LocalMedia::Torrent { file, .. }), _) => file.name.as_str(),
            (_, Some(url)) => url
                .path_segments()
                .and_then(Iterator::last)
                .unwrap_or_default(),
            _ => "",
        };
        let extension = Path::new(candidate)
            .extension()
            .and_then(|part| part.to_str())
            .unwrap_or_default();
        let name = if super::torrent::content_type(candidate) == "application/octet-stream" {
            "media.mp4".into()
        } else {
            format!("media.{}", extension.to_ascii_lowercase())
        };
        let title = prepared.playback["local"]["title"]
            .as_str()
            .unwrap_or(candidate);
        let title = if title.is_empty() {
            "下载视频".into()
        } else {
            title.chars().take(200).collect()
        };
        let export_id = uuid::Uuid::new_v4().simple().to_string();
        let base = self.sessions.base.get().unwrap();
        let mut tracks = json!({});
        for (field, selection) in [
            ("subtitles", track_selection.map(|tracks| tracks.subtitle.as_deref())),
            ("audioTracks", track_selection.map(|tracks| tracks.audio.as_deref())),
        ] {
            let available = prepared.playback[field].as_array().into_iter().flatten();
            let chosen = match selection {
                None => available.into_iter().find(|track| track["default"] == true),
                Some(None) => None,
                Some(Some(id)) => Some(available.into_iter().find(|track| track["id"].as_str() == Some(id))
                    .ok_or_else(|| PluginError::new("UPSTREAM_CHANGED", "所选音轨或字幕已变化，请重新选择后保存"))?),
            };
            if let Some(track) = chosen {
                let mut track = track.clone();
                let prefix = format!("{base}/hpp/{id}/");
                let slot = track["url"]
                    .as_str()
                    .unwrap()
                    .strip_prefix(&prefix)
                    .unwrap()
                    .split('?')
                    .next()
                    .unwrap();
                track["url"] = json!(format!("{base}/hpp/{export_id}/{slot}?v=0"));
                track["default"] = json!(true);
                tracks[field] = json!([track]);
            }
        }
        Ok(DownloadMedia {
            source,
            title,
            name,
            format: prepared.format,
            tracks,
            id: export_id,
            session: detached(&session, cancel),
            streaming_flag: None,
        })
    }

    pub(crate) async fn restore_download_media(
        self: &Arc<Self>,
        source: &DownloadSource,
        torrent_metadata: &Path,
        track_selection: Option<&DownloadTrackSelection>,
        cancel: CancellationToken,
    ) -> Result<DownloadMedia> {
        let request_id = uuid::Uuid::new_v4().to_string();
        let opening = async {
            match source {
                DownloadSource::Plugin { input } => {
                    self.prepare_content_selected(
                        &input.plugin_id,
                        &input.method,
                        input.params.clone(),
                        input.selection.clone(),
                        request_id.clone(),
                    )
                    .await
                }
                DownloadSource::Url { url } => self.open_media_input(url, &request_id).await,
                DownloadSource::Torrent {
                    identity,
                    provider,
                    index,
                    magnet,
                } => {
                    let mut context = TorrentContext::local(json!({}));
                    let network = if provider == torrent_open::LOCAL_PROVIDER {
                        self.distribution_network.clone()
                    } else {
                        context.provider = provider.to_owned();
                        let network = self.network(provider).await?;
                        context.providers.insert(
                            provider.to_owned(),
                            (network.clone(), self.revision(provider).await?),
                        );
                        network
                    };
                    let input = if let Some(magnet) = magnet {
                        torrent::TorrentInput::Magnet(magnet.clone())
                    } else {
                        let info = tokio::fs::metadata(torrent_metadata).await?;
                        if info.len() > torrent::METAINFO_LIMIT as u64 {
                            return Err(PluginError::invalid("离线种子文件大小无效"));
                        }
                        torrent::TorrentInput::Metainfo(tokio::fs::read(torrent_metadata).await?)
                    };
                    let transfer = self
                        .torrent_transfers
                        .open(input, self.torrent_route(&network), cancel.clone())
                        .await?;
                    if transfer.file_identity(*index) != *identity {
                        return Err(PluginError::new("UPSTREAM_CHANGED", "种子身份已变化"));
                    }
                    self.register_torrent_context(transfer, *index, Some(context))
                        .await
                }
                DownloadSource::File {
                    path: Some(path),
                    name,
                    ..
                } => {
                    let file = File::open(path)?;
                    self.open_picked_media_with_path(
                        file,
                        name.clone(),
                        Some(path.clone()),
                        &request_id,
                    )
                    .await
                }
                DownloadSource::File { path: None, .. } => Err(PluginError::new(
                    "INTERACTION_REQUIRED",
                    "请重新选择原文件，再打开离线下载继续",
                )),
            }
        };
        let prepared = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                self.cancel(&request_id).await;
                self.sessions.torrent_requests.cancel(&request_id);
                return Err(PluginError::cancelled());
            }
            result = opening => result?,
        };
        let captured = self.download_media(&prepared.session_id, prepared.version, track_selection, cancel);
        self.sessions.release(&prepared.session_id);
        let captured = captured?;
        if let DownloadSource::File { identity, .. } = source {
            if !matches!(&captured.source, DownloadSource::File { identity: current, .. } if current == identity)
            {
                return Err(PluginError::new(
                    "UPSTREAM_CHANGED",
                    "原文件已变化，请将新文件另行保存",
                ));
            }
        }
        Ok(captured)
    }

    pub(crate) async fn open_download_file(
        self: &Arc<Self>,
        download_id: &str,
        playback_id: &str,
        title: &str,
        name: &str,
        file: File,
        length: u64,
    ) -> Result<PreparedMedia> {
        self.register_local_media_with_download(
            torrent::LocalMedia::File(input::FileMedia::saved(file, name.to_owned(), length)),
            TorrentContext::local(json!({"local":{"id":playback_id,"title":title,"downloadId":download_id}})),
            Some(download_id.to_owned()),
        )
        .await
    }

    pub(crate) async fn open_download_archive(
        self: &Arc<Self>,
        id: &str,
        title: &str,
        format: &str,
        path: PathBuf,
        entries: Vec<ArchiveFile>,
        mut tracks: Value,
    ) -> Result<PreparedMedia> {
        if entries.is_empty()
            || entries.iter().enumerate().any(|(slot, entry)| {
                !std::fs::metadata(path.join(slot.to_string()))
                    .is_ok_and(|info| info.is_file() && entry.length == info.len())
            })
        {
            return Err(PluginError::invalid("离线媒体的清单或分段不完整"));
        }
        tracks["local"] = json!({"id":format!("download:{id}"),"title":title,"downloadId":id});
        self.register_local_media_with_download(
            torrent::LocalMedia::Archive(Arc::new(OfflineArchive {
                format: format.into(),
                path,
                entries,
            })),
            TorrentContext::local(tracks),
            Some(id.to_owned()),
        )
        .await
    }

    pub(crate) async fn open_streaming_progressive(
        self: &Arc<Self>,
        id: &str,
        title: &str,
        handle: Arc<crate::downloads::ProgressiveHandle>,
    ) -> Result<PreparedMedia> {
        let playback = json!({
            "local": {
                "id": format!("download:{id}"),
                "title": title,
                "downloadId": id,
                "streaming": true,
            },
            "downloadable": false,
        });
        self.register_local_media_with_download(
            torrent::LocalMedia::StreamingProgressive(handle),
            TorrentContext::local(playback),
            Some(id.to_owned()),
        )
        .await
    }

    pub(crate) async fn open_streaming_archive(
        self: &Arc<Self>,
        id: &str,
        title: &str,
        handle: Arc<crate::downloads::SegmentArchiveHandle>,
        mut tracks: Value,
    ) -> Result<PreparedMedia> {
        if !tracks.is_object() {
            tracks = json!({});
        }
        tracks["local"] = json!({
            "id": format!("download:{id}"),
            "title": title,
            "downloadId": id,
            "streaming": true,
        });
        tracks["downloadable"] = json!(false);
        self.register_local_media_with_download(
            torrent::LocalMedia::StreamingArchive(handle),
            TorrentContext::local(tracks),
            Some(id.to_owned()),
        )
        .await
    }

    pub(crate) async fn open_download_media_preview(
        self: &Arc<Self>,
        id: &str,
        media: &DownloadMedia,
    ) -> Result<PreparedMedia> {
        let Some(local) = media.session.local_media.clone() else {
            return Err(PluginError::new("UNSUPPORTED", "该下载不支持边下边播"));
        };
        let playback = json!({
            "local": {
                "id": match &media.source {
                    DownloadSource::Torrent { identity, .. }
                    | DownloadSource::File { identity, .. } => identity.clone(),
                    _ => format!("download:{id}"),
                },
                "title": media.title,
                "downloadId": id,
                "streaming": true,
            },
            "downloadable": false,
        });
        self.register_local_media_with_download(
            local,
            TorrentContext::local(playback),
            Some(id.to_owned()),
        )
        .await
    }
}
