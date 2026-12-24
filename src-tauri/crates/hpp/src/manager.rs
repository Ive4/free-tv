use crate::{
    model::{self, Meta},
    native::Logs,
    network::Network,
    runtime::{self, Worker},
    store::{atomic_write, Store},
    wire::Transfer,
    PluginError, Result,
};
use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};

#[path = "distribution.rs"]
mod distribution;
#[path = "distribution_collection.rs"]
mod distribution_collection;
#[path = "distribution_compare.rs"]
mod distribution_compare;
#[path = "content_snapshot.rs"]
mod content_snapshot;
#[path = "endpoints.rs"]
pub(crate) mod endpoints;
#[path = "plugin_groups.rs"]
mod plugin_groups;
#[path = "plugin_sync.rs"]
mod plugin_sync;
#[path = "source_health.rs"]
mod source_health;
#[path = "updater.rs"]
mod updater;
pub use distribution::{
    DocumentReader, ImportDowngradePending, ImportKind, ImportPreview, ImportReport,
    ImportSourceGroup, InstalledSummary, PluginOrigin, PluginTransferFile, SubscriptionKind,
    UpdateCheck, VersionRelation,
};
pub use distribution_compare::{ImportComparison, ProbeCompareResult};
pub(crate) use distribution::{ImportInput, PreviewMode};
pub use source_health::{AvailabilityChange, SourceCheck, SourceCheckUpdate, SourceTarget};
pub use updater::{Subscription, UpdatePolicy, UpdateState};

struct StagedInstall {
    guard: tokio::sync::OwnedMutexGuard<Installed>,
    can_restore: bool,
    existing: Option<Arc<tokio::sync::Mutex<Installed>>>,
    old_code: Option<Vec<u8>>,
    file: PathBuf,
    id: String,
    replaced_id: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Discovery {
    source: String,
    context: String,
    methods: Vec<String>,
}

impl Discovery {
    fn source_key(meta: &Meta, code_digest: &str) -> String {
        let source = json!([1, env!("CARGO_PKG_VERSION"), code_digest, meta]);
        crate::disk_cache::digest(&source.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_origin: Option<String>,
    pub url: String,
    #[serde(default)]
    pub auto: bool,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedSiteChange {
    pub from_origin: String,
    pub to_origin: String,
    pub status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub final_status: Option<u16>,
    pub detected_at: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IndexEntry {
    pub(crate) meta: Meta,
    pub(crate) enabled: bool,
    #[serde(default)]
    pub(crate) group_disabled: bool,
    #[serde(default)]
    pub(crate) source_invalid: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) source_check_query: Option<String>,
    pub(crate) source: Option<String>,
    #[serde(default)]
    pub(crate) origin: Option<PluginOrigin>,
    #[serde(default)]
    pub(crate) usable: bool,
    #[serde(default)]
    pub(crate) settings: BTreeMap<String, Value>,
    #[serde(default)]
    pub(crate) endpoint: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) site_override: Option<SiteOverride>,
    #[serde(default)]
    pub(crate) site_auto_adjust: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) detected_site_change: Option<DetectedSiteChange>,
    #[serde(default)]
    pub(crate) proxy_mode: crate::proxy::PluginMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) image_rules: Vec<crate::repair::ImageRepairRule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    discovery: Option<Discovery>,
}
pub(crate) struct Installed {
    pub(crate) entry: IndexEntry,
    pub(crate) base_site_origin: Option<String>,
    worker: Option<Worker>,
    pub(crate) network: Arc<Network>,
    store: Arc<Store>,
    pub(crate) logs: Logs,
    source_error: Option<PluginError>,
    error: Option<PluginError>,
    pub(crate) revision: String,
    code_digest: String,
    retired: bool,
    source_health: source_health::SavedCheck,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginInfo {
    pub meta: Meta,
    pub enabled: bool,
    pub configured_enabled: bool,
    pub group_enabled: bool,
    pub source_invalid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_check_query: Option<String>,
    pub source: Option<String>,
    pub origin: Option<PluginOrigin>,
    pub can_restore: bool,
    pub status: String,
    pub methods: Vec<String>,
    pub error: Option<PluginError>,
    pub endpoint: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_override: Option<SiteOverride>,
    pub site_auto_adjust: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_site_change: Option<DetectedSiteChange>,
    pub revision: String,
    pub proxy_mode: crate::proxy::PluginMode,
    pub default_proxy_enabled: bool,
    pub default_proxy_policy: crate::proxy::Policy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_rules: Vec<crate::repair::ImageRepairRule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_diagnostics: Option<crate::repair::ImageDiagnosticsSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_check: Option<SourceCheck>,
}
pub struct PluginManager {
    media_capabilities: Mutex<crate::capabilities::MediaCapabilities>,
    pub(crate) root: PathBuf,
    document_reader: Option<Arc<dyn DocumentReader>>,
    web_login: Option<Arc<dyn crate::web_login::WebLoginProvider>>,
    debug_logger: Option<Arc<dyn Fn(&str) + Send + Sync>>,
    plugins: tokio::sync::RwLock<BTreeMap<String, Arc<tokio::sync::Mutex<Installed>>>>,
    pub(crate) mutation: tokio::sync::Mutex<()>,
    strict: Option<bool>,
    cooldown: Arc<Mutex<HashMap<String, Instant>>>,
    pub(crate) distribution_network: Arc<Network>,
    distribution: distribution::Distribution,
    sync: plugin_sync::PluginSync,
    updater: updater::Updater,
    pub(crate) playback_gate: tokio::sync::RwLock<()>,
    pub(crate) resolver_preferences: crate::resolver_preferences::ResolverPreferences,
    pub sessions: crate::media::MediaSessions,
    pub(crate) diagnostics: crate::diagnostics::Diagnostics,
    pub(crate) image_diagnostics: crate::repair::ImageTracker,
    pub(crate) torrent_transfers: crate::media::torrent::TorrentTransfers,
    pub(crate) stream_buffer_dir: PathBuf,
    pub(crate) disk_cache: Arc<crate::disk_cache::DiskCache>,
    pub(crate) downloads: crate::downloads::Downloads,
    pub library: crate::library::Library,
    stream_acceleration: Arc<std::sync::atomic::AtomicBool>,
}
impl PluginManager {
    pub async fn playback_diagnosis(&self, request_id: &str) -> Option<crate::PlaybackDiagnosis> {
        if let Some(report) = self.diagnostics.get(request_id) {
            return Some(report);
        }
        self.list().await.into_iter().filter_map(|plugin| plugin.source_check?.diagnosis)
            .find(|report| report.request_id() == request_id)
    }

    pub fn open(root: PathBuf) -> Result<Self> {
        Self::with_mode(root, None)
    }
    pub fn with_mode(root: PathBuf, strict: Option<bool>) -> Result<Self> {
        crate::ensure_rustls_provider();
        let cache_dir = root.join(".cache");
        Self::with_cache_dir(root, cache_dir, strict)
    }
    pub fn with_cache_dir(root: PathBuf, cache_dir: PathBuf, strict: Option<bool>) -> Result<Self> {
        std::fs::create_dir_all(&root)?;
        let cooldown: Arc<Mutex<HashMap<String, Instant>>> = Default::default();
        let mut plugins = BTreeMap::new();
        let path = root.join("index.json");
        let index: Vec<IndexEntry> = if path.exists() {
            serde_json::from_slice(&std::fs::read(path)?)
                .map_err(|_| PluginError::internal("插件索引损坏，原文件已保留"))?
        } else {
            vec![]
        };
        for mut entry in index {
            let indexed = Meta::parse(serde_json::to_value(&entry.meta).unwrap())?;
            let dir = root.join(&indexed.id);
            let code = std::fs::read_to_string(dir.join("plugin.js"));
            let raw_code = code.as_deref().unwrap_or_default().to_owned();
            let health = source_health::SavedCheck::open(&dir, &raw_code);
            let code_digest = crate::disk_cache::digest(&raw_code);
            let cached_source = entry.discovery.as_ref().is_some_and(|discovery| {
                discovery.source == Discovery::source_key(&indexed, &code_digest)
            });
            if !cached_source {
                entry.discovery = None;
            }
            let recovered = code.map_err(PluginError::from).and_then(|code| {
                if cached_source {
                    Ok(indexed.clone())
                } else {
                    runtime::inspect(&code)
                }
            });
            let mut error = None;
            match recovered {
                Ok(meta) if meta.id == indexed.id => {
                    if serde_json::to_value(&meta).unwrap()
                        != serde_json::to_value(&indexed).unwrap()
                    {
                        entry.usable = false;
                    }
                    entry.meta = meta;
                }
                Ok(_) => error = Some(PluginError::invalid("插件文件与索引身份不一致")),
                Err(e) => error = Some(e),
            }
            let mut installed = Self::installed(dir, entry, strict, cooldown.clone(), health, code_digest, &raw_code)?;
            installed.source_error = error;
            plugins.insert(indexed.id, Arc::new(tokio::sync::Mutex::new(installed)));
        }
        let library = crate::library::Library::open(root.join("library.json"))?;
        let updater = updater::Updater::open(root.clone())?;
        let resolver_preferences = crate::resolver_preferences::ResolverPreferences::open(
            root.join("resolver-preferences.json"),
        )?;
        let torrent_transfers = crate::media::torrent::TorrentTransfers::new(cache_dir.join("torrent"));
        let stream_buffer_dir = cache_dir.join("stream-buffer");
        crate::media::cleanup_stream_buffers(&stream_buffer_dir);
        let disk_cache = Arc::new(crate::disk_cache::DiskCache::open(&root, cache_dir)?);
        let distribution_network = Arc::new(Self::new_distribution_network(&root, strict, cooldown.clone())?);
        let accel_enabled = std::fs::read(root.join("stream-acceleration.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|value| value["enabled"].as_bool())
            .unwrap_or(true);
        let stream_acceleration = Arc::new(std::sync::atomic::AtomicBool::new(accel_enabled));
        let sessions = crate::media::MediaSessions::with_acceleration(stream_acceleration.clone());
        Ok(Self {
            media_capabilities: Default::default(),
            downloads: crate::downloads::Downloads::open(root.join("downloads"))?,
            root,
            document_reader: None,
            web_login: None,
            debug_logger: None,
            plugins: tokio::sync::RwLock::new(plugins),
            mutation: tokio::sync::Mutex::new(()),
            strict,
            cooldown,
            distribution_network,
            distribution: Default::default(),
            sync: Default::default(),
            updater,
            playback_gate: Default::default(),
            resolver_preferences,
            sessions,
            diagnostics: Default::default(),
            image_diagnostics: Default::default(),
            torrent_transfers,
            stream_buffer_dir,
            disk_cache,
            library,
            stream_acceleration,
        })
    }
    pub fn with_web_login(mut self, provider: Arc<dyn crate::web_login::WebLoginProvider>) -> Self {
        self.web_login = Some(provider);
        self
    }
    pub fn with_document_reader(mut self, reader: Arc<dyn DocumentReader>) -> Self {
        self.document_reader = Some(reader);
        self
    }
    pub fn with_debug_logger(mut self, logger: Arc<dyn Fn(&str) + Send + Sync>) -> Self {
        self.debug_logger = Some(logger);
        self
    }
    pub(crate) fn debug_log(&self, message: &str) {
        if let Some(logger) = &self.debug_logger {
            logger(message);
        }
    }
    pub(crate) fn debug_logger_clone(&self) -> Option<Arc<dyn Fn(&str) + Send + Sync>> {
        self.debug_logger.clone()
    }
    pub async fn configure_media(
        &self,
        media: crate::capabilities::MediaCapabilities,
    ) -> Result<bool> {
        media.validate()?;
        let _playback = self.playback_gate.write().await;
        let _mutation = self.mutation.lock().await;
        {
            let mut current = self.media_capabilities.lock().unwrap();
            if *current == media {
                return Ok(false);
            }
            *current = media;
        }
        // Environment is a load-time snapshot: cancel old workers and sessions;
        // the next list/call initializes using the new capabilities.
        let plugins = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for plugin in plugins {
            let mut p = plugin.lock().await;
            if let Some(worker) = p.worker.take() {
                worker.stop();
            }
            self.sessions.release_plugin(&p.entry.meta.id);
            p.revision = uuid::Uuid::new_v4().to_string();
            p.error = None;
        }
        Ok(true)
    }
    fn installed(
        dir: PathBuf,
        entry: IndexEntry,
        strict: Option<bool>,
        cooldown: Arc<Mutex<HashMap<String, Instant>>>,
        source_health: source_health::SavedCheck,
        code_digest: String,
        source: &str,
    ) -> Result<Installed> {
        std::fs::create_dir_all(&dir)?;
        let network = Network::new(entry.meta.clone(), dir.clone(), strict, cooldown)?;
        network.set_proxy_mode(entry.proxy_mode);
        let base_site_origin = endpoints::derive_base_site_origin(&entry, source);
        let installed = Installed {
            network: Arc::new(network),
            store: Arc::new(Store::open(dir.join("storage.json"))?),
            entry,
            base_site_origin,
            worker: None,
            logs: Default::default(),
            source_error: None,
            error: None,
            revision: uuid::Uuid::new_v4().to_string(),
            code_digest,
            retired: false,
            source_health,
        };
        Self::sync_site_state(&installed);
        Ok(installed)
    }

    fn sync_site_state(p: &Installed) {
        let active = endpoints::effective_site_origin(&p.entry, p.base_site_origin.as_deref());
        let rewrite = endpoints::site_rewrite_pair(&p.entry, p.base_site_origin.as_deref());
        p.network.set_site_config(active, rewrite);
    }
    async fn index_entries(&self) -> BTreeMap<String, IndexEntry> {
        let plugins = self.plugins.read().await;
        let mut entries = BTreeMap::new();
        for (id, plugin) in plugins.iter() {
            entries.insert(id.clone(), plugin.lock().await.entry.clone());
        }
        entries
    }
    fn save_index(&self, entries: &[&IndexEntry]) -> Result<()> {
        atomic_write(
            &self.root.join("index.json"),
            &serde_json::to_vec_pretty(entries)
                .map_err(|_| PluginError::internal("无法保存插件索引"))?,
        )
    }
    pub(crate) async fn save(&self) -> Result<()> {
        self.save_index(&self.index_entries().await.values().collect::<Vec<_>>())
    }
    async fn commit_entries(&self, entries: BTreeMap<String, IndexEntry>) -> Result<()> {
        self.commit_entries_with(entries, |index| {
            if index.is_empty() {
                Ok(())
            } else {
                self.save_index(index)
            }
        })
        .await
    }
    // Callers hold mutation while staging entry configurations and committing them together.
    async fn commit_entries_with(
        &self,
        mut entries: BTreeMap<String, IndexEntry>,
        persist: impl FnOnce(&[&IndexEntry]) -> Result<()>,
    ) -> Result<()> {
        if entries.is_empty() {
            return persist(&[]);
        }
        let plugins = self.plugins.read().await;
        let mut staged = Vec::with_capacity(plugins.len());
        for (id, plugin) in plugins.iter() {
            let plugin = plugin.lock().await;
            let next = entries.remove(id).map(|configuration| IndexEntry {
                enabled: configuration.enabled,
                group_disabled: configuration.group_disabled,
                source_invalid: configuration.source_invalid,
                source_check_query: configuration.source_check_query,
                settings: configuration.settings,
                endpoint: configuration.endpoint,
                site_override: configuration.site_override,
                site_auto_adjust: configuration.site_auto_adjust,
                detected_site_change: configuration.detected_site_change,
                proxy_mode: configuration.proxy_mode,
                image_rules: configuration.image_rules,
                ..plugin.entry.clone()
            });
            staged.push((plugin, next));
        }
        let index: Vec<_> = staged
            .iter()
            .map(|(plugin, next)| next.as_ref().unwrap_or(&plugin.entry))
            .collect();
        persist(&index)?;
        for (mut plugin, next) in staged {
            if let Some(next) = next {
                let enable_changed = plugin.entry.effective_enabled() != next.effective_enabled();
                let settings_changed = Self::settings(&plugin.entry) != Self::settings(&next);
                let endpoint_changed = plugin.entry.endpoint != next.endpoint;
                let site_changed = plugin.entry.site_override != next.site_override;
                let image_rules_changed = plugin.entry.image_rules != next.image_rules;
                if enable_changed || settings_changed || endpoint_changed || site_changed || image_rules_changed {
                    self.sessions.release_plugin(&next.meta.id);
                }
                if enable_changed || settings_changed || endpoint_changed || site_changed {
                    if let Some(worker) = plugin.worker.take() {
                        worker.stop();
                    }
                    plugin.error = None;
                }
                // Keep a staged update usable when the plugin is paused before installation.
                if settings_changed || endpoint_changed || site_changed || image_rules_changed {
                    plugin.revision = uuid::Uuid::new_v4().to_string();
                }
                if plugin.entry.proxy_mode != next.proxy_mode {
                    plugin.network.set_proxy_mode(next.proxy_mode);
                    crate::proxy::mark_changed();
                }
                plugin.entry = next;
                if endpoint_changed || site_changed {
                    if endpoint_changed {
                        let source = std::fs::read_to_string(
                            self.root.join(&plugin.entry.meta.id).join("plugin.js"),
                        )
                        .unwrap_or_default();
                        plugin.base_site_origin =
                            endpoints::derive_base_site_origin(&plugin.entry, &source);
                    }
                    Self::sync_site_state(&plugin);
                }
            }
        }
        Ok(())
    }
    pub(crate) async fn get(&self, id: &str) -> Result<Arc<tokio::sync::Mutex<Installed>>> {
        self.plugins
            .read()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| PluginError::new("NOT_FOUND", "插件未安装"))
    }
    fn settings(entry: &IndexEntry) -> Value {
        let mut v = serde_json::Map::new();
        for s in &entry.meta.settings {
            if let Some(k) = s["key"].as_str() {
                if let Some(val) = entry.settings.get(k).or_else(|| s.get("default")) {
                    v.insert(k.into(), val.clone());
                }
            }
        }
        Value::Object(v)
    }
    fn discovery_context(
        &self,
        p: &Installed,
        media: &crate::capabilities::MediaCapabilities,
    ) -> String {
        let context = json!([
            std::env::consts::OS,
            media,
            self.web_login.is_some(),
            p.entry.origin.as_ref().map(|origin| &origin.kind),
            Self::settings(&p.entry),
            p.entry.endpoint,
            p.entry.site_override,
        ]);
        crate::disk_cache::digest(&context.to_string())
    }
    fn cached_methods<'a>(&self, p: &'a Installed) -> Option<&'a [String]> {
        let discovery = p.entry.discovery.as_ref()?;
        let media = self.media_capabilities.lock().unwrap();
        (discovery.context == self.discovery_context(p, &media)).then_some(discovery.methods.as_slice())
    }
    pub(crate) fn methods<'a>(&self, p: &'a Installed) -> Option<&'a [String]> {
        p.worker.as_ref()
            .map(|worker| worker.methods.as_slice())
            .or_else(|| self.cached_methods(p))
    }
    pub(crate) fn supports_media_feature(&self, feature: &str) -> bool {
        use crate::capabilities::MediaFormat;
        let media = self.media_capabilities.lock().unwrap();
        match feature {
            "playback.torrent" => media.formats.contains(&MediaFormat::Progressive),
            "format.dash" => media.formats.contains(&MediaFormat::Dash),
            "subtitle.ass" => media.ass,
            _ => false,
        }
    }
    fn requirements(&self, meta: &Meta) -> Result<()> {
        for r in &meta.requires {
            let supported = match r.r#type.as_str() {
                "feature" if r.name == "webview" => self.web_login.is_some(),
                "api" if r.name == "webview.open" => self.web_login.is_some(),
                "feature" => r.name == "charset.legacy" || self.supports_media_feature(&r.name),
                "api" => [
                    "http.fetch",
                    "storage.get",
                    "storage.set",
                    "storage.delete",
                    "storage.clear",
                    "storage.keys",
                    "cookies.get",
                    "cookies.set",
                    "cookies.clear",
                    "html.parse",
                    "crypto.digest",
                    "crypto.hmac",
                    "crypto.aesEncrypt",
                    "crypto.aesDecrypt",
                    "crypto.rsaEncrypt",
                    "crypto.randomBytes",
                    "crypto.randomUUID",
                    "codec.base64Encode",
                    "codec.base64Decode",
                    "codec.hexEncode",
                    "codec.hexDecode",
                    "codec.utf8Encode",
                    "codec.utf8Decode",
                    "codec.decodeText",
                    "settings.get",
                    "settings.getAll",
                    "endpoint.url",
                ]
                .contains(&r.name.as_str()),
                _ => false,
            };
            if !supported {
                return Err(PluginError::new(
                    "UNSUPPORTED",
                    format!("缺少必需能力 {}:{}", r.r#type, r.name),
                ));
            }
        }
        Ok(())
    }
    async fn initialize(&self, p: &mut Installed, full: bool) -> Result<Worker> {
        if p.retired {
            return Err(PluginError::cancelled());
        }
        if !p.entry.effective_enabled() {
            return Err(PluginError::new("UNSUPPORTED", "插件已停用"));
        }
        if let Some(error) = &p.source_error {
            return Err(error.clone());
        }
        if !full {
            if let Some(w) = &p.worker {
                if let Some(error) = w.fault() {
                    p.error = Some(error.clone());
                    return Err(error);
                }
                if !w.closed() {
                    return Ok(w.clone());
                }
                if p.error.is_some() {
                    return Err(p.error.clone().unwrap());
                }
            }
        }
        if full {
            p.entry.discovery = None;
            self.sessions.release_plugin(&p.entry.meta.id);
            p.revision = uuid::Uuid::new_v4().to_string();
        }
        self.requirements(&p.entry.meta)?;
        if let Some(w) = p.worker.take() {
            w.stop();
        }
        let source = std::fs::read_to_string(self.root.join(&p.entry.meta.id).join("plugin.js"))?;
        if crate::disk_cache::digest(&source) != p.code_digest {
            return Err(PluginError::new(
                "UPSTREAM_CHANGED",
                "已安装的插件文件已变化，请重新导入",
            ));
        }
        let tvbox = p
            .entry
            .origin
            .as_ref()
            .and_then(|origin| crate::tvbox::Origin::from_kind(&origin.kind));
        let rewrite = endpoints::site_rewrite_pair(&p.entry, p.base_site_origin.as_deref());
        let source = if tvbox.is_some() {
            // Persisted TVBox sources carry site data and a copy of the adapter at import time.
            let meta = &p.entry.meta;
            let mut site = crate::tvbox::Site::from_code(&source)?;
            if matches!(tvbox, Some(crate::tvbox::Origin::Feed)) {
                if let Some((from, to)) = &rewrite {
                    if let Some(rewritten) = endpoints::rewrite_url_origin(&site.api, from, to) {
                        site.api = rewritten;
                    }
                }
            }
            site.code(&meta.id, &meta.name, &meta.version)
        } else if p
            .entry
            .origin
            .as_ref()
            .is_some_and(|origin| origin.kind == crate::kazumi::KIND)
        {
            let meta = &p.entry.meta;
            let mut rule = crate::kazumi::from_code(&source)?;
            if let Some((from, to)) = &rewrite {
                endpoints::rewrite_kazumi_rule(&mut rule, from, to);
            }
            crate::kazumi::code(&rule, &meta.id, &meta.name, &meta.version)
        } else {
            source
        };
        Self::sync_site_state(p);
        let worker_meta = p.entry.meta.clone();
        let worker_settings = Self::settings(&p.entry);
        let worker_store = p.store.clone();
        let worker_network = p.network.clone();
        let worker_logs = p.logs.clone();
        let worker_media = self.media_capabilities.lock().unwrap().clone();
        let worker_login = self.web_login.clone();
        let spawn = |endpoint: Value| {
            Worker::spawn(
                source.clone(),
                worker_meta.clone(),
                worker_settings.clone(),
                endpoint,
                worker_store.clone(),
                worker_network.clone(),
                worker_logs.clone(),
                worker_media.clone(),
                worker_login.clone(),
                tvbox,
            )
        };
        let initial_effective = endpoints::effective_endpoint(&p.entry);
        let mut w = spawn(initial_effective.clone()).await?;
        if full && w.methods.contains(&"endpoints.list".into()) {
            let result = w
                .call(
                    uuid::Uuid::new_v4().to_string(),
                    "endpoints.list".into(),
                    Transfer::from_json(json!({"refresh":false})),
                    p.entry.meta.budget("endpoints.list"),
                )
                .await?;
            let endpoints = model::validate_result(
                "endpoints.list",
                result.json(),
                p.entry.meta.allow_insecure_http,
            )?;
            let array = endpoints.as_array().unwrap();
            if array.is_empty() {
                w.stop();
                return Err(PluginError::internal("线路列表为空"));
            }
            let selected = array
                .iter()
                .find(|e| e["id"] == p.entry.endpoint["id"])
                .unwrap_or(&array[0])
                .clone();
            if selected != p.entry.endpoint {
                p.entry.endpoint = selected;
                if p.entry.site_override.as_ref().is_some_and(|ov| {
                    p.entry.endpoint["url"].as_str() == Some(ov.url.as_str())
                }) {
                    p.entry.site_override = None;
                }
                Self::sync_site_state(p);
            }
            let next_effective = endpoints::effective_endpoint(&p.entry);
            if next_effective != initial_effective {
                w.stop();
                w = spawn(next_effective).await?;
            }
        }
        p.worker = Some(w.clone());
        p.error = None;
        p.entry.usable = true;
        p.entry.discovery = Some(Discovery {
            source: Discovery::source_key(&p.entry.meta, &p.code_digest),
            context: self.discovery_context(p, &w.media),
            methods: w.methods.clone(),
        });
        Ok(w)
    }
    async fn initialize_if_needed(&self, p: &mut Installed) -> bool {
        if !p.entry.effective_enabled()
            || p.worker.is_some()
            || p.error.is_some()
            || p.source_error.is_some()
        {
            return false;
        }
        match self.initialize(p, true).await {
            Ok(_) => true,
            Err(error) => {
                p.error = Some(error);
                false
            }
        }
    }
    async fn initialize_configured(
        &self,
        plugin: Arc<tokio::sync::Mutex<Installed>>,
    ) -> Result<PluginInfo> {
        let (info, index_changed) = {
            let mut p = plugin.lock().await;
            let initialized = self.initialize_if_needed(&mut p).await;
            (self.info(&p), initialized)
        };
        if index_changed {
            self.save().await?;
        }
        Ok(info)
    }
    pub(crate) fn info(&self, p: &Installed) -> PluginInfo {
        let error = p.source_error.as_ref()
            .or(p.error.as_ref())
            .cloned()
            .or_else(|| p.worker.as_ref().and_then(Worker::fault));
        let enabled = p.entry.effective_enabled();
        let methods = if enabled && error.is_none() {
            self.methods(p).unwrap_or_default().to_vec()
        } else {
            Vec::new()
        };
        let status = if !enabled {
            "disabled"
        } else if error.as_ref().is_some_and(|e| e.code == "UNSUPPORTED") {
            "incompatible"
        } else if error.is_some() {
            "failed"
        } else if p.worker.as_ref().is_some_and(|w| !w.closed()) {
            "ready"
        } else {
            "unloaded"
        };
        PluginInfo {
            meta: p.entry.meta.clone(),
            enabled,
            configured_enabled: p.entry.enabled,
            group_enabled: !p.entry.group_disabled,
            source_invalid: p.entry.source_invalid,
            source_check_query: p.entry.source_check_query.clone(),
            source: p.entry.source.clone(),
            origin: p.entry.origin.clone(),
            can_restore: false,
            status: status.into(),
            methods,
            error,
            endpoint: endpoints::effective_endpoint(&p.entry),
            site_base_url: p
                .entry
                .endpoint["url"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| p.base_site_origin.clone()),
            site_override: p.entry.site_override.clone(),
            site_auto_adjust: p.entry.site_auto_adjust,
            detected_site_change: p.entry.detected_site_change.clone(),
            revision: p.revision.clone(),
            proxy_mode: p.entry.proxy_mode,
            default_proxy_enabled: crate::proxy::default_enabled(),
            default_proxy_policy: crate::proxy::default_policy(),
            image_rules: p.entry.image_rules.clone(),
            image_diagnostics: self.image_diagnostics.summary(&p.entry.meta.id),
            source_check: p.source_health.current(&p.entry, &p.network.proxy_fingerprint()),
        }
    }
    pub async fn list(&self) -> Vec<PluginInfo> {
        let all = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let pending = stream::iter(all)
            .map(|plugin| async move {
                let mut p = plugin.lock().await;
                let initialized = self.cached_methods(&p).is_none()
                    && self.initialize_if_needed(&mut p).await;
                let mut info = self.info(&p);
                info.can_restore = self.root.join(&info.meta.id).join("plugin.previous.json").exists();
                let resolver_route = (info.meta.kind == "resolver").then(|| p.network.proxy_fingerprint());
                let detection_routes = p.source_health.resolver_routes()
                    .filter(|routes| info.source_check.is_some() && !routes.is_empty())
                    .cloned();
                (info, resolver_route, detection_routes, initialized)
            })
            .buffered(if cfg!(any(
                target_os = "android",
                target_os = "ios",
                target_env = "ohos"
            )) {
                3
            } else {
                8
            });
        futures_util::pin_mut!(pending);
        let mut out = vec![];
        let mut resolver_routes = BTreeMap::new();
        let mut detection_routes = Vec::new();
        let mut index_changed = false;
        while let Some((info, route, routes, initialized)) = pending.next().await {
            index_changed |= initialized;
            if let Some(route) = route {
                resolver_routes.insert(info.meta.id.clone(), route);
            }
            if let Some(routes) = routes {
                detection_routes.push((out.len(), routes));
            }
            out.push(info);
        }
        if index_changed {
            let _mutation = self.mutation.lock().await;
            let _ = self.save().await;
        }
        for (index, routes) in detection_routes {
            if routes.iter().any(|(id, route)| resolver_routes.get(id) != Some(route)) {
                out[index].source_check = None;
            }
        }
        out
    }
    pub async fn initialize_enabled(&self) {
        let _mutation = self.mutation.lock().await;
        let plugins = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for plugin in plugins {
            let mut p = plugin.lock().await;
            self.initialize_if_needed(&mut p).await;
        }
        let _ = self.save().await;
    }
    pub(crate) fn media_capabilities_snapshot(&self) -> crate::capabilities::MediaCapabilities {
        self.media_capabilities.lock().unwrap().clone()
    }
    pub(crate) async fn stop_all_workers_and_wait(&self) {
        let list = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for plugin in list {
            let worker = plugin.lock().await.worker.take();
            if let Some(worker) = worker {
                let _ = worker.stop_and_wait().await;
            }
        }
    }
    pub(crate) async fn install_sandbox_plugin(
        &self,
        code: String,
        source: Option<String>,
        origin: Option<PluginOrigin>,
        proxy_mode: crate::proxy::PluginMode,
        enabled: bool,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<PluginInfo> {
        let _mutation = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            guard = self.mutation.lock() => guard,
        };
        let copy = code.clone();
        let meta = tokio::task::spawn_blocking(move || runtime::inspect(&copy))
            .await
            .map_err(|_| PluginError::internal("插件检查失败"))??;
        let mut staged = self
            .stage_install_locked(
                code,
                meta,
                source,
                origin,
                true,
                Some(enabled),
                None,
                None,
                false,
                false,
                false,
                cancel,
            )
            .await?;
        staged.guard.entry.proxy_mode = proxy_mode;
        staged.guard.network.set_proxy_mode(proxy_mode);
        if enabled {
            self.initialize_if_needed(&mut staged.guard).await;
        }
        let info = self.info(&staged.guard);
        drop(staged.guard);
        self.save().await?;
        Ok(info)
    }
    pub async fn import_code(
        &self,
        code: String,
        source: Option<String>,
        allow_downgrade: bool,
    ) -> Result<PluginInfo> {
        self.import_code_mode(code, source, allow_downgrade, false)
            .await
    }
    pub async fn import_code_mode(
        &self,
        code: String,
        source: Option<String>,
        allow_downgrade: bool,
        install_only: bool,
    ) -> Result<PluginInfo> {
        let origin = crate::miru::has_header(&code).then(|| PluginOrigin {
            kind: crate::miru::KIND.into(),
            location: source.clone().unwrap_or_else(|| "粘贴的内容".into()),
            manifest: None,
            manifest_name: None,
            collection: None,
            collection_name: None,
        });
        self.install_code(
            code,
            source,
            origin,
            allow_downgrade,
            Some(!install_only),
            None,
            false,
            None,
        )
        .await
    }
    async fn install_code(
        &self,
        code: String,
        source: Option<String>,
        origin: Option<PluginOrigin>,
        allow_downgrade: bool,
        enabled: Option<bool>,
        expected_revision: Option<&str>,
        restoring: bool,
        cancel: Option<&tokio_util::sync::CancellationToken>,
    ) -> Result<PluginInfo> {
        let cancel = cancel.cloned().unwrap_or_default();
        let _mutation = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            guard = self.mutation.lock() => guard,
        };
        let copy = code.clone();
        let meta = tokio::task::spawn_blocking(move || runtime::inspect(&copy))
            .await
            .map_err(|_| PluginError::internal("插件检查失败"))??;
        self.install_code_locked(
            code, meta, source, origin, allow_downgrade, enabled, expected_revision, restoring,
            &cancel,
        )
        .await
    }

    async fn install_code_locked(
        &self,
        code: String,
        meta: Meta,
        source: Option<String>,
        origin: Option<PluginOrigin>,
        allow_downgrade: bool,
        enabled: Option<bool>,
        expected_revision: Option<&str>,
        restoring: bool,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<PluginInfo> {
        self.install_code_locked_with_backup(
            code,
            meta,
            source,
            origin,
            allow_downgrade,
            enabled,
            expected_revision,
            restoring,
            false,
            cancel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn install_staged_for_batch(
        &self,
        code: String,
        meta: Meta,
        source: Option<String>,
        origin: Option<PluginOrigin>,
        allow_downgrade: bool,
        enabled: Option<bool>,
        expected_revision: Option<&str>,
        replaces_id: Option<&str>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(PluginInfo, Option<String>)> {
        let mut staged = {
            let _mutation = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                guard = self.mutation.lock() => guard,
            };
            self.stage_install_locked(
                code,
                meta,
                source,
                origin,
                allow_downgrade,
                enabled,
                expected_revision,
                replaces_id,
                false,
                false,
                false,
                cancel,
            )
            .await?
        };
        let replaced_id = staged.replaced_id.take();
        self.initialize_if_needed(&mut staged.guard).await;
        let mut info = self.info(&staged.guard);
        info.can_restore = staged.can_restore;
        Ok((info, replaced_id))
    }

    #[allow(clippy::too_many_arguments)]
    async fn stage_install_locked(
        &self,
        code: String,
        meta: Meta,
        source: Option<String>,
        origin: Option<PluginOrigin>,
        allow_downgrade: bool,
        enabled: Option<bool>,
        expected_revision: Option<&str>,
        replaces_id: Option<&str>,
        restoring: bool,
        force_backup: bool,
        track_rollback: bool,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<StagedInstall> {
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let existing_same = self.plugins.read().await.get(&meta.id).cloned();
        let replaced_target = if existing_same.is_none() {
            replaces_id
                .filter(|old_id| *old_id != meta.id)
                .and_then(|old_id| {
                    let plugins = self.plugins.try_read().ok()?;
                    plugins.get(old_id).cloned().map(|p| (old_id.to_owned(), p))
                })
        } else {
            None
        };
        let mut settings = BTreeMap::new();
        let mut endpoint = Value::Null;
        let mut site_override = None;
        let mut site_auto_adjust = false;
        let mut detected_site_change = None;
        let mut was_enabled = true;
        let mut source_invalid = false;
        let mut source_check_query = None;
        let mut proxy_mode = crate::proxy::PluginMode::Default;
        let mut image_rules = Vec::new();
        let mut previous = None;
        let previous_file = self.root.join(&meta.id).join("plugin.previous.json");
        let existing = existing_same.clone().or_else(|| replaced_target.as_ref().map(|(_, p)| p.clone()));
        let existing_id = if existing_same.is_some() {
            meta.id.as_str()
        } else if let Some((old_id, _)) = &replaced_target {
            old_id.as_str()
        } else {
            meta.id.as_str()
        };
        if let Some(p) = &existing {
            let p = p.lock().await;
            if expected_revision.is_some_and(|r| r != p.revision) {
                return Err(PluginError::invalid("插件已变化，请重新检查更新"));
            }
            let candidate_ver = model::version(&meta.version)?;
            let installed_ver = model::version(&p.entry.meta.version)?;
            let is_downgrade = candidate_ver < installed_ver;
            if is_downgrade && !allow_downgrade {
                let mut err = PluginError::invalid("该版本更低；确认降级后再导入");
                err.details = Some(json!({
                    "reason": "downgrade",
                    "installedVersion": p.entry.meta.version,
                    "candidateVersion": meta.version,
                }));
                return Err(err);
            }
            settings = p.entry.settings.clone();
            endpoint = p.entry.endpoint.clone();
            site_override = p.entry.site_override.clone();
            site_auto_adjust = p.entry.site_auto_adjust;
            detected_site_change = p.entry.detected_site_change.clone();
            was_enabled = p.entry.enabled;
            source_invalid = p.entry.source_invalid;
            source_check_query = p.entry.source_check_query.clone();
            proxy_mode = p.entry.proxy_mode;
            image_rules = p.entry.image_rules.clone();
            if existing_same.is_some() {
                let healthy = p.error.is_none()
                    && p.source_error.is_none()
                    && p.worker.as_ref().and_then(Worker::fault).is_none();
                let should_backup = !restoring
                    && (p.entry.usable
                        || (is_downgrade && healthy)
                        || ((force_backup || is_downgrade) && !previous_file.exists()));
                if should_backup {
                    previous = Some(distribution::Snapshot {
                        code: std::fs::read_to_string(self.root.join(existing_id).join("plugin.js"))?,
                        entry: p.entry.clone(),
                    });
                }
            }
        } else if expected_revision.is_some() {
            return Err(PluginError::invalid("插件已移除，请重新导入"));
        }
        if restoring {
            let snapshot: distribution::Snapshot = serde_json::from_slice(&std::fs::read(
                &previous_file,
            )?)
            .map_err(|_| PluginError::invalid("恢复文件损坏"))?;
            let current = settings;
            settings = snapshot.entry.settings;
            settings.extend(current);
        }
        settings.retain(|key, value| {
            meta.settings
                .iter()
                .find(|s| s["key"].as_str() == Some(key))
                .is_some_and(|s| model::validate_setting(s, value).is_ok())
        });
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let dir = self.root.join(&meta.id);
        std::fs::create_dir_all(&dir)?;
        if let Some((old_id, _)) = &replaced_target {
            let old_dir = self.root.join(old_id);
            for file_name in ["store.json", "cookies.json"] {
                let from = old_dir.join(file_name);
                let to = dir.join(file_name);
                if from.exists() && !to.exists() {
                    let _ = std::fs::copy(&from, &to);
                }
            }
        }
        let file = dir.join("plugin.js");
        if let Some(previous) = previous {
            atomic_write(
                &previous_file,
                &serde_json::to_vec(&previous)
                    .map_err(|_| PluginError::internal("无法保存恢复文件"))?,
            )?;
        }
        // Keep stale references from reinitializing against a replaced file. Wait for the old
        // thread to finish before reopening storage/cookies, so final writes are visible.
        let old_code = track_rollback.then(|| std::fs::read(&file).ok()).flatten();
        let mut entry = IndexEntry {
            meta: meta.clone(),
            enabled: enabled.unwrap_or(was_enabled),
            group_disabled: false,
            source_invalid,
            source_check_query,
            source,
            origin,
            usable: false,
            settings,
            endpoint,
            site_override,
            site_auto_adjust,
            detected_site_change,
            proxy_mode,
            image_rules,
            discovery: None,
        };
        if let Some(group) = entry.group_key() {
            entry.group_disabled = self.group_disabled(&group).await;
        }
        let mut old_guard = match &existing {
            Some(old) => Some(old.lock().await),
            None => None,
        };
        if let Some(old) = old_guard.as_mut() {
            if let Some(w) = old.worker.take() {
                w.stop_and_wait().await?;
            }
        }
        let health = source_health::SavedCheck::open(&dir, &code);
        let code_digest = crate::disk_cache::digest(&code);
        let mut p = Self::installed(
            dir.clone(),
            entry,
            self.strict,
            self.cooldown.clone(),
            health,
            code_digest,
            &code,
        )?;
        if existing_same.is_some() {
            if let Some(old) = old_guard.as_ref() {
                p.store = old.store.clone();
            }
        }
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        atomic_write(&file, code.as_bytes())?;
        if let Some(old) = old_guard.as_mut() {
            old.retired = true;
        }
        drop(old_guard);
        let mut migrated_from = None;
        if let Some((old_id, _)) = &replaced_target {
            self.sessions.release_plugin(old_id);
            self.plugins.write().await.remove(old_id);
            self.library.migrate_plugin(old_id, &meta.id)?;
            if let (Ok(target), Ok(root)) = (self.root.join(old_id).canonicalize(), self.root.canonicalize()) {
                if target.parent() == Some(root.as_path()) {
                    let _ = std::fs::remove_dir_all(target);
                }
            }
            self.disk_cache.remove_provider(old_id);
            self.sessions.remove_provider_cache(old_id);
            self.image_diagnostics.clear(old_id);
            let _ = self.dismiss_update(old_id);
            migrated_from = Some(old_id.clone());
        } else {
            self.sessions.release_plugin(&meta.id);
        }
        self.image_diagnostics.clear(&meta.id);
        let can_restore = dir.join("plugin.previous.json").exists();
        let plugin = Arc::new(tokio::sync::Mutex::new(p));
        let guard = plugin.clone().lock_owned().await;
        self.plugins.write().await.insert(meta.id.clone(), plugin);
        Ok(StagedInstall {
            guard,
            can_restore,
            existing: existing_same,
            old_code,
            file,
            id: meta.id,
            replaced_id: migrated_from,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn install_code_locked_with_backup(
        &self,
        code: String,
        meta: Meta,
        source: Option<String>,
        origin: Option<PluginOrigin>,
        allow_downgrade: bool,
        enabled: Option<bool>,
        expected_revision: Option<&str>,
        restoring: bool,
        force_backup: bool,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<PluginInfo> {
        let mut staged = self
            .stage_install_locked(
                code,
                meta,
                source,
                origin,
                allow_downgrade,
                enabled,
                expected_revision,
                None,
                restoring,
                force_backup,
                true,
                cancel,
            )
            .await?;
        self.initialize_if_needed(&mut staged.guard).await;
        let mut info = self.info(&staged.guard);
        info.can_restore = staged.can_restore;
        drop(staged.guard);
        if let Err(e) = self.save().await {
            if let Some(new) = self.plugins.write().await.remove(&staged.id) {
                if let Some(w) = new.lock().await.worker.take() {
                    w.stop();
                }
            }
            if let Some(bytes) = staged.old_code {
                atomic_write(&staged.file, &bytes)?;
            } else {
                let _ = std::fs::remove_file(&staged.file);
            }
            if let Some(old) = staged.existing {
                old.lock().await.retired = false;
                self.plugins.write().await.insert(staged.id, old);
            }
            return Err(e);
        }
        Ok(info)
    }
    pub async fn retry(&self, id: &str) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let p = self.get(id).await?;
        let info = {
            let mut p = p.lock().await;
            if let Err(e) = self.initialize(&mut p, true).await {
                p.error = Some(e);
            }
            self.info(&p)
        };
        self.save().await?;
        Ok(info)
    }
    pub async fn set_enabled(&self, id: &str, enabled: bool) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let mut entry = plugin.lock().await.entry.clone();
        if entry.enabled != enabled {
            entry.enabled = enabled;
            self.commit_entries(BTreeMap::from([(id.to_owned(), entry)]))
                .await?;
        }
        self.initialize_configured(plugin).await
    }
    pub async fn remove(&self, id: &str) -> Result<()> {
        let _mutation = self.mutation.lock().await;
        let p = self.get(id).await?;
        {
            let p = p.lock().await;
            if let Some(w) = &p.worker {
                w.stop();
            }
            self.sessions.release_plugin(id);
        }
        self.plugins.write().await.remove(id);
        self.save().await?;
        // The ID was validated on import/load; resolved target must remain an immediate child.
        let target = self.root.join(id).canonicalize()?;
        let root = self.root.canonicalize()?;
        if target.parent() != Some(root.as_path()) {
            return Err(PluginError::invalid("插件目录越界"));
        }
        std::fs::remove_dir_all(target)?;
        self.disk_cache.remove_provider(id);
        self.sessions.remove_provider_cache(id);
        self.image_diagnostics.clear(id);
        Ok(())
    }
    pub async fn call_transfer(
        &self,
        id: &str,
        method: &str,
        params: Transfer,
        request_id: String,
    ) -> Result<Transfer> {
        self.call_scoped(id, method, params, request_id, false, false)
            .await
    }
    pub(crate) async fn call_scoped(
        &self,
        id: &str,
        method: &str,
        mut params: Transfer,
        request_id: String,
        user_auth: bool,
        refresh_http: bool,
    ) -> Result<Transfer> {
        if request_id.is_empty() || request_id.len() > 128 {
            return Err(PluginError::invalid("requestId 无效"));
        }
        crate::forms::validate_params(method, &params.json())?;
        let plugin = self.get(id).await?;
        let (w, meta, logs) = {
            let mut p = plugin.lock().await;
            let full = p.worker.is_none() && self.cached_methods(&p).is_none();
            let w = self.initialize(&mut p, full).await?;
            if !w.methods.iter().any(|m| m == method) {
                return Err(PluginError::new("UNSUPPORTED", "插件未实现该方法"));
            }
            if matches!(
                method,
                "media.resolvePlayback" | "live.resolve" | "resolver.resolve"
            ) {
                let Transfer::Object(ref mut fields) = params else {
                    return Err(PluginError::invalid("播放参数必须是对象"));
                };
                fields.insert("codecs".into(), Transfer::from_json(json!(w.media.codecs)));
            }
            (w, p.entry.meta.clone(), p.logs.clone())
        };
        let result = w
            .call_scoped(
                request_id.clone(),
                method.into(),
                params,
                meta.budget(method),
                user_auth && method == "auth.submit",
                refresh_http,
            )
            .await
            .map_err(|mut e| {
                if matches!(e.code.as_str(), "AUTH_REQUIRED" | "AUTH_EXPIRED") {
                    e.plugin_id = Some(id.into());
                }
                e
            });
        if let Err(err) = self.reconcile_detected_site_change(id).await {
            crate::native::validation_log(&logs, "warn", &err.message, &request_id);
        }
        let result = result?;
        if method == "transformResource" {
            result.validate(8 * 1024 * 1024)?;
            return Ok(result);
        }
        let mut warnings = Vec::new();
        let validated = model::validate_result_with_warnings(
            method,
            result.json(),
            meta.allow_insecure_http,
            &mut warnings,
        );
        for warning in warnings {
            crate::native::validation_log(&logs, "warn", &warning, &request_id);
        }
        if let Err(e) = &validated {
            crate::native::validation_log(&logs, "error", &e.message, &request_id);
        }
        validated.map(Transfer::from_json)
    }
    pub async fn call(
        &self,
        id: &str,
        method: &str,
        params: Value,
        request_id: String,
    ) -> Result<Value> {
        self.call_transfer(id, method, Transfer::from_json(params), request_id)
            .await
            .map(|v| v.json())
    }
    pub(crate) fn torrent_route(&self, network: &Network) -> crate::media::torrent::TorrentRoute {
        use crate::media::torrent::TorrentRoute;
        if matches!(network.proxy_route(), crate::proxy::Route::Direct) {
            TorrentRoute::Direct { strict: network.strict(), dht: self.strict.is_none() }
        } else {
            TorrentRoute::ProxyRequired
        }
    }

    pub async fn cancel(&self, request_id: &str) {
        self.sessions.cancel_torrent_request(request_id);
        self.sessions.cancel_refresh_waiter(request_id);
        self.distribution.cancel(request_id);
        let list = self
            .plugins
            .read()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for p in list {
            if let Some(w) = &p.lock().await.worker {
                w.cancel(request_id);
            }
        }
    }
    pub async fn logs(&self, id: &str) -> Result<Vec<Value>> {
        let p = self.get(id).await?;
        let p = p.lock().await;
        let logs = p.logs.lock().unwrap().snapshot();
        Ok(logs)
    }
    pub async fn settings_get(&self, id: &str) -> Result<Value> {
        Ok(Self::settings(&self.get(id).await?.lock().await.entry))
    }

    pub(crate) async fn set_default_proxy(&self, options: &Value) -> Result<Value> {
        let _mutation = self.mutation.lock().await;
        let before = crate::proxy::routing_fingerprint();
        let next = crate::proxy::save_options(options).await.map_err(PluginError::invalid)?;
        if crate::proxy::routing_fingerprint() != before {
            self.release_torrents();
            self.image_diagnostics.clear_all();
        }
        Ok(next)
    }

    pub(crate) async fn set_proxy_mode(&self, id: &str, mode: crate::proxy::PluginMode) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let mut entry = plugin.lock().await.entry.clone();
        if entry.proxy_mode != mode {
            entry.proxy_mode = mode;
            self.commit_entries(BTreeMap::from([(id.to_owned(), entry)])).await?;
            self.release_torrents();
            self.image_diagnostics.clear(id);
        }
        let plugin = plugin.lock().await;
        Ok(self.info(&plugin))
    }

    pub fn release_torrents(&self) {
        self.sessions.release_torrents();
        self.downloads.cancel_torrents();
    }

    pub fn stream_acceleration_enabled(&self) -> bool {
        self.stream_acceleration
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn set_stream_acceleration(&self, enabled: bool) -> Result<bool> {
        let payload = serde_json::to_vec(&json!({ "enabled": enabled }))
            .map_err(|_| PluginError::internal("序列化加速配置失败"))?;
        atomic_write(&self.root.join("stream-acceleration.json"), &payload)?;
        self.stream_acceleration
            .store(enabled, std::sync::atomic::Ordering::Release);
        self.sessions.apply_acceleration_enabled(enabled);
        Ok(enabled)
    }
    pub async fn settings_set(&self, id: &str, key: String, value: Value) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let mut entry = plugin.lock().await.entry.clone();
        let setting = entry
            .meta
            .settings
            .iter()
            .find(|s| s["key"] == key)
            .ok_or_else(|| PluginError::invalid("未知设置 key"))?;
        model::validate_setting(setting, &value)?;
        if entry.settings.get(&key) != Some(&value) {
            entry.settings.insert(key, value);
            self.commit_entries(BTreeMap::from([(id.to_owned(), entry)]))
                .await?;
        }
        self.initialize_configured(plugin).await
    }
    pub async fn endpoint_set(&self, id: &str, endpoint_id: &str) -> Result<PluginInfo> {
        let entries = self
            .call(
                id,
                "endpoints.list",
                json!({"refresh":false}),
                uuid::Uuid::new_v4().to_string(),
            )
            .await?;
        let selected = entries
            .as_array()
            .and_then(|a| a.iter().find(|e| e["id"] == endpoint_id))
            .ok_or_else(|| PluginError::invalid("线路 ID 不存在"))?
            .clone();
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let info = {
            let mut p = plugin.lock().await;
            if !p.entry.effective_enabled() {
                return Err(PluginError::cancelled());
            }
            p.entry.endpoint = selected;
            p.entry.site_override = None;
            p.entry.detected_site_change = None;
            Self::sync_site_state(&p);
            p.revision = uuid::Uuid::new_v4().to_string();
            self.sessions.release_plugin(id);
            self.image_diagnostics.clear(id);
            if let Some(w) = p.worker.take() {
                w.stop();
            }
            if let Err(e) = self.initialize(&mut p, false).await {
                p.error = Some(e);
            }
            self.info(&p)
        };
        self.save().await?;
        Ok(info)
    }
    pub(crate) async fn network(&self, id: &str) -> Result<Arc<Network>> {
        let p = self.get(id).await?;
        let p = p.lock().await;
        if !p.entry.effective_enabled() {
            return Err(PluginError::new("UNSUPPORTED", "插件已停用"));
        }
        Ok(p.network.clone())
    }
    pub(crate) async fn disk_media_scope(&self, id: &str, revision: &str) -> Option<Value> {
        let plugin = self.get(id).await.ok()?;
        let plugin = plugin.lock().await;
        (plugin.revision == revision && plugin.entry.effective_enabled() && !plugin.retired)
            .then(|| json!([plugin.code_digest, plugin.entry.endpoint, plugin.entry.site_override, plugin.entry.settings, plugin.entry.image_rules]))
    }

    pub(crate) async fn is_public_artwork_provider(&self, id: &str) -> bool {
        let Ok(plugin) = self.get(id).await else {
            return false;
        };
        let plugin = plugin.lock().await;
        !plugin.network.has_web_login()
            && self.methods(&plugin).is_some_and(|methods| {
                !methods.iter().any(|method| method.starts_with("auth."))
            })
    }

    pub(crate) async fn http_cache_bytes(&self, clear: bool) -> usize {
        let mut total = self.sessions.playlist_cache_bytes(clear);
        let plugins: Vec<_> = self.plugins.read().await.values().cloned().collect();
        for plugin in plugins {
            total += plugin.lock().await.network.response_cache_bytes(clear);
        }
        total
    }

    pub(crate) async fn with_asset_provider(
        &self,
        id: &str,
        register: impl FnOnce(&Meta, Arc<Network>, String, &[crate::repair::ImageRepairRule]) -> Result<Value>,
    ) -> Result<Value> {
        let plugin = self.get(id).await?;
        let plugin = plugin.lock().await;
        if plugin.retired {
            return Err(PluginError::cancelled());
        }
        if !plugin.entry.effective_enabled() {
            return Err(PluginError::new("UNSUPPORTED", "插件已停用"));
        }
        register(
            &plugin.entry.meta,
            plugin.network.clone(),
            plugin.revision.clone(),
            &plugin.entry.image_rules,
        )
    }
    pub async fn meta(&self, id: &str) -> Result<Meta> {
        Ok(self.get(id).await?.lock().await.entry.meta.clone())
    }
    pub(crate) async fn revision(&self, id: &str) -> Result<String> {
        let p = self.get(id).await?;
        let p = p.lock().await;
        if !p.entry.effective_enabled() {
            return Err(PluginError::cancelled());
        }
        Ok(p.revision.clone())
    }
}
impl Drop for PluginManager {
    fn drop(&mut self) {
        if let Ok(all) = self.plugins.try_read() {
            for p in all.values() {
                if let Ok(p) = p.try_lock() {
                    if let Some(w) = &p.worker {
                        w.stop();
                    }
                }
            }
        }
    }
}
