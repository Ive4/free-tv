use super::{Network, PreparedMedia};
use crate::{
    network::HttpCacheMode, proxy::Route, wire::Transfer, PluginError, PluginManager, Result,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use url::Url;

use super::torrent::{TorrentInput, TorrentRoute, TorrentTransfer, METAINFO_LIMIT};

pub(super) const LOCAL_PROVIDER: &str = "freetv.local";

const CHOICE_LIFETIME: Duration = Duration::from_secs(90);

pub(super) type Providers = BTreeMap<String, (Arc<Network>, String)>;

pub(super) struct TorrentContext {
    pub provider: String,
    pub providers: Providers,
    pub playback: Value,
    pub choices: Value,
}

impl TorrentContext {
    pub fn local(playback: Value) -> Self {
        Self {
            provider: LOCAL_PROVIDER.into(),
            providers: BTreeMap::new(),
            playback,
            choices: json!({}),
        }
    }
}

struct Choice {
    transfer: TorrentTransfer,
    context: TorrentContext,
}

struct Pending {
    cancel: CancellationToken,
    choice: Mutex<Option<Choice>>,
}

#[derive(Default)]
pub(super) struct TorrentRequests(Mutex<HashMap<String, Arc<Pending>>>);

impl TorrentRequests {
    pub fn begin(&self, id: &str) -> Result<Opening<'_>> {
        let mut requests = self.0.lock().unwrap();
        if requests.contains_key(id) {
            return Err(PluginError::invalid("播放请求 ID 已存在"));
        }
        let pending = Arc::new(Pending {
            cancel: CancellationToken::new(),
            choice: Mutex::new(None),
        });
        requests.insert(id.into(), pending.clone());
        Ok(Opening {
            requests: self,
            id: id.into(),
            pending,
            keep: false,
        })
    }

    pub fn cancel(&self, id: &str) {
        if let Some(pending) = self.0.lock().unwrap().remove(id) {
            pending.cancel.cancel();
        }
    }

    pub fn cancel_all(&self) {
        let pending = std::mem::take(&mut *self.0.lock().unwrap());
        for choice in pending.into_values() {
            choice.cancel.cancel();
        }
    }

    fn get(&self, id: &str) -> Option<Arc<Pending>> {
        self.0.lock().unwrap().get(id).cloned()
    }

    fn finish(&self, id: &str, pending: &Arc<Pending>) {
        let mut requests = self.0.lock().unwrap();
        if requests
            .get(id)
            .is_some_and(|entry| Arc::ptr_eq(entry, pending))
        {
            requests.remove(id);
        }
    }
}

pub(super) struct Opening<'a> {
    requests: &'a TorrentRequests,
    id: String,
    pending: Arc<Pending>,
    pub keep: bool,
}

impl Opening<'_> {
    pub fn cancel(&self) -> CancellationToken {
        self.pending.cancel.clone()
    }

    pub fn retain_choice(&mut self, result: &Result<PreparedMedia>) {
        self.keep = result
            .as_ref()
            .err()
            .and_then(|error| error.playback_choices.as_ref())
            .is_some_and(|choices| choices["torrentFiles"].is_object());
    }
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        if !self.keep {
            self.pending.cancel.cancel();
            self.requests.finish(&self.id, &self.pending);
        }
    }
}

impl PluginManager {
    pub(super) async fn prepare_torrent(
        self: &Arc<Self>,
        request_id: &str,
        selected: &Value,
        context: TorrentContext,
    ) -> Result<PreparedMedia> {
        let selection_required = || {
            let mut error = PluginError::new("INTERACTION_REQUIRED", "请选择 BT 线路开始播放");
            error.playback_choices = Some(context.choices.clone());
            error
        };
        let pending = self
            .sessions
            .torrent_requests
            .get(request_id)
            .ok_or_else(selection_required)?;
        let (network, _) = &context.providers[&context.provider];
        let url = selected["url"].as_str().unwrap();
        let headers =
            super::effective_headers(&self.meta(&context.provider).await?, &selected["headers"])?;
        let transfer = self
            .open_torrent_url(network, url, headers, pending.cancel.clone())
            .await?;
        let index = selected["fileIndex"].as_u64().map(|index| index as u32);
        self.offer_torrent(request_id, transfer, index, context)
            .await
    }

    pub(super) async fn offer_torrent(
        self: &Arc<Self>,
        request_id: &str,
        transfer: TorrentTransfer,
        index: Option<u32>,
        mut context: TorrentContext,
    ) -> Result<PreparedMedia> {
        let pending = self
            .sessions
            .torrent_requests
            .get(request_id)
            .ok_or_else(PluginError::cancelled)?;
        let files = transfer.files();
        let index = index.or_else(|| (files.len() == 1).then(|| files[0].index));
        if let Some(index) = index {
            return self
                .finish_torrent(transfer, index, context, &pending.cancel)
                .await;
        }
        if files.is_empty() {
            return Err(PluginError::new(
                "UNSUPPORTED",
                "种子没有可在播放器打开的视频文件",
            ));
        }
        if pending.cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let mut error = PluginError::new("INTERACTION_REQUIRED", "请选择要播放的种子文件");
        context.choices["torrentFiles"] = json!({"requestId":request_id,"files":files});
        error.playback_choices = Some(context.choices.clone());
        *pending.choice.lock().unwrap() = Some(Choice { transfer, context });
        let weak = Arc::downgrade(self);
        let id = request_id.to_owned();
        let choice_timeout = Arc::downgrade(&pending);
        tokio::spawn(async move {
            tokio::time::sleep(CHOICE_LIFETIME).await;
            if let (Some(host), Some(current)) = (weak.upgrade(), choice_timeout.upgrade()) {
                current.cancel.cancel();
                host.sessions.torrent_requests.finish(&id, &current);
            }
        });
        Err(error)
    }

    pub(super) async fn open_torrent_url(
        &self,
        network: &Arc<Network>,
        raw: &str,
        headers: Value,
        cancel: CancellationToken,
    ) -> Result<TorrentTransfer> {
        let route = self.torrent_route(network);
        if matches!(route, TorrentRoute::ProxyRequired) {
            return Err(PluginError::new(
                "UNSUPPORTED",
                "当前代理路线无法承载 BT 连接，请选择直连",
            ));
        }
        let url = Url::parse(raw).map_err(|_| PluginError::invalid("BT 地址无效"))?;
        let input = if url.scheme() == "magnet" {
            TorrentInput::Magnet(url.into())
        } else {
            let response = network.fetch(Transfer::from_json(json!({
                "url": raw, "headers": headers, "responseType":"bytes", "maxBytes":METAINFO_LIMIT, "retry":0,
            })), cancel.clone(), HttpCacheMode::Bypass).await?;
            if response.json()["ok"] != true {
                return Err(PluginError::new("NETWORK", "无法下载种子文件"));
            }
            let bytes = response
                .field("data")
                .ok_or_else(|| PluginError::internal("种子响应缺少内容"))?
                .bytes()?;
            TorrentInput::Metainfo(bytes)
        };
        self.torrent_transfers.open(input, route, cancel).await
    }

    pub(crate) async fn select_torrent_file(
        self: &Arc<Self>,
        request_id: &str,
        file_index: u32,
    ) -> Result<PreparedMedia> {
        let pending = self
            .sessions
            .torrent_requests
            .get(request_id)
            .ok_or_else(PluginError::cancelled)?;
        let choice = pending
            .choice
            .lock()
            .unwrap()
            .take()
            .ok_or_else(PluginError::cancelled)?;
        let result = self
            .finish_torrent(choice.transfer, file_index, choice.context, &pending.cancel)
            .await;
        self.sessions.torrent_requests.finish(request_id, &pending);
        result
    }

    async fn finish_torrent(
        self: &Arc<Self>,
        transfer: TorrentTransfer,
        index: u32,
        mut context: TorrentContext,
        cancel: &CancellationToken,
    ) -> Result<PreparedMedia> {
        if cancel.is_cancelled()
            || context.playback["expiresAt"]
                .as_u64()
                .is_some_and(|at| at <= crate::store::now())
        {
            return Err(PluginError::cancelled());
        }
        for (owner, (network, revision)) in &context.providers {
            if self.revision(owner).await? != *revision
                || owner == &context.provider && !matches!(network.proxy_route(), Route::Direct)
            {
                return Err(PluginError::cancelled());
            }
        }
        context
            .choices
            .as_object_mut()
            .unwrap()
            .remove("torrentFiles");
        context.playback.as_object_mut().unwrap().remove("streams");
        // Subtitles are only exposed after the host has registered their resources.
        context
            .playback
            .as_object_mut()
            .unwrap()
            .remove("subtitles");
        let media = self
            .register_torrent_context(transfer, index, Some(context))
            .await?;
        if cancel.is_cancelled() {
            self.sessions.release(&media.session_id);
            return Err(PluginError::cancelled());
        }
        Ok(media)
    }
}
