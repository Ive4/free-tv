use super::*;
use crate::proxy::ConnectAction;
use reqwest::StatusCode;
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};

#[derive(Clone, Copy)]
pub enum Queue {
    Api,
    Media,
}

struct Permits {
    _plugin: OwnedSemaphorePermit,
    _host: OwnedSemaphorePermit,
}

#[derive(Clone)]
pub(super) struct Outgoing {
    route: Route,
    target: Url,
    method: Method,
    headers: HeaderMap,
    body: Option<Vec<u8>>,
    cookies: bool,
    generation: Option<String>,
    explicit_credentialed: bool,
    pub(super) stripe_slot: Option<u64>,
}

struct SendFailure {
    error: PluginError,
    connection: bool,
}

impl From<PluginError> for SendFailure {
    fn from(error: PluginError) -> Self {
        Self { error, connection: false }
    }
}

impl Outgoing {
    fn credentialed(&self) -> bool {
        self.generation.is_some() || self.headers.contains_key("cookie") || self.headers.contains_key("authorization")
    }

    pub(super) fn add_cache_validator(&mut self, name: &str, value: HeaderValue) {
        if !self.credentialed() {
            let name = if name == "if-none-match" { reqwest::header::IF_NONE_MATCH } else { reqwest::header::IF_MODIFIED_SINCE };
            self.headers.insert(name, value);
        }
    }
}

pub(super) struct BufferedResponse {
    pub status: StatusCode,
    pub url: Url,
    pub headers: HeaderMap,
    pub bytes: Vec<u8>,
    pub anonymous: bool,
    pub explicit_private: bool,
    pub egress_path: Option<String>,
}

impl BufferedResponse {
    pub(super) fn validated(&self, response: &Self) -> Self {
        let mut headers = self.headers.clone();
        for name in ["age", "date"] {
            headers.remove(name);
        }
        for name in ["age", "date", "etag", "last-modified", "cache-control", "expires", "vary"] {
            if response.headers.contains_key(name) {
                headers.remove(name);
                for value in response.headers.get_all(name) {
                    headers.append(name, value.clone());
                }
            }
        }
        Self {
            status: self.status,
            url: self.url.clone(),
            headers,
            bytes: self.bytes.clone(),
            anonymous: true,
            explicit_private: false,
            egress_path: response.egress_path.clone().or_else(|| self.egress_path.clone()),
        }
    }

    pub(super) fn cache_size(&self) -> usize {
        self.bytes.len() + self.headers.iter().map(|(name, value)| name.as_str().len() + value.len()).sum::<usize>()
    }
}

pub(super) struct Flight {
    pub(super) result: watch::Sender<Option<Result<Arc<BufferedResponse>>>>,
}

fn is_asset_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [
        ".mp4", ".m3u8", ".mpd", ".ts", ".mkv", ".webm", ".flv", ".mp3", ".aac", ".jpg", ".jpeg",
        ".png", ".webp", ".gif", ".svg", ".ico", ".css", ".js", ".woff", ".woff2", ".pdf", ".zip",
        ".torrent",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn norm_site_path(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() { "/" } else { trimmed }
}

impl Network {
    fn maybe_record_site_redirect(
        &self,
        initial_url: &Url,
        final_url: &Url,
        status: u16,
        final_status: u16,
    ) {
        if initial_url.scheme() == "https" && final_url.scheme() != "https" {
            return;
        }
        let initial_origin = initial_url.origin().ascii_serialization();
        let final_origin = final_url.origin().ascii_serialization();
        if initial_origin == final_origin || self.target(&final_origin).is_err() {
            return;
        }
        if is_asset_path(initial_url.path()) || is_asset_path(final_url.path()) {
            return;
        }
        let active = self.active_site_origin.lock().unwrap().clone();
        if let Some(expected) = active.as_deref() {
            if initial_origin != expected {
                return;
            }
        } else if !matches!(status, 301 | 308) {
            return;
        }
        let init_path = norm_site_path(initial_url.path());
        let final_path = norm_site_path(final_url.path());
        let path_matches = match status {
            301 | 308 => init_path == final_path || final_path == "/",
            302 | 307 => init_path == final_path,
            _ => false,
        };
        if !path_matches {
            return;
        }
        let mut slot = self.detected_redirect.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|cur| matches!(cur.status, 301 | 308) && !matches!(status, 301 | 308))
        {
            return;
        }
        *slot = Some(crate::DetectedSiteChange {
            from_origin: initial_origin,
            to_origin: final_origin,
            status,
            final_status: Some(final_status),
            detected_at: crate::store::now(),
        });
    }

    pub(super) fn outgoing(
        &self,
        route: Route,
        target: Url,
        method: Method,
        mut headers: HeaderMap,
        body: Option<Vec<u8>>,
        cookies: bool,
    ) -> Result<Outgoing> {
        let explicit_cookie_header = headers.contains_key("cookie");
        let (generation, has_explicit, cookie) =
            self.request_cookies_detail(&target, cookies && !explicit_cookie_header);
        if !cookie.is_empty() {
            headers.insert(
                "cookie",
                HeaderValue::from_str(&cookie).map_err(|_| PluginError::invalid("Cookie 无效"))?,
            );
        }
        let explicit_credentialed = generation.is_some()
            || headers.contains_key("authorization")
            || explicit_cookie_header
            || has_explicit;
        headers
            .entry("user-agent")
            .or_insert(HeaderValue::from_static("HGhub/HPP-dev"));
        Ok(Outgoing {
            route,
            target,
            method,
            headers,
            body,
            cookies,
            generation,
            explicit_credentialed,
            stripe_slot: None,
        })
    }

    fn check_cooldown(&self, host: &str) -> Result<()> {
        if let Some(until) = self.cooldown.lock().unwrap().get(host).copied() {
            let remaining = until.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                let mut e = PluginError::new("RATE_LIMITED", "该主机正在冷却");
                e.retry_after_sec = Some(remaining.as_secs().max(1));
                return Err(e);
            }
        }
        Ok(())
    }

    async fn permits(&self, host: &str, cancel: &CancellationToken) -> Result<Permits> {
        let gate = {
            let mut hosts = self.hosts.lock().unwrap();
            hosts.retain(|_, gate| gate.strong_count() > 0);
            if let Some(gate) = hosts.get(host).and_then(Weak::upgrade) {
                gate
            } else {
                let gate = Arc::new(Semaphore::new(4));
                hosts.insert(host.to_string(), Arc::downgrade(&gate));
                gate
            }
        };
        // A saturated host must not occupy all plugin slots while waiting.
        let host = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            value = gate.acquire_owned() => value.map_err(|_| PluginError::internal("网络队列已关闭"))?,
        };
        let plugin = tokio::select! {
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            value = self.gate.clone().acquire_owned() => value.map_err(|_| PluginError::internal("网络队列已关闭"))?,
        };
        Ok(Permits {
            _plugin: plugin,
            _host: host,
        })
    }

    pub(super) async fn send(
        &self,
        mut outgoing: Outgoing,
        queue: Queue,
        cancel: &CancellationToken,
    ) -> Result<Response> {
        let proxy_key = outgoing.route.persistent_key();
        let Route::Auto(proxy, generation, plan) = outgoing.route.clone() else {
            return self
                .send_once(outgoing, queue, cancel, Duration::from_secs(10), None)
                .await
                .map_err(|failure| failure.error);
        };
        let Some(proxy) = crate::proxy::auto::concrete_proxy(&proxy, &outgoing.target) else {
            outgoing.route = Route::Direct;
            return self
                .send_once(outgoing, queue, cancel, Duration::from_secs(10), None)
                .await
                .map_err(|failure| failure.error);
        };
        let origin = outgoing.target.origin().ascii_serialization();
        let (sequence, recent) = self.auto_routes.lock().unwrap().start(&origin, generation, &proxy_key);
        let mut use_proxy = {
            let plan = plan.lock().unwrap();
            plan.switched.as_ref().filter(|(site, _)| site == &origin)
                .map(|(_, selected)| *selected).or(plan.preferred).unwrap_or(recent)
        };
        let may_switch = matches!(outgoing.method, Method::GET | Method::HEAD) && outgoing.body.is_none();
        loop {
            let can_switch = may_switch && plan.lock().unwrap().switched.is_none();
            let connect_timeout = if can_switch {
                if use_proxy && matches!(proxy, Route::Builtin(_)) {
                    Duration::from_secs(8)
                } else {
                    Duration::from_secs(3)
                }
            } else {
                Duration::from_secs(10)
            };
            let direct_header_timeout =
                (can_switch && !use_proxy && outgoing.target.scheme() == "http")
                    .then_some(Duration::from_secs(5));
            outgoing.route = if use_proxy { proxy.clone() } else { Route::Direct };
            let result = self
                .send_once(
                    outgoing.clone(),
                    queue,
                    cancel,
                    connect_timeout,
                    direct_header_timeout,
                )
                .await;
            match result {
                Ok(response) => {
                    if response.status().is_success() || response.status() == StatusCode::NOT_MODIFIED {
                        self.auto_routes.lock().unwrap().remember(origin, generation, sequence, use_proxy, &proxy_key);
                    }
                    return Ok(response);
                }
                Err(failure) if may_switch && failure.connection && !cancel.is_cancelled() =>
                {
                    let mut plan = plan.lock().unwrap();
                    if plan.switched.is_some() {
                        return Err(failure.error);
                    }
                    use_proxy = !use_proxy;
                    plan.switched = Some((origin.clone(), use_proxy));
                }
                Err(failure) => return Err(failure.error),
            }
        }
    }

    async fn send_once(
        &self,
        outgoing: Outgoing,
        queue: Queue,
        cancel: &CancellationToken,
        connect_timeout: Duration,
        direct_header_timeout: Option<Duration>,
    ) -> std::result::Result<Response, SendFailure> {
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled().into());
        }
        let host = outgoing.target.host_str().unwrap();
        self.check_cooldown(host)?;
        let permits = if matches!(queue, Queue::Api) {
            let permits = self.permits(host, cancel).await?;
            self.rate_limit(cancel).await?;
            Some(Arc::new(permits))
        } else {
            None
        };
        self.check_cooldown(host)?;
        let credentialed = outgoing.credentialed();
        let explicit_credentialed = outgoing.explicit_credentialed;
        let is_builtin = matches!(outgoing.route, Route::Builtin(_));
        let stripe_plan = if is_builtin
            && matches!(queue, Queue::Media)
            && crate::proxy::multi_node_media_enabled()
        {
            if let Some(slot) = outgoing.stripe_slot {
                let nodes =
                    crate::proxy::stripe_nodes(&outgoing.route, &outgoing.target, 6).await;
                (nodes.len() >= 2).then_some((nodes, slot))
            } else {
                None
            }
        } else {
            None
        };
        let is_striped = stripe_plan.is_some();
        let mut cold_preferred_node: Option<String> = None;
        let (mut response, egress) = 'sent: {
            if is_builtin {
                let pooled_hit = if let Some((ref nodes, slot)) = stripe_plan {
                    let idx = (slot as usize) % nodes.len();
                    cold_preferred_node = Some(nodes[idx].0.clone());
                    self.lookup_pooled_builtin_client(
                        &outgoing.route,
                        &outgoing.target,
                        connect_timeout,
                        &nodes[idx].1,
                        cancel,
                    )
                    .await?
                } else {
                    self.get_pooled_builtin_client(
                        &outgoing.route,
                        &outgoing.target,
                        connect_timeout,
                        cancel,
                    )
                    .await?
                };
                if let Some((pooled_client, pooled_receipt, egress_path, pool_key)) = pooled_hit {
                    let mut pooled_request = pooled_client
                        .request(outgoing.method.clone(), outgoing.target.clone())
                        .headers(outgoing.headers.clone());
                    if let Some(ref body) = outgoing.body {
                        pooled_request = pooled_request.body(body.clone());
                    }
                    let can_fallback = pooled_request.try_clone().is_some();
                    let sent = tokio::select! {
                        _ = cancel.cancelled() => return Err(PluginError::cancelled().into()),
                        value = pooled_request.send() => value,
                    };
                    match sent {
                        Ok(response) => break 'sent (response, Some(egress_path)),
                        Err(error) => {
                            let connection = crate::proxy::auto::connect_failed(&error, true);
                            if connection {
                                pooled_receipt.fail_pinned(&error);
                                self.evict_pooled_builtin_client(&pool_key).await;
                                if !can_fallback {
                                    return Err(SendFailure {
                                        error: PluginError::new(
                                            "NETWORK",
                                            crate::proxy::connection_error(&error),
                                        ),
                                        connection: true,
                                    });
                                }
                                if let Some((ref nodes, slot)) = stripe_plan {
                                    let next_idx = ((slot as usize) + 1) % nodes.len();
                                    cold_preferred_node = Some(nodes[next_idx].0.clone());
                                }
                            } else {
                                return Err(SendFailure {
                                    error: PluginError::new(
                                        "NETWORK",
                                        crate::proxy::connection_error(&error),
                                    ),
                                    connection: false,
                                });
                            }
                        }
                    }
                }
            }
            let client_result = if let Some(preferred_node) = cold_preferred_node.as_deref() {
                self.client_for_node(
                    &outgoing.route,
                    &outgoing.target,
                    connect_timeout,
                    preferred_node,
                    cancel,
                )
                .await
            } else {
                self.client(&outgoing.route, &outgoing.target, connect_timeout, cancel)
                    .await
            };
            let (client, receipt) = client_result.map_err(|error| {
                    // These values come from the host's DNS boundary before any HTTP request.
                    let connection = matches!(
                        error.message.as_str(),
                        "DNS 解析超时"
                            | "DNS 解析失败"
                            | "目标没有可用的 DNS 地址"
                            | "内置代理 DNS 查询失败"
                            | "内置代理 DNS 没有返回地址"
                    );
                    SendFailure { error, connection }
                })?;
            let mut request = client
                .request(outgoing.method, outgoing.target.clone())
                .headers(outgoing.headers);
            if let Some(body) = outgoing.body {
                request = request.body(body);
            }
            let retry_template = receipt.as_ref().and_then(|_| request.try_clone());
            let is_direct = matches!(outgoing.route, Route::Direct);
            let response = loop {
                let sent = if let Some(limit) = direct_header_timeout {
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(PluginError::cancelled().into()),
                        value = tokio::time::timeout(limit, request.send()) => match value {
                            Ok(result) => result,
                            Err(_) => return Err(SendFailure {
                                error: PluginError::new("NETWORK", "连接超时，请检查代理与网络"),
                                connection: true,
                            }),
                        },
                    }
                } else {
                    tokio::select! {
                        _ = cancel.cancelled() => return Err(PluginError::cancelled().into()),
                        value = request.send() => value,
                    }
                };
                let error = match sent {
                    Ok(response) => break response,
                    Err(error) => error,
                };
                let connection = if let Some(receipt) = &receipt {
                    match receipt.connect_action(&error) {
                        ConnectAction::RetryNode => {
                            if let Some(next_request) = retry_template
                                .as_ref()
                                .and_then(reqwest::RequestBuilder::try_clone)
                            {
                                request = next_request;
                                continue;
                            }
                            true
                        }
                        ConnectAction::SwitchRoute => true,
                        ConnectAction::Stop => false,
                    }
                } else {
                    crate::proxy::auto::connect_failed(&error, is_direct)
                };
                return Err(SendFailure {
                    error: PluginError::new("NETWORK", crate::proxy::connection_error(&error)),
                    connection,
                });
            };
            let egress = match receipt.as_ref() {
                Some(receipt) => receipt.response_path(),
                None => Some(outgoing.route.cache_key()),
            };
            if is_builtin {
                if let (Some(receipt), Some(egress_path)) = (receipt, egress.as_ref()) {
                    if receipt.promote_pinned() {
                        let pool_key = Self::builtin_pool_key(
                            &outgoing.route,
                            self.strict(),
                            &outgoing.target,
                            connect_timeout,
                            egress_path,
                        );
                        self.store_pooled_builtin_client(
                            pool_key,
                            outgoing.route.builtin_revision(),
                            egress_path.clone(),
                            client.clone(),
                            Arc::new(receipt),
                        )
                        .await;
                    }
                }
            }
            (response, egress)
        };
        response.extensions_mut().insert(super::Egress {
            path: egress,
            via_proxy: !matches!(outgoing.route, Route::Direct),
        });
        if is_striped {
            response.extensions_mut().insert(super::StripedEgress);
        }
        if credentialed {
            response.extensions_mut().insert(super::CredentialedResponse);
        }
        if explicit_credentialed {
            response
                .extensions_mut()
                .insert(super::ExplicitCredentialedResponse);
        }
        if self.receive_cookies(
            &outgoing.target,
            response.headers_mut(),
            outgoing.generation.as_deref(),
            outgoing.cookies,
        )? {
            response.extensions_mut().insert(RedactedSetCookie);
        }
        if matches!(response.status().as_u16(), 429 | 503) {
            if let Some(sec) = response
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok())
            {
                self.cooldown.lock().unwrap().insert(
                    host.to_string(),
                    Instant::now() + Duration::from_secs(sec.min(600)),
                );
            }
        }
        // API callers retain Response through chunk reads. Media streams use their
        // own permit, retained by the loopback response body.
        if let Some(permits) = permits {
            response.extensions_mut().insert(permits);
        }
        Ok(response)
    }

    pub(super) fn redirect(
        &self,
        target: &Url,
        status: StatusCode,
        headers: &HeaderMap,
        follow: bool,
        hop: usize,
    ) -> Result<Option<Url>> {
        if !follow || !matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Ok(None);
        }
        if hop == 5 {
            return Err(PluginError::new("NETWORK", "重定向次数超过上限"));
        }
        let location = headers
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| PluginError::new("NETWORK", "重定向缺少 Location"))?;
        let next = target
            .join(location)
            .map_err(|_| PluginError::new("NETWORK", "重定向地址无效"))?;
        if target.scheme() == "https" && next.scheme() != "https" {
            return Err(PluginError::new("NETWORK", "禁止 HTTPS 降级"));
        }
        self.target(next.as_str()).map(Some)
    }

    pub(super) async fn buffered(
        self: &Arc<Self>,
        route: &Route,
        mut target: Url,
        method: Method,
        mut headers: HeaderMap,
        body: Option<Vec<u8>>,
        cookies: bool,
        follow: bool,
        max: usize,
        cancel: &CancellationToken,
        validator: Option<(&'static str, HeaderValue)>,
        detect_site: bool,
    ) -> Result<Arc<BufferedResponse>> {
        let initial_url = target.clone();
        let initial = initial_url.origin();
        let mut first_redirect_status = None;
        for hop in 0..=5 {
            target.set_fragment(None);
            if target.origin() != initial {
                headers.remove("authorization");
                headers.remove("cookie");
            }
            let mut outgoing = self.outgoing(
                route.clone(),
                target.clone(),
                method.clone(),
                headers.clone(),
                body.clone(),
                cookies,
            )?;
            if hop == 0 {
                if let Some((name, value)) = validator.as_ref() {
                    outgoing.add_cache_validator(name, value.clone());
                }
            }
            let response = self.shared_hop(outgoing, follow, max, cancel).await?;
            if let Some(next) =
                self.redirect(&target, response.status, &response.headers, follow, hop)?
            {
                if first_redirect_status.is_none() {
                    first_redirect_status = Some(response.status.as_u16());
                }
                target = next;
            } else {
                if detect_site && follow {
                    if let Some(status) = first_redirect_status {
                        if response.url.origin() != initial_url.origin() {
                            self.maybe_record_site_redirect(
                                &initial_url,
                                &response.url,
                                status,
                                response.status.as_u16(),
                            );
                        }
                    }
                }
                return Ok(response);
            }
        }
        unreachable!("redirect rejects a sixth hop")
    }

    async fn read_hop(
        &self,
        outgoing: Outgoing,
        follow: bool,
        max: usize,
        cancel: &CancellationToken,
    ) -> Result<Arc<BufferedResponse>> {
        let mut response = self.send(outgoing, Queue::Api, cancel).await?;
        let mut bytes = Vec::new();
        if !follow || !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            while let Some(chunk) = tokio::select! {
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                value = response.chunk() => value.map_err(|_| PluginError::new("NETWORK", "响应读取失败"))?,
            } {
                if bytes.len() + chunk.len() > max {
                    return Err(PluginError::new("UPSTREAM_ERROR", "响应体超过 maxBytes"));
                }
                bytes.extend_from_slice(&chunk);
            }
        }
        Ok(Arc::new(BufferedResponse {
            status: response.status(),
            url: response.url().clone(),
            headers: response.headers().clone(),
            bytes,
            anonymous: response.extensions().get::<RedactedSetCookie>().is_none()
                && response.extensions().get::<super::CredentialedResponse>().is_none()
                && !response.headers().contains_key("set-cookie"),
            explicit_private: response.extensions().get::<RedactedSetCookie>().is_some()
                || response
                    .extensions()
                    .get::<super::ExplicitCredentialedResponse>()
                    .is_some(),
            egress_path: response
                .extensions()
                .get::<super::Egress>()
                .and_then(|egress| egress.path.clone()),
        }))
    }

    async fn shared_hop(
        self: &Arc<Self>,
        outgoing: Outgoing,
        follow: bool,
        max: usize,
        cancel: &CancellationToken,
    ) -> Result<Arc<BufferedResponse>> {
        self.check_cooldown(outgoing.target.host_str().unwrap())?;
        if outgoing.method != Method::GET
            || outgoing.headers.contains_key("authorization")
            || outgoing.headers.contains_key("cookie")
        {
            return self.read_hop(outgoing, follow, max, cancel).await;
        }
        let Some(route_key) = self.cache_route_key(&outgoing.route, &outgoing.target).await else {
            return self.read_hop(outgoing, follow, max, cancel).await;
        };
        let key = json!([
            route_key,
            self.strict(),
            outgoing.target.as_str(),
            outgoing
                .headers
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_bytes()))
                .collect::<std::collections::BTreeMap<_, _>>(),
            outgoing.cookies,
            outgoing.generation,
            follow,
            max,
        ])
        .to_string();
        let mut receiver = {
            let mut pending = self.inflight.lock().unwrap();
            if let Some(flight) = pending.get(&key).filter(|f| !f.result.is_closed()) {
                flight.result.subscribe()
            } else {
                let (result, receiver) = watch::channel(None);
                let flight = Arc::new(Flight { result });
                pending.insert(key.clone(), flight.clone());
                let network = self.clone();
                tokio::spawn(async move {
                    let cancel = CancellationToken::new();
                    let work = network.read_hop(outgoing, follow, max, &cancel);
                    tokio::pin!(work);
                    let result = loop {
                        tokio::select! {
                            biased;
                            _ = flight.result.closed() => {
                                let mut pending = network.inflight.lock().unwrap();
                                if flight.result.is_closed() {
                                    if pending.get(&key).is_some_and(|current| Arc::ptr_eq(current, &flight)) {
                                        pending.remove(&key);
                                    }
                                    break Err(PluginError::cancelled());
                                }
                            },
                            value = &mut work => break value,
                        }
                    };
                    cancel.cancel();
                    let mut pending = network.inflight.lock().unwrap();
                    if pending
                        .get(&key)
                        .is_some_and(|current| Arc::ptr_eq(current, &flight))
                    {
                        pending.remove(&key);
                    }
                    flight.result.send_replace(Some(result));
                });
                receiver
            }
        };
        loop {
            if cancel.is_cancelled() {
                return Err(PluginError::cancelled());
            }
            if let Some(result) = receiver.borrow().clone() {
                return result;
            }
            tokio::select! {
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                changed = receiver.changed() => changed.map_err(|_| PluginError::internal("网络合并请求缺少结果"))?,
            }
        }
    }
}
