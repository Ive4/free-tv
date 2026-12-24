//! App-local upstream proxy preferences. WebView loopback routing is separate.
//! Required Notice: Copyright (c) 2026 HGhubX contributors (https://github.com/zxsos/HGhubX)
//! Adapted under PolyForm Noncommercial 1.0.0; see the root LICENSE for terms.
//! Adopted from zhujinrun/HGhubX, with atomic state/persistence and URL validation.

use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::{collections::{BTreeMap, HashMap, HashSet}, net::SocketAddr};

#[cfg(feature = "builtin-proxy")]
mod embedded;
#[cfg(feature = "builtin-proxy")]
mod ingress;
pub(crate) mod auto;
pub(crate) enum ConnectAction {
    Stop,
    SwitchRoute,
    RetryNode,
}

pub(crate) enum DialReceipt {
    #[cfg(feature = "builtin-proxy")]
    Builtin(Arc<embedded::Dial>),
}

impl DialReceipt {
    pub(crate) fn connect_action(&self, _error: &reqwest::Error) -> ConnectAction {
        match *self {
            #[cfg(feature = "builtin-proxy")]
            Self::Builtin(ref dial) => dial.connect_action(_error),
        }
    }

    pub(crate) fn response_path(&self) -> Option<String> {
        match *self {
            #[cfg(feature = "builtin-proxy")]
            Self::Builtin(ref dial) => dial.response_path(),
        }
    }

    pub(crate) fn promote_pinned(&self) -> bool {
        match *self {
            #[cfg(feature = "builtin-proxy")]
            Self::Builtin(ref dial) => dial.promote_pinned(),
        }
    }

    pub(crate) fn fail_pinned(&self, _error: &reqwest::Error) {
        match *self {
            #[cfg(feature = "builtin-proxy")]
            Self::Builtin(ref dial) => dial.fail_pinned(_error),
        }
    }

    pub(crate) fn is_failed(&self) -> bool {
        match *self {
            #[cfg(feature = "builtin-proxy")]
            Self::Builtin(ref dial) => dial.is_failed(),
        }
    }
}

pub const MAX_PROFILE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PROFILES: usize = 32;
#[cfg(feature = "builtin-proxy")]
const MAX_DRAFTS: usize = 16;
const MAX_PROFILE_NAME_CHARS: usize = 80;
pub const BUILTIN_AVAILABLE: bool = cfg!(feature = "builtin-proxy");

fn validate_safe_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn normalize_profile_name(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("请填写配置名称".into());
    }
    if name.chars().any(char::is_control) {
        return Err("配置名称含控制字符".into());
    }
    if name.chars().count() > MAX_PROFILE_NAME_CHARS {
        return Err("配置名称最多 80 个字符".into());
    }
    Ok(name.to_owned())
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct StoredBuiltin {
    id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    revision: String,
    #[serde(rename = "providerId", default, skip_serializing_if = "String::is_empty")]
    provider_id: String,
    name: String,
    #[serde(rename = "yaml")]
    contents: String,
    subscription: Option<String>,
    #[serde(rename = "updatedAt", skip_serializing_if = "Option::is_none")]
    updated_at: Option<u64>,
    groups: Vec<Value>,
    nodes: BTreeMap<String, String>,
}

impl StoredBuiltin {
    fn normalized(mut self) -> Self {
        if !validate_safe_id(&self.id) {
            self.id = uuid::Uuid::new_v4().to_string();
        }
        if !validate_safe_id(&self.revision) {
            self.revision = self.id.clone();
        }
        if !validate_safe_id(&self.provider_id) {
            self.provider_id = self.id.clone();
        }
        self
    }

    fn view(&self, live_groups: Option<Vec<Value>>) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "subscription": self.subscription.is_some(),
            "updatedAt": self.updated_at,
            "groups": live_groups.unwrap_or_else(|| self.groups.clone()),
            "nodes": self.nodes,
        })
    }
}

pub(crate) struct Builtin {
    id: String,
    revision: String,
    provider_id: String,
    name: String,
    contents: String,
    subscription: Option<String>,
    updated_at: Option<u64>,
    groups: Vec<Value>,
    nodes: BTreeMap<String, String>,
    #[cfg(feature = "builtin-proxy")]
    engine: Arc<tokio::sync::OnceCell<Box<embedded::Engine>>>,
    #[cfg(feature = "builtin-proxy")]
    persistent: std::sync::atomic::AtomicBool,
}

impl PartialEq for Builtin {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.revision == other.revision
    }
}
impl Eq for Builtin {}

impl Builtin {
    fn cache_id(&self) -> &str {
        &self.revision
    }

    #[cfg(feature = "builtin-proxy")]
    fn provider_dir_id(&self) -> &str {
        &self.provider_id
    }

    fn from_stored(stored: &StoredBuiltin, persistent: bool) -> Self {
        let _ = persistent;
        Self {
            id: stored.id.clone(),
            revision: stored.revision.clone(),
            provider_id: stored.provider_id.clone(),
            name: stored.name.clone(),
            contents: stored.contents.clone(),
            subscription: stored.subscription.clone(),
            updated_at: stored.updated_at,
            groups: stored.groups.clone(),
            nodes: stored.nodes.clone(),
            #[cfg(feature = "builtin-proxy")]
            engine: Arc::new(Default::default()),
            #[cfg(feature = "builtin-proxy")]
            persistent: std::sync::atomic::AtomicBool::new(persistent),
        }
    }

    fn to_stored(&self) -> StoredBuiltin {
        StoredBuiltin {
            id: self.id.clone(),
            revision: self.revision.clone(),
            provider_id: self.provider_id.clone(),
            name: self.name.clone(),
            contents: self.contents.clone(),
            subscription: self.subscription.clone(),
            updated_at: self.updated_at,
            groups: self.live_groups(),
            nodes: self.nodes.clone(),
        }
    }

    #[cfg(feature = "builtin-proxy")]
    fn engine_for_probe<'a>(
        &'a self,
        start_background: bool,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<&'a embedded::Engine, String>> + Send + 'a>,
    > {
        Box::pin(async move {
            let engine = self
                .engine
                .get_or_try_init(|| futures_util::FutureExt::boxed(embedded::Engine::build(self)))
                .await?;
            if start_background && self.persistent.load(std::sync::atomic::Ordering::Acquire) {
                engine.start_background_tasks();
            }
            Ok(engine.as_ref())
        })
    }

    #[cfg(feature = "builtin-proxy")]
    async fn engine(&self) -> Result<&embedded::Engine, String> {
        self.engine_for_probe(true).await
    }

    fn live_groups(&self) -> Vec<Value> {
        #[cfg(feature = "builtin-proxy")]
        if let Some(engine) = self.engine.get() {
            return engine.current_groups();
        }
        self.groups.clone()
    }

    #[cfg(feature = "builtin-proxy")]
    pub(crate) fn predicted_egress<'a>(
        &'a self,
        target: &'a url::Url,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send + 'a>> {
        Box::pin(async move {
            let engine = self.engine().await.ok()?;
            engine.predicted_egress(self, target).await
        })
    }

    #[cfg(feature = "builtin-proxy")]
    fn view(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "subscription": self.subscription.is_some(),
            "updatedAt": self.updated_at,
            "groups": self.live_groups(),
            "nodes": self.nodes,
        })
    }

    fn with_nodes(&self, nodes: BTreeMap<String, String>) -> Self {
        Self {
            id: self.id.clone(),
            revision: uuid::Uuid::new_v4().to_string(),
            provider_id: self.provider_id.clone(),
            name: self.name.clone(),
            contents: self.contents.clone(),
            subscription: self.subscription.clone(),
            updated_at: self.updated_at,
            groups: self.groups.clone(),
            nodes,
            #[cfg(feature = "builtin-proxy")]
            engine: Arc::new(Default::default()),
            #[cfg(feature = "builtin-proxy")]
            persistent: std::sync::atomic::AtomicBool::new(
                self.persistent.load(std::sync::atomic::Ordering::Acquire),
            ),
        }
    }

    fn with_identity(&self, id: String, name: String) -> Self {
        Self {
            id,
            revision: self.revision.clone(),
            provider_id: self.provider_id.clone(),
            name,
            contents: self.contents.clone(),
            subscription: self.subscription.clone(),
            updated_at: self.updated_at,
            groups: self.groups.clone(),
            nodes: self.nodes.clone(),
            #[cfg(feature = "builtin-proxy")]
            engine: self.engine.clone(),
            #[cfg(feature = "builtin-proxy")]
            persistent: std::sync::atomic::AtomicBool::new(
                self.persistent.load(std::sync::atomic::Ordering::Acquire),
            ),
        }
    }

    #[cfg(feature = "builtin-proxy")]
    fn ephemeral(&self) -> Self {
        Self {
            id: self.id.clone(),
            revision: self.revision.clone(),
            provider_id: self.provider_id.clone(),
            name: self.name.clone(),
            contents: self.contents.clone(),
            subscription: self.subscription.clone(),
            updated_at: self.updated_at,
            groups: self.groups.clone(),
            nodes: self.nodes.clone(),
            engine: Arc::new(Default::default()),
            persistent: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
    Direct,
    #[default]
    Proxy,
    Auto,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    System,
    Custom,
    Builtin,
}

impl Source {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "system" | "auto" | "" => Ok(Self::System),
            "custom" | "manual" => Ok(Self::Custom),
            "builtin" if BUILTIN_AVAILABLE => Ok(Self::Builtin),
            _ => Err("默认代理来源无效".into()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginMode {
    #[default]
    Default,
    Direct,
    Proxy,
    Auto,
}

#[derive(Clone)]
pub(crate) enum Route {
    System,
    Custom(String),
    Direct,
    Builtin(Arc<Builtin>),
    Unavailable,
    Auto(Box<Route>, u64, Arc<Mutex<auto::RequestPlan>>),
}

impl Route {
    pub(crate) fn cache_key(&self) -> String {
        match self {
            Self::System => "system".into(),
            Self::Direct => "direct".into(),
            Self::Custom(url) => crate::disk_cache::digest(url),
            Self::Builtin(profile) => format!("builtin:{}", profile.cache_id()),
            Self::Unavailable => "proxy-unavailable".into(),
            Self::Auto(proxy, generation, _) => format!("auto:{generation}:{}", proxy.cache_key()),
        }
    }

    pub(crate) fn persistent_key(&self) -> String {
        match self {
            Self::Auto(proxy, ..) => format!("auto:{}", proxy.persistent_key()),
            _ => self.cache_key(),
        }
    }

    pub(crate) fn stable(&self) -> bool {
        !matches!(self, Self::Auto(..) | Self::Builtin(_) | Self::Unavailable)
    }

    pub(crate) fn prefer_proxy(&self, preferred: Option<bool>) {
        if let Self::Auto(_, _, plan) = self {
            plan.lock().unwrap().preferred = preferred;
        }
    }

    pub(crate) fn builtin_revision(&self) -> u64 {
        match self {
            #[cfg(feature = "builtin-proxy")]
            Self::Builtin(profile) => profile.engine.get().map_or(0, |e| embedded::Engine::revision(e)),
            Self::Auto(proxy, ..) => proxy.builtin_revision(),
            _ => 0,
        }
    }
}

pub(crate) type RoutingFingerprint = (Source, Policy, String, Option<String>, bool);

#[derive(Clone, Serialize)]
struct Config {
    source: Source,
    policy: Policy,
    url: String,
    #[serde(rename = "activeProfileId", skip_serializing_if = "Option::is_none")]
    active_profile_id: Option<String>,
    #[serde(default)]
    profiles: Vec<StoredBuiltin>,
    #[serde(rename = "multiNodeMedia", default, skip_serializing_if = "std::ops::Not::not")]
    multi_node_media: bool,
    #[serde(skip)]
    active_profile: Option<Arc<Builtin>>,
}

impl PartialEq for Config {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
            && self.policy == other.policy
            && self.url == other.url
            && self.active_profile_id == other.active_profile_id
            && self.profiles == other.profiles
            && self.multi_node_media == other.multi_node_media
    }
}
impl Eq for Config {}

impl Default for Config {
    fn default() -> Self {
        Self {
            source: Source::System,
            policy: Policy::Proxy,
            url: String::new(),
            active_profile_id: None,
            profiles: Vec::new(),
            multi_node_media: false,
            active_profile: None,
        }
    }
}

impl Config {
    fn active_stored(&self) -> Option<&StoredBuiltin> {
        self.active_profile_id
            .as_deref()
            .and_then(|id| self.profiles.iter().find(|p| p.id == id))
            .or_else(|| self.profiles.first())
    }

    fn routing_fingerprint(&self) -> RoutingFingerprint {
        let custom_url = if self.source == Source::Custom {
            self.url.clone()
        } else {
            String::new()
        };
        let builtin_rev = if self.source == Source::Builtin {
            self.active_profile
                .as_ref()
                .map(|p| p.revision.clone())
                .or_else(|| self.active_stored().map(|p| p.revision.clone()))
        } else {
            None
        };
        (self.source, self.policy, custom_url, builtin_rev, self.multi_node_media)
    }

    fn route(&self, mode: PluginMode) -> Route {
        let policy = match mode {
            PluginMode::Default => self.policy,
            PluginMode::Direct => Policy::Direct,
            PluginMode::Proxy => Policy::Proxy,
            PluginMode::Auto => Policy::Auto,
        };
        if policy == Policy::Direct {
            return Route::Direct;
        }
        let proxy = match self.source {
            Source::System => Route::System,
            Source::Custom => Route::Custom(self.url.clone()),
            Source::Builtin => self
                .active_profile
                .clone()
                .map(Route::Builtin)
                .unwrap_or(Route::Unavailable),
        };
        if policy == Policy::Auto {
            Route::Auto(Box::new(proxy), generation(), Default::default())
        } else {
            proxy
        }
    }

    fn view(&self) -> Value {
        let profiles: Vec<Value> = self
            .profiles
            .iter()
            .map(|stored| {
                let live_groups = self
                    .active_profile
                    .as_ref()
                    .filter(|live| live.id == stored.id && live.revision == stored.revision)
                    .map(|live| live.live_groups());
                stored.view(live_groups)
            })
            .collect();
        let active_id = self
            .active_profile_id
            .as_deref()
            .filter(|id| self.profiles.iter().any(|p| p.id == *id))
            .or_else(|| self.profiles.first().map(|p| p.id.as_str()));
        let active_view = active_id.and_then(|id| {
            self.profiles
                .iter()
                .position(|p| p.id == id)
                .map(|idx| profiles[idx].clone())
        });
        json!({
            "source": self.source,
            "policy": self.policy,
            "enabled": self.policy != Policy::Direct,
            "url": self.url,
            "builtinAvailable": BUILTIN_AVAILABLE,
            "profile": active_view,
            "activeProfileId": active_id,
            "profiles": profiles,
            "multiNodeMedia": self.multi_node_media,
        })
    }

    fn decode(text: &str) -> Self {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        let url = normalize_proxy(value.get("url").and_then(Value::as_str).unwrap_or(""))
            .unwrap_or_default();
        let (source, policy) = if let Some(source) = value["source"].as_str() {
            let Ok(source) = Source::parse(source) else {
                return Self::default();
            };
            (source, policy(&value).unwrap_or_default())
        } else {
            let mode = value["mode"].as_str().unwrap_or("system").trim().to_ascii_lowercase();
            match mode.as_str() {
                "off" | "none" | "direct" => {
                    (if url.is_empty() { Source::System } else { Source::Custom }, Policy::Direct)
                }
                _ => match Source::parse(&mode) {
                    Ok(source) => (source, Policy::Proxy),
                    Err(_) => return Self::default(),
                },
            }
        };
        if source == Source::Custom && url.is_empty() {
            return Self::default();
        }
        let mut profiles = Vec::new();
        let mut active_profile_id = None;
        if let Some(entries) = value.get("profiles").and_then(Value::as_array) {
            let mut seen = HashSet::new();
            for entry in entries {
                if profiles.len() >= MAX_PROFILES {
                    break;
                }
                if let Ok(parsed) = serde_json::from_value::<StoredBuiltin>(entry.clone()) {
                    let stored = parsed.normalized();
                    if seen.insert(stored.id.clone()) {
                        profiles.push(stored);
                    }
                }
            }
            active_profile_id = value
                .get("activeProfileId")
                .and_then(Value::as_str)
                .filter(|id| profiles.iter().any(|p| p.id == *id))
                .map(str::to_owned)
                .or_else(|| profiles.first().map(|p| p.id.clone()));
        } else if let Ok(Some(legacy)) =
            serde_json::from_value::<Option<StoredBuiltin>>(value["profile"].clone())
        {
            let stored = legacy.normalized();
            active_profile_id = Some(stored.id.clone());
            profiles.push(stored);
        }
        let active_profile = if source == Source::Builtin {
            active_profile_id
                .as_deref()
                .and_then(|id| profiles.iter().find(|p| p.id == id))
                .map(|stored| Arc::new(Builtin::from_stored(stored, true)))
        } else {
            None
        };
        let multi_node_media = value
            .get("multiNodeMedia")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Self {
            source,
            policy,
            url,
            active_profile_id,
            profiles,
            multi_node_media,
            active_profile,
        }
    }
}

#[derive(Default)]
struct State {
    config: Config,
    path: Option<PathBuf>,
    drafts: Vec<Arc<Builtin>>,
}

impl State {
    fn find_draft(&self, id: &str) -> Result<&Arc<Builtin>, String> {
        self.drafts
            .iter()
            .find(|draft| draft.id == id)
            .ok_or_else(|| "代理配置草稿已失效".into())
    }

    #[cfg(feature = "builtin-proxy")]
    fn push_draft(&mut self, draft: Arc<Builtin>) {
        self.drafts.push(draft);
        if self.drafts.len() > MAX_DRAFTS {
            let overflow = self.drafts.len() - MAX_DRAFTS;
            self.drafts.drain(..overflow);
        }
    }

    fn resolve_builtin(
        &self,
        draft_id: Option<&str>,
        profile_id: Option<&str>,
    ) -> Result<Option<(Arc<Builtin>, bool)>, String> {
        if let Some(did) = draft_id {
            return Ok(Some((self.find_draft(did)?.clone(), false)));
        }
        if let Some(pid) = profile_id {
            if let Some(live) = self
                .config
                .active_profile
                .as_ref()
                .filter(|profile| profile.id == pid)
            {
                return Ok(Some((live.clone(), true)));
            }
            if let Some(stored) = self.config.profiles.iter().find(|profile| profile.id == pid) {
                return Ok(Some((Arc::new(Builtin::from_stored(stored, false)), false)));
            }
            return Err("指定的代理配置不存在".into());
        }
        if let Some(live) = self.config.active_profile.as_ref() {
            return Ok(Some((live.clone(), true)));
        }
        Ok(self
            .config
            .active_stored()
            .map(|stored| (Arc::new(Builtin::from_stored(stored, false)), false)))
    }

    fn bind(&mut self, dir: &Path) {
        let path = dir.join("proxy.json");
        self.config = std::fs::read_to_string(&path)
            .map(|text| Config::decode(&text))
            .unwrap_or_default();
        self.path = Some(path);
        self.drafts.clear();
    }

    fn set(&mut self, source: Source, enabled: bool, url: &str) -> Result<(), String> {
        let url = if source == Source::Custom || !url.trim().is_empty() {
            normalize_proxy(url)?
        } else {
            self.config.url.clone()
        };
        let active_profile = if source == Source::Builtin {
            self.config.active_profile.clone().or_else(|| {
                self.config
                    .active_stored()
                    .map(|stored| Arc::new(Builtin::from_stored(stored, true)))
            })
        } else {
            None
        };
        let config = Config {
            source,
            policy: if enabled { Policy::Proxy } else { Policy::Direct },
            url,
            active_profile_id: self.config.active_profile_id.clone(),
            profiles: self.config.profiles.clone(),
            multi_node_media: self.config.multi_node_media,
            active_profile,
        };
        self.save(config)
    }

    fn save(&mut self, config: Config) -> Result<(), String> {
        let path = self.path.as_ref().ok_or("代理设置尚未初始化")?;
        write_atomic(
            path,
            &serde_json::to_string(&config).expect("代理偏好可序列化"),
        )?;
        self.config = config;
        Ok(())
    }
}

fn prune_provider_caches(state_path: &Path, keep_provider_ids: &HashSet<String>) {
    let dir = state_path.with_file_name("proxy-providers");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if uuid::Uuid::parse_str(&name).is_ok() && !keep_provider_ids.contains(&name) {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) fn generation() -> u64 { GENERATION.load(std::sync::atomic::Ordering::Acquire) }
pub(crate) fn mark_changed() { GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel); }

static STATE: Lazy<RwLock<State>> = Lazy::new(|| RwLock::new(State::default()));

pub(crate) fn route(mode: PluginMode) -> Route {
    STATE.read().unwrap().config.route(mode)
}

pub(crate) fn routing_fingerprint() -> RoutingFingerprint {
    STATE.read().unwrap().config.routing_fingerprint()
}

pub(crate) fn default_enabled() -> bool {
    default_policy() != Policy::Direct
}

pub(crate) fn default_policy() -> Policy {
    STATE.read().unwrap().config.policy
}

pub fn bind(dir: &Path) {
    crate::ensure_rustls_provider();
    if let Ok(mut state) = STATE.write() {
        state.bind(dir);
    }
}

pub fn set(source: Source, enabled: bool, url: &str) -> Result<Value, String> {
    let mut state = STATE.write().map_err(|_| "代理设置锁失败")?;
    let previous = state.config.routing_fingerprint();
    state.set(source, enabled, url)?;
    if state.config.routing_fingerprint() != previous { mark_changed(); }
    Ok(state.config.view())
}

pub fn get() -> Value {
    STATE.read().unwrap().config.view()
}

fn policy(input: &Value) -> Result<Policy, String> {
    if let Some(value) = input.get("policy") {
        return serde_json::from_value(value.clone()).map_err(|_| "默认选路无效".into());
    }
    match input["enabled"].as_bool() {
        Some(true) => Ok(Policy::Proxy),
        Some(false) => Ok(Policy::Direct),
        None => Err("请选择默认选路".into()),
    }
}

fn validate_and_apply_nodes(
    groups: &[Value],
    current_nodes: &BTreeMap<String, String>,
    nodes_obj: &serde_json::Map<String, Value>,
) -> Result<Option<BTreeMap<String, String>>, String> {
    let mut choices = BTreeMap::new();
    for (group, node) in nodes_obj {
        let node = node.as_str().ok_or("节点选择格式无效")?;
        if !node.is_empty() {
            let valid = groups.iter().any(|g| {
                g["name"] == group.as_str()
                    && g["nodes"]
                        .as_array()
                        .is_some_and(|members| members.iter().any(|member| member == node))
            });
            if !valid {
                return Err("固定节点不在对应的代理组中".into());
            }
            choices.insert(group.clone(), node.to_owned());
        }
    }
    if choices != *current_nodes {
        Ok(Some(choices))
    } else {
        Ok(None)
    }
}

fn options(state: &State, input: &Value) -> Result<(Config, Vec<String>), String> {
    let mut source = Source::parse(input["source"].as_str().ok_or("缺少代理来源")?)?;
    let pol = policy(input)?;
    let url = if source == Source::Custom {
        normalize_proxy(input["url"].as_str().unwrap_or(""))?
    } else {
        state.config.url.clone()
    };

    let mut next_profiles = Vec::new();
    let mut consumed_drafts = Vec::new();
    let mut live_candidates: HashMap<String, Arc<Builtin>> = HashMap::new();
    let active_id: Option<String>;

    if let Some(entries) = input.get("profiles").and_then(Value::as_array) {
        if entries.len() > MAX_PROFILES {
            return Err("最多保存 32 个内置代理配置".into());
        }
        let mut seen_ids = HashSet::new();
        for entry in entries {
            let entry_id = entry["id"].as_str().filter(|s| !s.is_empty());
            let entry_draft_id = entry["draftId"].as_str().filter(|s| !s.is_empty());
            let (id, stored) = if let Some(did) = entry_draft_id {
                let draft = state.find_draft(did)?;
                consumed_drafts.push(did.to_owned());
                let id = match entry_id {
                    Some(eid) if validate_safe_id(eid) => eid.to_owned(),
                    Some(_) => return Err("代理配置标识无效".into()),
                    None => draft.id.clone(),
                };
                let name = match entry.get("name").and_then(Value::as_str) {
                    Some(raw) => normalize_profile_name(raw)?,
                    None => draft.name.clone(),
                };
                let live_groups = draft.live_groups();
                let updated = match entry.get("nodes").and_then(Value::as_object) {
                    Some(nodes_obj) => {
                        match validate_and_apply_nodes(&live_groups, &draft.nodes, nodes_obj)? {
                            Some(choices) => {
                                let mut next = draft.with_nodes(choices);
                                next.id = id.clone();
                                next.name = name;
                                next
                            }
                            None => draft.with_identity(id.clone(), name),
                        }
                    }
                    None => draft.with_identity(id.clone(), name),
                };
                let stored = updated.to_stored();
                live_candidates.insert(id.clone(), Arc::new(updated));
                (id, stored)
            } else if let Some(eid) = entry_id {
                let existing = state
                    .config
                    .profiles
                    .iter()
                    .find(|p| p.id == eid)
                    .ok_or_else(|| "指定的代理配置不存在".to_string())?;
                let live = state
                    .config
                    .active_profile
                    .as_ref()
                    .filter(|p| p.id == eid && p.revision == existing.revision);
                let groups_for_validation = live
                    .map(|p| p.live_groups())
                    .unwrap_or_else(|| existing.groups.clone());
                let name = match entry.get("name").and_then(Value::as_str) {
                    Some(raw) => normalize_profile_name(raw)?,
                    None => existing.name.clone(),
                };
                let mut updated = existing.clone();
                updated.name = name.clone();
                let nodes_changed = match entry.get("nodes").and_then(Value::as_object) {
                    Some(nodes_obj) => {
                        match validate_and_apply_nodes(
                            &groups_for_validation,
                            &existing.nodes,
                            nodes_obj,
                        )? {
                            Some(choices) => {
                                updated.nodes = choices;
                                updated.revision = uuid::Uuid::new_v4().to_string();
                                true
                            }
                            None => false,
                        }
                    }
                    None => false,
                };
                if !nodes_changed {
                    if let Some(live_profile) = live {
                        live_candidates.insert(
                            eid.to_owned(),
                            Arc::new(live_profile.with_identity(eid.to_owned(), name)),
                        );
                    }
                }
                (eid.to_owned(), updated)
            } else {
                return Err("代理配置条目缺少标识".into());
            };
            if !seen_ids.insert(id) {
                return Err("代理配置标识重复".into());
            }
            next_profiles.push(stored);
        }
        if next_profiles.is_empty()
            && (input["removeProfile"] == true || !state.config.profiles.is_empty())
            && source == Source::Builtin
        {
            source = Source::System;
        }
        active_id = if next_profiles.is_empty() {
            None
        } else if let Some(req_id) = input["activeProfileId"]
            .as_str()
            .or_else(|| input["profileId"].as_str())
            .filter(|id| next_profiles.iter().any(|p| p.id == *id))
        {
            Some(req_id.to_owned())
        } else if let Some(cur_id) = state
            .config
            .active_profile_id
            .as_deref()
            .filter(|id| next_profiles.iter().any(|p| p.id == *id))
        {
            Some(cur_id.to_owned())
        } else {
            next_profiles.first().map(|p| p.id.clone())
        };
    } else {
        next_profiles = state.config.profiles.clone();
        let mut next_active = state.config.active_profile_id.clone();
        if let Some(live) = state.config.active_profile.as_ref() {
            live_candidates.insert(live.id.clone(), live.clone());
        }
        let draft_id = input["draftId"].as_str().filter(|s| !s.is_empty());
        let profile_id = input["profileId"]
            .as_str()
            .or_else(|| input["activeProfileId"].as_str())
            .filter(|s| !s.is_empty());
        let add_profile = input["addProfile"] == true;
        if input["removeProfile"] == true {
            if draft_id.is_some() {
                return Err("移除代理配置时不能同时保存新配置".into());
            }
            let target = profile_id.or(next_active.as_deref()).map(str::to_owned);
            if let Some(rid) = target.as_deref() {
                next_profiles.retain(|p| p.id != rid);
                live_candidates.remove(rid);
            }
            if next_active.as_deref() == target.as_deref()
                || next_active
                    .as_deref()
                    .is_none_or(|id| !next_profiles.iter().any(|p| p.id == id))
            {
                next_active = next_profiles.first().map(|p| p.id.clone());
            }
            if next_profiles.is_empty() && source == Source::Builtin {
                source = Source::System;
            }
        } else if let Some(did) = draft_id {
            let draft = state.find_draft(did)?;
            consumed_drafts.push(did.to_owned());
            let name = match input.get("name").and_then(Value::as_str) {
                Some(raw) => normalize_profile_name(raw)?,
                None => draft.name.clone(),
            };
            let live_groups = draft.live_groups();
            if add_profile || next_profiles.is_empty() {
                if next_profiles.len() >= MAX_PROFILES {
                    return Err("最多保存 32 个内置代理配置".into());
                }
                let updated = match input.get("nodes").and_then(Value::as_object) {
                    Some(nodes_obj) => {
                        match validate_and_apply_nodes(&live_groups, &draft.nodes, nodes_obj)? {
                            Some(choices) => {
                                let mut next = draft.with_nodes(choices);
                                next.name = name;
                                next
                            }
                            None => draft.with_identity(draft.id.clone(), name),
                        }
                    }
                    None => draft.with_identity(draft.id.clone(), name),
                };
                let new_id = updated.id.clone();
                next_profiles.push(updated.to_stored());
                live_candidates.insert(new_id.clone(), Arc::new(updated));
                next_active = Some(new_id);
            } else {
                let idx = if let Some(pid) = profile_id {
                    next_profiles
                        .iter()
                        .position(|p| p.id == pid)
                        .ok_or_else(|| "指定的代理配置不存在".to_string())?
                } else {
                    next_active
                        .as_deref()
                        .and_then(|aid| next_profiles.iter().position(|p| p.id == aid))
                        .unwrap_or(0)
                };
                let keep_id = next_profiles[idx].id.clone();
                let updated = match input.get("nodes").and_then(Value::as_object) {
                    Some(nodes_obj) => {
                        match validate_and_apply_nodes(&live_groups, &draft.nodes, nodes_obj)? {
                            Some(choices) => {
                                let mut next = draft.with_nodes(choices);
                                next.id = keep_id.clone();
                                next.name = name;
                                next
                            }
                            None => draft.with_identity(keep_id.clone(), name),
                        }
                    }
                    None => draft.with_identity(keep_id.clone(), name),
                };
                next_profiles[idx] = updated.to_stored();
                live_candidates.insert(keep_id.clone(), Arc::new(updated));
                next_active = Some(keep_id);
            }
        } else {
            if let Some(pid) = profile_id {
                if !next_profiles.iter().any(|p| p.id == pid) {
                    return Err("指定的代理配置不存在".into());
                }
                next_active = Some(pid.to_owned());
            }
            if next_active.is_none() && !next_profiles.is_empty() {
                next_active = Some(next_profiles[0].id.clone());
            }
            if let Some(aid) = next_active.as_deref() {
                if let Some(idx) = next_profiles.iter().position(|p| p.id == aid) {
                    if let Some(raw_name) = input.get("name").and_then(Value::as_str) {
                        let name = normalize_profile_name(raw_name)?;
                        next_profiles[idx].name = name.clone();
                        if let Some(live) = live_candidates.get(aid).cloned() {
                            live_candidates
                                .insert(aid.to_owned(), Arc::new(live.with_identity(aid.to_owned(), name)));
                        }
                    }
                    if let Some(nodes_obj) = input.get("nodes").and_then(Value::as_object) {
                        let groups_for_validation = live_candidates
                            .get(aid)
                            .filter(|p| p.revision == next_profiles[idx].revision)
                            .map(|p| p.live_groups())
                            .unwrap_or_else(|| next_profiles[idx].groups.clone());
                        if let Some(choices) = validate_and_apply_nodes(
                            &groups_for_validation,
                            &next_profiles[idx].nodes,
                            nodes_obj,
                        )? {
                            next_profiles[idx].nodes = choices;
                            next_profiles[idx].revision = uuid::Uuid::new_v4().to_string();
                            live_candidates.remove(aid);
                        }
                    }
                }
            }
        }
        active_id = next_active;
    }

    if source == Source::Builtin && active_id.is_none() {
        return Err("请先导入内置代理配置".into());
    }
    let active_profile = if source == Source::Builtin {
        let aid = active_id.as_deref().expect("validated active profile id");
        let stored = next_profiles
            .iter()
            .find(|p| p.id == aid)
            .expect("validated active profile entry");
        let reused = live_candidates
            .remove(aid)
            .filter(|live| live.revision == stored.revision);
        Some(reused.unwrap_or_else(|| Arc::new(Builtin::from_stored(stored, true))))
    } else {
        None
    };

    let multi_node_media = input
        .get("multiNodeMedia")
        .and_then(Value::as_bool)
        .unwrap_or(state.config.multi_node_media);

    Ok((
        Config {
            source,
            policy: pol,
            url,
            active_profile_id: active_id,
            profiles: next_profiles,
            multi_node_media,
            active_profile,
        },
        consumed_drafts,
    ))
}

pub(crate) async fn save_options(input: &Value) -> Result<Value, String> {
    let (config, consumed_drafts) = options(&STATE.read().unwrap(), input)?;
    #[cfg(feature = "builtin-proxy")]
    if let Some(profile) = config
        .active_profile
        .as_ref()
        .filter(|_| config.source == Source::Builtin)
    {
        profile
            .persistent
            .store(true, std::sync::atomic::Ordering::Release);
        profile.engine().await?;
    } else {
        embedded::clear_active_host_resolver();
    }
    let mut state = STATE.write().unwrap();
    let routing_changed = state.config.routing_fingerprint() != config.routing_fingerprint();
    state.save(config)?;
    if input["profiles"].is_array() || input["removeProfile"] == true {
        state.drafts.clear();
    } else if !consumed_drafts.is_empty() {
        state.drafts.retain(|draft| !consumed_drafts.contains(&draft.id));
    }
    if let Some(path) = state.path.clone() {
        let mut keep_provider_ids: HashSet<String> = state
            .config
            .profiles
            .iter()
            .map(|p| p.provider_id.clone())
            .collect();
        for draft in &state.drafts {
            keep_provider_ids.insert(draft.provider_id.clone());
        }
        prune_provider_caches(&path, &keep_provider_ids);
    }
    if routing_changed {
        mark_changed();
    }
    Ok(state.config.view())
}

pub(crate) fn subscription(draft_id: Option<&str>, profile_id: Option<&str>) -> Result<String, String> {
    STATE
        .read()
        .unwrap()
        .resolve_builtin(draft_id, profile_id)?
        .and_then(|(profile, _)| profile.subscription.clone())
        .ok_or_else(|| "没有可用的代理订阅".into())
}

pub async fn prepare(contents: String, name: String, subscription: Option<String>) -> Result<Value, String> {
    if contents.len() > MAX_PROFILE_BYTES {
        return Err("代理配置超过 8 MiB".into());
    }
    #[cfg(feature = "builtin-proxy")]
    {
        let id = uuid::Uuid::new_v4().to_string();
        let mut draft = Builtin {
            id: id.clone(),
            revision: id.clone(),
            provider_id: id,
            name,
            contents,
            subscription,
            updated_at: None,
            groups: Vec::new(),
            nodes: BTreeMap::new(),
            engine: Arc::new(Default::default()),
            persistent: Default::default(),
        };
        let engine = futures_util::FutureExt::boxed(embedded::Engine::build(&draft)).await?;
        if draft.subscription.is_some() {
            draft.updated_at = Some(crate::store::now());
        }
        draft.groups = engine.groups.clone();
        draft.engine = Arc::new(tokio::sync::OnceCell::new_with(Some(engine)));
        let result = json!({"draftId": draft.id, "profile": draft.view()});
        STATE.write().unwrap().push_draft(Arc::new(draft));
        Ok(result)
    }
    #[cfg(not(feature = "builtin-proxy"))]
    {
        let _ = (contents, name, subscription);
        Err("当前平台未启用内置代理".into())
    }
}

/// Construct a route per request so changes apply to existing provider instances.
/// Reqwest handles Windows/macOS fixed proxies, environment variables and NO_PROXY.
pub(crate) fn configure(builder: reqwest::ClientBuilder, route: &Route) -> Result<reqwest::ClientBuilder, String> {
    crate::ensure_rustls_provider();
    let explicit = match route {
        Route::Direct => return Ok(builder.no_proxy()),
        Route::Custom(url) => Some(url.clone()),
        Route::Builtin(_) | Route::Auto(..) | Route::Unavailable => return Err("请求的代理路径不可用".into()),
        Route::System => std::env::var("HGHUB_PROXY").ok().filter(|s| !s.trim().is_empty())
            .or_else(platform_proxy),
    };
    match explicit {
        Some(url) => Ok(builder.no_proxy().proxy(reqwest::Proxy::all(url).map_err(|_| "代理配置无效")?)),
        None => Ok(builder),
    }
}

pub(crate) async fn resolve(
    route: &Route,
    target: &url::Url,
    strict: bool,
    timeout: std::time::Duration,
) -> Result<Vec<SocketAddr>, String> {
    #[cfg(feature = "builtin-proxy")]
    if matches!(route, Route::Builtin(_)) && matches!(target.host(), Some(url::Host::Domain(_))) {
        return Ok(Vec::new());
    }
    let _ = route;
    crate::network_policy::resolve_target_with_timeout(target, strict, timeout).await
}

pub(crate) fn multi_node_media_enabled() -> bool {
    #[cfg(feature = "builtin-proxy")]
    {
        STATE.read().unwrap().config.multi_node_media
    }
    #[cfg(not(feature = "builtin-proxy"))]
    {
        false
    }
}

pub(crate) fn multi_node_runtime_info() -> (bool, bool) {
    #[cfg(feature = "builtin-proxy")]
    {
        let state = STATE.read().unwrap();
        let ready = state.config.source == Source::Builtin && state.config.active_profile.is_some();
        (ready, state.config.multi_node_media)
    }
    #[cfg(not(feature = "builtin-proxy"))]
    {
        (false, false)
    }
}

pub(crate) async fn stripe_nodes(
    route: &Route,
    target: &url::Url,
    max_nodes: usize,
) -> Vec<(String, String)> {
    #[cfg(feature = "builtin-proxy")]
    {
        if !multi_node_media_enabled() || max_nodes < 2 {
            return Vec::new();
        }
        if let Route::Builtin(profile) = route {
            return futures_util::FutureExt::boxed(async move {
                match profile.engine().await {
                    Ok(engine) => engine.stripe_egresses(profile, target, max_nodes).await,
                    Err(_) => Vec::new(),
                }
            })
            .await;
        }
    }
    let _ = (route, target, max_nodes);
    Vec::new()
}

pub(crate) async fn configure_target(
    builder: reqwest::ClientBuilder,
    route: &Route,
    target: &url::Url,
    addresses: &[SocketAddr],
    strict: bool,
) -> Result<(reqwest::ClientBuilder, Option<DialReceipt>), String> {
    #[cfg(feature = "builtin-proxy")]
    if let Route::Builtin(profile) = route {
        let engine = profile.engine().await?;
        let (client, dial) = futures_util::FutureExt::boxed(engine.configure(
            builder, profile, target, addresses, strict,
        ))
        .await?;
        return Ok((client, Some(DialReceipt::Builtin(dial))));
    }
    let _ = (target, addresses, strict);
    configure(builder, route).map(|client| (client, None))
}

pub(crate) async fn configure_target_node(
    builder: reqwest::ClientBuilder,
    route: &Route,
    target: &url::Url,
    addresses: &[SocketAddr],
    strict: bool,
    preferred_node: &str,
) -> Result<(reqwest::ClientBuilder, Option<DialReceipt>), String> {
    #[cfg(feature = "builtin-proxy")]
    if let Route::Builtin(profile) = route {
        let engine = profile.engine().await?;
        let (client, dial) = futures_util::FutureExt::boxed(engine.configure_for_node(
            builder,
            profile,
            target,
            addresses,
            strict,
            preferred_node,
        ))
        .await?;
        return Ok((client, Some(DialReceipt::Builtin(dial))));
    }
    let _ = preferred_node;
    configure_target(builder, route, target, addresses, strict).await
}

#[cfg(target_os = "android")]
fn platform_proxy() -> Option<String> {
    // Android Wi-Fi fixed proxy. VPN/TUN routes are handled by the OS below sockets.
    use jni::objects::{JObject, JString, JValue};
    let context = ndk_context::android_context();
    let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    let result = (|| -> jni::errors::Result<Option<String>> {
        let get = |env: &mut jni::JNIEnv, key: &str| -> jni::errors::Result<String> {
            let key = JObject::from(env.new_string(key)?);
            let value = env.call_static_method("java/lang/System", "getProperty", "(Ljava/lang/String;)Ljava/lang/String;", &[JValue::Object(&key)])?.l()?;
            if value.is_null() { return Ok(String::new()); }
            Ok(env.get_string(&JString::from(value))?.into())
        };
        let host = get(&mut env, "http.proxyHost")?;
        let port = get(&mut env, "http.proxyPort")?;
        if host.is_empty() || port.parse::<u16>().ok().filter(|v| *v > 0).is_none() { return Ok(None); }
        let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host };
        Ok(Some(format!("http://{host}:{port}")))
    })();
    if env.exception_check().unwrap_or(false) { let _ = env.exception_clear(); }
    result.ok().flatten()
}

#[cfg(target_os = "linux")]
fn platform_proxy() -> Option<String> {
    if ["HTTP_PROXY","HTTPS_PROXY","ALL_PROXY","http_proxy","https_proxy","all_proxy"].iter().any(|k| std::env::var(k).is_ok_and(|v| !v.is_empty())) { return None; }
    fn setting(schema: &str, key: &str) -> Option<String> {
        let out = std::process::Command::new("gsettings").args(["get",schema,key]).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().trim_matches('\'').to_string())
    }
    if setting("org.gnome.system.proxy", "mode").as_deref() != Some("manual") { return None; }
    for (schema, scheme) in [("org.gnome.system.proxy.http","http"),("org.gnome.system.proxy.socks","socks5")] {
        let host = setting(schema,"host").unwrap_or_default();
        let port = setting(schema,"port").unwrap_or_default();
        if !host.is_empty() && port.parse::<u16>().ok().filter(|n|*n>0).is_some() {
            let host = if host.contains(':') { format!("[{host}]") } else {host};
            return Some(format!("{scheme}://{host}:{port}"));
        }
    }
    None
}

#[cfg(not(any(target_os = "android", target_os = "linux")))]
fn platform_proxy() -> Option<String> { None }

pub(crate) fn connection_error(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() { "连接超时，请检查代理与网络" }
    else if error.is_connect() { "无法连接代理或目标服务器，请检查地址、认证与网络" }
    else if error.is_body() || error.is_decode() { "服务器响应读取失败" }
    else { "HTTP 请求失败" }
}

fn draft_route(source: Source, enabled: bool, url: &str) -> Result<Route, String> {
    match (source, enabled) {
        (_, false) => Ok(Route::Direct),
        (Source::System, true) => Ok(Route::System),
        (Source::Custom, true) => Ok(Route::Custom(normalize_proxy(url)?)),
        (Source::Builtin, true) => Err("请选择内置代理配置".into()),
    }
}

pub async fn probe(source: Source, enabled: bool, url: &str, target: &str) -> Result<Value, String> {
    probe_route(draft_route(source, enabled, url)?, target).await
}

pub(crate) async fn probe_options(network: &crate::network::Network, input: &Value, target: &str) -> Result<Value, String> {
    let (config, _) = options(&STATE.read().unwrap(), input)?;
    #[cfg(feature = "builtin-proxy")]
    let config = {
        let mut config = config;
        if config.source == Source::Builtin {
            let profile = config
                .active_profile
                .as_ref()
                .expect("validated proxy profile");
            config.active_profile = Some(Arc::new(profile.ephemeral()));
        }
        config
    };
    let route = config.route(PluginMode::Default);
    let start = std::time::Instant::now();
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(12),
        futures_util::FutureExt::boxed(network.request_with_validator(
            &route, target, reqwest::Method::GET, Default::default(), None, false, true,
            crate::network::Queue::Api, &tokio_util::sync::CancellationToken::new(), None,
        )),
    ).await;
    let ms = start.elapsed().as_millis() as u64;
    Ok(match response {
        Ok(Ok(response)) => {
            let status = response.status();
            let label = response.extensions().get::<crate::network::Egress>().map(|egress| {
                if egress.path.as_deref() == Some("direct") {
                    "direct"
                } else {
                    match config.source { Source::Builtin => "builtin", Source::System => "system", Source::Custom => "custom" }
                }
            });
            json!({"ok":status.is_success(),"status":status.as_u16(),"ms":ms,"route":label,
                "error":if status.is_success() { String::new() } else { format!("已连接，服务器返回 HTTP {}", status.as_u16()) }})
        }
        Ok(Err(error)) => json!({"ok":false,"ms":ms,"error":error.message}),
        Err(_) => json!({"ok":false,"ms":ms,"error":"连接测试超时（12 秒）"}),
    })
}

#[cfg(feature = "builtin-proxy")]
static NODE_TEST_PROGRESS: Lazy<Mutex<std::collections::HashMap<String, Value>>> =
    Lazy::new(|| Mutex::new(std::collections::HashMap::new()));

#[cfg(feature = "builtin-proxy")]
struct NodeTestProgressGuard(String);

#[cfg(feature = "builtin-proxy")]
impl Drop for NodeTestProgressGuard {
    fn drop(&mut self) {
        NODE_TEST_PROGRESS.lock().unwrap().remove(&self.0);
    }
}

pub(crate) fn node_test_progress(request_id: &str) -> Option<Value> {
    #[cfg(feature = "builtin-proxy")]
    {
        NODE_TEST_PROGRESS.lock().unwrap().get(request_id).cloned()
    }
    #[cfg(not(feature = "builtin-proxy"))]
    {
        let _ = request_id;
        None
    }
}

pub(crate) async fn test_nodes(
    input: &Value,
    strict: bool,
    request_id: Option<&str>,
    cancel: tokio_util::sync::CancellationToken,
) -> Result<Value, String> {
    #[cfg(feature = "builtin-proxy")]
    {
        let draft_id = match input.get("draftId").and_then(|v| (!v.is_null()).then_some(v)) {
            Some(value) => Some(value.as_str().ok_or("draftId 无效")?),
            None => None,
        };
        let profile_id = match input.get("profileId").and_then(|v| (!v.is_null()).then_some(v)) {
            Some(value) => Some(value.as_str().ok_or("profileId 无效")?),
            None => None,
        };
        let group = match input.get("group").and_then(|v| (!v.is_null()).then_some(v)) {
            Some(value) => {
                let raw = value.as_str().ok_or("代理组名称无效")?.trim();
                (!raw.is_empty()).then_some(raw)
            }
            None => None,
        };
        let node_filter = match input.get("nodes").and_then(|v| (!v.is_null()).then_some(v)) {
            Some(value) => {
                let list = value.as_array().ok_or("节点列表格式无效")?;
                let mut set = std::collections::HashSet::with_capacity(list.len());
                for item in list {
                    let name = item.as_str().ok_or("节点名称无效")?;
                    if !name.is_empty() {
                        set.insert(name.to_owned());
                    }
                }
                Some(set)
            }
            None => None,
        };
        let target = match input.get("target").and_then(|v| (!v.is_null()).then_some(v)) {
            Some(value) => Some(value.as_str().ok_or("测试地址无效")?),
            None => None,
        };
        let timeout_ms = match input.get("timeoutMs").and_then(|v| (!v.is_null()).then_some(v)) {
            Some(value) => value
                .as_u64()
                .filter(|ms| (1000..=15000).contains(ms))
                .ok_or("测试超时必须为 1000 至 15000 毫秒")?,
            None => embedded::DEFAULT_DELAY_TEST_TIMEOUT_MS,
        };

        let (profile, start_background) = {
            let state = STATE.read().unwrap();
            let (profile, is_active_live) = state
                .resolve_builtin(draft_id, profile_id)?
                .ok_or("请先导入内置代理配置")?;
            let start_background = is_active_live && state.config.source == Source::Builtin;
            (profile, start_background)
        };

        let engine = profile.engine_for_probe(start_background).await?;
        let _guard = request_id.map(|id| NodeTestProgressGuard(id.to_owned()));
        let on_progress = request_id.map(|id| {
            let id = id.to_owned();
            Arc::new(move |report: &embedded::NodeTestReport| {
                if let Ok(value) = serde_json::to_value(report) {
                    NODE_TEST_PROGRESS.lock().unwrap().insert(id.clone(), value);
                }
            }) as Arc<dyn Fn(&embedded::NodeTestReport) + Send + Sync>
        });

        let report = engine
            .test_nodes(
                group,
                node_filter.as_ref(),
                target,
                std::time::Duration::from_millis(timeout_ms),
                strict,
                cancel,
                on_progress,
            )
            .await?;
        Ok(serde_json::to_value(report).expect("node test report serializable"))
    }
    #[cfg(not(feature = "builtin-proxy"))]
    {
        let _ = (input, strict, request_id, cancel);
        Err("当前平台未启用内置代理".into())
    }
}

async fn probe_route(route: Route, target: &str) -> Result<Value, String> {
    let strict = crate::network_policy::strict_security();
    let mut target = crate::network_policy::parse_target_with_mode(target, strict)?;
    let started = std::time::Instant::now();
    let result = tokio::time::timeout(std::time::Duration::from_secs(12), async {
        for hop in 0..=5 {
            let addrs = resolve(&route, &target, strict, std::time::Duration::from_secs(8)).await?;
            let mut builder = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(std::time::Duration::from_secs(8));
            if !addrs.is_empty() {
                builder = builder.resolve_to_addrs(target.host_str().unwrap(), &addrs);
            }
            let client = configure_target(builder, &route, &target, &addrs, strict).await?.0.build()
                .map_err(|_| "无法创建 HTTP 客户端")?;
            let response = client.get(target.clone()).send().await.map_err(|e| connection_error(&e))?;
            if response.status().is_redirection() && hop < 5 {
                if let Some(location) = response.headers().get("location").and_then(|s|s.to_str().ok()) {
                    target = crate::network_policy::redirect_target_with_mode(&target, location, strict)?;
                    continue;
                }
            }
            let status = response.status().as_u16();
            return Ok::<_,String>(json!({"ok":response.status().is_success(),"status":status,"error":if response.status().is_success(){String::new()}else{format!("已连接，服务器返回 HTTP {status}")}}));
        }
        Err("重定向次数过多".into())
    }).await;
    let mut value = match result {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => json!({"ok":false,"error":error}),
        Err(_) => json!({"ok":false,"error":"连接测试超时（12 秒）"}),
    };
    value["ms"] = json!(started.elapsed().as_millis() as u64);
    Ok(value)
}

/// Credentials are retained for the user's input field; callers must redact logs.
pub fn normalize_proxy(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("请填写代理地址（例：http://127.0.0.1:7897）".into());
    }
    if raw.chars().any(char::is_control) {
        return Err("代理地址含控制字符".into());
    }
    let with_scheme = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    };
    let parsed = url::Url::parse(&with_scheme).map_err(|_| "代理地址格式无效".to_string())?;
    if !["http", "https", "socks5", "socks5h", "socks4", "socks4a"].contains(&parsed.scheme()) {
        return Err("代理协议只支持 http / https / socks5 / socks4".into());
    }
    let host = parsed
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or("代理地址缺少主机名")?;
    if !matches!(parsed.path(), "" | "/") || parsed.query().is_some() || parsed.fragment().is_some()
    {
        return Err("代理地址不要带路径、参数或片段".into());
    }
    if parsed.port() == Some(0) {
        return Err("代理端口应为 1–65535".into());
    }
    if parsed.username().is_empty() && parsed.password().is_some() {
        return Err("代理认证缺少用户名".into());
    }
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    let auth = match (parsed.username(), parsed.password()) {
        ("", _) => String::new(),
        (user, Some(pass)) => format!("{user}:{pass}@"),
        (user, None) => format!("{user}@"),
    };
    let port = parsed
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    let normalized = format!("{}://{auth}{host}{port}", parsed.scheme());
    reqwest::Proxy::all(&normalized).map_err(|_| "代理配置无效（已隐藏原始值）")?;
    Ok(normalized)
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let temp = path.with_extension(format!(
        "json.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let write = || -> std::io::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    };
    if write().is_err() {
        let _ = std::fs::remove_file(&temp);
        return Err("代理设置保存失败，已保留原设置".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn custom_routes_through_proxy_and_direct_removes_preconfigured_proxy() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        async fn endpoint(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            let task = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = Vec::new();
                loop {
                    let mut chunk = [0; 1024];
                    let count = socket.read(&mut chunk).await.unwrap();
                    if count == 0 { break; }
                    bytes.extend_from_slice(&chunk[..count]);
                    if bytes.windows(4).any(|v| v == b"\r\n\r\n") { break; }
                }
                let response = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body);
                socket.write_all(response.as_bytes()).await.unwrap();
                String::from_utf8(bytes).unwrap()
            });
            (address, task)
        }
        let (proxy_address, proxy_request) = endpoint("proxy response").await;
        let custom = draft_route(Source::Custom, true, &proxy_address).unwrap();
        let client = configure(reqwest::Client::builder(), &custom).unwrap().build().unwrap();
        let result = client.get("http://upstream.invalid/video").timeout(std::time::Duration::from_secs(3)).send().await.unwrap();
        assert_eq!(result.text().await.unwrap(), "proxy response");
        assert!(proxy_request.await.unwrap().starts_with("GET http://upstream.invalid/video HTTP/1.1"));

        let (origin, origin_request) = endpoint("direct response").await;
        let builder = reqwest::Client::builder().proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap());
        let client = configure(builder, &Route::Direct).unwrap().build().unwrap();
        let result = client.get(format!("{origin}/cover")).timeout(std::time::Duration::from_secs(3)).send().await.unwrap();
        assert_eq!(result.text().await.unwrap(), "direct response");
        assert!(origin_request.await.unwrap().starts_with("GET /cover HTTP/1.1"));
    }

    fn temp_dir() -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("hghubx-proxy-{}-{unique}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn proxy_normalization_supports_auth_ipv6_and_rejects_invalid_targets() {
        assert_eq!(
            normalize_proxy("127.0.0.1:7897").unwrap(),
            "http://127.0.0.1:7897"
        );
        assert_eq!(
            normalize_proxy("socks5h://name:p%40ss@[::1]:1080/").unwrap(),
            "socks5h://name:p%40ss@[::1]:1080"
        );
        assert_eq!(
            normalize_proxy("https://proxy.example:443/").unwrap(),
            "https://proxy.example"
        );
        for bad in [
            "",
            "ftp://proxy.example",
            "http://proxy.example/path",
            "http://proxy.example?token=x",
            "http://proxy.example#fragment",
            "http://proxy.example:0",
            "http://:pass@proxy.example",
            "http://proxy.example\nname",
        ] {
            assert!(normalize_proxy(bad).is_err());
        }
    }

    #[test]
    fn configuration_persists_restores_and_keeps_saved_address_while_off() {
        let dir = temp_dir();
        let mut state = State::default();
        state.bind(&dir);
        state.set(Source::Custom, true, "127.0.0.1:7897").unwrap();
        let mut restarted = State::default();
        restarted.bind(&dir);
        assert!(state.config == restarted.config);
        restarted.set(Source::Custom, false, "127.0.0.1:7897").unwrap();
        assert!(matches!(restarted.config.route(PluginMode::Default), Route::Direct));
        assert!(matches!(restarted.config.route(PluginMode::Proxy), Route::Custom(_)));
        assert_eq!(restarted.config.url, "http://127.0.0.1:7897");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(dir.join("proxy.json"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_save_does_not_change_live_configuration() {
        let dir = temp_dir();
        let mut state = State::default();
        state.bind(&dir);
        state.set(Source::Custom, true, "127.0.0.1:7897").unwrap();
        let previous = state.config.clone();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(state.set(Source::System, false, "").is_err());
        assert!(state.config == previous);
    }

    #[test]
    fn invalid_or_missing_file_resets_to_system_and_test_input_is_independent() {
        for text in [
            "broken",
            r#"{"mode":"custom","url":"ftp://proxy.example"}"#,
            r#"{"mode":"unexpected"}"#,
        ] {
            assert!(Config::decode(text) == Config::default());
        }
        assert!(matches!(draft_route(Source::System, true, "invalid ignored draft"), Ok(Route::System)));
        assert!(matches!(draft_route(Source::Custom, false, "invalid ignored draft"), Ok(Route::Direct)));
        assert!(Source::parse("invalid").is_err());
        assert!(draft_route(Source::Custom, true, "").is_err());
        let dir = temp_dir();
        let mut state = State::default();
        state.bind(&dir);
        state.set(Source::Custom, true, "127.0.0.1:7897").unwrap();
        std::fs::remove_file(dir.join("proxy.json")).unwrap();
        state.bind(&dir);
        assert!(state.config == Config::default());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_single_profile_migrates_preserving_cache_key() {
        let legacy = json!({
            "source": if BUILTIN_AVAILABLE { "builtin" } else { "system" },
            "policy": "proxy",
            "url": "",
            "profile": {
                "id": "legacy-profile-1",
                "name": "旧配置",
                "yaml": "mode: rule\n",
                "subscription": null,
                "groups": [],
                "nodes": {}
            }
        });
        let config = Config::decode(&legacy.to_string());
        assert_eq!(config.profiles.len(), 1);
        assert_eq!(config.active_profile_id.as_deref(), Some("legacy-profile-1"));
        assert_eq!(config.profiles[0].revision, "legacy-profile-1");
        assert_eq!(config.profiles[0].provider_id, "legacy-profile-1");
        if BUILTIN_AVAILABLE {
            assert_eq!(
                config.route(PluginMode::Default).cache_key(),
                "builtin:legacy-profile-1"
            );
        }
        let view = config.view();
        assert_eq!(view["activeProfileId"], "legacy-profile-1");
        assert_eq!(view["profile"]["id"], "legacy-profile-1");
        assert_eq!(view["profiles"].as_array().unwrap().len(), 1);
        assert!(!view.to_string().contains("mode: rule"));
    }

    #[test]
    fn profile_name_validation_and_max_profiles_guard() {
        assert_eq!(normalize_profile_name("  主力订阅  ").unwrap(), "主力订阅");
        assert!(normalize_profile_name("   ").is_err());
        assert!(normalize_profile_name("bad\nname").is_err());
        assert!(normalize_profile_name(&"a".repeat(MAX_PROFILE_NAME_CHARS + 1)).is_err());

        let state = State::default();
        let entries: Vec<Value> = (0..=MAX_PROFILES)
            .map(|i| json!({ "id": format!("p-{i}"), "name": format!("P{i}") }))
            .collect();
        let err = options(
            &state,
            &json!({ "source": "system", "policy": "proxy", "profiles": entries }),
        )
        .err()
        .unwrap();
        assert!(err.contains("32"), "{err}");
    }
}
