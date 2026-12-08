use super::*;
use serde::Deserialize;
use std::{fs::File, path::Path};

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum DownloadSource {
    Plugin { input: refresh::Input },
    Url { url: String },
}

pub(crate) struct DownloadMedia {
    pub(crate) source: DownloadSource,
    pub(crate) title: String,
    pub(crate) name: String,
    pub(crate) format: String,
    id: String,
    session: Arc<Session>,
}

impl DownloadMedia {
    pub(crate) async fn request(
        &self,
        host: &Arc<PluginManager>,
        headers: HeaderMap,
    ) -> Result<Response<Body>> {
        for (owner, (_, revision)) in &self.session.providers {
            if !revision.is_empty() && host.revision(owner).await? != *revision {
                return Err(PluginError::cancelled());
            }
        }
        if self.session.expires_at.is_some_and(|time| time <= now()) {
            return Err(PluginError::new("AUTH_EXPIRED", "下载地址已过期"));
        }
        let cancel = &self.session.cancel;
        while host.sessions.foreground.load(Ordering::Acquire) > 0 {
            tokio::select! {
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                _ = tokio::time::sleep(Duration::from_millis(50)) => (),
            }
        }
        let permit = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            permit = MEDIA_TRANSFERS.clone().acquire_owned() => permit.map_err(|_| PluginError::cancelled())?,
        };
        let resource = self.session.resources.lock().unwrap()[0].clone();
        let response = proxy(
            host,
            &self.session,
            &self.id,
            resource,
            Method::GET,
            headers,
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

impl PluginManager {
    pub(crate) fn download_media(
        &self,
        id: &str,
        version: u64,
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
        if prepared.playback["downloadable"] != true || session.local_media.is_some() {
            return Err(PluginError::new("UNSUPPORTED", "该播放格式暂不能离线保存"));
        }
        let mut resources = session.resources.lock().unwrap().clone();
        for resource in &mut resources {
            resource.disk_cache = None;
        }
        let source = match session.refresh_input.clone() {
            Some(mut input) if input.method == "media.resolvePlayback" => {
                input.params["reason"] = json!("refresh");
                DownloadSource::Plugin { input }
            }
            Some(_) => return Err(PluginError::new("UNSUPPORTED", "该播放内容不能离线保存")),
            None => DownloadSource::Url {
                url: resources[0].url.clone(),
            },
        };
        let url = url::Url::parse(&resources[0].url).unwrap();
        let candidate = url
            .path_segments()
            .and_then(Iterator::last)
            .unwrap_or_default();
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
        Ok(DownloadMedia {
            source,
            title: if title.is_empty() {
                "下载视频".into()
            } else {
                title.chars().take(200).collect()
            },
            name,
            format: prepared.format,
            id: uuid::Uuid::new_v4().simple().to_string(),
            session: Arc::new(Session {
                version: 0,
                refresh_input: None,
                prepared: Mutex::new(None),
                playback: AtomicBool::new(true),
                providers: session.providers.clone(),
                cancel,
                resources: Mutex::new(resources),
                local_media: None,
                expires_at: session.expires_at,
                cache: Default::default(),
                egress: Default::default(),
            }),
        })
    }

    pub(crate) async fn restore_download_media(
        self: &Arc<Self>,
        source: &DownloadSource,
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
        let captured = self.download_media(&prepared.session_id, prepared.version, cancel);
        self.sessions.release(&prepared.session_id);
        captured
    }

    pub(crate) async fn open_download_file(
        self: &Arc<Self>,
        id: &str,
        title: &str,
        name: &str,
        file: File,
        length: u64,
    ) -> Result<PreparedMedia> {
        self.register_local_media(
            torrent::LocalMedia::File(input::FileMedia::saved(file, name.to_owned(), length)),
            TorrentContext::local(json!({"local":{"id":format!("download:{id}"),"title":title}})),
        )
        .await
    }
}
