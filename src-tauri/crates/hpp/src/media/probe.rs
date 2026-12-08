use super::*;
use axum::body::to_bytes;
use std::collections::{HashSet, VecDeque};

const PLAYLIST_LIMIT: usize = 256 * 1024;
const PREFIX_LIMIT: usize = 512;
static PROBES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

struct ProbeSession<'a>(&'a MediaSessions, &'a str);

impl Drop for ProbeSession<'_> {
    fn drop(&mut self) {
        self.0.release(self.1);
    }
}

impl PluginManager {
    pub(crate) async fn probe_prepared(self: &Arc<Self>, media: &PreparedMedia) -> Result<()> {
        let id = &media.session_id;
        let _release = ProbeSession(&self.sessions, id);
        let _probe = PROBES
            .acquire()
            .await
            .map_err(|_| PluginError::cancelled())?;
        let cancel = CancellationToken::new();
        let (session, _transfer) = {
            let sessions = self.sessions.sessions.lock().unwrap();
            let session = sessions
                .get(id)
                .cloned()
                .ok_or_else(PluginError::cancelled)?;
            let busy = || PluginError::new("RATE_LIMITED", "播放占用媒体通道，稍后复测");
            if self.sessions.foreground.load(Ordering::Acquire) > 0 {
                return Err(busy());
            }
            let permit = MEDIA_TRANSFERS
                .clone()
                .try_acquire_owned()
                .map_err(|_| busy())?;
            *session.cache.cancel.lock().unwrap() = Some(cancel.clone());
            (session, permit)
        };
        if session.expires_at.is_some_and(|at| at <= now()) {
            return Err(PluginError::new("AUTH_EXPIRED", "样本播放地址已过期"));
        }
        for (owner, (_, revision)) in &session.providers {
            if self.revision(owner).await? != *revision {
                return Err(PluginError::cancelled());
            }
        }
        let work = async {
            if media.format == "progressive" {
                return self
                    .probe_resource(&session, id, 0, false, "")
                    .await
                    .map(|_| ());
            }
            if media.format == "dash" {
                let manifest = self.probe_resource(&session, id, 0, false, "").await?;
                let mut samples = Vec::new();
                offline_mpd(&manifest, |address| {
                    if samples.len() < 2 && !samples.iter().any(|sample: &String| sample == address) {
                        samples.push(address.to_owned());
                    }
                    Ok("./sample".into())
                }).map_err(|_| PluginError::new("UNSUPPORTED", "已读取 DASH 清单，媒体分段待复测"))?;
                if samples.is_empty() {
                    return Err(PluginError::new("UNSUPPORTED", "DASH 清单没有可抽查的分段"));
                }
                let prefix = format!("{}/hpp/{id}/", self.sessions.base.get().unwrap());
                for sample in samples {
                    let relative = sample.strip_prefix(&prefix)
                        .ok_or_else(|| PluginError::invalid("DASH 抽查地址不属于当前会话"))?;
                    let (index, query) = relative.split_once('?').unwrap_or((relative, ""));
                    let index = index.parse().map_err(|_| PluginError::invalid("DASH 抽查资源索引无效"))?;
                    self.probe_resource(&session, id, index, false, query).await?;
                }
                return Ok(());
            }
            let mut playlists = VecDeque::from([0]);
            let mut visited = HashSet::new();
            let mut segments = false;
            let mut alternatives = false;
            while let Some(index) = playlists.pop_front() {
                if !visited.insert(index) || visited.len() > 5 {
                    return Err(PluginError::new("UNSUPPORTED", "HLS 清单超出抽样范围"));
                }
                let result = async {
                    let text = self.probe_resource(&session, id, index, false, "").await?;
                    let text = std::str::from_utf8(&text)
                        .map_err(|_| PluginError::new("UPSTREAM_CHANGED", "HLS 清单编码无效"))?;
                    let (variants, first) = preload::plan(text, 0.0, true);
                    if variants.is_empty() && first.is_empty() {
                        return Err(PluginError::new("UNSUPPORTED", "HLS 清单没有可抽查分片"));
                    }
                    alternatives |= text.matches("#EXT-X-STREAM-INF:").count() > 1;
                    playlists.extend(variants);
                    let encrypted = {
                        let resources = session.resources.lock().unwrap();
                        first.iter().any(|(index, _)| {
                            resources.get(*index).is_some_and(|r| r.kind == "key")
                        })
                    };
                    for (part, _) in first {
                        self.probe_resource(&session, id, part, encrypted, "").await?;
                        segments = true;
                    }
                    Ok(())
                }
                .await;
                if result.is_err() && alternatives {
                    return Err(PluginError::new(
                        "UNSUPPORTED",
                        "HLS 首个变体抽查失败，其他变体待复测",
                    ));
                }
                result?;
            }
            if !segments {
                return Err(PluginError::new("UNSUPPORTED", "HLS 清单没有可抽查分片"));
            }
            Ok(())
        };
        tokio::select! {
            biased;
            _ = session.cancel.cancelled() => Err(PluginError::cancelled()),
            _ = cancel.cancelled() => Err(PluginError::new("RATE_LIMITED", "播放已接管媒体通道，稍后复测")),
            result = work => result,
        }
    }

    async fn probe_resource(
        self: &Arc<Self>,
        session: &Arc<Session>,
        id: &str,
        index: usize,
        encrypted: bool,
        query: &str,
    ) -> Result<Vec<u8>> {
        let mut resource = session
            .resources
            .lock()
            .unwrap()
            .get(index)
            .cloned()
            .ok_or_else(|| PluginError::internal("HLS 抽查资源不存在"))?;
        if let Some(template) = resource.dash_template.take() {
            let query = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
            resource.url = template.resolve(&resource.url, &query)?;
        }
        let playlist = resource.kind == "playlist";
        let manifest = playlist || resource.kind == "dash";
        let key = resource.kind == "key";
        let mut headers = HeaderMap::new();
        if !manifest && !key {
            headers.insert("range", "bytes=0-511".parse().unwrap());
        }
        let route = session.providers[&resource.provider].0.proxy_route();
        let response = proxy_upstream(
            self,
            session,
            id,
            resource,
            &route,
            Method::GET,
            headers,
            if manifest {
                PLAYLIST_LIMIT
            } else {
                MAX_RESOURCE
            },
        )
        .await?;
        let status = response.status();
        if !status.is_success() {
            let mut error =
                PluginError::new("UPSTREAM_ERROR", format!("媒体请求返回 HTTP {status}"));
            error.details = Some(json!({"status":status.as_u16()}));
            return Err(error);
        }
        if manifest {
            return to_bytes(response.into_body(), PLAYLIST_LIMIT)
                .await
                .map(|bytes| bytes.to_vec())
                .map_err(|_| PluginError::new("UNSUPPORTED", "媒体清单超出抽样范围"));
        }
        let mime = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mut body = response.into_body().into_data_stream();
        let mut bytes = Vec::with_capacity(PREFIX_LIMIT);
        while bytes.len() < PREFIX_LIMIT {
            let Some(chunk) = body.next().await else {
                break;
            };
            let chunk = chunk.map_err(|_| PluginError::new("NETWORK", "媒体读取失败"))?;
            bytes.extend_from_slice(&chunk[..chunk.len().min(PREFIX_LIMIT - bytes.len())]);
        }
        let prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(32)]);
        let prefix = prefix.trim_start_matches('\u{feff}').trim_start();
        if bytes.is_empty()
            || mime.starts_with("text/html")
            || mime.starts_with("application/json")
            || ((!key && !encrypted) && (prefix.starts_with('<') || prefix.starts_with('{')))
        {
            return Err(PluginError::new(
                "UPSTREAM_CHANGED",
                "媒体请求返回空响应或网页数据",
            ));
        }
        let container = matches!(bytes.get(4..8), Some(b"ftyp" | b"styp" | b"moof" | b"moov"))
            || bytes.starts_with(b"\x1a\x45\xdf\xa3")
            || bytes.starts_with(b"OggS")
            || bytes.starts_with(b"FLV")
            || bytes.starts_with(b"ID3")
            || (bytes.first() == Some(&0x47) && bytes.get(188) == Some(&0x47))
            || bytes.starts_with(b"\x00\x00\x01\xba")
            || (bytes.len() > 2 && bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0);
        if !key && !encrypted && !container {
            return Err(PluginError::new("UNSUPPORTED", "样本未识别到媒体容器"));
        }
        Ok(bytes)
    }
}
