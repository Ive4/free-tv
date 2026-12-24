mod config;
mod net;
mod quality;

use super::{Builtin, ConnectAction};
use config::{
    describe_build_error, log_redacted_build_error, parse_raw_input, sanitize_raw_config,
    DEFAULT_PROXY_TEST_URL, HedgeOptions,
};
use concord_common::{
    Address, BoxStream, CoreError, DialCx, FlowMeta, HostResolver, InboundInfo, InboundKind,
    Initiator, IpVersion, Network, NullSink, Outbound, OutboundKind, RouteState, Tasks, TestUrl,
    TunnelMode, Underlay,
};
use concord_config::{
    hosts::HostsConfig,
    load_raw,
    proxy::Capabilities,
    LoadOptions,
};
use concord_dns::{Resolver, RuleEnv};
use concord_download::http::{connect as http_connect, Target, TlsSettings};
use concord_group::{
    health::NOT_ALIVE, DelayTarget, DelayTest, Group, GroupDeps, Leaf, Node, NoDefaults, Outbounds,
    Policy, ProxyFactory, Resolved, RouteMoved, SelectionStore, StatusRanges, Touch,
    DEFAULT_TEST_TIMEOUT,
};
use concord_platform::{HomeDir, NativePlatform};
use concord_proxy::BuildCtx;
use concord_rules::{
    geo::GeoStore, CompileEnv, MatchCtx, RouteProgram, RuleSetStore, Step,
};
use concord_tls::TrustStore;
use futures_util::{stream::FuturesUnordered, StreamExt};
use net::{
    build_dial_env, build_rule_providers, compile_route_program_with_geo,
    create_profile_resolver_with_geo, load_rule_provider_initial, lookup_hosts,
    resolve_direct_addresses, resolve_non_fake_or_fallback, resolve_system_non_fake_ips,
    spawn_rule_provider_refresh, EngineFetcher, EngineRuleEnv, FreeTvHostResolver, FreeTvSockets,
    OutboundsUpstreamTunnel, RuleProviderEntry,
};
use quality::{FailureKind, MemberQualityStore, ObservedConn};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    error::Error,
    io,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, Once},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use url::Url;

pub(crate) const DEFAULT_DELAY_TEST_TIMEOUT_MS: u64 = 5_000;
const MAX_STRIPE_NODES: usize = 6;
const NODE_TEST_CONCURRENCY: usize = 12;

pub(super) fn clear_active_host_resolver() {}

struct NoopRouteMoved;

impl RouteMoved for NoopRouteMoved {
    fn moved(&self) {}
}

#[derive(Default)]
struct Choices {
    winners: BTreeMap<String, (String, u64)>,
    failed: BTreeMap<(String, String), (u64, Instant)>,
    sequence: u64,
    revision: u64,
}

#[derive(Clone)]
enum CandidateTarget {
    Leaf(Arc<Leaf>),
    LoadBalance(Arc<Group>),
}

impl CandidateTarget {
    fn name(&self) -> &str {
        match self {
            CandidateTarget::Leaf(leaf) => leaf.name().as_ref(),
            CandidateTarget::LoadBalance(group) => group.name().as_ref(),
        }
    }

    fn is_rejected(&self) -> bool {
        match self {
            CandidateTarget::Leaf(leaf) => is_rejected_kind(leaf.info().kind),
            CandidateTarget::LoadBalance(_) => false,
        }
    }

    fn is_exempt(&self) -> bool {
        match self {
            CandidateTarget::Leaf(leaf) => config::is_exempt_kind(leaf.info().kind),
            CandidateTarget::LoadBalance(_) => false,
        }
    }

    fn is_direct(&self) -> bool {
        match self {
            CandidateTarget::Leaf(leaf) => leaf.info().kind.is_direct(),
            CandidateTarget::LoadBalance(_) => false,
        }
    }

    fn has_configured_dialer(&self) -> bool {
        match self {
            CandidateTarget::Leaf(leaf) => leaf_has_dialer(leaf.as_ref()),
            CandidateTarget::LoadBalance(_) => false,
        }
    }
}

struct Candidate {
    target: CandidateTarget,
    last_delay: u16,
    members: Vec<(String, String)>,
    observers: Vec<(Arc<MemberQualityStore>, String)>,
    hedge: Option<(Arc<MemberQualityStore>, String, Option<u64>)>,
}

pub(super) struct Engine {
    mode: TunnelMode,
    outbounds: Arc<Outbounds>,
    program: Arc<RouteProgram>,
    geo: Arc<GeoStore>,
    rule_sets: Arc<RuleSetStore>,
    rule_providers: Mutex<Vec<RuleProviderEntry>>,
    hosts: Arc<HostsConfig>,
    resolver: Option<Arc<Resolver>>,
    home: Arc<HomeDir>,
    fetcher: Arc<EngineFetcher>,
    #[allow(dead_code)]
    trust: Arc<TrustStore>,
    tasks: Tasks,
    tasks_stop: CancellationToken,
    pub(super) groups: Vec<serde_json::Value>,
    selectable_groups: Vec<Arc<Group>>,
    auto_groups: HashSet<String>,
    hedge_options: HedgeOptions,
    explicit_group_urls: HashMap<String, (String, Option<String>)>,
    quality_stores: Arc<Mutex<HashMap<String, Arc<MemberQualityStore>>>>,
    lazy_checks: Vec<(String, Duration, StatusRanges, Duration)>,
    lazy_touches: Arc<Mutex<HashMap<String, Instant>>>,
    background_started: Once,
    ingress: tokio::sync::OnceCell<Arc<super::ingress::Ingress>>,
    choices: Arc<Mutex<Choices>>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.tasks_stop.cancel();
    }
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
    outbounds: Arc<Outbounds>,
    dns_resolver: Option<Arc<Resolver>>,
    hosts: Arc<HostsConfig>,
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
    pub(super) async fn connect(&self) -> io::Result<BoxStream> {
        let start = {
            let mut state = self.state.lock().unwrap();
            match *state {
                DialState::Ready(index) => {
                    *state = DialState::Started;
                    Ok(index)
                }
                DialState::Pinned(index) => Err(index),
                _ => return Err(no_proxy_available()),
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
                if !self.candidates[0].target.is_rejected()
                    && !self.candidates[1].target.is_rejected()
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
    ) -> io::Result<BoxStream> {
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
                            if !self.candidates[0].target.is_exempt() {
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
        mut last: Option<io::Error>,
    ) -> io::Result<BoxStream> {
        for (index, candidate) in self.candidates.iter().enumerate().skip(start) {
            if candidate.target.is_rejected() {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "destination rejected by the selected group",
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
        Err(last.unwrap_or_else(no_proxy_available))
    }

    async fn dial_candidate(&self, index: usize, deadline: Instant) -> io::Result<BoxStream> {
        let target = &self.candidates[index].target;
        let dial = async {
            match target {
                CandidateTarget::Leaf(leaf) => {
                    self.dial_addresses(leaf.outbound().as_ref(), leaf.info().kind)
                        .await
                }
                CandidateTarget::LoadBalance(group) => {
                    let flow = make_flow(&self.host, self.port, self.is_ip_literal);
                    match self
                        .outbounds
                        .resolve(group.name().as_ref(), &flow, Some(&self.host), Touch::Yes)
                    {
                        Resolved::Route { leaf, .. } => {
                            let kind = leaf.info().kind;
                            self.dial_addresses(leaf.as_ref(), kind).await
                        }
                        Resolved::Rejected(reason) => {
                            Err(io::Error::new(io::ErrorKind::ConnectionRefused, reason.to_string()))
                        }
                        _ => Err(no_proxy_available()),
                    }
                }
            }
        };
        tokio::time::timeout_at(deadline, dial)
            .await
            .unwrap_or_else(|_| Err(io::Error::from(io::ErrorKind::TimedOut)))
    }

    fn observe_conn(&self, index: usize, mut conn: BoxStream) -> BoxStream {
        let candidate = &self.candidates[index];
        if !candidate.target.is_exempt() {
            for (store, member) in &candidate.observers {
                store.record_dial_success(member);
                conn = ObservedConn::wrap(conn, store.clone(), member.as_str().into());
            }
        }
        conn
    }

    fn finish_connect(&self, index: usize, conn: BoxStream) -> BoxStream {
        let conn = self.observe_conn(index, conn);
        *self.state.lock().unwrap() = DialState::Tunneled(index);
        conn
    }

    fn fail_candidate(&self, index: usize, error: &io::Error) {
        let candidate = &self.candidates[index];
        self.record(&candidate.members, false);
        if !candidate.target.is_exempt() {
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
                if error.is_timeout() && !candidate.target.is_exempt() {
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
        let target = &self.candidates[index].target;
        if target.has_configured_dialer() || matches!(target, CandidateTarget::LoadBalance(_)) {
            return None;
        }
        Some(if target.is_direct() {
            "direct".into()
        } else {
            format!("builtin:{}:{}", self.profile, target.name())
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
        if !candidate.target.is_exempt() {
            for (store, member) in &candidate.observers {
                if error.is_timeout() {
                    store.record_soft_fault(member, FailureKind::TtfbStall);
                } else {
                    let io_err = io::Error::new(
                        if peer_closed(error) {
                            io::ErrorKind::ConnectionReset
                        } else {
                            io::ErrorKind::ConnectionAborted
                        },
                        "pooled proxy request failed",
                    );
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
        outbound: &dyn Outbound,
        kind: OutboundKind,
    ) -> io::Result<BoxStream> {
        let env = self.outbounds.env();
        let cx = DialCx::new(&env, Initiator::Direct, Some(self.deadline));
        if !self.is_ip_literal && !kind.is_direct() {
            let dst = Address::new(&self.host, self.port);
            return outbound.connect(&cx, &dst).await;
        }
        let addrs = if !self.addresses.is_empty() {
            self.addresses.clone()
        } else {
            resolve_direct_addresses(
                &self.host,
                self.port,
                self.dns_resolver.as_deref(),
                &self.hosts,
                self.strict,
            )
            .await?
        };
        let mut attempts: FuturesUnordered<_> = addrs
            .into_iter()
            .enumerate()
            .map(|(index, addr)| {
                let env_ref = &env;
                async move {
                    if index > 0 {
                        tokio::time::sleep(Duration::from_millis(250 * index as u64)).await;
                    }
                    let attempt_cx = DialCx::new(env_ref, Initiator::Direct, Some(self.deadline));
                    let dst = Address::Socket(addr);
                    outbound.connect(&attempt_cx, &dst).await
                }
            })
            .collect();
        let mut last = no_proxy_available();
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

fn migrate_legacy_geosite(geodata_dir: &std::path::Path) {
    let legacy = geodata_dir.join("geosite.dat");
    let canonical = geodata_dir.join("GeoSite.dat");
    if legacy.is_file() && !canonical.exists() {
        let _ = std::fs::rename(&legacy, &canonical)
            .or_else(|_| std::fs::copy(&legacy, &canonical).map(|_| ()));
    }
}

fn no_proxy_available() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "no proxy available")
}

fn make_flow(host: &str, port: u16, is_ip_literal: bool) -> FlowMeta {
    let dst = if is_ip_literal {
        host.parse::<IpAddr>()
            .map(|ip| Address::Socket(SocketAddr::new(ip, port)))
            .unwrap_or_else(|_| Address::new(host, port))
    } else {
        Address::new(host, port)
    };
    FlowMeta {
        dscp: 0,
        network: Network::Tcp,
        inbound: InboundInfo::new(InboundKind::Inner),
        src: SocketAddr::from(([0, 0, 0, 0], 0)),
        dst,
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

fn retryable(error: &io::Error) -> bool {
    if super::auto::socket_failed(error.kind()) {
        return true;
    }
    if let Some(core) = CoreError::find(error) {
        return matches!(
            core,
            CoreError::IpNotFound(_)
                | CoreError::Ipv6Disabled
                | CoreError::TargetRefused(_)
                | CoreError::FdPressure
                | CoreError::UnknownNode(_)
        );
    }
    let msg = error.to_string().to_ascii_lowercase();
    msg.contains("no proxy available")
        || msg.contains("http connect")
        || msg.contains("socks5")
        || msg.contains("bad gateway")
        || msg.contains("service unavailable")
        || msg.contains("gateway timeout")
        || msg.contains("502")
        || msg.contains("503")
        || msg.contains("504")
}

fn is_rejected_kind(kind: OutboundKind) -> bool {
    matches!(kind, OutboundKind::Reject | OutboundKind::RejectDrop)
}

fn leaf_has_dialer(leaf: &Leaf) -> bool {
    matches!(
        leaf.outbound().underlay(),
        Underlay::Dialer | Underlay::Policy(_)
    )
}

fn node_is_selectable(node: &Node) -> bool {
    match node {
        Node::Leaf(_) => false,
        Node::Group(group) => !matches!(group.policy(), Policy::Relay),
    }
}

fn node_alive(node: &Node, url: &TestUrl) -> bool {
    node.health().alive_for(url)
}

fn node_last_delay(node: &Node, url: &TestUrl) -> u16 {
    let raw = node.health().last_delay_for(url);
    if raw == NOT_ALIVE { 0 } else { raw }
}

fn is_exempt_node(node: &Node) -> bool {
    match node {
        Node::Leaf(leaf) => config::is_exempt_kind(leaf.info().kind),
        Node::Group(_) => false,
    }
}

fn delay_rank(delay: u16) -> (bool, u16) {
    let untested = delay == 0;
    (untested, if untested { u16::MAX } else { delay })
}

fn stripe_leaf_usable(leaf: &Leaf) -> bool {
    !is_rejected_kind(leaf.info().kind)
        && !config::is_exempt_kind(leaf.info().kind)
        && !leaf_has_dialer(leaf)
}

struct CandidateContext<'a> {
    flow: &'a FlowMeta,
    pins: &'a BTreeMap<String, String>,
    choices: &'a Choices,
    auto_groups: &'a HashSet<String>,
    hedge_options: &'a HedgeOptions,
    quality_stores: &'a Mutex<HashMap<String, Arc<MemberQualityStore>>>,
    lazy_touches: &'a Arc<Mutex<HashMap<String, Instant>>>,
    max_candidates: usize,
    path: Vec<(String, String)>,
    observers: Vec<(Arc<MemberQualityStore>, String)>,
    hedge: Option<(Arc<MemberQualityStore>, String, Option<u64>)>,
}

impl CandidateContext<'_> {
    fn quality_store(&self, group: &str) -> Arc<MemberQualityStore> {
        let mut guard = self.quality_stores.lock().unwrap();
        guard
            .entry(group.to_owned())
            .or_insert_with(|| Arc::new(MemberQualityStore::default()))
            .clone()
    }
}

fn collect_candidates(
    node: Node,
    ctx: &mut CandidateContext<'_>,
    parent_url: Option<&TestUrl>,
    candidates: &mut Vec<Candidate>,
) {
    let Node::Group(group) = node else {
        let Node::Leaf(leaf) = node else { return };
        let last_delay = parent_url.map_or(0, |url| {
            let d = leaf.health().last_delay_for(url);
            if d == NOT_ALIVE { 0 } else { d }
        });
        candidates.push(Candidate {
            target: CandidateTarget::Leaf(leaf),
            last_delay,
            members: ctx.path.clone(),
            observers: ctx.observers.clone(),
            hedge: ctx.hedge.clone(),
        });
        return;
    };
    if matches!(group.policy(), Policy::Relay) {
        return;
    }
    group.touch();
    let group_name = group.name().to_string();
    ctx.lazy_touches
        .lock()
        .unwrap()
        .insert(group_name.clone(), Instant::now());
    let url = group.url();
    let members = group.members();
    let mut nodes: Vec<Node> = members.nodes().to_vec();
    if nodes.is_empty() {
        let fallback = group.empty_fallback().clone();
        if !is_rejected_kind(fallback.info().kind) {
            candidates.push(Candidate {
                target: CandidateTarget::Leaf(fallback),
                last_delay: 0,
                members: ctx.path.clone(),
                observers: ctx.observers.clone(),
                hedge: ctx.hedge.clone(),
            });
        }
        return;
    }

    let mut group_quality: Option<Arc<MemberQualityStore>> = None;
    let mut group_hedge: Option<(bool, Option<u64>)> = None;

    if let Some(pinned) = ctx.pins.get(&group_name) {
        nodes.retain(|member| member.name().as_ref() == pinned.as_str());
    } else if group.is_load_balance() {
        candidates.push(Candidate {
            target: CandidateTarget::LoadBalance(group),
            last_delay: 0,
            members: ctx.path.clone(),
            observers: ctx.observers.clone(),
            hedge: ctx.hedge.clone(),
        });
        return;
    } else if ctx.auto_groups.contains(&group_name) {
        ctx.max_candidates = ctx.max_candidates.max(3);
        let now = Instant::now();
        let std_now = std::time::Instant::now();
        let primary_name = {
            let pick = group.now(ctx.flow);
            (!pick.is_empty()).then_some(pick)
        };
        let store = ctx.quality_store(&group_name);
        let preferred = ctx
            .choices
            .winners
            .get(&group_name)
            .map(|(n, _)| n.as_str());
        nodes.sort_by(|a, b| {
            let rank = |member: &Node| {
                let name = member.name().as_ref();
                let failed = ctx
                    .choices
                    .failed
                    .get(&(group_name.clone(), name.to_owned()))
                    .is_some_and(|(_, retry_after)| *retry_after > now);
                let unavailable = !node_alive(member, url)
                    || (!is_exempt_node(member) && !store.is_available_at(name, std_now));
                let not_primary = primary_name.as_deref().is_some_and(|p| p != name);
                let cost = store
                    .effective_cost_ms_at(name, node_last_delay(member, url), std_now)
                    .unwrap_or(f64::INFINITY);
                let not_winner = preferred.is_some_and(|selected| selected != name);
                (failed, unavailable, not_primary, cost, not_winner)
            };
            let ra = rank(a);
            let rb = rank(b);
            (ra.0, ra.1, ra.2)
                .cmp(&(rb.0, rb.1, rb.2))
                .then_with(|| ra.3.total_cmp(&rb.3))
                .then_with(|| ra.4.cmp(&rb.4))
        });
        group_hedge = ctx
            .hedge_options
            .get(&group_name)
            .copied()
            .or(Some((true, None)));
        group_quality = Some(store);
    } else {
        let now = Instant::now();
        let preferred = ctx
            .choices
            .winners
            .get(&group_name)
            .map(|(n, _)| n.as_str());
        let current = {
            let pick = group.now(ctx.flow);
            (!pick.is_empty()).then_some(pick)
        };
        if matches!(group.policy(), Policy::UrlTest { .. } | Policy::Smart { .. }) {
            let current_probed = current
                .as_deref()
                .and_then(|c| members.find(c))
                .is_some_and(|m| node_last_delay(m, url) > 0);
            nodes.sort_by_key(|member| {
                let name = member.name().as_ref();
                let failed = ctx
                    .choices
                    .failed
                    .get(&(group_name.clone(), name.to_owned()))
                    .is_some_and(|(_, retry_after)| *retry_after > now);
                let dead = !node_alive(member, url);
                let target = if current_probed {
                    current.as_deref()
                } else {
                    preferred.or(current.as_deref())
                };
                let not_preferred = target.is_some_and(|selected| selected != name);
                let delay = {
                    let d = node_last_delay(member, url);
                    if d > 0 { d } else { u16::MAX }
                };
                (failed, dead, not_preferred, delay)
            });
        } else {
            nodes.sort_by_key(|member| {
                let name = member.name().as_ref();
                let failed = ctx
                    .choices
                    .failed
                    .get(&(group_name.clone(), name.to_owned()))
                    .is_some_and(|(_, retry_after)| *retry_after > now);
                let dead = !node_alive(member, url);
                let target = preferred.or_else(|| {
                    matches!(group.policy(), Policy::Fallback)
                        .then_some(current.as_deref())
                        .flatten()
                });
                (failed, dead, target.is_some_and(|selected| selected != name))
            });
        }
    }

    for member in nodes {
        if candidates.len() >= ctx.max_candidates {
            break;
        }
        let name = member.name().to_string();
        if ctx.path.iter().any(|(parent, _)| parent == &name) {
            continue;
        }
        ctx.path.push((group_name.clone(), name.clone()));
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
        collect_candidates(member, ctx, Some(url), candidates);
        ctx.hedge = prev_hedge;
        if pushed_observer {
            ctx.observers.pop();
        }
        ctx.path.pop();
    }
}

struct StripeContext<'a> {
    flow: &'a FlowMeta,
    pins: &'a BTreeMap<String, String>,
    choices: &'a Choices,
    auto_groups: &'a HashSet<String>,
    quality_stores: &'a Mutex<HashMap<String, Arc<MemberQualityStore>>>,
    lazy_touches: &'a Arc<Mutex<HashMap<String, Instant>>>,
    limit: usize,
    seen: &'a mut HashSet<String>,
    path: &'a mut Vec<(String, String)>,
    observers: &'a mut Vec<(Arc<MemberQualityStore>, String)>,
}

impl StripeContext<'_> {
    fn quality_store(&self, group: &str) -> Arc<MemberQualityStore> {
        let mut guard = self.quality_stores.lock().unwrap();
        guard
            .entry(group.to_owned())
            .or_insert_with(|| Arc::new(MemberQualityStore::default()))
            .clone()
    }
}

fn push_stripe_leaf(
    leaf: Arc<Leaf>,
    url: Option<&TestUrl>,
    ctx: &mut StripeContext<'_>,
    candidates: &mut Vec<Candidate>,
) {
    if candidates.len() >= ctx.limit {
        return;
    }
    if let Some(u) = url {
        if !leaf.health().alive_for(u) {
            return;
        }
    }
    let name = leaf.name().as_ref();
    if !stripe_leaf_usable(&leaf) || !ctx.seen.insert(name.to_owned()) {
        return;
    }
    let last_delay = url.map_or(0, |u| {
        let d = leaf.health().last_delay_for(u);
        if d == NOT_ALIVE { 0 } else { d }
    });
    candidates.push(Candidate {
        target: CandidateTarget::Leaf(leaf),
        last_delay,
        members: ctx.path.clone(),
        observers: ctx.observers.clone(),
        hedge: None,
    });
}

fn collect_stripe_candidates(
    node: Node,
    parent_url: Option<&TestUrl>,
    ctx: &mut StripeContext<'_>,
    candidates: &mut Vec<Candidate>,
) {
    if candidates.len() >= ctx.limit {
        return;
    }
    let Node::Group(group) = node else {
        let Node::Leaf(leaf) = node else { return };
        push_stripe_leaf(leaf, parent_url, ctx, candidates);
        return;
    };
    if matches!(group.policy(), Policy::Relay) {
        return;
    }
    group.touch();
    let group_name = group.name().to_string();
    ctx.lazy_touches
        .lock()
        .unwrap()
        .insert(group_name.clone(), Instant::now());
    let url = group.url();
    let members = group.members();
    let mut nodes: Vec<Node> = members.nodes().to_vec();
    let now = Instant::now();
    let is_failed = |name: &str| {
        ctx.choices
            .failed
            .get(&(group_name.clone(), name.to_owned()))
            .is_some_and(|(_, retry_after)| *retry_after > now)
    };

    if let Some(pinned) = ctx.pins.get(&group_name).cloned() {
        let Some(pinned_member) = members.find(&pinned).cloned() else {
            return;
        };
        if ctx.path.iter().any(|(parent, _)| parent == &pinned) {
            return;
        }
        if node_is_selectable(&pinned_member) {
            ctx.path.push((group_name, pinned));
            collect_stripe_candidates(pinned_member, Some(url), ctx, candidates);
            ctx.path.pop();
            return;
        }
        let Node::Leaf(pinned_leaf) = pinned_member else {
            return;
        };
        if is_rejected_kind(pinned_leaf.info().kind)
            || config::is_exempt_kind(pinned_leaf.info().kind)
        {
            return;
        }
        if !is_failed(&pinned) {
            ctx.path.push((group_name.clone(), pinned.clone()));
            push_stripe_leaf(pinned_leaf, Some(url), ctx, candidates);
            ctx.path.pop();
        }
        let mut siblings: Vec<Node> = nodes
            .into_iter()
            .filter(|m| m.name().as_ref() != pinned.as_str())
            .collect();
        siblings.sort_by_key(|m| delay_rank(node_last_delay(m, url)));
        for member in siblings {
            if candidates.len() >= ctx.limit {
                break;
            }
            let name = member.name().to_string();
            if is_failed(&name) {
                continue;
            }
            let Node::Leaf(leaf) = member else {
                continue;
            };
            ctx.path.push((group_name.clone(), name));
            push_stripe_leaf(leaf, Some(url), ctx, candidates);
            ctx.path.pop();
        }
        return;
    }

    let mut group_quality: Option<Arc<MemberQualityStore>> = None;
    if ctx.auto_groups.contains(&group_name) {
        let std_now = std::time::Instant::now();
        let primary_name = {
            let pick = group.now(ctx.flow);
            (!pick.is_empty()).then_some(pick)
        };
        let store = ctx.quality_store(&group_name);
        let preferred = ctx
            .choices
            .winners
            .get(&group_name)
            .map(|(n, _)| n.as_str());
        nodes.retain(|member| {
            let name = member.name().as_ref();
            !is_failed(name)
                && node_alive(member, url)
                && (is_exempt_node(member) || store.is_available_at(name, std_now))
        });
        nodes.sort_by(|a, b| {
            let rank = |member: &Node| {
                let name = member.name().as_ref();
                let not_primary = primary_name.as_deref().is_some_and(|p| p != name);
                let cost = store
                    .effective_cost_ms_at(name, node_last_delay(member, url), std_now)
                    .unwrap_or(f64::INFINITY);
                let not_winner = preferred.is_some_and(|selected| selected != name);
                (not_primary, cost, not_winner)
            };
            let ra = rank(a);
            let rb = rank(b);
            ra.0.cmp(&rb.0)
                .then_with(|| ra.1.total_cmp(&rb.1))
                .then_with(|| ra.2.cmp(&rb.2))
        });
        group_quality = Some(store);
    } else if matches!(
        group.policy(),
        Policy::LoadBalance(_) | Policy::UrlTest { .. } | Policy::Smart { .. }
    ) {
        nodes.retain(|member| !is_failed(member.name().as_ref()));
        nodes.sort_by_key(|member| delay_rank(node_last_delay(member, url)));
    } else {
        let preferred = ctx
            .choices
            .winners
            .get(&group_name)
            .map(|(n, _)| n.as_str());
        let current = {
            let pick = group.now(ctx.flow);
            (!pick.is_empty()).then_some(pick)
        };
        let target = preferred.or_else(|| {
            matches!(group.policy(), Policy::Fallback)
                .then_some(current.as_deref())
                .flatten()
        });
        nodes.retain(|member| !is_failed(member.name().as_ref()));
        nodes.sort_by_key(|member| target.is_some_and(|selected| selected != member.name().as_ref()));
    }

    for member in nodes {
        if candidates.len() >= ctx.limit {
            break;
        }
        let name = member.name().to_string();
        if ctx.path.iter().any(|(parent, _)| parent == &name) || !node_alive(&member, url) {
            continue;
        }
        ctx.path.push((group_name.clone(), name.clone()));
        let pushed_observer = if let Some(ref store) = group_quality {
            ctx.observers.push((Arc::clone(store), name));
            true
        } else {
            false
        };
        match member {
            Node::Group(_) => collect_stripe_candidates(member, Some(url), ctx, candidates),
            Node::Leaf(leaf) => push_stripe_leaf(leaf, Some(url), ctx, candidates),
        }
        if pushed_observer {
            ctx.observers.pop();
        }
        ctx.path.pop();
    }
}

fn format_groups(groups: &[Arc<Group>]) -> Vec<serde_json::Value> {
    groups
        .iter()
        .map(|group| {
            let members = group.members();
            let nodes: Vec<String> = group
                .listing(&members)
                .into_iter()
                .map(|s| s.to_string())
                .collect();
            serde_json::json!({
                "name": group.name().as_ref(),
                "nodes": nodes,
            })
        })
        .collect()
}

impl Engine {
    pub(super) fn revision(&self) -> u64 {
        self.choices.lock().unwrap().revision
    }

    pub(super) fn current_groups(&self) -> Vec<serde_json::Value> {
        format_groups(&self.selectable_groups)
    }

    pub(super) fn start_background_tasks(&self) {
        self.background_started.call_once(|| {
            let answered = CancellationToken::new();
            answered.cancel();
            self.outbounds
                .start_background(self.tasks_stop.child_token(), answered);
            for (group_name, period, expected, timeout) in self.lazy_checks.clone() {
                let stop = self.tasks_stop.child_token();
                let outbounds = self.outbounds.clone();
                let lazy_touches = self.lazy_touches.clone();
                self.tasks.spawn(async move {
                    let mut ticker = tokio::time::interval_at(Instant::now() + period, period);
                    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        tokio::select! {
                            _ = stop.cancelled() => return,
                            _ = ticker.tick() => {}
                        }
                        let recently_touched = lazy_touches
                            .lock()
                            .unwrap()
                            .get(&group_name)
                            .is_some_and(|at| at.elapsed() < period);
                        if !recently_touched {
                            continue;
                        }
                        let Some(group) = outbounds.group(&group_name) else {
                            return;
                        };
                        let url = group.url().clone();
                        let members = group.members().nodes().to_vec();
                        let test = DelayTest::new(
                            Some(outbounds.clone()),
                            url,
                            expected.clone(),
                            timeout,
                        );
                        for member in members {
                            let member_name = member.name().to_string();
                            let target = DelayTarget::Member(member);
                            tokio::select! {
                                _ = stop.cancelled() => return,
                                _ = test.run(&target, &member_name) => {}
                            }
                        }
                        outbounds.refresh_picks();
                    }
                });
            }
            let entries = std::mem::take(&mut *self.rule_providers.lock().unwrap());
            if !entries.is_empty() {
                let env = Arc::new(CompileEnv::new(self.geo.clone(), self.rule_sets.clone()));
                spawn_rule_provider_refresh(
                    entries,
                    env,
                    self.home.clone(),
                    self.fetcher.clone(),
                    &self.tasks,
                );
            }
        });
    }

    pub(super) async fn build(profile: &Builtin) -> Result<Box<Self>, String> {
        crate::ensure_rustls_provider();
        let (mut raw, has_share_links) = parse_raw_input(&profile.contents)?;
        let meta = sanitize_raw_config(&mut raw, has_share_links);

        let mut parsed = load_raw(
            raw,
            &LoadOptions {
                capabilities: Capabilities::full(),
                ..Default::default()
            },
        )
        .map_err(|error| {
            let category = describe_build_error(&error);
            log_redacted_build_error(category, &error);
            category.to_owned()
        })?;
        if meta.strict && (!parsed.quarantined.is_empty() || !parsed.refused_groups.is_empty()) {
            return Err("配置包含当前内置代理不支持的节点协议，请检查配置".into());
        }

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
        std::fs::create_dir_all(&provider_cache_dir).map_err(|_| "无法创建内置代理缓存目录")?;

        let home = Arc::new(HomeDir::new(provider_cache_dir));
        let trust = TrustStore::new(&[], Vec::new());
        let tasks_stop = CancellationToken::new();
        let tasks = Tasks::current(TaskTracker::new(), tasks_stop.clone());
        let platform = Arc::new(NativePlatform::new());
        let sockets: Arc<dyn concord_common::SocketFactory> =
            Arc::new(FreeTvSockets::new(platform.clone()));
        migrate_legacy_geosite(&geodata_dir);
        let geo = Arc::new(GeoStore::new(geodata_dir.clone()));
        let rule_sets = Arc::new(RuleSetStore::new());
        let hosts = Arc::new(parsed.hosts.clone());
        let rule_env: Arc<dyn RuleEnv> = Arc::new(EngineRuleEnv {
            geo: geo.clone(),
            rule_sets: rule_sets.clone(),
        });

        let rule_providers = build_rule_providers(
            parsed.rule_providers.clone(),
            &rule_sets,
            &home,
        )
        .map_err(|err| {
            let category = describe_build_error(&err);
            log_redacted_build_error(category, &err);
            category.to_owned()
        })?;

        let upstream_tunnel = OutboundsUpstreamTunnel::new();
        let bootstrap_resolver: Arc<dyn concord_common::HostResolver> =
            Arc::new(FreeTvHostResolver::new(None, hosts.clone()));
        let bootstrap_fetcher = EngineFetcher::new(
            sockets.clone(),
            bootstrap_resolver,
            trust.clone(),
            tasks.clone(),
        );

        let resolver = if meta.dns_enabled {
            Some(
                Box::pin(create_profile_resolver_with_geo(
                    &parsed.dns,
                    &hosts,
                    rule_env,
                    &geo,
                    &parsed.geo,
                    &geodata_dir,
                    &bootstrap_fetcher,
                    trust.clone(),
                    sockets.clone(),
                    platform.clone(),
                    &upstream_tunnel,
                    tasks.clone(),
                ))
                .await
                .map_err(|err| {
                    let category = describe_build_error(&err);
                    log_redacted_build_error(category, &err);
                    category.to_owned()
                })?,
            )
        } else {
            None
        };

        let host_resolver: Arc<dyn concord_common::HostResolver> =
            Arc::new(FreeTvHostResolver::new(resolver.clone(), hosts.clone()));
        let fetcher = EngineFetcher::new(
            sockets.clone(),
            host_resolver.clone(),
            trust.clone(),
            tasks.clone(),
        );

        let tcp_concurrent = parsed.general.tcp_concurrent;
        let ipv6 = parsed.general.ipv6;
        let etag_support = parsed.general.etag_support;
        let sockets_for_env = sockets.clone();
        let resolver_for_env = host_resolver.clone();
        let env_factory: concord_group::EnvFactory = Arc::new(move |nodes| {
            build_dial_env(
                sockets_for_env.clone(),
                resolver_for_env.clone(),
                nodes,
                tcp_concurrent,
                ipv6,
            )
        });
        let build_ctx = BuildCtx {
            home: Some(home.clone()),
            ..BuildCtx::new(trust.clone(), tasks.clone())
        };
        let default_url = TestUrl::new(DEFAULT_PROXY_TEST_URL).unwrap_or_default();
        let deps = GroupDeps {
            selections: Arc::new(SelectionStore::default()),
            env: env_factory,
            fetcher: fetcher.clone(),
            events: Arc::new(NullSink),
            route: Arc::new(NoopRouteMoved),
            options: Arc::new(NoDefaults),
            default_url,
            home: home.clone(),
            trust: trust.clone(),
            factory: Arc::new(ProxyFactory::new(build_ctx, Capabilities::full())),
            extra_builtins: Vec::new(),
            tasks: tasks.clone(),
            etag_support,
        };
        let mode = parsed.general.mode;
        let mut lazy_checks = Vec::new();
        for group in &mut parsed.groups {
            if group.lazy && group.interval > 0 {
                let period = Duration::from_secs(u64::from(group.interval));
                let expected = StatusRanges::parse(&group.expected_status).unwrap_or_default();
                let timeout = if group.timeout > 0 {
                    Duration::from_millis(u64::from(group.timeout))
                } else {
                    DEFAULT_TEST_TIMEOUT
                };
                lazy_checks.push((group.name.clone(), period, expected, timeout));
                group.interval = 0;
            }
        }
        let outbounds = Outbounds::build(&mut parsed, deps).map_err(|error| {
            let category = describe_build_error(&error);
            log_redacted_build_error(category, &error);
            category.to_owned()
        })?;
        upstream_tunnel.bind(&outbounds);
        fetcher.bind_outbounds(&outbounds);

        for provider in outbounds.providers() {
            if let Err(err) = Box::pin(provider.initial()).await {
                let category = describe_build_error(&err);
                log_redacted_build_error(category, &err);
                if meta.strict {
                    return Err(category.to_owned());
                }
            }
        }

        let compile_env = CompileEnv::new(geo.clone(), rule_sets.clone());
        for entry in &rule_providers {
            if let Err(err) =
                Box::pin(load_rule_provider_initial(entry, &compile_env, &home, &fetcher)).await
            {
                let category = describe_build_error(&err);
                log_redacted_build_error(category, &err);
                if meta.strict {
                    return Err(category.to_owned());
                }
            }
        }

        let program = Arc::new(
            Box::pin(compile_route_program_with_geo(
                &parsed.rules,
                &parsed.sub_rules,
                &geo,
                &rule_sets,
                &parsed.geo,
                &geodata_dir,
                &fetcher,
            ))
            .await
            .map_err(|error| {
                let category = describe_build_error(&error);
                log_redacted_build_error(category, &error);
                category.to_owned()
            })?,
        );

        let selectable_groups: Vec<Arc<Group>> = meta
            .group_order
            .iter()
            .filter_map(|name| {
                let group = outbounds.group(name)?;
                (!matches!(group.policy(), Policy::Relay)).then_some(group)
            })
            .collect();
        let groups = format_groups(&selectable_groups);

        Ok(Box::new(Self {
            mode,
            outbounds,
            program,
            geo,
            rule_sets,
            rule_providers: Mutex::new(rule_providers),
            hosts,
            resolver,
            home,
            fetcher,
            trust,
            tasks,
            tasks_stop,
            groups,
            selectable_groups,
            auto_groups: meta.auto_groups,
            hedge_options: meta.hedge_options,
            explicit_group_urls: meta.explicit_group_urls,
            quality_stores: Arc::new(Mutex::new(HashMap::new())),
            lazy_checks,
            lazy_touches: Arc::new(Mutex::new(HashMap::new())),
            background_started: Once::new(),
            ingress: Default::default(),
            choices: Default::default(),
        }))
    }

    async fn resolve_target_ip(&self, host: &str) -> Option<IpAddr> {
        let host_ips = lookup_hosts(&self.hosts, host);
        if let Some(ip) = host_ips.into_iter().next() {
            return Some(ip);
        }
        let timeout = Duration::from_secs(3);
        let ips = if let Some(resolver) = &self.resolver {
            match tokio::time::timeout(
                timeout,
                resolver.lookup(host, IpVersion::Dual, Initiator::Direct),
            )
            .await
            {
                Ok(Ok(found)) => {
                    let combined: Vec<IpAddr> = found.v4.into_iter().chain(found.v6).collect();
                    resolve_non_fake_or_fallback(combined, false, || async {
                        Err(io::Error::new(io::ErrorKind::NotFound, "no bootstrap"))
                    })
                    .await
                    .ok()
                }
                _ => None,
            }
        } else {
            resolve_system_non_fake_ips(host, timeout, false).await.ok()
        };
        ips.and_then(|list| list.into_iter().next())
    }

    async fn resolve_target_policy(&self, flow: &FlowMeta, host: Option<&str>) -> Option<Node> {
        match self.mode {
            TunnelMode::Direct => return self.outbounds.node("DIRECT"),
            TunnelMode::Global => {
                return self
                    .outbounds
                    .node("GLOBAL")
                    .or_else(|| self.outbounds.node("DIRECT"));
            }
            TunnelMode::Rule => {}
        }

        let mut state = RouteState::seed(&flow.dst);
        let ctx = MatchCtx::new(&self.geo);
        let mut run = self.program.start_uncounted();
        let mut chosen: Option<Node> = None;

        for _ in 0..64 {
            match run.step(flow, &state, &ctx) {
                Step::Candidate { target, .. } => {
                    let preview = self.outbounds.preview(target, flow, host);
                    match preview {
                        Resolved::Pass | Resolved::PassRule => continue,
                        Resolved::Rematch(outbound) => {
                            if let Some(rematch) = outbound.rematch() {
                                run.restart(rematch.sub_rule.as_deref());
                            }
                            continue;
                        }
                        Resolved::Rejected(_) => {
                            chosen = self.outbounds.node("REJECT");
                            break;
                        }
                        Resolved::Unknown => continue,
                        Resolved::Route { .. } => {
                            if let Some(node) = self.outbounds.node(target) {
                                chosen = Some(node);
                                break;
                            }
                        }
                    }
                }
                Step::NeedIp => {
                    if !state.ip_resolved {
                        if let Some(h) = host {
                            state.ip = self.resolve_target_ip(h).await;
                        }
                        state.ip_resolved = true;
                    }
                }
                Step::NeedProcess => {
                    state.process_looked_up = true;
                }
                Step::NeedScript { id, .. } => {
                    state.scripts.push((id, false));
                }
                Step::Done => break,
            }
        }
        let _ = run.finish();
        chosen.or_else(|| self.outbounds.node("DIRECT"))
    }

    pub(super) async fn predicted_egress(&self, profile: &Builtin, target: &Url) -> Option<String> {
        let host = target.host_str()?.trim_matches(['[', ']']);
        let port = target.port_or_known_default()?;
        let is_ip_literal = matches!(target.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)));
        let flow = make_flow(host, port, is_ip_literal);
        let selected = self.resolve_target_policy(&flow, Some(host)).await?;
        let candidates = {
            let choices = self.choices.lock().unwrap();
            let mut candidates = Vec::with_capacity(1);
            let mut ctx = CandidateContext {
                flow: &flow,
                pins: &profile.nodes,
                choices: &choices,
                auto_groups: &self.auto_groups,
                hedge_options: &self.hedge_options,
                quality_stores: &self.quality_stores,
                lazy_touches: &self.lazy_touches,
                max_candidates: 1,
                path: Vec::new(),
                observers: Vec::new(),
                hedge: None,
            };
            collect_candidates(selected, &mut ctx, None, &mut candidates);
            candidates
        };
        let first = candidates.first()?;
        let target = &first.target;
        if target.is_rejected()
            || target.has_configured_dialer()
            || matches!(target, CandidateTarget::LoadBalance(_))
        {
            return None;
        }
        Some(if target.is_direct() {
            "direct".into()
        } else {
            format!("builtin:{}:{}", profile.cache_id(), target.name())
        })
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
        let is_ip_literal = matches!(target.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)));
        let flow = make_flow(host, port, is_ip_literal);
        let Some(selected) = self.resolve_target_policy(&flow, Some(host)).await else {
            return Vec::new();
        };
        if matches!(&selected, Node::Leaf(leaf) if is_rejected_kind(leaf.info().kind) || config::is_exempt_kind(leaf.info().kind))
        {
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
                flow: &flow,
                pins: &profile.nodes,
                choices: &choices,
                auto_groups: &self.auto_groups,
                quality_stores: &self.quality_stores,
                lazy_touches: &self.lazy_touches,
                limit,
                seen: &mut seen,
                path: &mut path,
                observers: &mut observers,
            };
            collect_stripe_candidates(selected, None, &mut ctx, &mut candidates);
            candidates
        };
        if candidates.len() < 2 {
            return Vec::new();
        }
        candidates
            .into_iter()
            .map(|candidate| {
                let name = candidate.target.name().to_owned();
                let egress = format!("builtin:{}:{}", profile.cache_id(), name);
                (name, egress)
            })
            .collect()
    }

    async fn resolve_configure_target(
        &self,
        target: &Url,
        addresses: &[SocketAddr],
    ) -> Result<(String, bool, FlowMeta, Vec<SocketAddr>, Node), String> {
        let is_ip_literal = matches!(target.host(), Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)));
        let host = target
            .host_str()
            .expect("validated target")
            .trim_matches(['[', ']']);
        let port = target
            .port_or_known_default()
            .expect("validated HTTP scheme");
        let flow = if is_ip_literal {
            let first = addresses[0];
            FlowMeta {
                dscp: 0,
                network: Network::Tcp,
                inbound: InboundInfo::new(InboundKind::Inner),
                src: SocketAddr::from(([0, 0, 0, 0], 0)),
                dst: Address::Socket(first),
            }
        } else {
            make_flow(host, port, false)
        };
        let mut dial_addresses = Vec::new();
        if is_ip_literal {
            dial_addresses.push(addresses[0]);
        }
        let selected = self
            .resolve_target_policy(&flow, Some(host))
            .await
            .ok_or("内置代理没有可用出站")?;
        if matches!(&selected, Node::Leaf(leaf) if is_rejected_kind(leaf.info().kind)) {
            return Err("目标被内置代理规则拒绝".into());
        }
        if is_ip_literal {
            for address in &addresses[1..] {
                let other = FlowMeta {
                    dst: Address::Socket(*address),
                    ..flow.clone()
                };
                if self
                    .resolve_target_policy(&other, Some(host))
                    .await
                    .is_some_and(|node| node.name().as_ref() == selected.name().as_ref())
                {
                    dial_addresses.push(*address);
                }
            }
        }
        Ok((host.to_owned(), is_ip_literal, flow, dial_addresses, selected))
    }

    pub(super) async fn configure(
        &self,
        builder: reqwest::ClientBuilder,
        profile: &Builtin,
        target: &Url,
        addresses: &[SocketAddr],
        strict: bool,
    ) -> Result<(reqwest::ClientBuilder, Arc<Dial>), String> {
        let (host, is_ip_literal, flow, dial_addresses, selected) =
            self.resolve_configure_target(target, addresses).await?;
        let (sequence, candidates) = {
            let mut choices = self.choices.lock().unwrap();
            choices.sequence = choices.sequence.wrapping_add(1);
            let mut candidates = Vec::with_capacity(3);
            let mut ctx = CandidateContext {
                flow: &flow,
                pins: &profile.nodes,
                choices: &choices,
                auto_groups: &self.auto_groups,
                hedge_options: &self.hedge_options,
                quality_stores: &self.quality_stores,
                lazy_touches: &self.lazy_touches,
                max_candidates: 2,
                path: Vec::new(),
                observers: Vec::new(),
                hedge: None,
            };
            collect_candidates(selected, &mut ctx, None, &mut candidates);
            (choices.sequence, candidates)
        };
        if candidates
            .first()
            .is_some_and(|candidate| candidate.target.is_rejected())
        {
            return Err("目标被内置代理规则拒绝".into());
        }
        let dial = Arc::new(Dial {
            host,
            port: flow.dst.port(),
            cancel: CancellationToken::new(),
            is_ip_literal,
            strict,
            outbounds: self.outbounds.clone(),
            dns_resolver: self.resolver.clone(),
            hosts: self.hosts.clone(),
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
        let (host, is_ip_literal, flow, dial_addresses, selected) =
            self.resolve_configure_target(target, addresses).await?;
        let (sequence, candidates, is_striped) = {
            let mut choices = self.choices.lock().unwrap();
            choices.sequence = choices.sequence.wrapping_add(1);
            let mut candidates = Vec::with_capacity(MAX_STRIPE_NODES);
            let mut seen = HashSet::new();
            let mut path = Vec::new();
            let mut observers = Vec::new();
            let mut ctx = StripeContext {
                flow: &flow,
                pins: &profile.nodes,
                choices: &choices,
                auto_groups: &self.auto_groups,
                quality_stores: &self.quality_stores,
                lazy_touches: &self.lazy_touches,
                limit: MAX_STRIPE_NODES,
                seen: &mut seen,
                path: &mut path,
                observers: &mut observers,
            };
            collect_stripe_candidates(selected.clone(), None, &mut ctx, &mut candidates);
            let is_striped = !candidates.is_empty();
            if is_striped {
                if let Some(pos) = candidates
                    .iter()
                    .position(|candidate| candidate.target.name() == preferred_node)
                {
                    let chosen = candidates.remove(pos);
                    candidates.insert(0, chosen);
                }
            } else {
                let mut ctx = CandidateContext {
                    flow: &flow,
                    pins: &profile.nodes,
                    choices: &choices,
                    auto_groups: &self.auto_groups,
                    hedge_options: &self.hedge_options,
                    quality_stores: &self.quality_stores,
                    lazy_touches: &self.lazy_touches,
                    max_candidates: 2,
                    path: Vec::new(),
                    observers: Vec::new(),
                    hedge: None,
                };
                collect_candidates(selected, &mut ctx, None, &mut candidates);
            }
            (choices.sequence, candidates, is_striped)
        };
        if candidates
            .first()
            .is_some_and(|candidate| candidate.target.is_rejected())
        {
            return Err("目标被内置代理规则拒绝".into());
        }
        let dial = Arc::new(Dial {
            host,
            port: flow.dst.port(),
            cancel: CancellationToken::new(),
            is_ip_literal,
            strict,
            outbounds: self.outbounds.clone(),
            dns_resolver: self.resolver.clone(),
            hosts: self.hosts.clone(),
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
            node: Node,
            url: String,
            expected: Option<String>,
            parsed: Option<Url>,
            custom: bool,
            has_group_url: bool,
        }

        let groups: Vec<&Arc<Group>> = if let Some(group_name) = group {
            let found = self
                .selectable_groups
                .iter()
                .find(|g| g.name().as_ref() == group_name)
                .ok_or("找不到指定的代理组")?;
            vec![found]
        } else {
            self.selectable_groups.iter().collect()
        };

        let mut tasks: Vec<ProbeTask> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for group_obj in groups {
            let group_name = group_obj.name().as_ref();
            let (group_url, group_expected, has_group_url) =
                if let Some((parsed, expected)) = &custom_target {
                    (parsed.as_str().to_owned(), expected.clone(), true)
                } else if let Some((url, expected)) = self.explicit_group_urls.get(group_name) {
                    if crate::network_policy::parse_target_with_mode(url, strict).is_ok() {
                        (url.clone(), expected.clone(), true)
                    } else {
                        (DEFAULT_PROXY_TEST_URL.to_owned(), None, false)
                    }
                } else {
                    (DEFAULT_PROXY_TEST_URL.to_owned(), None, false)
                };
            let members = group_obj.members();
            for node in members.nodes() {
                let name = node.name().to_string();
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
                    node: node.clone(),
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

        let outbounds = self.outbounds.clone();
        let trust = self.trust.clone();
        let probe_tasks = self.tasks.clone();
        let stream = futures_util::stream::iter(tasks)
            .map(move |task| {
                let outbounds = outbounds.clone();
                let trust = trust.clone();
                let probe_tasks = probe_tasks.clone();
                async move {
                    probe_single_node(
                        task.name,
                        task.node,
                        outbounds,
                        trust,
                        probe_tasks,
                        task.url,
                        task.expected,
                        task.parsed,
                        task.custom,
                        timeout,
                        strict,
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

#[allow(clippy::too_many_arguments)]
async fn probe_single_node(
    name: String,
    node: Node,
    outbounds: Arc<Outbounds>,
    trust: Arc<TrustStore>,
    tasks: Tasks,
    url: String,
    expected: Option<String>,
    parsed: Option<Url>,
    custom_target: bool,
    timeout: Duration,
    strict: bool,
) -> NodeTestResult {
    let target = match Target::parse(&url) {
        Ok(t) => t,
        Err(_) => {
            return NodeTestResult {
                name,
                ok: false,
                ms: None,
                error: Some("不可用".into()),
            };
        }
    };
    let flow = FlowMeta {
        dscp: 0,
        network: Network::Tcp,
        inbound: InboundInfo::new(InboundKind::Inner),
        src: SocketAddr::from(([0, 0, 0, 0], 0)),
        dst: target.address(),
    };
    let leaf = match &node {
        Node::Leaf(leaf) => leaf.outbound().clone(),
        Node::Group(group) => {
            match outbounds.resolve(group.name().as_ref(), &flow, Some(&target.host), Touch::No) {
                Resolved::Route { leaf, .. } => leaf,
                Resolved::Rejected(_) => {
                    return NodeTestResult {
                        name,
                        ok: false,
                        ms: None,
                        error: Some("拒绝连接".into()),
                    };
                }
                Resolved::Pass | Resolved::PassRule => {
                    return NodeTestResult {
                        name,
                        ok: false,
                        ms: None,
                        error: Some("跳过规则".into()),
                    };
                }
                _ => {
                    return NodeTestResult {
                        name,
                        ok: false,
                        ms: None,
                        error: Some("不可用".into()),
                    };
                }
            }
        }
    };
    match leaf.info().kind {
        OutboundKind::Reject | OutboundKind::RejectDrop => {
            return NodeTestResult {
                name,
                ok: false,
                ms: None,
                error: Some("拒绝连接".into()),
            };
        }
        OutboundKind::Pass | OutboundKind::PassRule | OutboundKind::Rematch => {
            return NodeTestResult {
                name,
                ok: false,
                ms: None,
                error: Some("跳过规则".into()),
            };
        }
        OutboundKind::Direct | OutboundKind::Compatible if strict && custom_target => {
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

    let started = Instant::now();
    let probe = async {
        let env = outbounds.env();
        let cx = DialCx::new(&env, Initiator::Direct, Some(started + timeout));
        let stream = leaf
            .connect(&cx, &target.address())
            .await
            .map_err(|_| "连接失败".to_owned())?;
        let tls = TlsSettings {
            trust,
            skip_cert_verify: false,
        };
        let mut conn = http_connect(stream, &target, &tls, &tasks)
            .await
            .map_err(|err| match err {
                concord_download::http::HttpError::Tls(_) => "TLS 失败".to_owned(),
                _ => "连接失败".to_owned(),
            })?;
        let headers = vec![
            ("User-Agent".to_owned(), "FreeTV/0.1".to_owned()),
            ("Connection".to_owned(), "close".to_owned()),
        ];
        let response = conn
            .open(http::Method::GET, &headers, bytes::Bytes::new(), 64 * 1024)
            .await
            .map_err(|_| "不可用".to_owned())?;
        let ok = if let Some(exp) = expected.as_deref().filter(|s| !s.is_empty()) {
            StatusRanges::parse(exp).is_some_and(|ranges| ranges.accepts(response.status))
        } else {
            (200..=399).contains(&response.status)
        };
        if !ok {
            return Err(format!("HTTP {}", response.status));
        }
        Ok(started.elapsed().as_millis().clamp(1, u128::from(u16::MAX)) as u16)
    };

    match tokio::time::timeout(timeout, probe).await {
        Ok(Ok(ms)) => NodeTestResult {
            name,
            ok: true,
            ms: Some(ms),
            error: None,
        },
        Ok(Err(error)) => NodeTestResult {
            name,
            ok: false,
            ms: None,
            error: Some(error),
        },
        Err(_) => NodeTestResult {
            name,
            ok: false,
            ms: None,
            error: Some("超时".into()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use config::{normalize_dns, DEFAULT_DNS_BOOTSTRAP, LINK_GROUP};
    use net::{bootstrap_resolver, filter_ips_for_version, resolve_non_fake_or_fallback, strip_fake_ips};
    use std::collections::BTreeSet;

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
        let (mut raw, has_links) = parse_raw_input(yaml).unwrap();
        assert!(!has_links);
        let meta = sanitize_raw_config(&mut raw, false);
        assert!(meta.auto_groups.contains("AutoCustom"));
        assert_eq!(
            meta.explicit_group_urls.get("AutoCustom").map(|(u, _)| u.as_str()),
            Some("https://example.com/custom-204")
        );

        let url_of = |name: &str| {
            raw.proxy_groups
                .iter()
                .find(|g| g.get("name").and_then(serde_json::Value::as_str) == Some(name))
                .unwrap()
                .get("url")
                .and_then(serde_json::Value::as_str)
        };
        assert_eq!(url_of("SelectGroup"), None);
        assert_eq!(url_of("UrlTestGroup"), Some(DEFAULT_PROXY_TEST_URL));
        assert_eq!(url_of("FallbackGroup"), Some(DEFAULT_PROXY_TEST_URL));
        assert_eq!(url_of("BalanceGroup"), Some(DEFAULT_PROXY_TEST_URL));
        assert_eq!(url_of("AutoCustom"), Some("https://example.com/custom-204"));
    }

    #[test]
    fn parse_raw_input_share_links_sets_default_proxy_test_url_and_dedups() {
        let input = "ss://YWVzLTEyOC1nY206cGFzcw@127.0.0.1:8388#NodeA\nss://YWVzLTEyOC1nY206cGFzcw@127.0.0.1:8389#NodeA\n";
        let (mut raw, has_links) = parse_raw_input(input).unwrap();
        assert!(has_links);
        sanitize_raw_config(&mut raw, true);
        assert_eq!(raw.proxies.len(), 2);
        let names: Vec<&str> = raw
            .proxies
            .iter()
            .filter_map(|p| p.get("name").and_then(serde_json::Value::as_str))
            .collect();
        assert_eq!(names, vec!["NodeA", "NodeA #2"]);
        let group = raw.proxy_groups.first().unwrap();
        assert_eq!(
            group.get("name").and_then(serde_json::Value::as_str),
            Some(LINK_GROUP)
        );
        assert_eq!(
            group.get("url").and_then(serde_json::Value::as_str),
            Some(DEFAULT_PROXY_TEST_URL)
        );
    }

    #[test]
    fn strip_fake_ips_removes_benchmark_and_v4_mapped_entries() {
        let input: Vec<IpAddr> = [
            "198.18.0.1",
            "198.19.255.244",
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
    }

    #[tokio::test]
    async fn bootstrap_resolver_uses_valid_doh_upstreams() {
        let _resolver = bootstrap_resolver();
        assert_eq!(DEFAULT_DNS_BOOTSTRAP.len(), 4);
    }

    #[tokio::test]
    async fn resolve_non_fake_or_fallback_handles_clean_bootstrap_and_last_resort_fake_ip() {
        let real: IpAddr = "93.184.216.34".parse().unwrap();
        let fake: IpAddr = "198.18.0.42".parse().unwrap();

        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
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

        let dual = filter_ips_for_version(mixed.clone(), IpVersion::Dual);
        assert_eq!(dual.v4, vec![v4, v4]);
        assert_eq!(dual.v6, vec![v6]);

        let only_v4 = filter_ips_for_version(mixed.clone(), IpVersion::Ipv4);
        assert_eq!(only_v4.v4, vec![v4, v4]);
        assert!(only_v4.v6.is_empty());

        let only_v6 = filter_ips_for_version(mixed, IpVersion::Ipv6);
        assert!(only_v6.v4.is_empty());
        assert_eq!(only_v6.v6, vec![v6]);
    }

    #[test]
    fn normalize_dns_populates_doh_default_bootstrap_with_h3_disabled() {
        let mut dns = concord_config::Map::new();
        dns.insert("enable".into(), serde_json::Value::Bool(true));
        dns.insert("respect-rules".into(), serde_json::Value::Bool(true));
        dns.insert("prefer-h3".into(), serde_json::Value::Bool(true));
        normalize_dns(&mut dns, &BTreeSet::new(), &BTreeSet::new());
        let expected: Vec<serde_json::Value> = DEFAULT_DNS_BOOTSTRAP
            .iter()
            .map(|entry| serde_json::Value::String((*entry).to_owned()))
            .collect();
        assert_eq!(dns.get("default-nameserver"), Some(&serde_json::Value::Array(expected.clone())));
        assert_eq!(dns.get("proxy-server-nameserver"), Some(&serde_json::Value::Array(expected)));
    }
}
