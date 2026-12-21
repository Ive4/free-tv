use super::{Builtin, ConnectAction};
use base64::{engine::general_purpose, Engine as _};
use dashmap::DashMap;
use futures_util::{stream::FuturesUnordered, StreamExt};
use meow_common::{
    tcp_opts::OutboundTcpKeepalive, AdapterType, HealthCheckSpec, MeowError, Metadata, Proxy,
    ProxyAdapter, ProxyConn,
};
use meow_config::{
    proxy_provider::ProxyProvider,
    proxy_provider_refresh::ProxyProviderRefreshSupervisor,
    raw::{
        RawConfig, RawDns, RawGeoDataConfig, RawNameserverPolicy, RawNspValue, RawProfile,
        RawProxyProvider,
    },
    rule_provider::RuleProvider,
    rule_provider_refresh::RefreshSupervisor,
    Config,
};
use meow_proxy::{
    group::quality::{
        is_exempt_member, FailureKind, MemberQualityStore, ObservedConn,
    },
    AutoGroup, AutoGroupOptions,
};
use meow_tunnel::{tunnel::RouteTable, Tunnel};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    error::Error,
    fmt::Write as _,
    io,
    net::{IpAddr, SocketAddr},
    path::Path,
    sync::{Arc, Mutex, Once},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

const LINK_GROUP: &str = "GLOBAL";
const DEFAULT_PROXY_TEST_URL: &str = "https://cp.cloudflare.com/generate_204";
const MAX_STRIPE_NODES: usize = 6;

const RESERVED_ADAPTER_NAMES: [&str; 7] = [
    "DIRECT",
    "GLOBAL",
    "REJECT",
    "REJECT-DROP",
    "PASS",
    "PASS-RULE",
    "COMPATIBLE",
];

fn share_link_input(contents: &str) -> Option<Cow<'_, str>> {
    fn has_links(text: &str) -> bool {
        let mut count = 0usize;
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((scheme, _)) = line.split_once("://") else {
                return false;
            };
            if !scheme
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
                || !scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
            {
                return false;
            }
            count += 1;
        }
        count != 0
    }

    let text = contents.trim_start_matches('\u{feff}').trim();
    if has_links(text) {
        return Some(Cow::Borrowed(text));
    }
    let compact: String = text.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    [
        general_purpose::STANDARD,
        general_purpose::STANDARD_NO_PAD,
        general_purpose::URL_SAFE,
        general_purpose::URL_SAFE_NO_PAD,
    ]
    .iter()
    .find_map(|engine| {
        let decoded = String::from_utf8(engine.decode(&compact).ok()?).ok()?;
        has_links(&decoded).then_some(Cow::Owned(decoded))
    })
}

fn decode_base64_utf8(input: &str) -> Option<String> {
    let trimmed = input.trim();
    [
        general_purpose::STANDARD,
        general_purpose::STANDARD_NO_PAD,
        general_purpose::URL_SAFE,
        general_purpose::URL_SAFE_NO_PAD,
    ]
    .iter()
    .find_map(|engine| String::from_utf8(engine.decode(trimmed).ok()?).ok())
}

fn percent_decode_bytes(input: &str) -> String {
    let hex_val = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    };
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn authority_fallback_name(scheme: &str, head: &str) -> String {
    let authority = head.split('?').next().unwrap_or(head);
    let hostport = if let Some((_, hp)) = authority.rsplit_once('@') {
        hp
    } else if scheme.eq_ignore_ascii_case("ss") {
        if let Some(decoded) = decode_base64_utf8(authority) {
            if let Some((_, hp)) = decoded.rsplit_once('@') {
                return strip_authority_path(hp).to_owned();
            }
        }
        authority
    } else {
        authority
    };
    let clean = strip_authority_path(hostport).trim();
    if clean.is_empty() {
        "node".to_owned()
    } else {
        clean.to_owned()
    }
}

fn strip_authority_path(input: &str) -> &str {
    let mut in_brackets = false;
    for (i, c) in input.char_indices() {
        match c {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            '/' if !in_brackets => return &input[..i],
            _ => {}
        }
    }
    input
}

fn allocate_unique_name(raw_name: &str, seen: &mut HashSet<String>) -> (String, bool) {
    let trimmed = raw_name.trim();
    let base = if trimmed.is_empty() { "node" } else { trimmed };
    if seen.insert(base.to_owned()) {
        return (base.to_owned(), false);
    }
    let mut idx = 2usize;
    loop {
        let candidate = format!("{base} #{idx}");
        if seen.insert(candidate.clone()) {
            return (candidate, true);
        }
        idx += 1;
    }
}

fn deduplicate_share_link_names(links: &str) -> String {
    let mut seen: HashSet<String> = RESERVED_ADAPTER_NAMES.into_iter().map(str::to_owned).collect();
    let mut out = String::with_capacity(links.len());
    for raw_line in links.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((scheme, rest)) = line.split_once("://") else {
            out.push_str(line);
            out.push('\n');
            continue;
        };
        if scheme.eq_ignore_ascii_case("vmess") {
            let (body, frag) = rest.split_once('#').map_or((rest, None), |(b, f)| (b, Some(f)));
            if let Some(decoded) = decode_base64_utf8(body) {
                if let Ok(mut json) = serde_json::from_str::<serde_json::Value>(&decoded) {
                    if let Some(obj) = json.as_object_mut() {
                        let str_field = |key: &str| match obj.get(key) {
                            Some(serde_json::Value::String(s)) => s.clone(),
                            Some(serde_json::Value::Number(n)) => n.to_string(),
                            Some(serde_json::Value::Bool(b)) => b.to_string(),
                            _ => String::new(),
                        };
                        let ps = str_field("ps");
                        let base_name = if !ps.trim().is_empty() {
                            ps
                        } else if let Some(raw_frag) = frag
                            .map(percent_decode_bytes)
                            .filter(|s| !s.trim().is_empty())
                        {
                            raw_frag
                        } else {
                            let add = str_field("add");
                            let port = str_field("port");
                            if !add.is_empty() && !port.is_empty() {
                                format!("{add}:{port}")
                            } else {
                                "vmess".to_owned()
                            }
                        };
                        let (unique, changed) = allocate_unique_name(&base_name, &mut seen);
                        if changed {
                            obj.insert("ps".to_owned(), serde_json::Value::String(unique));
                            if let Ok(serialized) = serde_json::to_string(&json) {
                                out.push_str("vmess://");
                                out.push_str(&general_purpose::STANDARD.encode(serialized));
                                out.push('\n');
                                continue;
                            }
                        }
                    }
                }
            }
            out.push_str(line);
            out.push('\n');
            continue;
        }

        let (head, frag) = line.split_once('#').map_or((line, None), |(h, f)| (h, Some(f)));
        let base_name = frag
            .map(percent_decode_bytes)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| authority_fallback_name(scheme, rest));
        let (unique, changed) = allocate_unique_name(&base_name, &mut seen);
        if changed {
            out.push_str(head);
            out.push('#');
            out.push_str(&percent_encode_proxy_name(&unique));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

async fn install_link_group(config: &mut Config, links: &str) -> Result<(), String> {
    let deduplicated = deduplicate_share_link_names(links);
    // Only parse the bytes FreeTV has already read. This provider has no fetchable URL.
    let definition = serde_json::from_value(serde_json::json!({
        "type": "http", "url": "about:blank"
    }))
    .expect("in-memory provider definition");
    let provider = ProxyProvider::new(
        LINK_GROUP,
        &definition,
        None,
        config.general.ipv6,
        false,
        config.provider_dialer_registry.clone(),
    )
    .map_err(|_| "无法创建本地节点列表")?;
    provider
        .load_candidate_payload(deduplicated.as_bytes())
        .await
        .map_err(|_| "节点列表没有当前内核可读取的有效节点")?;
    let mut kept = Vec::new();
    for node in provider.proxies() {
        if !config.proxies.contains_key(node.name()) {
            config.proxies.insert(node.name().into(), node.clone());
            kept.push(node);
        }
    }
    if kept.is_empty() {
        return Err("节点列表没有当前内核可读取的有效节点".into());
    }
    config.proxies.insert(
        LINK_GROUP.into(),
        Arc::new(
            AutoGroup::new(LINK_GROUP, kept, AutoGroupOptions::default()).with_runtime_options(
                DEFAULT_PROXY_TEST_URL.to_owned(),
                String::new(),
                None,
            ),
        ),
    );
    Ok(())
}

#[derive(Default)]
struct Choices {
    winners: BTreeMap<String, (String, u64)>,
    failed: BTreeMap<(String, String), (u64, Instant)>,
    sequence: u64,
    revision: u64,
}

struct Candidate {
    adapter: Arc<dyn ProxyAdapter>,
    last_delay: u16,
    members: Vec<(String, String)>,
    observers: Vec<(Arc<MemberQualityStore>, String)>,
    hedge: Option<(Arc<MemberQualityStore>, String, Option<u64>)>,
}

type HedgeOptions = BTreeMap<String, (bool, Option<u64>)>;

pub(super) struct Engine {
    tunnel: Tunnel,
    dns: bool,
    pub(super) groups: Vec<serde_json::Value>,
    selectable_groups: Vec<(String, Arc<dyn Proxy>)>,
    health_checks: Vec<HealthCheckSpec>,
    proxy_providers: Arc<DashMap<String, Arc<ProxyProvider>>>,
    rule_providers: Arc<parking_lot::RwLock<HashMap<String, Arc<RuleProvider>>>>,
    raw_proxy_providers: Option<HashMap<String, RawProxyProvider>>,
    proxy_provider_refresh: ProxyProviderRefreshSupervisor,
    rule_provider_refresh: RefreshSupervisor,
    tcp_concurrent: bool,
    outbound_keepalive: OutboundTcpKeepalive,
    background_started: Once,
    hedge_options: HedgeOptions,
    host_hook: Option<Arc<meow_dns::ResolverHostHook>>,
    ingress: tokio::sync::OnceCell<Arc<super::ingress::Ingress>>,
    choices: Arc<Mutex<Choices>>,
}

enum DialState {
    Ready(usize),
    Started,
    Tunneled(usize),
    Pinned(usize),
    Failed,
}

pub(crate) struct Dial {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) cancel: CancellationToken,
    is_ip_literal: bool,
    strict: bool,
    dns_resolver: Option<Arc<meow_dns::Resolver>>,
    host_hook: Option<Arc<meow_dns::ResolverHostHook>>,
    candidates: Vec<Candidate>,
    addresses: Vec<SocketAddr>,
    choices: Arc<Mutex<Choices>>,
    sequence: u64,
    state: Mutex<DialState>,
    deadline: Instant,
    profile: String,
    is_striped: bool,
}

impl Dial {
    pub(super) async fn connect(&self) -> Result<Box<dyn ProxyConn>, MeowError> {
        SCOPED_HOST_RESOLVER
            .scope(self.host_hook.clone(), async move {
                let start = {
                    let mut state = self.state.lock().unwrap();
                    match *state {
                        DialState::Ready(index) => {
                            *state = DialState::Started;
                            Ok(index)
                        }
                        DialState::Pinned(index) => Err(index),
                        _ => return Err(MeowError::NoProxyAvailable),
                    }
                };
                let start = match start {
                    Ok(index) => index,
                    Err(index) => {
                        let deadline = Instant::now() + Duration::from_secs(10);
                        return match self.dial_candidate(index, deadline).await {
                            Ok(conn) => Ok(self.observe_conn(index, conn)),
                            Err(err) => {
                                self.fail_candidate(index, &err);
                                Err(err)
                            }
                        };
                    }
                };
                if !self.is_striped && start == 0 && self.candidates.len() >= 2 {
                    if let Some((store, member, override_ms)) = self.candidates[0].hedge.clone() {
                        if !rejected(self.candidates[0].adapter.as_ref())
                            && !rejected(self.candidates[1].adapter.as_ref())
                        {
                            return self.connect_hedged(store, member, override_ms).await;
                        }
                    }
                }
                self.connect_sequential(start, None).await
            })
            .await
    }

    async fn connect_hedged(
        &self,
        store: Arc<MemberQualityStore>,
        member: String,
        override_ms: Option<u64>,
    ) -> Result<Box<dyn ProxyConn>, MeowError> {
        let delay = store.hedge_delay(&member, override_ms, self.candidates[0].last_delay);
        let deadline_0 = self.deadline - Duration::from_secs(4);
        let started = Instant::now();
        let mut fut0 = Box::pin(self.dial_candidate(0, deadline_0));
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);

        let (next_idx, last) = tokio::select! {
            res0 = &mut fut0 => match res0 {
                Ok(conn) => return Ok(self.finish_connect(0, conn)),
                Err(err) if retryable(&err) => {
                    self.fail_candidate(0, &err);
                    (1, Some(err))
                }
                Err(err) => {
                    self.fail_candidate(0, &err);
                    *self.state.lock().unwrap() = DialState::Failed;
                    return Err(err);
                }
            },
            () = &mut sleep => {
                let mut fut1 = Box::pin(self.dial_candidate(1, self.deadline));
                tokio::select! {
                    res0 = &mut fut0 => match res0 {
                        Ok(conn) => return Ok(self.finish_connect(0, conn)),
                        Err(err0) => {
                            self.fail_candidate(0, &err0);
                            if !retryable(&err0) {
                                *self.state.lock().unwrap() = DialState::Failed;
                                return Err(err0);
                            }
                            match fut1.await {
                                Ok(conn) => return Ok(self.finish_connect(1, conn)),
                                Err(err1) => {
                                    self.fail_candidate(1, &err1);
                                    if !retryable(&err1) {
                                        *self.state.lock().unwrap() = DialState::Failed;
                                        return Err(err1);
                                    }
                                    (2, Some(err1))
                                }
                            }
                        }
                    },
                    res1 = &mut fut1 => match res1 {
                        Ok(conn) => {
                            if !is_exempt_adapter(self.candidates[0].adapter.as_ref()) {
                                store.record_slow_hedge_loss(&member, started.elapsed());
                            }
                            return Ok(self.finish_connect(1, conn));
                        }
                        Err(err1) => {
                            self.fail_candidate(1, &err1);
                            match fut0.await {
                                Ok(conn) => return Ok(self.finish_connect(0, conn)),
                                Err(err0) => {
                                    self.fail_candidate(0, &err0);
                                    if !retryable(&err0) {
                                        *self.state.lock().unwrap() = DialState::Failed;
                                        return Err(err0);
                                    }
                                    (2, Some(if retryable(&err1) { err0 } else { err1 }))
                                }
                            }
                        }
                    }
                }
            }
        };

        self.connect_sequential(next_idx, last).await
    }

    async fn connect_sequential(
        &self,
        start: usize,
        mut last: Option<MeowError>,
    ) -> Result<Box<dyn ProxyConn>, MeowError> {
        for (index, candidate) in self.candidates.iter().enumerate().skip(start) {
            if rejected(candidate.adapter.as_ref()) {
                return Err(MeowError::Proxy(
                    "destination rejected by the selected group".into(),
                ));
            }
            let deadline = if index == 0 && self.candidates.len() > 1 {
                self.deadline - Duration::from_secs(4)
            } else {
                self.deadline
            };
            match self.dial_candidate(index, deadline).await {
                Ok(conn) => return Ok(self.finish_connect(index, conn)),
                Err(error) if retryable(&error) => {
                    self.fail_candidate(index, &error);
                    last = Some(error);
                }
                Err(error) => {
                    self.fail_candidate(index, &error);
                    return Err(error);
                }
            }
        }
        *self.state.lock().unwrap() = DialState::Failed;
        Err(last.unwrap_or(MeowError::NoProxyAvailable))
    }

    async fn dial_candidate(
        &self,
        index: usize,
        deadline: Instant,
    ) -> Result<Box<dyn ProxyConn>, MeowError> {
        let adapter = &self.candidates[index].adapter;
        let dial = self.dial_addresses(adapter.as_ref());
        tokio::time::timeout_at(deadline, dial)
            .await
            .unwrap_or_else(|_| Err(io::Error::from(io::ErrorKind::TimedOut).into()))
    }

    fn observe_conn(&self, index: usize, mut conn: Box<dyn ProxyConn>) -> Box<dyn ProxyConn> {
        let candidate = &self.candidates[index];
        if !is_exempt_adapter(candidate.adapter.as_ref()) {
            for (store, member) in &candidate.observers {
                store.record_dial_success(member);
                conn = ObservedConn::wrap(conn, store.clone(), member.as_str().into());
            }
        }
        conn
    }

    fn finish_connect(&self, index: usize, conn: Box<dyn ProxyConn>) -> Box<dyn ProxyConn> {
        let conn = self.observe_conn(index, conn);
        *self.state.lock().unwrap() = DialState::Tunneled(index);
        conn
    }

    fn fail_candidate(&self, index: usize, error: &MeowError) {
        let candidate = &self.candidates[index];
        self.record(&candidate.members, false);
        if !is_exempt_adapter(candidate.adapter.as_ref()) {
            for (store, member) in &candidate.observers {
                store.record_dial_failure(member, error);
            }
        }
    }

    pub(super) fn connect_action(&self, error: &reqwest::Error) -> ConnectAction {
        if !error.is_connect() {
            return ConnectAction::Stop;
        }
        let mut state = self.state.lock().unwrap();
        match *state {
            DialState::Failed => ConnectAction::SwitchRoute,
            DialState::Tunneled(index) if error.is_timeout() || peer_closed(error) => {
                let candidate = &self.candidates[index];
                self.record(&candidate.members, false);
                if error.is_timeout() && !is_exempt_adapter(candidate.adapter.as_ref()) {
                    for (store, member) in &candidate.observers {
                        store.record_soft_fault(member, FailureKind::TtfbStall);
                    }
                }
                let next = index + 1;
                if next < self.candidates.len() && Instant::now() < self.deadline {
                    *state = DialState::Ready(next);
                    ConnectAction::RetryNode
                } else {
                    *state = DialState::Failed;
                    ConnectAction::SwitchRoute
                }
            }
            _ => ConnectAction::Stop,
        }
    }

    fn candidate_path(&self, index: usize) -> Option<String> {
        let adapter = &self.candidates[index].adapter;
        if adapter.has_configured_dialer()
            || matches!(
                adapter.adapter_type(),
                AdapterType::Selector
                    | AdapterType::Fallback
                    | AdapterType::UrlTest
                    | AdapterType::Auto
                    | AdapterType::LoadBalance
                    | AdapterType::Relay
            )
        {
            return None;
        }
        Some(if adapter.adapter_type() == AdapterType::Direct {
            "direct".into()
        } else {
            format!("builtin:{}:{}", self.profile, adapter.name())
        })
    }

    pub(super) fn response_path(&self) -> Option<String> {
        let index = match *self.state.lock().unwrap() {
            DialState::Tunneled(index) | DialState::Pinned(index) => index,
            _ => return None,
        };
        let candidate = &self.candidates[index];
        self.record(&candidate.members, true);
        self.candidate_path(index)
    }

    pub(super) fn promote_pinned(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        let DialState::Tunneled(index) = *state else {
            return false;
        };
        if self.candidate_path(index).is_none() {
            return false;
        }
        self.record(&self.candidates[index].members, true);
        *state = DialState::Pinned(index);
        true
    }

    pub(super) fn fail_pinned(&self, error: &reqwest::Error) {
        let mut state = self.state.lock().unwrap();
        let DialState::Pinned(index) = *state else {
            return;
        };
        let candidate = &self.candidates[index];
        self.record_pinned_failure(&candidate.members);
        if !is_exempt_adapter(candidate.adapter.as_ref()) {
            for (store, member) in &candidate.observers {
                if error.is_timeout() {
                    store.record_soft_fault(member, FailureKind::TtfbStall);
                } else {
                    let io_err = MeowError::Io(io::Error::new(
                        if peer_closed(error) {
                            io::ErrorKind::ConnectionReset
                        } else {
                            io::ErrorKind::ConnectionAborted
                        },
                        "pooled proxy request failed",
                    ));
                    store.record_dial_failure(member, &io_err);
                }
            }
        }
        *state = DialState::Failed;
    }

    pub(super) fn is_failed(&self) -> bool {
        matches!(*self.state.lock().unwrap(), DialState::Failed)
    }

    async fn dial_addresses(
        &self,
        adapter: &dyn ProxyAdapter,
    ) -> Result<Box<dyn ProxyConn>, MeowError> {
        if !self.is_ip_literal && !is_direct_adapter(adapter) {
            return adapter
                .dial_tcp(&Metadata {
                    host: self.host.as_str().into(),
                    dst_ip: None,
                    dst_port: self.port,
                    ..Default::default()
                })
                .await;
        }
        let addrs = if !self.addresses.is_empty() {
            self.addresses.clone()
        } else {
            resolve_direct_addresses(
                &self.host,
                self.port,
                self.dns_resolver.as_deref(),
                self.strict,
            )
            .await?
        };
        let mut attempts: FuturesUnordered<_> = addrs
            .into_iter()
            .enumerate()
            .map(|(index, addr)| async move {
                if index > 0 {
                    tokio::time::sleep(Duration::from_millis(250 * index as u64)).await;
                }
                adapter
                    .dial_tcp(&Metadata {
                        dst_ip: Some(addr.ip()),
                        dst_port: addr.port(),
                        ..Default::default()
                    })
                    .await
            })
            .collect();
        let mut last = MeowError::NoProxyAvailable;
        while let Some(result) = attempts.next().await {
            match result {
                Err(error) if retryable(&error) => last = error,
                result => return result,
            }
        }
        Err(last)
    }

    fn record(&self, members: &[(String, String)], success: bool) {
        let mut choices = self.choices.lock().unwrap();
        for (group, node) in members {
            let key = (group.clone(), node.clone());
            if choices
                .winners
                .get(group)
                .is_some_and(|(_, seq)| *seq > self.sequence)
                || choices
                    .failed
                    .get(&key)
                    .is_some_and(|(seq, _)| *seq > self.sequence)
            {
                continue;
            }
            if success {
                choices.failed.remove(&key);
                if self.is_striped {
                    continue;
                }
                if choices
                    .winners
                    .get(group)
                    .is_some_and(|(previous, _)| previous != node)
                {
                    choices.revision = choices.revision.wrapping_add(1);
                }
                choices
                    .winners
                    .insert(group.clone(), (node.clone(), self.sequence));
            } else {
                choices.failed.insert(
                    key,
                    (self.sequence, Instant::now() + Duration::from_secs(30)),
                );
            }
        }
    }

    fn record_pinned_failure(&self, members: &[(String, String)]) {
        let mut choices = self.choices.lock().unwrap();
        let seq = choices.sequence.wrapping_add(1);
        choices.sequence = seq;
        let retry_after = Instant::now() + Duration::from_secs(30);
        for (group, node) in members {
            choices
                .failed
                .insert((group.clone(), node.clone()), (seq, retry_after));
        }
    }
}

fn peer_closed(error: &reqwest::Error) -> bool {
    std::iter::successors(error.source(), |&cause| cause.source())
        .filter_map(|cause| cause.downcast_ref::<io::Error>())
        .any(|cause| {
            matches!(
                cause.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
            )
        })
}

fn retryable(error: &MeowError) -> bool {
    match error {
        MeowError::Io(error) => super::auto::socket_failed(error.kind()),
        MeowError::Dns(_)
        | MeowError::NoProxyAvailable
        | MeowError::HttpConnectFailed(502..=504)
        | MeowError::Socks5ConnectFailed(3..=6) => true,
        MeowError::RelayHopFailed { source, .. } => retryable(source),
        _ => false,
    }
}

fn is_direct_adapter(adapter: &dyn ProxyAdapter) -> bool {
    matches!(
        adapter.adapter_type(),
        AdapterType::Direct | AdapterType::Compatible
    )
}

fn is_exempt_adapter(adapter: &dyn ProxyAdapter) -> bool {
    matches!(
        adapter.adapter_type(),
        AdapterType::Direct
            | AdapterType::Compatible
            | AdapterType::Reject
            | AdapterType::RejectDrop
            | AdapterType::Pass
            | AdapterType::PassRule
    )
}

fn rejected(adapter: &dyn ProxyAdapter) -> bool {
    matches!(adapter.name(), "REJECT" | "REJECT-DROP")
}

fn selectable(adapter: &dyn ProxyAdapter) -> bool {
    !adapter.has_configured_dialer()
        && matches!(
            adapter.adapter_type(),
            AdapterType::Selector
                | AdapterType::Fallback
                | AdapterType::UrlTest
                | AdapterType::Auto
                | AdapterType::LoadBalance
        )
}

struct CandidateContext<'a> {
    table: &'a RouteTable,
    metadata: &'a Metadata,
    pins: &'a BTreeMap<String, String>,
    choices: &'a Choices,
    hedge_options: &'a HedgeOptions,
    max_candidates: usize,
    path: Vec<(String, String)>,
    observers: Vec<(Arc<MemberQualityStore>, String)>,
    hedge: Option<(Arc<MemberQualityStore>, String, Option<u64>)>,
}

fn collect_candidates(
    adapter: Arc<dyn ProxyAdapter>,
    ctx: &mut CandidateContext<'_>,
    candidates: &mut Vec<Candidate>,
) {
    if !selectable(adapter.as_ref()) {
        let last_delay = ctx
            .table
            .proxies
            .get(adapter.name())
            .map_or(0, |p| p.last_delay());
        candidates.push(Candidate {
            adapter,
            last_delay,
            members: ctx.path.clone(),
            observers: ctx.observers.clone(),
            hedge: ctx.hedge.clone(),
        });
        return;
    }
    let group = adapter.name();
    let Some(group_proxy) = ctx.table.proxies.get(group).cloned() else {
        return;
    };
    group_proxy.record_use(ctx.metadata);
    let Some(mut names) = group_proxy.members() else {
        return;
    };
    let member_map: HashMap<String, Arc<dyn Proxy>> = group_proxy
        .member_proxies()
        .unwrap_or_default()
        .into_iter()
        .map(|member| (member.name().to_owned(), member))
        .collect();
    let lookup_member = |name: &str| member_map.get(name).or_else(|| ctx.table.proxies.get(name));
    let mut group_quality: Option<Arc<MemberQualityStore>> = None;
    let mut group_hedge: Option<(bool, Option<u64>)> = None;

    if let Some(pinned) = ctx.pins.get(group) {
        names.retain(|name| name == pinned);
    } else if adapter.adapter_type() == AdapterType::LoadBalance {
        candidates.push(Candidate {
            adapter,
            last_delay: group_proxy.last_delay(),
            members: ctx.path.clone(),
            observers: ctx.observers.clone(),
            hedge: ctx.hedge.clone(),
        });
        return;
    } else if let Some(auto_group) = group_proxy
        .as_any()
        .and_then(|any| any.downcast_ref::<AutoGroup>())
    {
        ctx.max_candidates = ctx.max_candidates.max(3);
        let now = Instant::now();
        let std_now = std::time::Instant::now();
        let primary = auto_group.unwrap_proxy(ctx.metadata, false);
        let primary_name = primary.as_ref().map(|p| p.name().to_owned());
        let store = Arc::clone(auto_group.quality_store());
        let preferred = ctx
            .choices
            .winners
            .get(group)
            .map(|(node, _)| node.as_str());
        names.sort_by(|a, b| {
            let rank = |node: &String| {
                let failed = ctx
                    .choices
                    .failed
                    .get(&(group.to_owned(), node.clone()))
                    .is_some_and(|(_, retry_after)| *retry_after > now);
                let member = lookup_member(node.as_str());
                let unavailable = member.is_none_or(|m| !m.alive())
                    || (!member.is_some_and(is_exempt_member)
                        && !store.is_available_at(node, std_now));
                let not_primary = primary_name.as_deref().is_some_and(|p| p != node);
                let cost = member
                    .and_then(|m| store.effective_cost_ms_at(node, m.last_delay(), std_now))
                    .unwrap_or(f64::INFINITY);
                let not_winner = preferred.is_some_and(|selected| selected != node);
                (failed, unavailable, not_primary, cost, not_winner)
            };
            let ra = rank(a);
            let rb = rank(b);
            (ra.0, ra.1, ra.2)
                .cmp(&(rb.0, rb.1, rb.2))
                .then_with(|| ra.3.total_cmp(&rb.3))
                .then_with(|| ra.4.cmp(&rb.4))
        });
        group_hedge = ctx.hedge_options.get(group).copied().or(Some((true, None)));
        group_quality = Some(store);
    } else {
        let now = Instant::now();
        let preferred = ctx
            .choices
            .winners
            .get(group)
            .map(|(node, _)| node.as_str());
        let current = group_proxy.current();
        if adapter.adapter_type() == AdapterType::UrlTest {
            let current_probed = current
                .as_deref()
                .and_then(&lookup_member)
                .is_some_and(|m| m.last_delay() > 0);
            names.sort_by_key(|node| {
                let failed = ctx
                    .choices
                    .failed
                    .get(&(group.to_owned(), node.clone()))
                    .is_some_and(|(_, retry_after)| *retry_after > now);
                let member = lookup_member(node.as_str());
                let dead = member.is_none_or(|m| !m.alive());
                let target = if current_probed {
                    current.as_deref()
                } else {
                    preferred.or(current.as_deref())
                };
                let not_preferred = target.is_some_and(|selected| selected != node);
                let delay = member
                    .map(|m| m.last_delay())
                    .filter(|&d| d > 0)
                    .unwrap_or(u16::MAX);
                (failed, dead, not_preferred, delay)
            });
        } else {
            names.sort_by_key(|node| {
                let failed = ctx
                    .choices
                    .failed
                    .get(&(group.to_owned(), node.clone()))
                    .is_some_and(|(_, retry_after)| *retry_after > now);
                let dead = lookup_member(node.as_str()).is_none_or(|m| !m.alive());
                let target = preferred.or_else(|| {
                    (adapter.adapter_type() == AdapterType::Fallback)
                        .then_some(current.as_deref())
                        .flatten()
                });
                (failed, dead, target.is_some_and(|selected| selected != node))
            });
        }
    }
    for name in names {
        if candidates.len() >= ctx.max_candidates
            || ctx.path.iter().any(|(parent, _)| parent == &name)
        {
            break;
        }
        if let Some(member) = lookup_member(name.as_str()).cloned() {
            ctx.path.push((group.to_owned(), name.clone()));
            let pushed_observer = if let Some(ref store) = group_quality {
                ctx.observers.push((Arc::clone(store), name.clone()));
                true
            } else {
                false
            };
            let prev_hedge = ctx.hedge.take();
            if let (Some(ref store), Some((true, override_ms))) = (&group_quality, group_hedge) {
                ctx.hedge = Some((Arc::clone(store), name, override_ms));
            } else {
                ctx.hedge = prev_hedge.clone();
            }
            collect_candidates(member, ctx, candidates);
            ctx.hedge = prev_hedge;
            if pushed_observer {
                ctx.observers.pop();
            }
            ctx.path.pop();
        }
    }
}

struct StripeContext<'a> {
    table: &'a RouteTable,
    metadata: &'a Metadata,
    pins: &'a BTreeMap<String, String>,
    choices: &'a Choices,
    limit: usize,
    seen: &'a mut HashSet<String>,
    path: &'a mut Vec<(String, String)>,
    observers: &'a mut Vec<(Arc<MemberQualityStore>, String)>,
}

fn delay_rank(delay: u16) -> (bool, u16) {
    let untested = delay == 0;
    (untested, if untested { u16::MAX } else { delay })
}

fn stripe_leaf_usable(adapter: &dyn ProxyAdapter) -> bool {
    !rejected(adapter)
        && !is_exempt_adapter(adapter)
        && !adapter.has_configured_dialer()
        && adapter.adapter_type() != AdapterType::Relay
}

fn push_stripe_leaf(
    member: Arc<dyn Proxy>,
    ctx: &mut StripeContext<'_>,
    candidates: &mut Vec<Candidate>,
) {
    if candidates.len() >= ctx.limit || !member.alive() {
        return;
    }
    let name = member.name();
    if !stripe_leaf_usable(member.as_ref()) || ctx.seen.contains(name) {
        return;
    }
    let last_delay = ctx
        .table
        .proxies
        .get(name)
        .map_or(0, |p| p.last_delay());
    ctx.seen.insert(name.to_owned());
    candidates.push(Candidate {
        adapter: member,
        last_delay,
        members: ctx.path.clone(),
        observers: ctx.observers.clone(),
        hedge: None,
    });
}

fn collect_stripe_candidates(
    adapter: Arc<dyn ProxyAdapter>,
    ctx: &mut StripeContext<'_>,
    candidates: &mut Vec<Candidate>,
) {
    if candidates.len() >= ctx.limit {
        return;
    }
    if !selectable(adapter.as_ref()) {
        if !stripe_leaf_usable(adapter.as_ref()) {
            return;
        }
        let name = adapter.name();
        if let Some(proxy) = ctx.table.proxies.get(name).cloned() {
            if !proxy.alive() || !ctx.seen.insert(name.to_owned()) {
                return;
            }
            candidates.push(Candidate {
                adapter,
                last_delay: proxy.last_delay(),
                members: ctx.path.clone(),
                observers: ctx.observers.clone(),
                hedge: None,
            });
        }
        return;
    }

    let group = adapter.name().to_owned();
    let Some(group_proxy) = ctx.table.proxies.get(group.as_str()).cloned() else {
        return;
    };
    group_proxy.record_use(ctx.metadata);
    let Some(mut names) = group_proxy.members() else {
        return;
    };
    let member_map: HashMap<String, Arc<dyn Proxy>> = group_proxy
        .member_proxies()
        .unwrap_or_default()
        .into_iter()
        .map(|member| (member.name().to_owned(), member))
        .collect();
    let lookup_member = |name: &str| member_map.get(name).or_else(|| ctx.table.proxies.get(name));
    let now = Instant::now();
    let is_failed = |name: &str| {
        ctx.choices
            .failed
            .get(&(group.clone(), name.to_owned()))
            .is_some_and(|(_, retry_after)| *retry_after > now)
    };

    if let Some(pinned) = ctx.pins.get(&group).cloned() {
        let Some(pinned_member) = lookup_member(&pinned).cloned() else {
            return;
        };
        if ctx.path.iter().any(|(parent, _)| parent == &pinned) {
            return;
        }
        if selectable(pinned_member.as_ref()) {
            ctx.path.push((group, pinned));
            collect_stripe_candidates(pinned_member, ctx, candidates);
            ctx.path.pop();
            return;
        }
        if rejected(pinned_member.as_ref()) || is_exempt_adapter(pinned_member.as_ref()) {
            return;
        }
        if !is_failed(&pinned) {
            ctx.path.push((group.clone(), pinned.clone()));
            push_stripe_leaf(pinned_member, ctx, candidates);
            ctx.path.pop();
        }
        let mut siblings: Vec<String> = names.into_iter().filter(|n| n != &pinned).collect();
        siblings.sort_by_key(|name| {
            lookup_member(name.as_str()).map_or(delay_rank(0), |m| delay_rank(m.last_delay()))
        });
        for name in siblings {
            if candidates.len() >= ctx.limit {
                break;
            }
            if is_failed(&name) {
                continue;
            }
            let Some(member) = lookup_member(name.as_str()).cloned() else {
                continue;
            };
            if selectable(member.as_ref()) {
                continue;
            }
            ctx.path.push((group.clone(), name));
            push_stripe_leaf(member, ctx, candidates);
            ctx.path.pop();
        }
        return;
    }

    let mut group_quality: Option<Arc<MemberQualityStore>> = None;
    if let Some(auto_group) = group_proxy
        .as_any()
        .and_then(|any| any.downcast_ref::<AutoGroup>())
    {
        let std_now = std::time::Instant::now();
        let primary = auto_group.unwrap_proxy(ctx.metadata, false);
        let primary_name = primary.as_ref().map(|p| p.name().to_owned());
        let store = Arc::clone(auto_group.quality_store());
        let preferred = ctx
            .choices
            .winners
            .get(&group)
            .map(|(node, _)| node.as_str());
        names.retain(|node| {
            !is_failed(node)
                && lookup_member(node.as_str()).is_some_and(|m| {
                    m.alive()
                        && (is_exempt_member(m) || store.is_available_at(node, std_now))
                })
        });
        names.sort_by(|a, b| {
            let rank = |node: &String| {
                let not_primary = primary_name.as_deref().is_some_and(|p| p != node);
                let cost = lookup_member(node.as_str())
                    .and_then(|m| store.effective_cost_ms_at(node, m.last_delay(), std_now))
                    .unwrap_or(f64::INFINITY);
                let not_winner = preferred.is_some_and(|selected| selected != node);
                (not_primary, cost, not_winner)
            };
            let ra = rank(a);
            let rb = rank(b);
            ra.0.cmp(&rb.0)
                .then_with(|| ra.1.total_cmp(&rb.1))
                .then_with(|| ra.2.cmp(&rb.2))
        });
        group_quality = Some(store);
    } else if adapter.adapter_type() == AdapterType::LoadBalance
        || adapter.adapter_type() == AdapterType::UrlTest
    {
        names.retain(|node| !is_failed(node));
        names.sort_by_key(|name| {
            lookup_member(name.as_str()).map_or(delay_rank(0), |m| delay_rank(m.last_delay()))
        });
    } else {
        let preferred = ctx
            .choices
            .winners
            .get(&group)
            .map(|(node, _)| node.as_str());
        let current = group_proxy.current();
        let target = preferred.or_else(|| {
            (adapter.adapter_type() == AdapterType::Fallback)
                .then_some(current.as_deref())
                .flatten()
        });
        names.retain(|node| !is_failed(node));
        names.sort_by_key(|node| target.is_some_and(|selected| selected != node));
    }

    for name in names {
        if candidates.len() >= ctx.limit {
            break;
        }
        if ctx.path.iter().any(|(parent, _)| parent == &name) {
            continue;
        }
        let Some(member) = lookup_member(name.as_str()).cloned() else {
            continue;
        };
        if !member.alive() {
            continue;
        }
        ctx.path.push((group.clone(), name.clone()));
        let pushed_observer = if let Some(ref store) = group_quality {
            ctx.observers.push((Arc::clone(store), name));
            true
        } else {
            false
        };
        if selectable(member.as_ref()) {
            collect_stripe_candidates(member, ctx, candidates);
        } else {
            push_stripe_leaf(member, ctx, candidates);
        }
        if pushed_observer {
            ctx.observers.pop();
        }
        ctx.path.pop();
    }
}

const BOOTSTRAP_DOH_SERVERS: [(&str, &str, &str); 6] = [
    ("223.5.5.5", "dns.alidns.com", "/dns-query"),
    ("223.6.6.6", "dns.alidns.com", "/dns-query"),
    ("1.12.12.12", "doh.pub", "/dns-query"),
    ("120.53.53.53", "doh.pub", "/dns-query"),
    ("1.1.1.1", "cloudflare-dns.com", "/dns-query"),
    ("8.8.8.8", "dns.google", "/dns-query"),
];

static ACTIVE_HOST_RESOLVER: parking_lot::RwLock<Option<Arc<meow_dns::ResolverHostHook>>> =
    parking_lot::RwLock::new(None);

tokio::task_local! {
    static SCOPED_HOST_RESOLVER: Option<Arc<meow_dns::ResolverHostHook>>;
}

fn active_host_resolver() -> Option<Arc<meow_dns::ResolverHostHook>> {
    if let Ok(scoped) = SCOPED_HOST_RESOLVER.try_with(Clone::clone) {
        return scoped;
    }
    ACTIVE_HOST_RESOLVER.read().clone()
}

static BOOTSTRAP_RESOLVER: once_cell::sync::Lazy<Arc<meow_dns::Resolver>> =
    once_cell::sync::Lazy::new(|| {
        let clients = BOOTSTRAP_DOH_SERVERS
            .iter()
            .map(|(ip, sni, path)| {
                let addr = SocketAddr::new(ip.parse().expect("valid bootstrap DoH IP"), 443);
                Arc::new(
                    meow_dns::DnsClient::doh(addr, sni, path)
                        .with_timeout(Duration::from_secs(4)),
                )
            })
            .collect();
        Arc::new(meow_dns::Resolver::from_clients(clients, true))
    });

pub(super) fn clear_active_host_resolver() {
    *ACTIVE_HOST_RESOLVER.write() = None;
}

fn strip_fake_ips(ips: Vec<IpAddr>) -> (Vec<IpAddr>, bool) {
    let mut non_fake = Vec::with_capacity(ips.len());
    let mut had_fake = false;
    for ip in ips {
        if crate::network_policy::is_fake_ip(ip) {
            had_fake = true;
        } else if !non_fake.contains(&ip) {
            non_fake.push(ip);
        }
    }
    (non_fake, had_fake)
}

fn filter_ips_for_version(
    ips: Vec<IpAddr>,
    ip_version: meow_common::IpVersion,
) -> Option<Vec<IpAddr>> {
    if ip_version == meow_common::IpVersion::Dual {
        return (!ips.is_empty()).then_some(ips);
    }
    let want_v4 = matches!(
        ip_version,
        meow_common::IpVersion::Ipv4 | meow_common::IpVersion::Ipv4Prefer
    );
    let (primary, secondary): (Vec<IpAddr>, Vec<IpAddr>) = ips
        .into_iter()
        .partition(|ip| ip.to_canonical().is_ipv4() == want_v4);
    let filtered = match ip_version {
        meow_common::IpVersion::Ipv4 | meow_common::IpVersion::Ipv6 => primary,
        _ => primary.into_iter().chain(secondary).collect(),
    };
    (!filtered.is_empty()).then_some(filtered)
}

async fn resolve_bootstrap_ips(host: &str, timeout: Duration) -> io::Result<Vec<IpAddr>> {
    let ips = tokio::time::timeout(timeout, BOOTSTRAP_RESOLVER.resolve_ips(host))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "bootstrap DNS timed out"))??
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "bootstrap DNS returned no addresses"))?;
    let (non_fake, _) = strip_fake_ips(ips);
    if non_fake.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "bootstrap DNS returned no usable addresses",
        ));
    }
    Ok(non_fake)
}

async fn resolve_non_fake_or_fallback<F, Fut>(
    ips: Vec<IpAddr>,
    allow_fake_fallback: bool,
    bootstrap: F,
) -> io::Result<Vec<IpAddr>>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = io::Result<Vec<IpAddr>>>,
{
    let (non_fake, had_fake) = strip_fake_ips(ips.clone());
    if !non_fake.is_empty() {
        return Ok(non_fake);
    }
    if had_fake {
        return match bootstrap().await {
            Ok(real) => Ok(real),
            Err(_) if allow_fake_fallback => Ok(ips),
            Err(err) => Err(err),
        };
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "DNS lookup returned no addresses",
    ))
}

async fn resolve_system_non_fake_ips(
    host: &str,
    timeout: Duration,
    allow_fake_fallback: bool,
) -> io::Result<Vec<IpAddr>> {
    let raw: Vec<IpAddr> = tokio::time::timeout(timeout, tokio::net::lookup_host((host, 0)))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "DNS lookup timed out"))??
        .map(|addr| addr.ip())
        .collect();
    resolve_non_fake_or_fallback(raw, allow_fake_fallback, || {
        resolve_bootstrap_ips(host, timeout)
    })
    .await
}

async fn resolve_direct_addresses(
    host: &str,
    port: u16,
    dns_resolver: Option<&meow_dns::Resolver>,
    strict: bool,
) -> Result<Vec<SocketAddr>, MeowError> {
    let timeout = Duration::from_secs(5);
    let ips = if let Some(resolver) = dns_resolver {
        let resolved = tokio::time::timeout(timeout, resolver.resolve_ips(host))
            .await
            .map_err(|_| MeowError::Dns("内置代理 DNS 查询超时".into()))?
            .map_err(|_| MeowError::Dns("内置代理 DNS 查询失败".into()))?
            .ok_or_else(|| MeowError::Dns("内置代理 DNS 没有返回地址".into()))?;
        resolve_non_fake_or_fallback(resolved, true, || resolve_bootstrap_ips(host, timeout))
            .await
            .map_err(|_| MeowError::Dns("内置代理 DNS 没有返回地址".into()))?
    } else {
        resolve_system_non_fake_ips(host, timeout, true)
            .await
            .map_err(|err| {
                if err.kind() == io::ErrorKind::TimedOut {
                    MeowError::Dns("DNS 解析超时".into())
                } else {
                    MeowError::Dns("DNS 解析失败".into())
                }
            })?
    };
    let mut addrs: Vec<SocketAddr> = ips.into_iter().map(|ip| SocketAddr::new(ip, port)).collect();
    addrs.sort_unstable_by_key(|addr| (addr.is_ipv4(), *addr));
    addrs.dedup();
    crate::network_policy::validated_addresses(addrs, strict).map_err(MeowError::Proxy)
}

struct FreeTvHostResolver;

#[async_trait::async_trait]
impl meow_common::HostResolver for FreeTvHostResolver {
    async fn resolve(&self, host: &str) -> io::Result<IpAddr> {
        self.resolve_all(host)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Host has no addresses"))
    }

    async fn resolve_all(&self, host: &str) -> io::Result<Vec<IpAddr>> {
        let hook_timeout = Duration::from_millis(2500);
        let fallback_timeout = Duration::from_secs(4);
        if let Some(hook) = active_host_resolver() {
            if let Ok(Ok(ips)) = tokio::time::timeout(
                hook_timeout,
                meow_common::HostResolver::resolve_all(hook.as_ref(), host),
            )
            .await
            {
                let (non_fake, had_fake) = strip_fake_ips(ips.clone());
                if !non_fake.is_empty() {
                    return Ok(non_fake);
                }
                if had_fake {
                    return Ok(resolve_bootstrap_ips(host, fallback_timeout)
                        .await
                        .unwrap_or(ips));
                }
            }
        }
        resolve_system_non_fake_ips(host, fallback_timeout, true).await
    }

    fn resolve_all_local(&self, host: &str) -> Option<Vec<IpAddr>> {
        let hook = active_host_resolver()?;
        let ips = meow_common::HostResolver::resolve_all_local(hook.as_ref(), host)?;
        let (non_fake, _) = strip_fake_ips(ips);
        (!non_fake.is_empty()).then_some(non_fake)
    }

    async fn resolve_all_bootstrap(&self, host: &str) -> Option<Vec<IpAddr>> {
        self.resolve_all_bootstrap_for(host, meow_common::IpVersion::Dual)
            .await
    }

    async fn resolve_all_bootstrap_for(
        &self,
        host: &str,
        ip_version: meow_common::IpVersion,
    ) -> Option<Vec<IpAddr>> {
        if let Some(hook) = active_host_resolver() {
            if let Some(ips) = meow_common::HostResolver::resolve_all_bootstrap_for(
                hook.as_ref(),
                host,
                ip_version,
            )
            .await
            {
                let (non_fake, _) = strip_fake_ips(ips);
                if !non_fake.is_empty() {
                    return Some(non_fake);
                }
            }
        }
        let ips = resolve_bootstrap_ips(host, Duration::from_secs(4))
            .await
            .ok()?;
        filter_ips_for_version(ips, ip_version)
    }
}

#[cfg(target_env = "ohos")]
struct HarmonyAppNetwork;

#[cfg(target_env = "ohos")]
impl meow_common::SocketProtector for HarmonyAppNetwork {
    fn protect(&self, _fd: std::os::fd::RawFd) -> io::Result<()> {
        // FreeTV's embedded engine uses the application's system routing.
        Ok(())
    }
}

#[cfg(target_env = "ohos")]
#[async_trait::async_trait]
impl meow_common::HostResolver for HarmonyAppNetwork {
    async fn resolve(&self, host: &str) -> io::Result<std::net::IpAddr> {
        self.resolve_all(host)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Proxy host has no addresses"))
    }

    async fn resolve_all(&self, host: &str) -> io::Result<Vec<std::net::IpAddr>> {
        let addresses = tokio::net::lookup_host((host, 0)).await?;
        Ok(addresses.map(|address| address.ip()).collect())
    }
}

impl Engine {
    pub(super) fn revision(&self) -> u64 {
        self.choices.lock().unwrap().revision
    }

    pub(super) async fn predicted_egress(&self, profile: &Builtin, target: &Url) -> Option<String> {
        let host = target.host_str()?.trim_matches(['[', ']']);
        let port = target.port_or_known_default()?;
        let dst_ip = host.parse::<std::net::IpAddr>().ok();
        let metadata = Metadata {
            host: host.into(),
            dst_ip,
            dst_port: port,
            ..Default::default()
        };
        let selected = self.tunnel.inner().resolve_proxy(&metadata).await?;
        if rejected(selected.adapter.as_ref()) {
            return None;
        }
        let candidates = {
            let choices = self.choices.lock().unwrap();
            let mut candidates = Vec::with_capacity(1);
            let mut ctx = CandidateContext {
                table: &selected.route,
                metadata: &metadata,
                pins: &profile.nodes,
                choices: &choices,
                hedge_options: &self.hedge_options,
                max_candidates: 1,
                path: Vec::new(),
                observers: Vec::new(),
                hedge: None,
            };
            collect_candidates(selected.adapter, &mut ctx, &mut candidates);
            candidates
        };
        let first = candidates.first()?;
        let adapter = &first.adapter;
        if rejected(adapter.as_ref())
            || adapter.has_configured_dialer()
            || matches!(
                adapter.adapter_type(),
                AdapterType::Selector
                    | AdapterType::Fallback
                    | AdapterType::UrlTest
                    | AdapterType::Auto
                    | AdapterType::LoadBalance
                    | AdapterType::Relay
            )
        {
            return None;
        }
        Some(if adapter.adapter_type() == AdapterType::Direct {
            "direct".into()
        } else {
            format!("builtin:{}:{}", profile.cache_id(), adapter.name())
        })
    }

    pub(super) fn current_groups(&self) -> Vec<serde_json::Value> {
        format_groups(&self.selectable_groups)
    }

    pub(super) fn start_background_tasks(&self) {
        *ACTIVE_HOST_RESOLVER.write() = self.host_hook.clone();
        self.background_started.call_once(|| {
            meow_common::dial::set_tcp_concurrent(self.tcp_concurrent);
            meow_common::set_outbound_tcp_keepalive(self.outbound_keepalive);
            if !self.health_checks.is_empty() {
                self.tunnel.reconcile_health_checks(&self.health_checks);
            }
            if !self.rule_providers.read().is_empty() {
                self.rule_provider_refresh.reconcile(&self.rule_providers);
            }
            if !self.proxy_providers.is_empty() {
                self.proxy_provider_refresh
                    .reconcile(&self.proxy_providers, self.raw_proxy_providers.as_ref());
                meow_config::proxy_provider::spawn_deferred_initial_fetches(&self.proxy_providers);
            }
        });
    }

    pub(super) async fn build(profile: &Builtin) -> Result<Box<Self>, String> {
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            meow_config::set_external_plugins_allowed(false);
            meow_common::set_host_resolver(Arc::new(FreeTvHostResolver));
            #[cfg(target_env = "ohos")]
            {
                let network = Arc::new(HarmonyAppNetwork);
                meow_common::set_socket_protector(network.clone());
                meow_common::set_bootstrap_host_resolver(network);
            }
        });

        let (mut raw, share_links) = match meow_config::parse_raw_yaml(&profile.contents) {
            Ok(raw) => (raw, None),
            Err(_) => {
                let links = share_link_input(&profile.contents)
                    .ok_or("无法读取代理配置，请选择 Clash/Mihomo YAML 或节点链接列表")?;
                (
                    RawConfig {
                        mode: Some("global".into()),
                        ..Default::default()
                    },
                    Some(links),
                )
            }
        };
        let adapters = collect_adapter_names(&raw);
        let domain_rule_providers = raw
            .rule_providers
            .as_ref()
            .into_iter()
            .flatten()
            .filter(|(_, rp)| !rp.behavior.eq_ignore_ascii_case("ipcidr"))
            .map(|(name, _)| name.clone())
            .collect::<BTreeSet<_>>();
        let dns_enabled = raw.dns.as_ref().and_then(|dns| dns.enable).unwrap_or(false);
        let mut groups = raw
            .proxy_groups
            .as_ref()
            .into_iter()
            .flatten()
            .map(|group| group.name.clone())
            .collect::<Vec<_>>();
        let state_path = super::STATE
            .read()
            .unwrap()
            .path
            .clone()
            .ok_or("代理设置尚未初始化")?;
        let geodata_dir = state_path.with_file_name("proxy-geodata");
        let provider_cache_dir = state_path
            .with_file_name("proxy-providers")
            .join(profile.provider_dir_id());
        std::fs::create_dir_all(&provider_cache_dir)
            .map_err(|_| "无法创建内置代理缓存目录")?;
        sanitize_raw_config(&mut raw, &adapters, &domain_rule_providers, &geodata_dir)?;
        let raw_proxy_providers = raw.proxy_providers.clone();
        let mut config = futures_util::FutureExt::boxed(meow_config::build_config(
            raw,
            Some(provider_cache_dir.as_path()),
        ))
        .await
        .map_err(|error| {
            let category = describe_build_error(&error);
            log_redacted_build_error(category, &error);
            category.to_owned()
        })?;
        // Meow can build an inactive GeoSite rule or DNS filter when a download fails.
        if (config.geo_needs.geosite && !meow_config::geosite_db_present(&config.geodata))
            || (config.geo_needs.mmdb && !geodata_dir.join("Country.mmdb").is_file())
            || (config.geo_needs.asn && !geodata_dir.join("ASN.mmdb").is_file())
        {
            return Err("未能下载配置所需的地理规则库，请检查网络后重试".into());
        }
        let has_share_links = share_links.is_some();
        if let Some(links) = share_links {
            install_link_group(&mut config, &links).await?;
            groups.push(LINK_GROUP.into());
        }
        let mut hedge_options = HedgeOptions::new();
        let mut health_checks = if has_share_links {
            hedge_options.insert(LINK_GROUP.into(), (true, None));
            vec![HealthCheckSpec {
                group_name: LINK_GROUP.into(),
                url: DEFAULT_PROXY_TEST_URL.into(),
                chain_url: None,
                interval_secs: 180,
                timeout_ms: meow_common::health_check::DEFAULT_DELAY_TEST_TIMEOUT_MS,
                lazy: true,
            }]
        } else {
            let raw_groups = config.raw.proxy_groups.as_deref().unwrap_or(&[]);
            for g in raw_groups {
                match g.group_type.as_str() {
                    "auto" => {
                        hedge_options.insert(
                            g.name.clone(),
                            (g.hedge_dial.unwrap_or(true), g.hedge_delay_ms),
                        );
                    }
                    "url-test" | "fallback" => {
                        hedge_options.insert(
                            g.name.clone(),
                            (g.hedge_dial.unwrap_or(false), g.hedge_delay_ms),
                        );
                    }
                    _ => {}
                }
            }
            let mut specs = meow_config::extract_health_check_specs(
                raw_groups,
                config.raw.default_delay_timeout(),
            );
            for spec in &mut specs {
                if let Some(raw_group) = raw_groups.iter().rev().find(|g| g.name == spec.group_name)
                {
                    if raw_group.lazy.is_none() {
                        spec.lazy = true;
                    }
                }
            }
            specs
        };
        health_checks.retain(|spec| config.proxies.contains_key(spec.group_name.as_str()));
        let selectable_groups: Vec<(String, Arc<dyn Proxy>)> = groups
            .into_iter()
            .filter_map(|name| {
                let proxy = config.proxies.get(name.as_str())?.clone();
                selectable(proxy.as_ref()).then_some((name, proxy))
            })
            .collect();
        let groups = format_groups(&selectable_groups);
        let outbound_keepalive =
            meow_config::resolve_outbound_tcp_keepalive(&config.raw).unwrap_or_default();
        let tcp_concurrent = config.general.tcp_concurrent;
        let proxy_providers =
            Arc::new(config.proxy_providers.into_iter().collect::<DashMap<_, _>>());
        let rule_providers = Arc::new(parking_lot::RwLock::new(config.rule_providers));
        let host_hook = dns_enabled.then(|| {
            Arc::new(meow_dns::ResolverHostHook::new_with_proxy_resolver(
                Arc::clone(&config.dns.resolver),
                config.dns.proxy_resolver.clone(),
            ))
        });
        let tunnel = Tunnel::new_with_slot(Arc::clone(&config.dns.resolver_slot));
        tunnel.set_dialer_registry(config.provider_dialer_registry);
        tunnel.set_mode(config.general.mode);
        tunnel.set_resolver(config.dns.resolver, dns_enabled);
        tunnel.set_dns_outbound_cell(config.provider_dns_cell);
        tunnel.set_tcp_idle_timeout(config.general.tcp_idle_timeout);
        tunnel.update_routing(
            config.proxies,
            config.rules,
            config.sub_rules,
            config.dialer_registry,
        );
        if let Some(cell) = &config.dns.respect_rules_cell {
            meow_tunnel::rules_dialer::publish(
                cell,
                &tunnel,
                config.dns.respect_rules_bootstrap.clone(),
            );
        }
        Ok(Box::new(Self {
            tunnel,
            dns: dns_enabled,
            groups,
            selectable_groups,
            health_checks,
            proxy_providers,
            rule_providers,
            raw_proxy_providers,
            proxy_provider_refresh: ProxyProviderRefreshSupervisor::default(),
            rule_provider_refresh: RefreshSupervisor::default(),
            tcp_concurrent,
            outbound_keepalive,
            background_started: Once::new(),
            hedge_options,
            host_hook,
            ingress: Default::default(),
            choices: Default::default(),
        }))
    }

    pub(super) async fn stripe_egresses(
        &self,
        profile: &Builtin,
        target: &Url,
        max_nodes: usize,
    ) -> Vec<(String, String)> {
        let Some(host) = target.host_str().map(|h| h.trim_matches(['[', ']'])) else {
            return Vec::new();
        };
        let Some(port) = target.port_or_known_default() else {
            return Vec::new();
        };
        let metadata = Metadata {
            host: host.into(),
            dst_ip: host.parse::<IpAddr>().ok(),
            dst_port: port,
            ..Default::default()
        };
        let Some(selected) = self.tunnel.inner().resolve_proxy(&metadata).await else {
            return Vec::new();
        };
        if rejected(selected.adapter.as_ref()) || is_exempt_adapter(selected.adapter.as_ref()) {
            return Vec::new();
        }
        let limit = max_nodes.clamp(1, MAX_STRIPE_NODES);
        let candidates = {
            let choices = self.choices.lock().unwrap();
            let mut candidates = Vec::with_capacity(limit);
            let mut seen = HashSet::new();
            let mut path = Vec::new();
            let mut observers = Vec::new();
            let mut ctx = StripeContext {
                table: &selected.route,
                metadata: &metadata,
                pins: &profile.nodes,
                choices: &choices,
                limit,
                seen: &mut seen,
                path: &mut path,
                observers: &mut observers,
            };
            collect_stripe_candidates(selected.adapter, &mut ctx, &mut candidates);
            candidates
        };
        if candidates.len() < 2 {
            return Vec::new();
        }
        candidates
            .into_iter()
            .map(|candidate| {
                let name = candidate.adapter.name().to_owned();
                let egress = format!("builtin:{}:{}", profile.cache_id(), name);
                (name, egress)
            })
            .collect()
    }

    async fn resolve_configure_target(
        &self,
        target: &Url,
        addresses: &[SocketAddr],
    ) -> Result<(String, bool, Metadata, Vec<SocketAddr>, meow_tunnel::tunnel::ResolvedTarget), String> {
        let is_ip_literal = matches!(target.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)));
        let host = target
            .host_str()
            .expect("validated target")
            .trim_matches(['[', ']']);
        let port = target
            .port_or_known_default()
            .expect("validated HTTP scheme");
        let mut metadata = Metadata {
            host: host.into(),
            dst_ip: None,
            dst_port: port,
            ..Default::default()
        };
        let mut dial_addresses = Vec::new();
        if is_ip_literal {
            let first = addresses[0];
            metadata.dst_ip = Some(first.ip());
            metadata.dst_port = first.port();
            dial_addresses.push(first);
        } else if self
            .tunnel
            .inner()
            .needs_ip_resolution
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            let timeout = Duration::from_secs(3);
            let ips = if self.dns {
                match tokio::time::timeout(timeout, self.tunnel.resolver().resolve_ips(host)).await {
                    Ok(Ok(Some(ips))) => {
                        resolve_non_fake_or_fallback(ips, false, || {
                            resolve_bootstrap_ips(host, timeout)
                        })
                        .await
                        .ok()
                    }
                    _ => None,
                }
            } else {
                resolve_system_non_fake_ips(host, timeout, false).await.ok()
            };
            metadata.dst_ip = ips.and_then(|list| list.into_iter().next());
        }
        let selected = self
            .tunnel
            .inner()
            .resolve_proxy(&metadata)
            .await
            .ok_or("内置代理没有可用出站")?;
        if rejected(selected.adapter.as_ref()) {
            return Err("目标被内置代理规则拒绝".into());
        }
        if is_ip_literal {
            // Each validated address must independently match the chosen rule.
            for address in &addresses[1..] {
                let other = Metadata {
                    dst_ip: Some(address.ip()),
                    ..metadata.clone()
                };
                if self
                    .tunnel
                    .inner()
                    .resolve_proxy(&other)
                    .await
                    .is_some_and(|result| result.adapter.name() == selected.adapter.name())
                {
                    dial_addresses.push(*address);
                }
            }
        }
        Ok((host.to_owned(), is_ip_literal, metadata, dial_addresses, selected))
    }

    pub(super) async fn configure(
        &self,
        builder: reqwest::ClientBuilder,
        profile: &Builtin,
        target: &Url,
        addresses: &[SocketAddr],
        strict: bool,
    ) -> Result<(reqwest::ClientBuilder, Arc<Dial>), String> {
        let (host, is_ip_literal, metadata, dial_addresses, selected) =
            self.resolve_configure_target(target, addresses).await?;
        let (sequence, candidates) = {
            let mut choices = self.choices.lock().unwrap();
            choices.sequence = choices.sequence.wrapping_add(1);
            let mut candidates = Vec::with_capacity(3);
            let mut ctx = CandidateContext {
                table: &selected.route,
                metadata: &metadata,
                pins: &profile.nodes,
                choices: &choices,
                hedge_options: &self.hedge_options,
                max_candidates: 2,
                path: Vec::new(),
                observers: Vec::new(),
                hedge: None,
            };
            collect_candidates(selected.adapter, &mut ctx, &mut candidates);
            (choices.sequence, candidates)
        };
        if candidates
            .first()
            .is_some_and(|candidate| rejected(candidate.adapter.as_ref()))
        {
            return Err("目标被内置代理规则拒绝".into());
        }
        let dial = Arc::new(Dial {
            host,
            port: metadata.dst_port,
            cancel: CancellationToken::new(),
            is_ip_literal,
            strict,
            dns_resolver: self.dns.then(|| self.tunnel.resolver()),
            host_hook: self.host_hook.clone(),
            candidates,
            addresses: dial_addresses,
            choices: self.choices.clone(),
            sequence,
            state: Mutex::new(DialState::Ready(0)),
            deadline: Instant::now() + Duration::from_secs(8),
            profile: profile.cache_id().to_owned(),
            is_striped: false,
        });
        let ingress = self
            .ingress
            .get_or_try_init(|| async { super::ingress::Ingress::bind().await.map(Arc::new) })
            .await?;
        Ok((ingress.configure(builder, dial.clone())?, dial))
    }

    pub(super) async fn configure_for_node(
        &self,
        builder: reqwest::ClientBuilder,
        profile: &Builtin,
        target: &Url,
        addresses: &[SocketAddr],
        strict: bool,
        preferred_node: &str,
    ) -> Result<(reqwest::ClientBuilder, Arc<Dial>), String> {
        let (host, is_ip_literal, metadata, dial_addresses, selected) =
            self.resolve_configure_target(target, addresses).await?;
        let (sequence, candidates, is_striped) = {
            let mut choices = self.choices.lock().unwrap();
            choices.sequence = choices.sequence.wrapping_add(1);
            let mut candidates = Vec::with_capacity(MAX_STRIPE_NODES);
            let mut seen = HashSet::new();
            let mut path = Vec::new();
            let mut observers = Vec::new();
            let mut ctx = StripeContext {
                table: &selected.route,
                metadata: &metadata,
                pins: &profile.nodes,
                choices: &choices,
                limit: MAX_STRIPE_NODES,
                seen: &mut seen,
                path: &mut path,
                observers: &mut observers,
            };
            collect_stripe_candidates(selected.adapter.clone(), &mut ctx, &mut candidates);
            let is_striped = !candidates.is_empty();
            if is_striped {
                if let Some(pos) = candidates
                    .iter()
                    .position(|candidate| candidate.adapter.name() == preferred_node)
                {
                    let chosen = candidates.remove(pos);
                    candidates.insert(0, chosen);
                }
            } else {
                let mut ctx = CandidateContext {
                    table: &selected.route,
                    metadata: &metadata,
                    pins: &profile.nodes,
                    choices: &choices,
                    hedge_options: &self.hedge_options,
                    max_candidates: 2,
                    path: Vec::new(),
                    observers: Vec::new(),
                    hedge: None,
                };
                collect_candidates(selected.adapter, &mut ctx, &mut candidates);
            }
            (choices.sequence, candidates, is_striped)
        };
        if candidates
            .first()
            .is_some_and(|candidate| rejected(candidate.adapter.as_ref()))
        {
            return Err("目标被内置代理规则拒绝".into());
        }
        let dial = Arc::new(Dial {
            host,
            port: metadata.dst_port,
            cancel: CancellationToken::new(),
            is_ip_literal,
            strict,
            dns_resolver: self.dns.then(|| self.tunnel.resolver()),
            host_hook: self.host_hook.clone(),
            candidates,
            addresses: dial_addresses,
            choices: self.choices.clone(),
            sequence,
            state: Mutex::new(DialState::Ready(0)),
            deadline: Instant::now() + Duration::from_secs(8),
            profile: profile.cache_id().to_owned(),
            is_striped,
        });
        let ingress = self
            .ingress
            .get_or_try_init(|| async { super::ingress::Ingress::bind().await.map(Arc::new) })
            .await?;
        Ok((ingress.configure(builder, dial.clone())?, dial))
    }

    pub(super) async fn test_nodes(
        &self,
        group: Option<&str>,
        node_filter: Option<&HashSet<String>>,
        target: Option<&str>,
        timeout: Duration,
        strict: bool,
        cancel: CancellationToken,
        on_progress: Option<Arc<dyn Fn(&NodeTestReport) + Send + Sync>>,
    ) -> Result<NodeTestReport, String> {
        let _route_guard = self.tunnel.route_snapshot();
        let custom_target = match target.map(str::trim).filter(|raw| !raw.is_empty()) {
            Some(raw) => {
                let parsed = crate::network_policy::parse_target_with_mode(raw, strict)?;
                let expected = (!parsed.path().ends_with("/generate_204"))
                    .then(|| "200-399".to_owned());
                Some((parsed, expected))
            }
            None => None,
        };

        struct ProbeTask {
            name: String,
            proxy: Arc<dyn Proxy>,
            url: String,
            expected: Option<String>,
            parsed: Option<Url>,
            custom: bool,
            has_group_url: bool,
        }

        let default_url = DEFAULT_PROXY_TEST_URL;
        let groups: Vec<&(String, Arc<dyn Proxy>)> = if let Some(group_name) = group {
            let found = self
                .selectable_groups
                .iter()
                .find(|(name, _)| name == group_name)
                .ok_or("找不到指定的代理组")?;
            vec![found]
        } else {
            self.selectable_groups.iter().collect()
        };

        let mut tasks: Vec<ProbeTask> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for (_, group_proxy) in groups {
            let (group_url, group_expected, has_group_url) = if let Some((parsed, expected)) = &custom_target {
                (parsed.as_str().to_owned(), expected.clone(), true)
            } else if let Some(url) = group_proxy
                .test_url()
                .filter(|u| crate::network_policy::parse_target_with_mode(u, strict).is_ok())
            {
                let expected = group_proxy
                    .expected_status()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let has_explicit_url = url != default_url || expected.is_some();
                (url.to_owned(), expected, has_explicit_url)
            } else {
                (default_url.to_owned(), None, false)
            };
            let Some(members) = group_proxy.member_proxies() else {
                continue;
            };
            for proxy in members {
                let name = proxy.name().to_owned();
                if let Some(&idx) = seen.get(&name) {
                    if custom_target.is_none() && !tasks[idx].has_group_url && has_group_url {
                        tasks[idx].url = group_url.clone();
                        tasks[idx].expected = group_expected.clone();
                        tasks[idx].has_group_url = true;
                    }
                    continue;
                }
                seen.insert(name.clone(), tasks.len());
                tasks.push(ProbeTask {
                    name,
                    proxy,
                    url: group_url.clone(),
                    expected: group_expected.clone(),
                    parsed: custom_target.as_ref().map(|(parsed, _)| parsed.clone()),
                    custom: custom_target.is_some(),
                    has_group_url,
                });
            }
        }

        if let Some(filter) = node_filter.filter(|set| !set.is_empty()) {
            tasks.retain(|task| filter.contains(&task.name));
            if tasks.is_empty() {
                return Err("找不到指定的代理节点".into());
            }
        }

        let mut report = NodeTestReport {
            total: tasks.len(),
            tested: 0,
            available: 0,
            cancelled: false,
            results: Vec::with_capacity(tasks.len()),
        };
        if let Some(cb) = &on_progress {
            cb(&report);
        }
        if tasks.is_empty() {
            return Ok(report);
        }

        let host_hook = self.host_hook.clone();
        let stream = futures_util::stream::iter(tasks)
            .map(move |task| {
                let host_hook = host_hook.clone();
                async move {
                    SCOPED_HOST_RESOLVER
                        .scope(
                            host_hook,
                            probe_single_node(
                                task.name,
                                task.proxy,
                                task.url,
                                task.expected,
                                task.parsed,
                                task.custom,
                                timeout,
                                strict,
                            ),
                        )
                        .await
                }
            })
            .buffer_unordered(NODE_TEST_CONCURRENCY);
        tokio::pin!(stream);

        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    report.cancelled = true;
                    break;
                }
                next = stream.next() => {
                    let Some(result) = next else {
                        break;
                    };
                    report.tested += 1;
                    if result.ok {
                        report.available += 1;
                    }
                    report.results.push(result);
                    if let Some(cb) = &on_progress {
                        cb(&report);
                    }
                }
            }
        }
        if report.cancelled {
            if let Some(cb) = &on_progress {
                cb(&report);
            }
        }
        Ok(report)
    }
}

const NODE_TEST_CONCURRENCY: usize = 12;

#[derive(Clone, Debug, serde::Serialize)]
pub(super) struct NodeTestResult {
    pub(super) name: String,
    pub(super) ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ms: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
}

#[derive(Clone, Debug, serde::Serialize)]
pub(super) struct NodeTestReport {
    pub(super) total: usize,
    pub(super) tested: usize,
    pub(super) available: usize,
    pub(super) cancelled: bool,
    pub(super) results: Vec<NodeTestResult>,
}

fn describe_url_test_error(error: &meow_proxy::health::UrlTestError) -> String {
    match error {
        meow_proxy::health::UrlTestError::Timeout => "超时".into(),
        meow_proxy::health::UrlTestError::Transport(message) => {
            if let Some((_, rest)) = message.split_once("unexpected status ") {
                let code: String = rest.chars().take_while(char::is_ascii_digit).collect();
                if !code.is_empty() {
                    return format!("HTTP {code}");
                }
            }
            if message.starts_with("tls") {
                "TLS 失败".into()
            } else if message.starts_with("dial:") {
                "连接失败".into()
            } else {
                "不可用".into()
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn probe_single_node(
    name: String,
    proxy: Arc<dyn Proxy>,
    url: String,
    expected: Option<String>,
    parsed: Option<Url>,
    custom_target: bool,
    timeout: Duration,
    strict: bool,
) -> NodeTestResult {
    match proxy.adapter_type() {
        AdapterType::Reject | AdapterType::RejectDrop => {
            return NodeTestResult {
                name,
                ok: false,
                ms: None,
                error: Some("拒绝连接".into()),
            };
        }
        AdapterType::Pass | AdapterType::PassRule | AdapterType::Rematch => {
            return NodeTestResult {
                name,
                ok: false,
                ms: None,
                error: Some("跳过规则".into()),
            };
        }
        AdapterType::Direct | AdapterType::Compatible if strict && custom_target => {
            if let Some(target_url) = parsed.as_ref() {
                if crate::network_policy::resolve_target(target_url, true)
                    .await
                    .is_err()
                {
                    return NodeTestResult {
                        name,
                        ok: false,
                        ms: None,
                        error: Some("目标地址受限".into()),
                    };
                }
            }
        }
        _ => {}
    }
    match meow_proxy::health::url_test(proxy.as_ref(), &url, expected.as_deref(), timeout).await {
        Ok(ms) => NodeTestResult {
            name,
            ok: true,
            ms: Some(ms),
            error: None,
        },
        Err(error) => NodeTestResult {
            name,
            ok: false,
            ms: None,
            error: Some(describe_url_test_error(&error)),
        },
    }
}

const DEFAULT_DNS_BOOTSTRAP: [&str; 4] = [
    "https://223.5.5.5/dns-query?h3=false#dns.alidns.com",
    "https://1.12.12.12/dns-query?h3=false#doh.pub",
    "https://1.1.1.1/dns-query?h3=false#cloudflare-dns.com",
    "https://8.8.8.8/dns-query?h3=false#dns.google",
];

fn collect_adapter_names(raw: &RawConfig) -> BTreeSet<String> {
    let mut adapters = [
        "DIRECT",
        "GLOBAL",
        "REJECT",
        "REJECT-DROP",
        "PASS",
        "PASS-RULE",
        "COMPATIBLE",
    ]
        .into_iter()
        .map(str::to_owned)
        .collect::<BTreeSet<_>>();
    for node in raw.proxies.iter().flatten() {
        if let Some(name) = node.get("name").and_then(serde_json::Value::as_str) {
            adapters.insert(name.to_owned());
        }
    }
    for group in raw.proxy_groups.iter().flatten() {
        adapters.insert(group.name.clone());
    }
    adapters
}

fn format_groups(groups: &[(String, Arc<dyn Proxy>)]) -> Vec<serde_json::Value> {
    groups
        .iter()
        .filter_map(|(name, proxy)| {
            let nodes = proxy.members()?;
            Some(serde_json::json!({"name": name, "nodes": nodes}))
        })
        .collect()
}

fn sanitize_raw_config(
    raw: &mut RawConfig,
    adapters: &BTreeSet<String>,
    domain_rule_providers: &BTreeSet<String>,
    geodata_dir: &Path,
) -> Result<(), String> {
    // Strip daemon/system-routing sections; the app only exposes an embedded client tunnel.
    raw.flclash_require_provider_payloads = None;
    raw.port = None;
    raw.socks_port = None;
    raw.mixed_port = None;
    raw.tproxy_port = None;
    raw.redir_port = None;
    raw.tproxy_sni = None;
    raw.listeners = None;
    raw.tun = None;
    raw.allow_lan = None;
    raw.allow_inbound_loopback = None;
    raw.disallow_inbound_private = None;
    raw.bind_address = None;
    raw.authentication = None;
    raw.skip_auth_prefixes = None;
    raw.lan_allowed_ips = None;
    raw.lan_disallowed_ips = None;
    raw.max_connections = None;
    raw.tcp_keepalive = None;
    raw.tcp_keepalive_idle = None;
    raw.tcp_keepalive_interval = None;
    raw.tcp_keepalive_probes = None;
    raw.external_controller = None;
    raw.external_controller_tls = None;
    raw.external_controller_unix = None;
    raw.external_controller_pipe = None;
    raw.external_controller_cors = None;
    raw.tls = None;
    raw.external_ui = None;
    raw.external_ui_name = None;
    raw.external_ui_url = None;
    raw.secret = None;
    raw.interface_name = None;
    raw.routing_mark = None;
    raw.find_process_mode = None;
    raw.ntp = None;
    raw.logbook = None;
    raw.traffic_ledger = None;
    raw.connection_notes = None;
    raw.subscriptions = None;
    raw.http_actions = None;
    raw.local_application_rules = None;
    for node in raw.proxies.iter_mut().flatten() {
        node.remove("interface-name");
        node.remove("routing-mark");
    }
    for group in raw.proxy_groups.iter_mut().flatten() {
        if group.checks_members()
            && group
                .url
                .as_deref()
                .is_none_or(|url| url.trim().is_empty())
        {
            group.url = Some(DEFAULT_PROXY_TEST_URL.to_owned());
        }
    }
    raw.strict = Some(raw.strict.unwrap_or(false));
    raw.profile = Some(RawProfile {
        store_selected: Some(false),
        store_fake_ip: Some(false),
        extra: BTreeMap::new(),
    });
    raw.dns = raw
        .dns
        .take()
        .map(|dns| normalize_dns(dns, adapters, domain_rule_providers));
    if raw.geo_update_interval == Some(0) {
        raw.geo_update_interval = None;
    }
    let geosite_is_mrs = raw
        .geodata
        .as_ref()
        .and_then(|g| g.url.as_ref())
        .and_then(|u| u.geosite.as_deref())
        .or_else(|| raw.geox_url.as_ref().and_then(|g| g.geosite.as_deref()))
        .is_some_and(|url| {
            let path = url.split(['?', '#']).next().unwrap_or(url);
            path.get(path.len().saturating_sub(4)..)
                .is_some_and(|ext| ext.eq_ignore_ascii_case(".mrs"))
        });
    let geodata_path = |name| {
        geodata_dir
            .join(name)
            .into_os_string()
            .into_string()
            .map(Some)
            .map_err(|_| "无法使用应用的地理规则库目录".to_owned())
    };
    let geodata = raw.geodata.get_or_insert_with(RawGeoDataConfig::default);
    geodata.mmdb_path = geodata_path("Country.mmdb")?;
    geodata.asn_path = geodata_path("ASN.mmdb")?;
    geodata.geosite_path = geodata_path(if geosite_is_mrs {
        "geosite.mrs"
    } else {
        "geosite.dat"
    })?;
    if geodata.auto_update_interval == Some(0) {
        geodata.auto_update_interval = None;
    }
    Ok(())
}

/// Normalizes Mihomo DNS fields into the syntax and bootstrap invariants required by meow-rs.
fn normalize_dns(
    mut dns: RawDns,
    adapters: &BTreeSet<String>,
    domain_rule_providers: &BTreeSet<String>,
) -> RawDns {
    let enabled = dns.enable.unwrap_or(false);
    let prefer_h3 = dns.prefer_h3.unwrap_or(false);
    dns.listen = None;
    dns.nftset = None;
    dns.enhanced_mode = Some("redir-host".into());
    dns.store_fake_ip = Some(false);

    if let Some(list) = dns.default_nameserver.take() {
        let mut normalized = normalize_dns_list(list, adapters, true, prefer_h3);
        normalized.retain(|entry| nameserver_is_ip_literal(entry));
        dns.default_nameserver = (!normalized.is_empty()).then_some(normalized);
    }
    if enabled && dns.default_nameserver.as_ref().is_none_or(Vec::is_empty) {
        dns.default_nameserver = Some(
            DEFAULT_DNS_BOOTSTRAP
                .iter()
                .map(|ip| (*ip).to_owned())
                .collect(),
        );
    }

    dns.nameserver = dns
        .nameserver
        .take()
        .map(|list| normalize_dns_list(list, adapters, false, prefer_h3));
    dns.fallback = dns
        .fallback
        .take()
        .map(|list| normalize_dns_list(list, adapters, false, prefer_h3));
    dns.proxy_server_nameserver = dns
        .proxy_server_nameserver
        .take()
        .map(|list| normalize_dns_list(list, adapters, false, prefer_h3));
    dns.direct_nameserver = dns
        .direct_nameserver
        .take()
        .map(|list| normalize_dns_list(list, adapters, false, prefer_h3));

    if enabled
        && dns.respect_rules == Some(true)
        && dns
            .proxy_server_nameserver
            .as_ref()
            .is_none_or(Vec::is_empty)
    {
        dns.proxy_server_nameserver = dns.default_nameserver.clone();
    }

    dns.nameserver_policy = dns
        .nameserver_policy
        .take()
        .map(|policy| normalize_policy_map(policy, adapters, domain_rule_providers, prefer_h3))
        .filter(|policy| !policy.is_empty());
    dns.proxy_server_nameserver_policy = dns
        .proxy_server_nameserver_policy
        .take()
        .map(|policy| normalize_policy_map(policy, adapters, domain_rule_providers, prefer_h3))
        .filter(|policy| !policy.is_empty());

    dns
}

fn normalize_dns_list(
    list: Vec<String>,
    adapters: &BTreeSet<String>,
    is_default: bool,
    prefer_h3: bool,
) -> Vec<String> {
    list.into_iter()
        .map(|entry| normalize_dns_url(&entry, adapters, is_default, prefer_h3))
        .collect()
}

fn normalize_policy_map(
    policy: RawNameserverPolicy,
    adapters: &BTreeSet<String>,
    domain_rule_providers: &BTreeSet<String>,
    prefer_h3: bool,
) -> RawNameserverPolicy {
    policy
        .into_iter()
        .filter_map(|(key, value)| {
            let key = filter_policy_key(&key, domain_rule_providers)?;
            let value = match value {
                RawNspValue::One(url) => {
                    RawNspValue::One(normalize_dns_url(&url, adapters, false, prefer_h3))
                }
                RawNspValue::Many(urls) => RawNspValue::Many(
                    urls.into_iter()
                        .map(|url| normalize_dns_url(&url, adapters, false, prefer_h3))
                        .collect(),
                ),
            };
            Some((key, value))
        })
        .collect()
}

fn has_ascii_prefix_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn filter_policy_key(raw_key: &str, domain_rule_providers: &BTreeSet<String>) -> Option<String> {
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed
        .split(',')
        .map(str::trim)
        .filter(|part| {
            if part.is_empty() {
                return false;
            }
            if has_ascii_prefix_ignore_case(part, "rule-set:") {
                let name = part["rule-set:".len()..].trim();
                return domain_rule_providers.contains(name);
            }
            true
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(","))
}

fn normalize_dns_url(
    raw: &str,
    adapters: &BTreeSet<String>,
    is_default: bool,
    prefer_h3: bool,
) -> String {
    let trimmed = raw.trim();
    if has_ascii_prefix_ignore_case(trimmed, "dhcp://") {
        return "system".to_owned();
    }
    let is_https = trimmed.starts_with("https://");
    let is_quic = trimmed.starts_with("quic://");
    let is_encrypted = is_https || trimmed.starts_with("tls://") || is_quic;
    if !is_encrypted {
        return normalize_plain_dns_url(trimmed, adapters, is_default);
    }

    let (before_hash, opt_frag) = match trimmed.split_once('#') {
        Some((head, frag)) => (head, Some(frag)),
        None => (trimmed, None),
    };
    let (url_head, existing_proxy, existing_h3) = split_meow_params(before_hash, is_default);
    let (frag_proxy, frag_h3, frag_sni) = match opt_frag {
        Some(frag) => parse_encrypted_fragment(frag, adapters, is_default),
        None => (None, None, None),
    };

    let mut encoded_proxy = if is_default {
        None
    } else {
        existing_proxy.or_else(|| frag_proxy.as_deref().map(percent_encode_proxy_name))
    };
    let mut final_h3 = if is_https {
        existing_h3.or(frag_h3)
    } else {
        None
    };

    if is_quic && encoded_proxy.is_some() && !nameserver_is_ip_literal(url_head) {
        // meow-config rejects proxied quic:// hostname upstreams because the QUIC peer IP is needed before dial.
        encoded_proxy = None;
    }

    let proxied_hostname =
        is_https && encoded_proxy.is_some() && !nameserver_is_ip_literal(url_head);
    if proxied_hostname {
        // meow-config rejects proxied QUIC/HTTP3 hostname upstreams; keep DoH on H2/H1.
        if matches!(final_h3.as_deref(), Some("true" | "prefer")) {
            final_h3 = None;
        }
        if prefer_h3 && final_h3.is_none() {
            final_h3 = Some("false".to_owned());
        }
    }

    let mut out = url_head.to_owned();
    let mut params = Vec::new();
    if let Some(ref proxy) = encoded_proxy {
        params.push(format!("proxy={proxy}"));
    }
    if let Some(h3) = final_h3 {
        params.push(format!("h3={h3}"));
    }
    if !params.is_empty() {
        out.push('?');
        out.push_str(&params.join("&"));
    }
    if let Some(sni) = frag_sni {
        out.push('#');
        out.push_str(&sni);
    }
    out
}

fn normalize_plain_dns_url(trimmed: &str, adapters: &BTreeSet<String>, is_default: bool) -> String {
    let Some((base, frag)) = trimmed.split_once('#') else {
        return trimmed.to_owned();
    };
    let base = base.trim();
    if is_default {
        return base.to_owned();
    }
    let first = frag.split('&').next().unwrap_or("").trim();
    if first.is_empty() || (!adapters.contains(first) && first.contains('=')) {
        return base.to_owned();
    }
    if frag.contains('&') {
        return format!("{base}#{first}");
    }
    trimmed.to_owned()
}

fn is_meow_param_key(kv: &str) -> bool {
    kv.split_once('=').is_some_and(|(key, _)| {
        let key = key.trim();
        key.eq_ignore_ascii_case("proxy") || key.eq_ignore_ascii_case("h3")
    })
}

fn split_meow_params(before_hash: &str, is_default: bool) -> (&str, Option<String>, Option<String>) {
    let Some(qidx) = before_hash.rfind('?') else {
        return (before_hash, None, None);
    };
    let tail = &before_hash[qidx + 1..];
    if !tail.split('&').any(is_meow_param_key) {
        return (before_hash, None, None);
    }
    let mut proxy = None;
    let mut h3 = None;
    for kv in tail.split('&') {
        let Some((key, val)) = kv.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if key.eq_ignore_ascii_case("proxy") && !is_default && !val.is_empty() && proxy.is_none() {
            proxy = Some(val.to_owned());
        } else if key.eq_ignore_ascii_case("h3") && h3.is_none() {
            h3 = normalize_h3_value(val).map(str::to_owned);
        }
    }
    (&before_hash[..qidx], proxy, h3)
}

fn parse_encrypted_fragment(
    frag: &str,
    adapters: &BTreeSet<String>,
    is_default: bool,
) -> (Option<String>, Option<String>, Option<String>) {
    let mut proxy = None;
    let mut h3 = None;
    let mut sni = None;
    for part in frag.split('&') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((key, val)) = part.split_once('=') {
            let key = key.trim();
            let val = val.trim();
            if key.eq_ignore_ascii_case("h3") && h3.is_none() {
                h3 = normalize_h3_value(val).map(str::to_owned);
            } else if key.eq_ignore_ascii_case("proxy")
                && !is_default
                && !val.is_empty()
                && proxy.is_none()
            {
                proxy = Some(val.to_owned());
            } else if key.eq_ignore_ascii_case("sni") && !val.is_empty() && sni.is_none() {
                sni = Some(val.to_owned());
            }
        } else if adapters.contains(part) {
            if !is_default && proxy.is_none() {
                proxy = Some(part.to_owned());
            }
        } else if part.contains('.')
            && part.is_ascii()
            && !part.bytes().any(|b| b.is_ascii_whitespace())
            && sni.is_none()
        {
            sni = Some(part.to_owned());
        }
    }
    (proxy, h3, sni)
}

fn normalize_h3_value(val: &str) -> Option<&'static str> {
    if val.eq_ignore_ascii_case("true") {
        Some("true")
    } else if val.eq_ignore_ascii_case("false") {
        Some("false")
    } else if val.eq_ignore_ascii_case("prefer") {
        Some("prefer")
    } else {
        None
    }
}

fn nameserver_is_ip_literal(raw: &str) -> bool {
    let without_frag = raw.trim().split('#').next().unwrap_or("");
    let rest = ["https://", "tls://", "quic://", "udp://", "tcp://"]
        .into_iter()
        .find_map(|scheme| without_frag.strip_prefix(scheme))
        .map_or_else(
            || (!without_frag.contains("://")).then_some(without_frag),
            |tail| tail.split(['/', '?']).next(),
        )
        .unwrap_or("")
        .trim();
    if rest.is_empty() {
        return false;
    }
    if rest.parse::<IpAddr>().is_ok() || rest.parse::<SocketAddr>().is_ok() {
        return true;
    }
    rest.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .is_some_and(|inner| inner.parse::<IpAddr>().is_ok())
}

fn percent_encode_proxy_name(name: &str) -> String {
    let mut encoded = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn describe_build_error(error: &(impl std::fmt::Display + ?Sized)) -> &'static str {
    let message = format!("{error:#}").to_ascii_lowercase();
    if message.contains("escapes the provider directory") {
        "配置中的 provider 路径超出应用私有目录，请检查配置"
    } else if message.contains("failed to load geoip database")
        || message.contains("failed to load geolite2-asn database")
        || message.contains("failed to build geoip")
        || message.contains("failed to build asn")
        || message.contains("requires a loaded geosite db")
        || message.contains("requires a loaded database")
    {
        "未能下载配置所需的地理规则库，请检查网络后重试"
    } else if message.contains("cannot resolve") || message.contains("bootstrap") {
        "内置代理 DNS 引导解析失败，请检查网络或配置中的 DNS 设置"
    } else if message.contains("nameserver")
        || message.contains("dns.")
        || message.contains("fallback-filter")
        || message.contains("default-nameserver")
    {
        "配置中的 DNS 设置无效或不受支持，请检查配置"
    } else if message.contains("not compiled into this build")
        || message.contains("unsupported proxy type")
    {
        "配置包含当前内置代理不支持的节点协议，请检查配置"
    } else if message.contains("has no valid proxies or providers")
        || message.contains("unsupported group type")
    {
        "配置中的代理组无效或没有可用节点，请检查配置"
    } else {
        "配置包含不支持的节点或规则，请检查配置"
    }
}

fn redact_summary(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(160));
    let mut chars = raw.chars().peekable();
    let mut active_quote: Option<char> = None;
    let mut token = String::new();
    let flush_token = |token: &mut String, out: &mut String| {
        if token.is_empty() {
            return;
        }
        if has_ascii_prefix_ignore_case(token, "http://")
            || has_ascii_prefix_ignore_case(token, "https://")
        {
            out.push_str("[url]");
        } else {
            let trimmed = token.trim_matches(|c: char| matches!(c, ',' | ';' | ')' | '('));
            let is_ip = trimmed.parse::<IpAddr>().is_ok()
                || trimmed.parse::<SocketAddr>().is_ok()
                || trimmed
                    .strip_prefix('[')
                    .and_then(|s| s.split(']').next())
                    .is_some_and(|inner| inner.parse::<IpAddr>().is_ok());
            if is_ip {
                out.push_str("[ip]");
            } else {
                out.push_str(token);
            }
        }
        token.clear();
    };
    while let Some(c) = chars.next() {
        if out.chars().count() >= 160 {
            break;
        }
        if let Some(q) = active_quote {
            if c == q {
                active_quote = None;
                out.push_str("[redacted]");
            }
            continue;
        }
        if matches!(c, '\'' | '"') {
            flush_token(&mut token, &mut out);
            active_quote = Some(c);
        } else if c.is_whitespace() {
            flush_token(&mut token, &mut out);
            out.push(' ');
        } else {
            token.push(c);
        }
    }
    if out.chars().count() < 160 {
        flush_token(&mut token, &mut out);
    }
    out.chars().take(160).collect()
}

fn log_redacted_build_error(category: &str, error: &(impl std::fmt::Display + ?Sized)) {
    let summary = redact_summary(&format!("{error:#}"));
    tracing::warn!(category, summary = %summary, "builtin proxy config build failed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_raw_config_defaults_health_check_url_and_preserves_explicit() {
        let yaml = r#"
mode: rule
proxies:
  - { name: NodeA, type: ss, server: 127.0.0.1, port: 8388, cipher: aes-128-gcm, password: pass }
proxy-groups:
  - { name: SelectGroup, type: select, proxies: [NodeA] }
  - { name: UrlTestGroup, type: url-test, proxies: [NodeA] }
  - { name: FallbackGroup, type: fallback, url: "  ", proxies: [NodeA] }
  - { name: BalanceGroup, type: load-balance, proxies: [NodeA] }
  - { name: AutoCustom, type: auto, url: "https://example.com/custom-204", proxies: [NodeA] }
rules:
  - MATCH,SelectGroup
"#;
        let mut raw = meow_config::parse_raw_yaml(yaml).unwrap();
        let adapters = collect_adapter_names(&raw);
        let dir = tempfile::tempdir().unwrap();
        sanitize_raw_config(&mut raw, &adapters, &BTreeSet::new(), dir.path()).unwrap();

        let groups = raw.proxy_groups.as_deref().unwrap();
        let url_of = |name: &str| {
            groups
                .iter()
                .find(|g| g.name == name)
                .unwrap()
                .url
                .as_deref()
        };
        assert_eq!(url_of("SelectGroup"), None);
        assert_eq!(url_of("UrlTestGroup"), Some(DEFAULT_PROXY_TEST_URL));
        assert_eq!(url_of("FallbackGroup"), Some(DEFAULT_PROXY_TEST_URL));
        assert_eq!(url_of("BalanceGroup"), Some(DEFAULT_PROXY_TEST_URL));
        assert_eq!(url_of("AutoCustom"), Some("https://example.com/custom-204"));

        let specs = meow_config::extract_health_check_specs(groups, raw.default_delay_timeout());
        let spec_url_of = |name: &str| {
            specs
                .iter()
                .find(|spec| spec.group_name == name)
                .unwrap()
                .url
                .as_str()
        };
        assert_eq!(spec_url_of("UrlTestGroup"), DEFAULT_PROXY_TEST_URL);
        assert_eq!(spec_url_of("FallbackGroup"), DEFAULT_PROXY_TEST_URL);
        assert_eq!(spec_url_of("BalanceGroup"), DEFAULT_PROXY_TEST_URL);
        assert_eq!(spec_url_of("AutoCustom"), "https://example.com/custom-204");
    }

    #[tokio::test]
    async fn install_link_group_sets_default_proxy_test_url() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = meow_config::build_config(
            RawConfig {
                mode: Some("global".into()),
                ..Default::default()
            },
            Some(dir.path()),
        )
        .await
        .unwrap();
        install_link_group(
            &mut config,
            "ss://YWVzLTEyOC1nY206cGFzcw@127.0.0.1:8388#NodeA",
        )
        .await
        .unwrap();
        assert_eq!(
            config.proxies.get(LINK_GROUP).unwrap().test_url(),
            Some(DEFAULT_PROXY_TEST_URL)
        );
    }

    #[test]
    fn strip_fake_ips_removes_benchmark_and_v4_mapped_entries() {
        let input: Vec<IpAddr> = [
            "198.18.0.1",
            "198.19.255.254",
            "::ffff:198.18.10.20",
            "1.1.1.1",
            "1.1.1.1",
            "127.0.0.1",
            "2606:4700:4700::1111",
        ]
        .iter()
        .map(|raw| raw.parse().unwrap())
        .collect();
        let (filtered, had_fake) = strip_fake_ips(input);
        assert!(had_fake);
        assert_eq!(
            filtered,
            vec![
                "1.1.1.1".parse::<IpAddr>().unwrap(),
                "127.0.0.1".parse::<IpAddr>().unwrap(),
                "2606:4700:4700::1111".parse::<IpAddr>().unwrap(),
            ]
        );

        let clean: Vec<IpAddr> = vec!["8.8.8.8".parse().unwrap()];
        let (filtered_clean, had_fake_clean) = strip_fake_ips(clean.clone());
        assert!(!had_fake_clean);
        assert_eq!(filtered_clean, clean);
    }

    #[test]
    fn bootstrap_resolver_uses_valid_doh_upstreams() {
        let _resolver = &*BOOTSTRAP_RESOLVER;
        assert_eq!(BOOTSTRAP_DOH_SERVERS.len(), 6);
    }

    #[tokio::test]
    async fn resolve_non_fake_or_fallback_handles_clean_bootstrap_and_last_resort_fake_ip() {
        let real: IpAddr = "93.184.216.34".parse().unwrap();
        let fake: IpAddr = "198.18.0.42".parse().unwrap();

        let called = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called_clone = called.clone();
        let clean = resolve_non_fake_or_fallback(vec![real, fake], false, || async move {
            called_clone.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(vec!["1.1.1.1".parse().unwrap()])
        })
        .await
        .unwrap();
        assert_eq!(clean, vec![real]);
        assert!(!called.load(std::sync::atomic::Ordering::SeqCst));

        let replacement: IpAddr = "104.20.23.15".parse().unwrap();
        let bootstrapped = resolve_non_fake_or_fallback(vec![fake], false, || async move {
            Ok(vec![replacement])
        })
        .await
        .unwrap();
        assert_eq!(bootstrapped, vec![replacement]);

        let fallback = resolve_non_fake_or_fallback(vec![fake], true, || async move {
            Err(io::Error::new(io::ErrorKind::TimedOut, "offline"))
        })
        .await
        .unwrap();
        assert_eq!(fallback, vec![fake]);

        let err = resolve_non_fake_or_fallback(vec![fake], false, || async move {
            Err(io::Error::new(io::ErrorKind::TimedOut, "offline"))
        })
        .await
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[test]
    fn filter_ips_for_version_handles_exact_prefer_and_v4_mapped() {
        let v4: IpAddr = "1.1.1.1".parse().unwrap();
        let v4_mapped: IpAddr = "::ffff:1.1.1.1".parse().unwrap();
        let v6: IpAddr = "2606:4700:4700::1111".parse().unwrap();
        let mixed = vec![v6, v4, v4_mapped];

        assert_eq!(
            filter_ips_for_version(mixed.clone(), meow_common::IpVersion::Dual),
            Some(mixed.clone())
        );
        assert_eq!(
            filter_ips_for_version(mixed.clone(), meow_common::IpVersion::Ipv4),
            Some(vec![v4, v4_mapped])
        );
        assert_eq!(
            filter_ips_for_version(mixed.clone(), meow_common::IpVersion::Ipv6),
            Some(vec![v6])
        );
        assert_eq!(
            filter_ips_for_version(mixed.clone(), meow_common::IpVersion::Ipv4Prefer),
            Some(vec![v4, v4_mapped, v6])
        );
        assert_eq!(
            filter_ips_for_version(mixed, meow_common::IpVersion::Ipv6Prefer),
            Some(vec![v6, v4, v4_mapped])
        );
        assert_eq!(
            filter_ips_for_version(vec![v6], meow_common::IpVersion::Ipv4),
            None
        );
    }

    #[tokio::test]
    async fn scoped_host_resolver_overrides_global_resolver() {
        let global_hook = Arc::new(meow_dns::ResolverHostHook::new(Arc::new(
            meow_dns::Resolver::from_clients(vec![], true),
        )));
        let scoped_hook = Arc::new(meow_dns::ResolverHostHook::new(Arc::new(
            meow_dns::Resolver::from_clients(vec![], false),
        )));
        let previous = ACTIVE_HOST_RESOLVER.write().replace(global_hook.clone());
        assert!(Arc::ptr_eq(
            &active_host_resolver().unwrap(),
            &global_hook
        ));
        SCOPED_HOST_RESOLVER
            .scope(Some(scoped_hook.clone()), async {
                assert!(Arc::ptr_eq(
                    &active_host_resolver().unwrap(),
                    &scoped_hook
                ));
            })
            .await;
        SCOPED_HOST_RESOLVER
            .scope(None, async {
                assert!(active_host_resolver().is_none());
            })
            .await;
        *ACTIVE_HOST_RESOLVER.write() = previous;
    }

    #[test]
    fn normalize_dns_populates_doh_default_bootstrap_with_h3_disabled() {
        let raw = RawDns {
            enable: Some(true),
            respect_rules: Some(true),
            prefer_h3: Some(true),
            ..Default::default()
        };
        let normalized = normalize_dns(raw, &BTreeSet::new(), &BTreeSet::new());
        let expected: Vec<String> = DEFAULT_DNS_BOOTSTRAP
            .iter()
            .map(|entry| (*entry).to_owned())
            .collect();
        assert_eq!(normalized.default_nameserver.as_ref(), Some(&expected));
        assert_eq!(normalized.proxy_server_nameserver.as_ref(), Some(&expected));
    }
}
