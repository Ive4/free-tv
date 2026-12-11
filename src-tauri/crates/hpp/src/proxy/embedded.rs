use super::{Builtin, ConnectAction};
use base64::{engine::general_purpose, Engine as _};
use futures_util::{stream::FuturesUnordered, StreamExt};
use meow_common::{AdapterType, HealthCheckSpec, MeowError, Metadata, ProxyAdapter, ProxyConn};
use meow_config::{
    proxy_provider::ProxyProvider,
    raw::{RawConfig, RawGeoDataConfig},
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
    collections::BTreeMap,
    error::Error,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex, Once},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

const LINK_GROUP: &str = "GLOBAL";

fn share_link_input(contents: &str) -> Option<(Cow<'_, str>, usize)> {
    fn count_links(text: &str) -> Option<usize> {
        let mut count = 0;
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (scheme, _) = line.split_once("://")?;
            if !scheme
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphabetic)
                || !scheme
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
            {
                return None;
            }
            count += 1;
        }
        (count != 0).then_some(count)
    }

    let text = contents.trim_start_matches('\u{feff}').trim();
    if let Some(count) = count_links(text) {
        return Some((Cow::Borrowed(text), count));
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
        let count = count_links(&decoded)?;
        Some((Cow::Owned(decoded), count))
    })
}

async fn install_link_group(
    config: &mut Config,
    links: &str,
    expected: usize,
) -> Result<(), String> {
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
        true,
        config.provider_dialer_registry.clone(),
    )
    .map_err(|_| "无法创建本地节点列表")?;
    provider
        .load_candidate_payload(links.as_bytes())
        .await
        .map_err(|_| "节点列表包含无效或当前内核不支持的链接")?;
    let nodes = provider.proxies();
    if nodes.len() != expected {
        return Err(format!(
            "节点列表有 {expected} 条链接，当前内核可读取 {} 条",
            nodes.len()
        ));
    }
    for node in &nodes {
        if config
            .proxies
            .insert(node.name().into(), node.clone())
            .is_some()
        {
            return Err("节点列表包含重复或保留的名称".into());
        }
    }
    config.proxies.insert(
        LINK_GROUP.into(),
        Arc::new(AutoGroup::new(
            LINK_GROUP,
            nodes,
            AutoGroupOptions::default(),
        )),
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
    health_checks: Vec<HealthCheckSpec>,
    health_started: Once,
    hedge_options: HedgeOptions,
    ingress: tokio::sync::OnceCell<Arc<super::ingress::Ingress>>,
    choices: Arc<Mutex<Choices>>,
}

enum DialState {
    Ready(usize),
    Started,
    Tunneled(usize),
    Failed,
}

pub(crate) struct Dial {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) cancel: CancellationToken,
    candidates: Vec<Candidate>,
    addresses: Vec<SocketAddr>,
    choices: Arc<Mutex<Choices>>,
    sequence: u64,
    state: Mutex<DialState>,
    deadline: Instant,
    profile: String,
}

impl Dial {
    pub(super) async fn connect(&self) -> Result<Box<dyn ProxyConn>, MeowError> {
        let start = {
            let mut state = self.state.lock().unwrap();
            let DialState::Ready(index) = *state else {
                return Err(MeowError::NoProxyAvailable);
            };
            *state = DialState::Started;
            index
        };
        if start == 0 && self.candidates.len() >= 2 {
            if let Some((store, member, override_ms)) = self.candidates[0].hedge.clone() {
                if !rejected(self.candidates[0].adapter.as_ref())
                    && !rejected(self.candidates[1].adapter.as_ref())
                {
                    return self.connect_hedged(store, member, override_ms).await;
                }
            }
        }
        self.connect_sequential(start, None).await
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

    fn finish_connect(&self, index: usize, mut conn: Box<dyn ProxyConn>) -> Box<dyn ProxyConn> {
        let candidate = &self.candidates[index];
        if !is_exempt_adapter(candidate.adapter.as_ref()) {
            for (store, member) in &candidate.observers {
                store.record_dial_success(member);
                conn = ObservedConn::wrap(conn, store.clone(), member.as_str().into());
            }
        }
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

    pub(super) fn response_path(&self) -> Option<String> {
        let DialState::Tunneled(index) = *self.state.lock().unwrap() else {
            return None;
        };
        let candidate = &self.candidates[index];
        self.record(&candidate.members, true);
        let adapter = &candidate.adapter;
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

    async fn dial_addresses(
        &self,
        adapter: &dyn ProxyAdapter,
    ) -> Result<Box<dyn ProxyConn>, MeowError> {
        let mut attempts: FuturesUnordered<_> = self
            .addresses
            .iter()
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
                let member = ctx.table.proxies.get(node.as_str());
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
                .and_then(|name| ctx.table.proxies.get(name))
                .is_some_and(|m| m.last_delay() > 0);
            names.sort_by_key(|node| {
                let failed = ctx
                    .choices
                    .failed
                    .get(&(group.to_owned(), node.clone()))
                    .is_some_and(|(_, retry_after)| *retry_after > now);
                let member = ctx.table.proxies.get(node.as_str());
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
                let target = preferred.or_else(|| {
                    (adapter.adapter_type() == AdapterType::Fallback)
                        .then_some(current.as_deref())
                        .flatten()
                });
                (failed, target.is_some_and(|selected| selected != node))
            });
        }
    }
    for name in names {
        if candidates.len() >= ctx.max_candidates
            || ctx.path.iter().any(|(parent, _)| parent == &name)
        {
            break;
        }
        if let Some(member) = ctx.table.proxies.get(name.as_str()) {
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
            collect_candidates(member.clone(), ctx, candidates);
            ctx.hedge = prev_hedge;
            if pushed_observer {
                ctx.observers.pop();
            }
            ctx.path.pop();
        }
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
            format!("builtin:{}:{}", profile.id, adapter.name())
        })
    }

    pub(super) fn start_health_checks(&self) {
        if self.health_checks.is_empty() {
            return;
        }
        self.health_started.call_once(|| {
            self.tunnel.reconcile_health_checks(&self.health_checks);
        });
    }

    pub(super) async fn build(profile: &Builtin) -> Result<Box<Self>, String> {
        #[cfg(target_env = "ohos")]
        {
            static INIT: std::sync::Once = std::sync::Once::new();
            INIT.call_once(|| {
                let network = Arc::new(HarmonyAppNetwork);
                meow_common::set_socket_protector(network.clone());
                meow_common::set_bootstrap_host_resolver(network);
            });
        }

        let (raw, share_links) = match meow_config::parse_raw_yaml(&profile.contents) {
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
        if raw.proxy_providers.as_ref().is_some_and(|v| !v.is_empty())
            || raw.rule_providers.as_ref().is_some_and(|v| !v.is_empty())
        {
            return Err("请导入节点和规则均在文件内的 YAML，内置代理不读取外部 provider".into());
        }
        let dns_enabled = raw.dns.as_ref().and_then(|dns| dns.enable).unwrap_or(false);
        let dns = raw.dns.map(|mut dns| {
            dns.listen = None;
            dns.nftset = None;
            dns.enhanced_mode = Some("redir-host".into());
            dns.store_fake_ip = Some(false);
            dns
        });
        let mut groups = raw
            .proxy_groups
            .as_ref()
            .into_iter()
            .flatten()
            .map(|group| group.name.clone())
            .collect::<Vec<_>>();
        let geodata_dir = super::STATE
            .read()
            .unwrap()
            .path
            .as_ref()
            .ok_or("代理设置尚未初始化")?
            .with_file_name("proxy-geodata");
        let geodata_path = |name| {
            geodata_dir
                .join(name)
                .into_os_string()
                .into_string()
                .map(Some)
                .map_err(|_| "无法使用应用的地理规则库目录")
        };
        let mut raw = RawConfig {
            mode: raw.mode,
            strict: Some(true),
            ipv6: raw.ipv6,
            proxies: raw.proxies,
            proxy_groups: raw.proxy_groups,
            rules: raw.rules,
            sub_rules: raw.sub_rules,
            dns,
            geodata: Some(RawGeoDataConfig {
                mmdb_path: geodata_path("Country.mmdb")?,
                asn_path: geodata_path("ASN.mmdb")?,
                geosite_path: geodata_path("geosite.dat")?,
                ..Default::default()
            }),
            ..Default::default()
        };
        // Adapter interface and socket marks belong to whole-system proxying.
        for node in raw.proxies.iter_mut().flatten() {
            node.remove("interface-name");
            node.remove("routing-mark");
            if node.get("plugin").is_some_and(|plugin| !plugin.is_null()) {
                return Err("此配置使用了独立节点插件，请导入可直接使用的节点".into());
            }
            if node.get("ech-opts").is_some_and(|ech| {
                ech["enable"] == true
                    && ech["config"]
                        .as_str()
                        .is_none_or(|config| config.trim().is_empty())
            }) {
                return Err("内置代理的 ECH 节点需要在 YAML 中提供 ECH 配置".into());
            }
        }
        let mut config = futures_util::FutureExt::boxed(meow_config::build_config(raw, None))
            .await
            .map_err(|_| "配置包含不支持的节点或规则，请检查配置")?;
        // Meow can build an inactive GeoSite rule or DNS filter when a download fails.
        if (config.geo_needs.geosite && !meow_config::geosite_db_present(&config.geodata))
            || (config.geo_needs.mmdb && !geodata_dir.join("Country.mmdb").is_file())
        {
            return Err("未能下载配置所需的地理规则库，请检查网络后重试".into());
        }
        let has_share_links = share_links.is_some();
        if let Some((links, count)) = share_links {
            install_link_group(&mut config, &links, count).await?;
            groups.push(LINK_GROUP.into());
        }
        let mut hedge_options = HedgeOptions::new();
        let mut health_checks = if has_share_links {
            hedge_options.insert(LINK_GROUP.into(), (true, None));
            vec![HealthCheckSpec {
                group_name: LINK_GROUP.into(),
                url: "https://www.gstatic.com/generate_204".into(),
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
        let groups = groups
            .into_iter()
            .filter_map(|name| {
                let proxy = config.proxies.get(name.as_str())?;
                if !selectable(proxy.as_ref()) {
                    return None;
                }
                let nodes = proxy.members()?;
                Some(serde_json::json!({"name": name, "nodes": nodes}))
            })
            .collect();
        let tunnel = Tunnel::new(config.dns.resolver.clone());
        tunnel.set_dialer_registry(config.provider_dialer_registry);
        tunnel.set_mode(config.general.mode);
        tunnel.set_resolver(config.dns.resolver, dns_enabled);
        tunnel.set_dns_outbound_cell(config.provider_dns_cell);
        tunnel.update_routing(
            config.proxies,
            config.rules,
            config.sub_rules,
            config.dialer_registry,
        );
        Ok(Box::new(Self {
            tunnel,
            dns: dns_enabled,
            groups,
            health_checks,
            health_started: Once::new(),
            hedge_options,
            ingress: Default::default(),
            choices: Default::default(),
        }))
    }

    pub(super) async fn resolve(
        &self,
        target: &Url,
        strict: bool,
    ) -> Result<Vec<SocketAddr>, String> {
        if !self.dns || !matches!(target.host(), Some(url::Host::Domain(_))) {
            return crate::network_policy::resolve_target(target, strict).await;
        }
        let host = target.host_str().expect("validated HTTP target");
        let port = target
            .port_or_known_default()
            .expect("validated HTTP scheme");
        let ips = self
            .tunnel
            .resolver()
            .resolve_ips(host)
            .await
            .map_err(|_| "内置代理 DNS 查询失败")?
            .ok_or("内置代理 DNS 没有返回地址")?;
        crate::network_policy::validated_addresses(
            ips.into_iter()
                .map(|address| SocketAddr::new(address, port))
                .collect(),
            strict,
        )
    }

    pub(super) async fn configure(
        &self,
        builder: reqwest::ClientBuilder,
        profile: &Builtin,
        target: &Url,
        addresses: &[SocketAddr],
    ) -> Result<(reqwest::ClientBuilder, Arc<Dial>), String> {
        let first = addresses[0];
        let host = target
            .host_str()
            .expect("validated target")
            .trim_matches(['[', ']']);
        let metadata = Metadata {
            host: host.into(),
            dst_ip: Some(first.ip()),
            dst_port: first.port(),
            ..Default::default()
        };
        let selected = self
            .tunnel
            .inner()
            .resolve_proxy(&metadata)
            .await
            .ok_or("内置代理没有可用出站")?;
        if rejected(selected.adapter.as_ref()) {
            return Err("目标被内置代理规则拒绝".into());
        }
        let mut matching_addresses = vec![first];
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
                matching_addresses.push(*address);
            }
        }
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
            host: host.to_owned(),
            port: first.port(),
            cancel: CancellationToken::new(),
            candidates,
            addresses: matching_addresses,
            choices: self.choices.clone(),
            sequence,
            state: Mutex::new(DialState::Ready(0)),
            deadline: Instant::now() + Duration::from_secs(8),
            profile: profile.id.clone(),
        });
        let ingress = self
            .ingress
            .get_or_try_init(|| async { super::ingress::Ingress::bind().await.map(Arc::new) })
            .await?;
        Ok((ingress.configure(builder, dial.clone())?, dial))
    }
}
