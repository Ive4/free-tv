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
use std::{collections::BTreeMap, net::SocketAddr};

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
}

pub const MAX_PROFILE_BYTES: usize = 8 * 1024 * 1024;
pub const BUILTIN_AVAILABLE: bool = cfg!(feature = "builtin-proxy");

#[derive(Serialize, Deserialize)]
pub(crate) struct Builtin {
    id: String,
    name: String,
    #[serde(rename = "yaml")]
    contents: String,
    subscription: Option<String>,
    #[serde(rename = "updatedAt", skip_serializing_if = "Option::is_none")]
    updated_at: Option<u64>,
    groups: Vec<Value>,
    nodes: BTreeMap<String, String>,
    #[cfg(feature = "builtin-proxy")]
    #[serde(skip)]
    engine: tokio::sync::OnceCell<Box<embedded::Engine>>,
    #[cfg(feature = "builtin-proxy")]
    #[serde(skip)]
    persistent: std::sync::atomic::AtomicBool,
}

impl PartialEq for Builtin {
    fn eq(&self, other: &Self) -> bool { self.id == other.id }
}
impl Eq for Builtin {}

impl Builtin {
    #[cfg(feature = "builtin-proxy")]
    async fn engine_for_probe(&self, start_background: bool) -> Result<&embedded::Engine, String> {
        let engine = self
            .engine
            .get_or_try_init(|| futures_util::FutureExt::boxed(embedded::Engine::build(self)))
            .await?;
        if start_background && self.persistent.load(std::sync::atomic::Ordering::Acquire) {
            engine.start_background_tasks();
        }
        Ok(engine)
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

    fn view(&self) -> Value {
        json!({"name":self.name, "subscription":self.subscription.is_some(), "updatedAt":self.updated_at,
            "groups":self.live_groups(), "nodes":self.nodes})
    }

    fn with_nodes(&self, nodes: BTreeMap<String, String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: self.name.clone(),
            contents: self.contents.clone(),
            subscription: self.subscription.clone(),
            updated_at: self.updated_at,
            groups: self.groups.clone(),
            nodes,
            #[cfg(feature = "builtin-proxy")]
            engine: Default::default(),
            #[cfg(feature = "builtin-proxy")]
            persistent: std::sync::atomic::AtomicBool::new(
                self.persistent.load(std::sync::atomic::Ordering::Acquire),
            ),
        }
    }

    #[cfg(feature = "builtin-proxy")]
    fn ephemeral(&self) -> Self {
        let mut copy = self.with_nodes(self.nodes.clone());
        copy.persistent = std::sync::atomic::AtomicBool::new(false);
        copy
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
            Self::Builtin(profile) => format!("builtin:{}", profile.id),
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

#[derive(Clone, PartialEq, Eq, Serialize)]
struct Config {
    source: Source,
    policy: Policy,
    url: String,
    profile: Option<Arc<Builtin>>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            source: Source::System,
            policy: Policy::Proxy,
            url: String::new(),
            profile: None,
        }
    }
}

impl Config {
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
            Source::Builtin => self.profile.clone().map(Route::Builtin).unwrap_or(Route::Unavailable),
        };
        if policy == Policy::Auto {
            Route::Auto(Box::new(proxy), generation(), Default::default())
        } else { proxy }
    }

    fn view(&self) -> Value {
        json!({
            "source": self.source, "policy":self.policy, "enabled":self.policy != Policy::Direct,
            "url": self.url, "builtinAvailable": BUILTIN_AVAILABLE,
            "profile": self.profile.as_ref().map(|profile| profile.view()),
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
        let mut profile: Option<Arc<Builtin>> =
            serde_json::from_value(value["profile"].clone()).ok().flatten();
        #[cfg(feature = "builtin-proxy")]
        if let Some(ref mut p) = profile {
            if let Some(inner) = Arc::get_mut(p) {
                inner
                    .persistent
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
        Self { source, policy, url, profile }
    }
}

#[derive(Default)]
struct State {
    config: Config,
    path: Option<PathBuf>,
    draft: Option<Arc<Builtin>>,
}

impl State {
    fn profile(&self, draft_id: Option<&str>) -> Result<Option<&Arc<Builtin>>, String> {
        match draft_id {
            Some(id) => self.draft.as_ref().filter(|draft| draft.id == id)
                .map(Some).ok_or_else(|| "代理配置草稿已失效".into()),
            None => Ok(self.config.profile.as_ref()),
        }
    }

    fn bind(&mut self, dir: &Path) {
        let path = dir.join("proxy.json");
        self.config = std::fs::read_to_string(&path)
            .map(|text| Config::decode(&text))
            .unwrap_or_default();
        self.path = Some(path);
        self.draft = None;
    }

    fn set(&mut self, source: Source, enabled: bool, url: &str) -> Result<(), String> {
        let url = if source == Source::Custom || !url.trim().is_empty() {
            normalize_proxy(url)?
        } else {
            self.config.url.clone()
        };
        let config = Config { source, policy: if enabled { Policy::Proxy } else { Policy::Direct },
            url, profile: self.config.profile.clone() };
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

static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) fn generation() -> u64 { GENERATION.load(std::sync::atomic::Ordering::Acquire) }
pub(crate) fn mark_changed() { GENERATION.fetch_add(1, std::sync::atomic::Ordering::AcqRel); }

static STATE: Lazy<RwLock<State>> = Lazy::new(|| RwLock::new(State::default()));

pub(crate) fn route(mode: PluginMode) -> Route {
    STATE.read().unwrap().config.route(mode)
}

pub(crate) fn default_enabled() -> bool {
    default_policy() != Policy::Direct
}

pub(crate) fn default_policy() -> Policy {
    STATE.read().unwrap().config.policy
}

pub fn bind(dir: &Path) {
    if let Ok(mut state) = STATE.write() {
        state.bind(dir);
    }
}

pub fn set(source: Source, enabled: bool, url: &str) -> Result<Value, String> {
    let mut state = STATE.write().map_err(|_| "代理设置锁失败")?;
    let previous = state.config.clone();
    state.set(source, enabled, url)?;
    if state.config != previous { mark_changed(); }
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

fn options(state: &State, input: &Value) -> Result<Config, String> {
    let mut source = Source::parse(input["source"].as_str().ok_or("缺少代理来源")?)?;
    let draft_id = input["draftId"].as_str();
    let mut profile = if input["removeProfile"] == true {
        if draft_id.is_some() { return Err("移除代理配置时不能同时保存新配置".into()); }
        if source == Source::Builtin { source = Source::System; }
        None
    } else {
        state.profile(draft_id)?.cloned()
    };
    if source == Source::Builtin && profile.is_none() {
        return Err("请先导入内置代理配置".into());
    }
    if let (Some(profile_state), Some(nodes)) = (profile.as_ref(), input["nodes"].as_object()) {
        let mut choices = BTreeMap::new();
        for (group, node) in nodes {
            let node = node.as_str().ok_or("节点选择格式无效")?;
            if !node.is_empty() {
                let valid = profile_state.live_groups().iter().any(|g| g["name"] == group.as_str()
                    && g["nodes"].as_array().is_some_and(|members| members.iter().any(|member| member == node)));
                if !valid { return Err("固定节点不在对应的代理组中".into()); }
                choices.insert(group.clone(), node.to_owned());
            }
        }
        if profile_state.nodes != choices {
            profile = Some(Arc::new(profile_state.with_nodes(choices)));
        }
    }
    let url = if source == Source::Custom {
        normalize_proxy(input["url"].as_str().unwrap_or(""))?
    } else {
        state.config.url.clone()
    };
    Ok(Config { source, policy: policy(input)?, url, profile })
}

pub(crate) async fn save_options(input: &Value) -> Result<Value, String> {
    let config = options(&STATE.read().unwrap(), input)?;
    #[cfg(feature = "builtin-proxy")]
    if let Some(profile) = config.profile.as_ref().filter(|_| config.source == Source::Builtin) {
        profile
            .persistent
            .store(true, std::sync::atomic::Ordering::Release);
        profile.engine().await?;
    } else {
        embedded::clear_active_host_resolver();
    }
    let mut state = STATE.write().unwrap();
    let changed = state.config != config;
    state.save(config)?;
    if input["removeProfile"] == true || state.draft.as_ref().is_some_and(|draft| input["draftId"] == draft.id) {
        state.draft = None;
    }
    if changed { mark_changed(); }
    Ok(state.config.view())
}

pub(crate) fn subscription(draft_id: Option<&str>) -> Result<String, String> {
    STATE.read().unwrap().profile(draft_id)?.and_then(|profile| profile.subscription.clone())
        .ok_or_else(|| "没有可用的代理订阅".into())
}

pub async fn prepare(contents: String, name: String, subscription: Option<String>) -> Result<Value, String> {
    if contents.len() > MAX_PROFILE_BYTES { return Err("代理配置超过 8 MiB".into()); }
    #[cfg(feature = "builtin-proxy")]
    {
        let mut draft = Builtin {
            id: uuid::Uuid::new_v4().to_string(), name, contents, subscription, updated_at: None,
            groups: Vec::new(), nodes: BTreeMap::new(), engine: Default::default(),
            persistent: Default::default(),
        };
        let engine = futures_util::FutureExt::boxed(embedded::Engine::build(&draft)).await?;
        if draft.subscription.is_some() { draft.updated_at = Some(crate::store::now()); }
        draft.groups = engine.groups.clone();
        draft.engine = tokio::sync::OnceCell::new_with(Some(engine));
        let result = json!({"draftId":draft.id,"profile":draft.view()});
        STATE.write().unwrap().draft = Some(Arc::new(draft));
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
    let mut config = options(&STATE.read().unwrap(), input)?;
    #[cfg(feature = "builtin-proxy")]
    if config.source == Source::Builtin {
        let profile = config.profile.as_ref().expect("validated proxy profile");
        config.profile = Some(Arc::new(profile.ephemeral()));
    }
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
            None => meow_common::health_check::DEFAULT_DELAY_TEST_TIMEOUT_MS,
        };

        let (profile, start_background) = {
            let state = STATE.read().unwrap();
            let profile = state
                .profile(draft_id)?
                .cloned()
                .ok_or("请先导入内置代理配置")?;
            let start_background = draft_id.is_none() && state.config.source == Source::Builtin;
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
}
