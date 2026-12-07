use crate::{
    model::Meta,
    network_policy,
    proxy::{self, PluginMode, Route},
    store::{atomic_write, now},
    wire::Transfer,
    PluginError, Result,
};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue},
    Method, Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;
use url::Url;

mod api;
pub use api::Queue;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    host_only: bool,
    secure: bool,
    http_only: bool,
    expires_at: Option<u64>,
}
#[derive(Clone, Serialize, Deserialize)]
struct WebLoginSession {
    generation: String,
    cookies: Vec<SavedCookie>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct CookieJars {
    ordinary: Vec<SavedCookie>,
    // Network belongs to a single plugin. URL origins include the scheme and port.
    web_logins: HashMap<String, WebLoginSession>,
}

impl CookieJars {
    fn len(&self) -> usize {
        self.ordinary.len()
            + self
                .web_logins
                .values()
                .map(|s| s.cookies.len())
                .sum::<usize>()
    }
}

pub struct Network {
    pub meta: Meta,
    pub strict_override: Option<bool>,
    proxy_mode: Mutex<PluginMode>,
    jar: Mutex<CookieJars>,
    jar_path: PathBuf,
    gate: Arc<tokio::sync::Semaphore>,
    hosts: Mutex<HashMap<String, Weak<tokio::sync::Semaphore>>>,
    inflight: Mutex<HashMap<String, Arc<api::Flight>>>,
    rate: Mutex<(f64, Instant)>,
    cache: Mutex<ResponseCache>,
    private_requests: AtomicU64,
    clients: tokio::sync::Mutex<HashMap<String, (Instant, reqwest::Client)>>,
    auto_routes: Mutex<proxy::auto::Routes>,
    pub cooldown: Arc<Mutex<HashMap<String, Instant>>>,
}
#[derive(Clone)]
struct RedactedSetCookie;
#[derive(Clone)]
struct CredentialedResponse;
#[derive(Clone)]
pub(crate) struct Egress {
    pub(crate) path: Option<String>,
    pub(crate) via_proxy: bool,
}

#[derive(Clone)]
struct CachedResponse {
    response: Arc<api::BufferedResponse>,
    metadata: crate::disk_cache::Metadata,
    used: Instant,
}

#[derive(Default)]
struct ResponseCache {
    entries: HashMap<String, CachedResponse>,
    generation: u64,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum HttpCacheMode {
    Default,
    Revalidate,
    Bypass,
}
impl Network {
    pub fn new(
        meta: Meta,
        dir: PathBuf,
        strict: Option<bool>,
        cooldown: Arc<Mutex<HashMap<String, Instant>>>,
    ) -> Result<Self> {
        let jar_path = dir.join("cookies.json");
        let jar = if jar_path.exists() {
            #[derive(Deserialize)]
            #[serde(untagged)]
            enum DiskJar {
                Ordinary(Vec<SavedCookie>),
                WithWebLogins(CookieJars),
            }
            match serde_json::from_slice(&std::fs::read(&jar_path)?)
                .map_err(|_| PluginError::internal("Cookie 存储损坏"))?
            {
                DiskJar::Ordinary(ordinary) => CookieJars {
                    ordinary,
                    ..Default::default()
                },
                DiskJar::WithWebLogins(jars) => jars,
            }
        } else {
            CookieJars::default()
        };
        Ok(Self {
            meta,
            strict_override: strict,
            proxy_mode: Default::default(),
            jar: Mutex::new(jar),
            jar_path,
            gate: Arc::new(tokio::sync::Semaphore::new(6)),
            hosts: Default::default(),
            inflight: Default::default(),
            rate: Mutex::new((15.0, Instant::now())),
            cache: Default::default(),
            private_requests: AtomicU64::new(0),
            clients: Default::default(),
            auto_routes: Default::default(),
            cooldown,
        })
    }
    pub fn strict(&self) -> bool {
        self.strict_override
            .unwrap_or_else(network_policy::strict_security)
    }
    pub(crate) fn set_proxy_mode(&self, mode: PluginMode) {
        *self.proxy_mode.lock().unwrap() = mode;
    }

    pub(crate) fn proxy_route(&self) -> Route {
        proxy::route(*self.proxy_mode.lock().unwrap())
    }

    pub(crate) fn proxy_fingerprint(&self) -> String {
        let route = self.proxy_route();
        if route.stable() {
            return route.cache_key();
        }
        format!("{}:{}:{}", route.cache_key(), route.builtin_revision(), self.auto_routes.lock().unwrap().fingerprint())
    }
    pub fn target(&self, raw: &str) -> Result<Url> {
        crate::model::url(raw, self.meta.allow_insecure_http, false)?;
        network_policy::parse_target_with_mode(raw, self.strict())
            .map_err(|e| PluginError::new("NETWORK", e))
    }
    fn matches(c: &SavedCookie, u: &Url) -> bool {
        let h = u.host_str().unwrap_or("");
        let path = u.path();
        let domain = h == c.domain || !c.host_only && h.ends_with(&format!(".{}", c.domain));
        let p = path == c.path
            || path.starts_with(&c.path)
                && (c.path.ends_with('/') || path.as_bytes().get(c.path.len()) == Some(&b'/'));
        domain
            && p
            && (!c.secure || u.scheme() == "https")
            && c.expires_at.is_none_or(|t| t > now())
    }
    fn save_jar(&self, jars: &CookieJars) -> Result<()> {
        let count = jars.len();
        if count > 3000 {
            return Err(PluginError::invalid("Cookie 数量超限"));
        }
        let encoded = if jars.web_logins.is_empty() {
            serde_json::to_vec(&jars.ordinary)
        } else {
            serde_json::to_vec(jars)
        }
        .map_err(|_| PluginError::internal("无法保存 Cookie"))?;
        atomic_write(&self.jar_path, &encoded)
    }
    fn parse_cookie(u: &Url, v: Value) -> Result<SavedCookie> {
        let host = u
            .host_str()
            .ok_or_else(|| PluginError::invalid("Cookie URL 缺少主机"))?;
        let domain = v["domain"]
            .as_str()
            .unwrap_or(host)
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if domain != host && !host.ends_with(&format!(".{domain}")) {
            return Err(PluginError::invalid("Cookie domain 与 URL 不匹配"));
        }
        let host_only = v["hostOnly"].as_bool().unwrap_or(v.get("domain").is_none());
        if host_only && domain != host {
            return Err(PluginError::invalid("hostOnly Cookie 必须绑定当前主机"));
        }
        let c = SavedCookie {
            name: v["name"]
                .as_str()
                .ok_or_else(|| PluginError::invalid("Cookie 缺少名称"))?
                .into(),
            value: v["value"]
                .as_str()
                .ok_or_else(|| PluginError::invalid("Cookie 缺少值"))?
                .into(),
            domain,
            path: v["path"].as_str().unwrap_or("/").into(),
            host_only,
            secure: v["secure"].as_bool().unwrap_or(false),
            http_only: v["httpOnly"].as_bool().unwrap_or(false),
            expires_at: v["expiresAt"].as_u64(),
        };
        if c.name.is_empty()
            || c.name.len() + c.value.len() > 16384
            || c.name.chars().any(|c| c.is_control() || ";= ".contains(c))
            || c.value.chars().any(|c| c.is_control() || c == ';')
        {
            return Err(PluginError::invalid("Cookie 名称或值无效"));
        }
        Ok(c)
    }
    fn upsert(jar: &mut Vec<SavedCookie>, c: SavedCookie) {
        jar.retain(|x| !(x.name == c.name && x.domain == c.domain && x.path == c.path));
        if c.expires_at.is_none_or(|t| t > now()) {
            jar.push(c);
        }
    }
    // Called only by the native host after a successful, first-party login.
    pub(crate) fn replace_web_login(
        &self,
        initial: &str,
        final_url: &str,
        values: Vec<Value>,
    ) -> Result<()> {
        let initial = self.target(initial)?;
        let final_url = self.target(final_url)?;
        if initial.scheme() != "https" || initial.origin() != final_url.origin() {
            return Err(PluginError::invalid("网页登录必须在起始 HTTPS origin 完成"));
        }
        if values.len() > 3000 {
            return Err(PluginError::invalid("网页登录 Cookie 数量无效"));
        }
        let mut cookies = Vec::new();
        for value in values {
            // The native adapter must supply the original scope, including host-only.
            if !value["hostOnly"].is_boolean()
                || !value["secure"].is_boolean()
                || !value["httpOnly"].is_boolean()
                || !value["domain"].is_string()
                || !value["path"].as_str().is_some_and(|p| p.starts_with('/'))
                || !(value["expiresAt"].is_null() || value["expiresAt"].is_u64())
            {
                return Err(PluginError::invalid("缺少有效的网页登录 Cookie 属性"));
            }
            let c = Self::parse_cookie(&final_url, value)?;
            if !Self::matches(&c, &final_url) {
                return Err(PluginError::invalid("Cookie 与登录完成地址不匹配"));
            }
            Self::upsert(&mut cookies, c);
        }
        let mut guard = self.jar.lock().unwrap();
        let mut next = guard.clone();
        let origin = initial.origin().ascii_serialization();
        if !next.web_logins.contains_key(&origin) && next.web_logins.len() >= 3000 {
            return Err(PluginError::invalid("网页登录站点数量超限"));
        }
        next.web_logins.insert(
            origin,
            WebLoginSession {
                generation: uuid::Uuid::new_v4().to_string(),
                cookies,
            },
        );
        self.save_jar(&next)?;
        *guard = next;
        Ok(())
    }
    pub fn cookies(&self, op: &str, p: Value) -> Result<Value> {
        let u = p["url"].as_str().map(|s| self.target(s)).transpose()?;
        match op {
            "get" => {
                let u = u.ok_or_else(|| PluginError::invalid("缺少 Cookie URL"))?;
                Ok(json!(self
                    .jar
                    .lock()
                    .unwrap()
                    .ordinary
                    .iter()
                    .filter(|c| Self::matches(c, &u))
                    .collect::<Vec<_>>()))
            }
            "set" => {
                let c = Self::parse_cookie(
                    &u.ok_or_else(|| PluginError::invalid("缺少 Cookie URL"))?,
                    p["cookie"].clone(),
                )?;
                let mut guard = self.jar.lock().unwrap();
                let mut next = guard.clone();
                Self::upsert(&mut next.ordinary, c);
                self.save_jar(&next)?;
                *guard = next;
                Ok(Value::Null)
            }
            "clear" => {
                let mut jar = self.jar.lock().unwrap();
                let mut next = jar.clone();
                next.ordinary
                    .retain(|c| u.as_ref().is_some_and(|u| !Self::matches(c, u)));
                if let Some(url) = u {
                    next.web_logins.remove(&url.origin().ascii_serialization());
                } else {
                    next.web_logins.clear();
                }
                self.save_jar(&next)?;
                *jar = next;
                Ok(Value::Null)
            }
            _ => Err(PluginError::invalid("未知 Cookie 操作")),
        }
    }
    fn request_cookies(&self, url: &Url, attach: bool) -> (Option<String>, String) {
        let jars = self.jar.lock().unwrap();
        let session = jars.web_logins.get(&url.origin().ascii_serialization());
        let generation = session.map(|s| s.generation.clone());
        if !attach {
            return (generation, String::new());
        }
        let cookies = session.map_or(&jars.ordinary, |s| &s.cookies);
        let mut matched: Vec<_> = cookies.iter().filter(|c| Self::matches(c, url)).collect();
        matched.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        (
            generation,
            matched
                .iter()
                .map(|c| format!("{}={}", c.name, c.value))
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
    fn receive_cookies(
        &self,
        u: &Url,
        headers: &mut HeaderMap,
        sent_generation: Option<&str>,
        store: bool,
    ) -> Result<bool> {
        if !headers.contains_key("set-cookie") {
            return Ok(false);
        }
        let mut guard = self.jar.lock().unwrap();
        let origin = u.origin().ascii_serialization();
        let current = guard.web_logins.get(&origin).map(|s| s.generation.as_str());
        let hidden = sent_generation.is_some() || current.is_some();
        // A late response after logout or account replacement cannot revive that session.
        if !store || sent_generation != current {
            if hidden {
                headers.remove("set-cookie");
            }
            return Ok(hidden);
        }
        let mut next = guard.clone();
        let total = next.len();
        let jar = next
            .web_logins
            .get_mut(&origin)
            .map_or(&mut next.ordinary, |s| &mut s.cookies);
        let capacity = 3000 - (total - jar.len());
        for h in headers.get_all("set-cookie") {
            if let Ok(s) = h.to_str() {
                if let Ok(c) = cookie::Cookie::parse(s.to_string()) {
                    let default_path = u
                        .path()
                        .rsplit_once('/')
                        .map(|(s, _)| if s.is_empty() { "/" } else { s })
                        .unwrap_or("/");
                    let mut v = json!({"name":c.name(),"value":c.value(),"path":c.path().unwrap_or(default_path),"secure":c.secure().unwrap_or(false),"httpOnly":c.http_only().unwrap_or(false)});
                    if let Some(d) = c.domain() {
                        v["domain"] = json!(d);
                    }
                    if let Some(age) = c.max_age() {
                        v["expiresAt"] = json!(if age.whole_seconds() <= 0 {
                            0
                        } else {
                            now().saturating_add(age.whole_milliseconds() as u64)
                        });
                    } else if let Some(t) = c.expires_datetime() {
                        v["expiresAt"] = json!((t.unix_timestamp().max(0) as u64) * 1000);
                    }
                    // Ignore individual invalid upstream cookies, as browsers do.
                    if let Ok(c) = Self::parse_cookie(u, v) {
                        Self::upsert(jar, c);
                        if jar.len() > capacity {
                            jar.pop();
                        }
                    }
                }
            }
        }
        if hidden {
            headers.remove("set-cookie");
        }
        self.save_jar(&next)?;
        *guard = next;
        Ok(hidden)
    }
    async fn rate_limit(&self, cancel: &CancellationToken) -> Result<()> {
        loop {
            {
                let mut r = self.rate.lock().unwrap();
                let elapsed = r.1.elapsed().as_secs_f64();
                r.0 = (r.0 + elapsed * 5.0).min(15.0);
                r.1 = Instant::now();
                if r.0 >= 1.0 {
                    r.0 -= 1.0;
                    return Ok(());
                }
            }
            tokio::select! {_=cancel.cancelled()=>return Err(PluginError::cancelled()),_=tokio::time::sleep(Duration::from_millis(50))=>{}}
        }
    }
    // A pool is bound to validated DNS answers and the effective network policy.
    // Revalidate periodically; never reuse a pool across proxy/security changes.
    async fn client(&self, route: &Route, target: &Url, cancel: &CancellationToken) -> Result<(reqwest::Client, Option<proxy::DialReceipt>)> {
        let strict = self.strict();
        let key = format!(
            "{}:{}:{}",
            route.cache_key(),
            strict,
            target.origin().ascii_serialization()
        );
        let mut pools = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            guard = self.clients.lock() => guard,
        };
        pools.retain(|_, (created, _)| created.elapsed() < Duration::from_secs(60));
        if let Some((_, client)) = pools.get(&key).filter(|_| route.stable()) {
            return Ok((client.clone(), None));
        }
        let addrs = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            value = proxy::resolve(route, target, strict) => value.map_err(|e| PluginError::new("NETWORK", e))?,
        };
        let builder = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .referer(false)
            .connect_timeout(Duration::from_secs(10))
            .pool_idle_timeout(Duration::from_secs(45))
            .pool_max_idle_per_host(6)
            .user_agent("HGhub/HPP-dev")
            .resolve_to_addrs(target.host_str().unwrap(), &addrs);
        let (builder, receipt) = proxy::configure_target(builder, route, target, &addrs).await
            .map_err(|e| PluginError::new("NETWORK", e))?;
        let client = builder.build()
            .map_err(|_| PluginError::new("NETWORK", "无法创建 HTTP 客户端"))?;
        if !route.stable() {
            return Ok((client, receipt));
        }
        if pools.len() >= 32 {
            if let Some(oldest) = pools
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(key, _)| key.clone())
            {
                pools.remove(&oldest);
            }
        }
        pools.insert(key, (Instant::now(), client.clone()));
        Ok((client, receipt))
    }
    pub async fn request(
        &self,
        raw: &str,
        method: Method,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
        cookies: bool,
        follow: bool,
        queue: Queue,
        cancel: &CancellationToken,
    ) -> Result<Response> {
        self.request_with_validator(&self.proxy_route(), raw, method, headers, body, cookies, follow, queue, cancel, None).await
    }

    pub(crate) fn cache_target(&self, raw: &str, headers: &HeaderMap) -> Option<Url> {
        self.cache_target_for(raw, headers, false)
    }

    pub(crate) fn cache_target_for(&self, raw: &str, headers: &HeaderMap, artwork: bool) -> Option<Url> {
        if !self.proxy_route().stable() {
            return None;
        }
        let target = self.target(raw).ok()?;
        let (session, cookies) = self.request_cookies(&target, true);
        if (target.query().is_some() && !(artwork && public_artwork_query(&target)))
            || target.fragment().is_some() || session.is_some() || !cookies.is_empty()
            || headers.keys().any(|name| !matches!(name.as_str(),
                "accept" | "accept-encoding" | "accept-language" | "origin" | "referer" | "user-agent"))
        {
            return None;
        }
        Some(target)
    }

    pub(crate) fn public_catalog(&self) -> bool {
        if !self.proxy_route().stable() {
            return false;
        }
        let jar = self.jar.lock().unwrap();
        jar.len() == 0 && jar.web_logins.is_empty()
            && self.meta.default_headers.keys().all(|name| is_public_header(&name.to_ascii_lowercase()))
    }

    pub(crate) fn private_requests(&self) -> u64 {
        self.private_requests.load(Ordering::Acquire)
    }

    pub(crate) fn cacheable_response(response: &Response, target: &Url) -> bool {
        response.url() == target
            && response.extensions().get::<CredentialedResponse>().is_none()
            && response.extensions().get::<RedactedSetCookie>().is_none()
    }

    pub(crate) async fn request_with_validator(
        &self,
        route: &Route,
        raw: &str,
        method: Method,
        headers: HeaderMap,
        body: Option<Vec<u8>>,
        cookies: bool,
        follow: bool,
        queue: Queue,
        cancel: &CancellationToken,
        validator: Option<(&str, reqwest::header::HeaderValue)>,
    ) -> Result<Response> {
        let mut target = self.target(raw)?;
        let initial = target.origin();
        let mut explicit = headers;
        for hop in 0..=5 {
            if target.origin() != initial {
                explicit.remove("authorization");
                explicit.remove("cookie");
            }
            let mut outgoing = self.outgoing(
                route.clone(),
                target.clone(),
                method.clone(),
                explicit.clone(),
                body.clone(),
                cookies,
            )?;
            if hop == 0 {
                if let Some((name, value)) = validator.as_ref() {
                    outgoing.add_cache_validator(name, value.clone());
                }
            }
            let response = self.send(outgoing, queue, cancel).await?;
            if let Some(next) =
                self.redirect(&target, response.status(), response.headers(), follow, hop)?
            {
                target = next;
            } else {
                return Ok(response);
            }
        }
        unreachable!("redirect rejects a sixth hop")
    }
    pub(crate) async fn fetch(
        self: &Arc<Self>,
        p: Transfer,
        cancel: CancellationToken,
        mode: HttpCacheMode,
    ) -> Result<Transfer> {
        use crate::disk_cache::Metadata;

        let route = self.proxy_route();
        let v = p.json();
        let effective = headers(&v["headers"])?;
        let mut target = self.target(v["url"].as_str()
            .ok_or_else(|| PluginError::invalid("缺少请求 URL"))?)?;
        target.set_fragment(None);
        if let Some(query) = v["query"].as_object().filter(|query| !query.is_empty()) {
            let mut pairs = target.query_pairs_mut();
            for (key, value) in query {
                pairs.append_pair(key, &value.as_str().map(String::from).unwrap_or_else(|| value.to_string()));
            }
        }
        let method = v["method"].as_str().unwrap_or("GET");
        let credentials = v["credentials"] != "omit";
        let retries = v["retry"].as_u64().unwrap_or(0).min(2);
        let ttl_ms = (v["cache"]["ttlSec"].as_f64().unwrap_or(60.0).clamp(0.0, 86400.0) * 1000.0) as u64;
        let stale_ms = (v["cache"]["staleIfErrorSec"].as_f64().unwrap_or(0.0).clamp(0.0, 604800.0) * 1000.0) as u64;
        let controls: Vec<_> = effective.get_all("cache-control").iter()
            .filter_map(|value| value.to_str().ok()).flat_map(|s| s.split(','))
            .map(|s| s.trim().to_ascii_lowercase()).collect();
        let credentialed = || {
            let (login, cookies) = self.request_cookies(&target, credentials);
            credentials && (login.is_some() || !cookies.is_empty())
        };
        if method != "GET" || credentialed() || !effective.keys().all(|name| is_public_header(name.as_str()))
            || controls.iter().any(|value| value == "no-store") {
            self.private_requests.fetch_add(1, Ordering::AcqRel);
        }
        let eligible = route.stable() && mode != HttpCacheMode::Bypass && method == "GET" && ttl_ms > 0 && p.field("body").is_none()
            && !controls.iter().any(|value| value == "no-store")
            && !effective.keys().any(|header| matches!(header.as_str(),
                "authorization" | "cookie" | "range" | "if-range" | "if-none-match" | "if-modified-since"
                | "if-match" | "if-unmodified-since"))
            && (v["cache"].is_object() || effective.keys().all(|name| is_public_header(name.as_str())))
            && !credentialed();
        let force = mode == HttpCacheMode::Revalidate
            || controls.iter().any(|value| matches!(value.as_str(), "no-cache" | "max-age=0"));
        let key = if eligible {
            let headers = effective.iter().map(|(name, value)| (name.as_str(), value.as_bytes()))
                .collect::<std::collections::BTreeMap<_, _>>();
            let max_bytes = v["maxBytes"].as_u64().unwrap_or(2 * 1024 * 1024).clamp(1, 8 * 1024 * 1024);
            Some(json!([route.cache_key(), self.strict(), target.as_str(),
                headers, credentials, v["redirect"], max_bytes, v["responseType"], v["charset"], ttl_ms]).to_string())
        } else {
            None
        };
        let transaction = key.as_ref().map(|key| {
            let mut cache = self.cache.lock().unwrap();
            let entry = cache.entries.get_mut(key).map(|entry| {
                entry.used = Instant::now();
                entry.clone()
            });
            (cache.generation, entry)
        });
        let (generation, old) = transaction.unwrap_or_default();
        if let Some(old) = old.as_ref().filter(|old| !force && old.metadata.fresh()) {
            if cancel.is_cancelled() {
                return Err(PluginError::cancelled());
            }
            return fetch_value(&p, &old.response, true);
        }

        let validator = old.as_ref().and_then(|old| old.metadata.validator());
        let mut attempt = 0;
        loop {
            let result = self.fetch_once(&route, &p, target.clone(), cancel.clone(), validator.clone(), force).await;
            let failed = match &result {
                Err(error) => matches!(error.code.as_str(), "NETWORK" | "TIMEOUT"),
                Ok(response) => response.status.is_server_error(),
            };
            if failed && matches!(method, "GET" | "HEAD") && attempt < retries {
                let cooling = self.cooldown.lock().unwrap().get(target.host_str().unwrap_or_default())
                    .is_some_and(|until| *until > Instant::now());
                if !cooling {
                    let delay = if attempt == 0 { 400 } else { 1200 };
                    attempt += 1;
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                        _ = tokio::time::sleep(Duration::from_millis(delay)) => {}
                    }
                    continue;
                }
            }
            if failed && !force && stale_ms > 0 && !credentialed() {
                if let Some(old) = old.as_ref().filter(|old| old.metadata.stale_within(stale_ms)) {
                    return fetch_value(&p, &old.response, true);
                }
            }
            let response = result?;
            if !response.anonymous || response.headers.get_all("cache-control").iter().any(|header| {
                header.to_str().is_ok_and(|value| value.split(',').any(|directive| {
                    let name = directive.split('=').next().unwrap_or("").trim();
                    name.eq_ignore_ascii_case("no-store") || name.eq_ignore_ascii_case("private")
                }))
            }) {
                self.private_requests.fetch_add(1, Ordering::AcqRel);
            }
            let anonymous = response.url == target && response.anonymous && !credentialed();
            if let Some(key) = key.as_ref() {
                if anonymous && response.status == reqwest::StatusCode::NOT_MODIFIED {
                    if let Some(old) = old.as_ref() {
                        let metadata = Metadata::with_ttl(&response.headers, Some(&old.metadata), ttl_ms, ttl_ms, false);
                        let merged = Arc::new(old.response.validated(&response));
                        self.cache_response(key, generation, merged.clone(), metadata);
                        return fetch_value(&p, &merged, true);
                    }
                }
                let value = fetch_value(&p, &response, false);
                if !response.status.is_server_error() {
                    let metadata = (anonymous && response.status == reqwest::StatusCode::OK)
                        .then(|| Metadata::with_ttl(&response.headers, None, if force { 0 } else { ttl_ms }, ttl_ms, false))
                        .flatten().filter(|_| value.is_ok());
                    self.cache_response(key, generation, response.clone(), metadata);
                }
                return value;
            }
            return fetch_value(&p, &response, false);
        }
    }

    fn cache_response(
        &self, key: &str, generation: u64, response: Arc<api::BufferedResponse>, metadata: Option<crate::disk_cache::Metadata>,
    ) {
        const MAX_BYTES: usize = 8 * 1024 * 1024;
        let mut state = self.cache.lock().unwrap();
        if state.generation != generation {
            return;
        }
        let cache = &mut state.entries;
        cache.remove(key);
        let Some(metadata) = metadata else { return };
        let size = response.cache_size() + key.len();
        if size > MAX_BYTES {
            return;
        }
        let mut bytes = cache.iter().map(|(key, entry)| key.len() + entry.response.cache_size()).sum::<usize>();
        while !cache.is_empty() && (bytes + size > MAX_BYTES || cache.len() >= 128) {
            let oldest = cache.iter().min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone()).unwrap();
            bytes -= oldest.len() + cache.remove(&oldest).unwrap().response.cache_size();
        }
        cache.insert(key.into(), CachedResponse { response, metadata, used: Instant::now() });
    }

    pub(crate) fn response_cache_bytes(&self, clear: bool) -> usize {
        let mut cache = self.cache.lock().unwrap();
        if clear {
            cache.generation = cache.generation.wrapping_add(1);
            cache.entries.clear();
        }
        cache.entries.iter().map(|(key, entry)| key.len() + entry.response.cache_size()).sum()
    }

    async fn fetch_once(
        self: &Arc<Self>,
        route: &Route,
        p: &Transfer,
        target: Url,
        cancel: CancellationToken,
        validator: Option<(&'static str, HeaderValue)>,
        force: bool,
    ) -> Result<Arc<api::BufferedResponse>> {
        let v = p.json();
        let timeout = Duration::from_millis(v["timeoutMs"].as_u64().unwrap_or(15000).clamp(1, 30000));
        let work = async {
            let method = Method::from_bytes(v["method"].as_str().unwrap_or("GET").as_bytes())
                .map_err(|_| PluginError::invalid("请求 method 无效"))?;
            if !matches!(
                method.as_str(),
                "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE"
            ) {
                return Err(PluginError::invalid("不支持该请求 method"));
            }
            let mut headers = headers(&v["headers"])?;
            if force && !headers.contains_key("cache-control") {
                headers.insert("cache-control", HeaderValue::from_static("no-cache"));
            }
            let mut body = None;
            if let Some(b) = p.field("body") {
                if method == Method::GET || method == Method::HEAD {
                    return Err(PluginError::invalid("GET/HEAD 不允许 body"));
                }
                let j = b.json();
                body = Some(if let Some(j) = j.get("json") {
                    if !headers.contains_key("content-type") {
                        headers
                            .insert("content-type", HeaderValue::from_static("application/json"));
                    }
                    serde_json::to_vec(j).unwrap()
                } else if let Some(form) = j["form"].as_object() {
                    if !headers.contains_key("content-type") {
                        headers.insert(
                            "content-type",
                            HeaderValue::from_static("application/x-www-form-urlencoded"),
                        );
                    }
                    let mut ser = url::form_urlencoded::Serializer::new(String::new());
                    for (k, v) in form {
                        ser.append_pair(
                            k,
                            v.as_str()
                                .ok_or_else(|| PluginError::invalid("form 值必须为字符串"))?,
                        );
                    }
                    ser.finish().into_bytes()
                } else {
                    b.bytes()?
                });
                if body.as_ref().unwrap().len() > 1024 * 1024 {
                    return Err(PluginError::invalid("请求 body 超过 1 MiB"));
                }
            }
            let follow = body.is_none() && v["redirect"] != "manual";
            let max = v["maxBytes"]
                .as_u64()
                .unwrap_or(2 * 1024 * 1024)
                .clamp(1, 8 * 1024 * 1024) as usize;
            self
                .buffered(
                    route,
                    target,
                    method,
                    headers,
                    body,
                    v["credentials"] != "omit",
                    follow,
                    max,
                    &cancel,
                    validator,
                )
                .await
        };
        tokio::select! {
            _ = cancel.cancelled() => Err(PluginError::cancelled()),
            result = tokio::time::timeout(timeout, work) => result.unwrap_or_else(|_| Err(PluginError::timeout()))
        }
    }
}

fn is_public_header(name: &str) -> bool {
    matches!(name, "accept" | "accept-encoding" | "accept-language" | "origin" | "referer"
        | "user-agent" | "cache-control")
}

pub(crate) fn public_artwork_query(url: &Url) -> bool {
    url.query_pairs().all(|(key, value)| match key.as_ref() {
        "w" | "h" | "width" | "height" | "q" | "quality" | "dpr" => {
            !value.is_empty() && value.len() <= 5 && value.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.')
        }
        "format" | "fm" => matches!(value.as_ref(), "webp" | "avif" | "png" | "jpeg" | "jpg" | "auto"),
        "v" | "version" => {
            let value = value.strip_prefix('v').unwrap_or(&value);
            !value.is_empty() && value.len() <= 24 && value.bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.' || byte == b'-')
        }
        _ => false,
    })
}

fn fetch_value(p: &Transfer, resp: &api::BufferedResponse, from_cache: bool) -> Result<Transfer> {
    let v = p.json();
    let mut meta = json!({"status":resp.status.as_u16(),"ok":resp.status.is_success(),"url":resp.url.as_str(),"headers":{},"setCookies":[],"fromCache":from_cache});
    for (k, v) in &resp.headers {
        if let Ok(s) = v.to_str() {
            meta["headers"][k.as_str()] = json!(s);
        }
    }
    meta["setCookies"] = json!(resp
        .headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect::<Vec<_>>());
    let charset = v["charset"]
        .as_str()
        .map(String::from)
        .or_else(|| {
            meta["headers"]["content-type"].as_str().and_then(|s| {
                s.split(';').find_map(|x| {
                    let (name, value) = x.trim().split_once('=')?;
                    name.trim()
                        .eq_ignore_ascii_case("charset")
                        .then(|| value.trim().trim_matches('"').to_string())
                })
            })
        })
        .unwrap_or_else(|| "utf-8".into());
    let data = if v["responseType"] == "bytes" {
        Transfer::Bytes(resp.bytes.clone())
    } else {
        let enc = encoding_rs::Encoding::for_label(charset.as_bytes())
            .ok_or_else(|| PluginError::invalid("不支持该字符集"))?;
        let (text, _, _) = enc.decode(&resp.bytes);
        if v["responseType"] == "json" {
            Transfer::from_json(serde_json::from_str(&text).map_err(|_| {
                let mut error = PluginError::new("UPSTREAM_CHANGED", "响应不是合法 JSON");
                error.details = Some(json!({"status":meta["status"]}));
                error
            })?)
        } else {
            Transfer::String(text.into_owned())
        }
    };
    let mut result = Transfer::from_json(meta);
    if let Transfer::Object(ref mut m) = result {
        m.insert("data".into(), data);
    }
    result.validate(8 * 1024 * 1024)?;
    Ok(result)
}

pub fn headers(v: &Value) -> Result<HeaderMap> {
    let mut out = HeaderMap::new();
    let mut size = 0;
    if !v.is_null() && !v.is_object() {
        return Err(PluginError::invalid("headers 必须为对象"));
    }
    if let Some(m) = v.as_object() {
        for (k, v) in m {
            let k = HeaderName::from_bytes(k.as_bytes())
                .map_err(|_| PluginError::invalid("请求头名称无效"))?;
            if matches!(
                k.as_str(),
                "host" | "content-length" | "connection" | "transfer-encoding" | "accept-encoding"
            ) {
                continue;
            }
            let s = v
                .as_str()
                .ok_or_else(|| PluginError::invalid("请求头值必须为字符串"))?;
            size += k.as_str().len() + s.len();
            if size > 16384 {
                return Err(PluginError::invalid("请求头超过 16 KiB"));
            }
            out.insert(
                k,
                HeaderValue::from_str(s).map_err(|_| PluginError::invalid("请求头值无效"))?,
            );
        }
    }
    Ok(out)
}

#[cfg(test)]
mod scheduling_tests;
#[cfg(test)]
mod web_login_tests;
