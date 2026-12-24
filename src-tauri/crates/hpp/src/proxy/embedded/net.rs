use async_trait::async_trait;
use bytes::{Buf as _, Bytes};
use concord_common::{
    budget::{DEFAULT_GEO_LIMIT, DEFAULT_MRS_INFLATE_LIMIT, DEFAULT_RESOURCE_LIMIT},
    redirect::{is_redirect_status, strip_cross_origin, MAX_REDIRECTS},
    Address, BoxStream, CoreError, DialCx, DialEnv, FlowMeta, HostResolver, InboundInfo,
    InboundKind, Initiator, IpVersion, LookupIps, Network, NodeDialer, NullSink,
    PacketSession, RawSocket, SockOpts, SocketFactory, Tasks,
};
use concord_config::{
    dns::{DnsConfig, EnhancedMode},
    geox::GeoConfig,
    hosts::{HostValue, HostsConfig},
    provider::{RuleBehavior, RuleFormat, RuleProviderDef, RuleSource},
};
use concord_dns::{
    DomainMatch, GeoIpLookup, IpMatch, Resolver, ResolverDeps, RuleEnv, RuleError,
    UpstreamDialer, UpstreamLookup, UpstreamTunnel,
};
use concord_download::{
    download_spilled,
    http::{connect as http_connect, Target, TlsSettings},
    FetchError, FetchErrorKind, FetchHead, FetchRequest, Fetcher,
};
use concord_group::{confine_source, Outbounds, Resolved, Touch};
use concord_net::Sockets;
use concord_platform::{HomeDir, NativePlatform};
use concord_rules::{
    geo::{GeoError, GeoFile, GeoStore, SiteSlot},
    Behavior, CompileEnv, Format, RouteProgram, RuleSet, RuleSetHandle, RuleSetStore,
};
use concord_tls::TrustStore;
use flate2::write::MultiGzDecoder;
use std::{
    io::{self, Write as _},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    time::Instant,
};
use tokio_util::sync::CancellationToken;

use super::config::DEFAULT_DNS_BOOTSTRAP;

/// Wraps Concord's `Sockets` and strips interface-name / routing-mark so FreeTV
/// always routes through the application's system network.
pub(super) struct FreeTvSockets {
    inner: Sockets,
}

impl FreeTvSockets {
    pub(super) fn new(platform: Arc<NativePlatform>) -> Self {
        Self {
            inner: Sockets::new(platform),
        }
    }

    fn strip_opts(opts: &SockOpts) -> SockOpts {
        let mut next = opts.clone();
        next.interface = None;
        next.routing_mark = None;
        next
    }
}

#[async_trait]
impl SocketFactory for FreeTvSockets {
    async fn connect_tcp(&self, target: SocketAddr, opts: &SockOpts) -> io::Result<TcpStream> {
        let stripped = Self::strip_opts(opts);
        self.inner.connect_tcp(target, &stripped).await
    }

    async fn connect_stream(&self, target: SocketAddr, opts: &SockOpts) -> io::Result<BoxStream> {
        let stripped = Self::strip_opts(opts);
        self.inner.connect_stream(target, &stripped).await
    }

    async fn connect_endpoint(
        &self,
        endpoint: SocketAddr,
        opts: &SockOpts,
    ) -> io::Result<BoxStream> {
        let stripped = Self::strip_opts(opts);
        self.inner.connect_endpoint(endpoint, &stripped).await
    }

    fn bind_udp(&self, peer: IpAddr, opts: &SockOpts) -> io::Result<UdpSocket> {
        let stripped = Self::strip_opts(opts);
        self.inner.bind_udp(peer, &stripped)
    }

    fn bind_udp_at(&self, local: SocketAddr, opts: &SockOpts) -> io::Result<UdpSocket> {
        let stripped = Self::strip_opts(opts);
        self.inner.bind_udp_at(local, &stripped)
    }

    fn listen_tcp(
        &self,
        local: SocketAddr,
        shared: bool,
        opts: &SockOpts,
    ) -> io::Result<TcpListener> {
        let stripped = Self::strip_opts(opts);
        self.inner.listen_tcp(local, shared, &stripped)
    }

    fn prepare_foreign(
        &self,
        socket: RawSocket,
        ipv6: bool,
        dest: Option<IpAddr>,
        opts: &SockOpts,
    ) -> io::Result<()> {
        let stripped = Self::strip_opts(opts);
        self.inner.prepare_foreign(socket, ipv6, dest, &stripped)
    }

    fn ip4p(&self, addr: SocketAddr) -> SocketAddr {
        self.inner.ip4p(addr)
    }
}

pub(super) struct NoUpstreamTunnel;

impl UpstreamTunnel for NoUpstreamTunnel {
    fn begin(self: Arc<Self>) -> Arc<dyn UpstreamDialer> {
        Arc::new(NoUpstreamDialer)
    }
}

struct NoUpstreamDialer;

#[async_trait]
impl UpstreamDialer for NoUpstreamDialer {
    fn knows(&self, _via: &str) -> bool {
        false
    }

    async fn connect(
        &self,
        via: &str,
        _target: &Address,
        _lookup: &dyn UpstreamLookup,
    ) -> io::Result<BoxStream> {
        Err(CoreError::UnknownNode(via.to_owned()).into())
    }

    async fn bind_udp(&self, via: &str, _target: &Address) -> io::Result<Arc<dyn PacketSession>> {
        Err(CoreError::UnknownNode(via.to_owned()).into())
    }
}

/// Shared bootstrap DoH resolver used only when the active/system DNS returns FakeIPs.
/// Keyed by Tokio runtime ID so short-lived runtimes (e.g. tests) never capture a dead handle.
pub(super) fn bootstrap_resolver() -> Arc<Resolver> {
    static CACHE: Mutex<Option<(tokio::runtime::Id, Arc<Resolver>)>> = Mutex::new(None);
    let runtime_id = tokio::runtime::Handle::current().id();
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((cached_id, resolver)) = guard.as_ref() {
        if *cached_id == runtime_id {
            return resolver.clone();
        }
    }
    let mut dns_map = concord_config::Map::new();
    dns_map.insert("enable".into(), serde_json::Value::Bool(true));
    dns_map.insert(
        "enhanced-mode".into(),
        serde_json::Value::String("redir-host".into()),
    );
    let servers: Vec<serde_json::Value> = DEFAULT_DNS_BOOTSTRAP
        .iter()
        .map(|s| serde_json::Value::String((*s).to_owned()))
        .collect();
    dns_map.insert(
        "default-nameserver".into(),
        serde_json::Value::Array(servers.clone()),
    );
    dns_map.insert("nameserver".into(), serde_json::Value::Array(servers));
    let dns_config = DnsConfig::from_map(&dns_map, true).expect("valid bootstrap DoH config");
    let platform = Arc::new(NativePlatform::new());
    let sockets: Arc<dyn SocketFactory> = Arc::new(FreeTvSockets::new(platform.clone()));
    let trust = TrustStore::new(&[], Vec::new());
    let stop = CancellationToken::new();
    let tasks = Tasks::current(tokio_util::task::TaskTracker::new(), stop);
    let tunnel: Arc<dyn UpstreamTunnel> = Arc::new(NoUpstreamTunnel);
    let resolver = Resolver::replacing(
        &dns_config,
        &HostsConfig::default(),
        ResolverDeps {
            sockets,
            trust,
            events: Arc::new(NullSink),
            platform,
            rules: Arc::new(concord_dns::NoRules),
            dialer: Arc::downgrade(&tunnel),
            sock_opts: SockOpts::default(),
            ipv6: true,
            store_fake_ip: false,
            cache_entries: None,
            tasks,
            scripts: Arc::new(concord_common::scripts::ScriptSlot::default()),
            mesh: None,
            own_dialer: Weak::<NoUpstreamTunnel>::new(),
        },
        None,
        None,
    )
    .expect("bootstrap DoH resolver");
    *guard = Some((runtime_id, resolver.clone()));
    resolver
}

pub(super) fn strip_fake_ips(ips: Vec<IpAddr>) -> (Vec<IpAddr>, bool) {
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

pub(super) fn filter_ips_for_version(ips: Vec<IpAddr>, version: IpVersion) -> LookupIps {
    let (mut v4, mut v6): (Vec<IpAddr>, Vec<IpAddr>) = ips
        .into_iter()
        .map(concord_common::addr::unmap)
        .partition(IpAddr::is_ipv4);
    match version {
        IpVersion::Ipv4 => v6.clear(),
        IpVersion::Ipv6 => v4.clear(),
        _ => {}
    }
    LookupIps { v4, v6 }
}

async fn resolve_bootstrap_ips(host: &str, timeout: Duration) -> io::Result<Vec<IpAddr>> {
    let found = tokio::time::timeout(
        timeout,
        bootstrap_resolver().lookup(host, IpVersion::Dual, Initiator::Direct),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "bootstrap DNS timed out"))??;
    let combined: Vec<IpAddr> = found.v4.into_iter().chain(found.v6).collect();
    let (non_fake, _) = strip_fake_ips(combined);
    if non_fake.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "bootstrap DNS returned no usable addresses",
        ));
    }
    Ok(non_fake)
}

pub(super) async fn resolve_non_fake_or_fallback<F, Fut>(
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

pub(super) async fn resolve_system_non_fake_ips(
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

pub(super) fn lookup_hosts(hosts: &HostsConfig, host: &str) -> Vec<IpAddr> {
    let mut current = host.trim_end_matches('.').to_ascii_lowercase();
    let mut visited = std::collections::HashSet::new();
    for _ in 0..8 {
        if !visited.insert(current.clone()) {
            return Vec::new();
        }
        let mut matched: Option<&HostValue> = None;
        for entry in hosts.entries.iter().rev() {
            let pat = entry.domain.to_ascii_lowercase();
            let hit = pat == current
                || pat
                    .strip_prefix("+.")
                    .is_some_and(|suffix| current == suffix || current.ends_with(&format!(".{suffix}")))
                || pat.strip_prefix("*.").is_some_and(|suffix| {
                    current
                        .strip_suffix(&format!(".{suffix}"))
                        .is_some_and(|head| !head.is_empty() && !head.contains('.'))
                });
            if hit {
                matched = Some(&entry.value);
                break;
            }
        }
        match matched {
            Some(HostValue::Ips(ips)) => return ips.clone(),
            Some(HostValue::Domain(next)) => {
                current = next.trim_end_matches('.').to_ascii_lowercase();
            }
            _ => return Vec::new(),
        }
    }
    Vec::new()
}

pub(super) async fn resolve_direct_addresses(
    host: &str,
    port: u16,
    dns_resolver: Option<&Resolver>,
    hosts: &HostsConfig,
    strict: bool,
) -> io::Result<Vec<SocketAddr>> {
    let host_ips = lookup_hosts(hosts, host);
    let ips = if !host_ips.is_empty() {
        host_ips
    } else if let Some(resolver) = dns_resolver {
        let timeout = Duration::from_secs(5);
        let found = tokio::time::timeout(
            timeout,
            resolver.lookup(host, IpVersion::Dual, Initiator::Direct),
        )
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "内置代理 DNS 查询超时"))?
        .map_err(|err| io::Error::new(err.kind(), "内置代理 DNS 查询失败"))?;
        let combined: Vec<IpAddr> = found.v4.into_iter().chain(found.v6).collect();
        resolve_non_fake_or_fallback(combined, true, || resolve_bootstrap_ips(host, timeout))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "内置代理 DNS 没有返回地址"))?
    } else {
        resolve_system_non_fake_ips(host, Duration::from_secs(5), true).await?
    };
    let mut addrs: Vec<SocketAddr> = ips.into_iter().map(|ip| SocketAddr::new(ip, port)).collect();
    addrs.sort_unstable_by_key(|addr| (addr.is_ipv4(), *addr));
    addrs.dedup();
    crate::network_policy::validated_addresses(addrs, strict)
        .map_err(|msg| io::Error::new(io::ErrorKind::PermissionDenied, msg))
}

pub(super) struct FreeTvHostResolver {
    profile: Option<Arc<Resolver>>,
    hosts: Arc<HostsConfig>,
}

impl FreeTvHostResolver {
    pub(super) fn new(profile: Option<Arc<Resolver>>, hosts: Arc<HostsConfig>) -> Self {
        Self { profile, hosts }
    }
}

#[async_trait]
impl HostResolver for FreeTvHostResolver {
    async fn lookup(
        &self,
        host: &str,
        version: IpVersion,
        initiator: Initiator,
    ) -> io::Result<LookupIps> {
        let host_ips = lookup_hosts(&self.hosts, host);
        if !host_ips.is_empty() {
            return Ok(filter_ips_for_version(host_ips, version));
        }
        let timeout = Duration::from_secs(4);
        if let Some(resolver) = &self.profile {
            if let Ok(Ok(found)) = tokio::time::timeout(
                Duration::from_millis(2500),
                resolver.lookup(host, version, initiator),
            )
            .await
            {
                let combined: Vec<IpAddr> = found.v4.into_iter().chain(found.v6).collect();
                let (non_fake, had_fake) = strip_fake_ips(combined.clone());
                if !non_fake.is_empty() {
                    return Ok(filter_ips_for_version(non_fake, version));
                }
                if had_fake {
                    let resolved = resolve_bootstrap_ips(host, timeout)
                        .await
                        .unwrap_or(combined);
                    return Ok(filter_ips_for_version(resolved, version));
                }
            }
        }
        let ips = resolve_system_non_fake_ips(host, timeout, true).await?;
        Ok(filter_ips_for_version(ips, version))
    }

    fn cached(&self, host: &str, version: IpVersion, initiator: Initiator) -> Option<io::Result<LookupIps>> {
        let host_ips = lookup_hosts(&self.hosts, host);
        if !host_ips.is_empty() {
            return Some(Ok(filter_ips_for_version(host_ips, version)));
        }
        let resolver = self.profile.as_ref()?;
        let found = resolver.cached(host, version, initiator)?.ok()?;
        let combined: Vec<IpAddr> = found.v4.into_iter().chain(found.v6).collect();
        let (non_fake, _) = strip_fake_ips(combined);
        (!non_fake.is_empty()).then(|| Ok(filter_ips_for_version(non_fake, version)))
    }
}

pub(super) struct OutboundsUpstreamTunnel {
    pub(super) outbounds: Arc<OnceLock<Weak<Outbounds>>>,
}

impl OutboundsUpstreamTunnel {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            outbounds: Arc::new(OnceLock::new()),
        })
    }

    pub(super) fn bind(&self, outbounds: &Arc<Outbounds>) {
        let _ = self.outbounds.set(Arc::downgrade(outbounds));
    }
}

impl UpstreamTunnel for OutboundsUpstreamTunnel {
    fn begin(self: Arc<Self>) -> Arc<dyn UpstreamDialer> {
        let outbounds = self.outbounds.get().and_then(Weak::upgrade);
        Arc::new(OutboundsUpstreamDialer { outbounds })
    }
}

struct OutboundsUpstreamDialer {
    outbounds: Option<Arc<Outbounds>>,
}

#[async_trait]
impl UpstreamDialer for OutboundsUpstreamDialer {
    fn knows(&self, via: &str) -> bool {
        let Some(outbounds) = &self.outbounds else {
            return false;
        };
        outbounds.node(via).is_some()
    }

    async fn connect(
        &self,
        via: &str,
        target: &Address,
        lookup: &dyn UpstreamLookup,
    ) -> io::Result<BoxStream> {
        let outbounds = self
            .outbounds
            .as_ref()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
        let flow = FlowMeta {
            dscp: 0,
            network: Network::Tcp,
            inbound: InboundInfo::new(InboundKind::Inner),
            src: SocketAddr::from(([0, 0, 0, 0], 0)),
            dst: target.clone(),
        };
        let Resolved::Route { leaf, .. } = outbounds.resolve(via, &flow, target.domain(), Touch::No)
        else {
            return Err(CoreError::UnknownNode(via.to_owned()).into());
        };
        let env = outbounds.env();
        let cx = DialCx::new(&env, Initiator::Direct, None);
        let dst = if leaf.info().kind.is_l3() && target.domain().is_some() {
            lookup.lookup(target).await?
        } else {
            target.clone()
        };
        leaf.connect(&cx, &dst).await
    }

    async fn bind_udp(&self, via: &str, target: &Address) -> io::Result<Arc<dyn PacketSession>> {
        let outbounds = self
            .outbounds
            .as_ref()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
        let flow = FlowMeta {
            dscp: 0,
            network: Network::Udp,
            inbound: InboundInfo::new(InboundKind::Inner),
            src: SocketAddr::from(([0, 0, 0, 0], 0)),
            dst: target.clone(),
        };
        let Resolved::Route { leaf, .. } = outbounds.resolve(via, &flow, target.domain(), Touch::No)
        else {
            return Err(CoreError::UnknownNode(via.to_owned()).into());
        };
        let env = outbounds.env();
        let cx = DialCx::new(&env, Initiator::Direct, None);
        leaf.associate(&cx, target).await
    }
}

struct SiteMatch(Arc<SiteSlot>);

impl DomainMatch for SiteMatch {
    fn matches(&self, domain: &str) -> bool {
        self.0.matches(domain)
    }
}

struct RuleSetDomainMatch(Arc<RuleSetHandle>, Arc<GeoStore>);

impl DomainMatch for RuleSetDomainMatch {
    fn matches(&self, domain: &str) -> bool {
        self.0.match_domain(domain, &self.1)
    }
}

struct RuleSetIpMatch(Arc<RuleSetHandle>, Arc<GeoStore>);

impl IpMatch for RuleSetIpMatch {
    fn matches(&self, ip: IpAddr) -> bool {
        self.0.match_ip(ip, &self.1)
    }
}

struct GeoIpStoreLookup(Arc<GeoStore>);

impl GeoIpLookup for GeoIpStoreLookup {
    fn country_codes(&self, ip: IpAddr) -> Vec<String> {
        self.0.country_codes(ip)
    }
}

pub(super) struct EngineRuleEnv {
    pub(super) geo: Arc<GeoStore>,
    pub(super) rule_sets: Arc<RuleSetStore>,
}

impl RuleEnv for EngineRuleEnv {
    fn geosite(&self, name: &str) -> Result<Arc<dyn DomainMatch>, RuleError> {
        self.geo
            .site_slot(name)
            .map(|slot| Arc::new(SiteMatch(slot)) as Arc<dyn DomainMatch>)
            .map_err(Into::into)
    }

    fn domain_rule_set(&self, name: &str) -> Result<Arc<dyn DomainMatch>, RuleError> {
        let handle = self
            .rule_sets
            .get(name)
            .ok_or_else(|| format!("rule-set {name} not found"))?;
        Ok(Arc::new(RuleSetDomainMatch(handle, self.geo.clone())))
    }

    fn geoip(&self) -> Result<Arc<dyn GeoIpLookup>, RuleError> {
        self.geo.ensure(GeoFile::Mmdb)?;
        Ok(Arc::new(GeoIpStoreLookup(self.geo.clone())))
    }

    fn ip_rule_set(&self, name: &str) -> Result<Arc<dyn IpMatch>, RuleError> {
        let handle = self
            .rule_sets
            .get(name)
            .ok_or_else(|| format!("not found rule-set: {name}"))?;
        if handle.declared() == Some(Behavior::Domain) {
            return Err(format!(
                "rule provider type error, expect ipcidr,actual {}",
                Behavior::Domain.name()
            )
            .into());
        }
        handle.use_for_ip();
        Ok(Arc::new(RuleSetIpMatch(handle, self.geo.clone())))
    }
}

/// Minimal HTTP/1.1 fetcher over Concord sockets (and optional `Outbounds` proxy) for
/// provider and geo-database downloads.
pub(super) struct EngineFetcher {
    sockets: Arc<dyn SocketFactory>,
    resolver: Arc<dyn HostResolver>,
    trust: Arc<TrustStore>,
    tasks: Tasks,
    outbounds: Arc<OnceLock<Weak<Outbounds>>>,
}

impl EngineFetcher {
    pub(super) fn new(
        sockets: Arc<dyn SocketFactory>,
        resolver: Arc<dyn HostResolver>,
        trust: Arc<TrustStore>,
        tasks: Tasks,
    ) -> Arc<Self> {
        Arc::new(Self {
            sockets,
            resolver,
            trust,
            tasks,
            outbounds: Arc::new(OnceLock::new()),
        })
    }

    pub(super) fn bind_outbounds(&self, outbounds: &Arc<Outbounds>) {
        let _ = self.outbounds.set(Arc::downgrade(outbounds));
    }

    async fn dial(&self, target: &Target, via_proxy: Option<&str>) -> Result<BoxStream, FetchError> {
        if let Some(via) = via_proxy.filter(|s| !s.is_empty()) {
            let outbounds = self
                .outbounds
                .get()
                .and_then(Weak::upgrade)
                .ok_or_else(|| FetchError::new(FetchErrorKind::Connection, "proxy not ready"))?;
            let flow = FlowMeta {
                dscp: 0,
                network: Network::Tcp,
                inbound: InboundInfo::new(InboundKind::Inner),
                src: SocketAddr::from(([0, 0, 0, 0], 0)),
                dst: target.address(),
            };
            let Resolved::Route { leaf, .. } =
                outbounds.resolve(via, &flow, Some(&target.host), Touch::No)
            else {
                return Err(FetchError::new(
                    FetchErrorKind::Connection,
                    format!("proxy {via} not found"),
                ));
            };
            let env = outbounds.env();
            let cx = DialCx::new(&env, Initiator::Direct, None);
            return leaf
                .connect(&cx, &target.address())
                .await
                .map_err(FetchError::from_io);
        }

        let addrs = if let Ok(ip) = target.host.parse::<IpAddr>() {
            vec![SocketAddr::new(ip, target.port)]
        } else {
            let found = self
                .resolver
                .lookup(&target.host, IpVersion::Dual, Initiator::Direct)
                .await
                .map_err(|err| FetchError::with_source(FetchErrorKind::Dns, err))?;
            found
                .v4
                .into_iter()
                .chain(found.v6)
                .map(|ip| SocketAddr::new(ip, target.port))
                .collect()
        };
        let mut last = None;
        for addr in addrs {
            match self.sockets.connect_stream(addr, &SockOpts::default()).await {
                Ok(stream) => return Ok(stream),
                Err(err) => last = Some(err),
            }
        }
        Err(FetchError::with_source(
            FetchErrorKind::Connection,
            last.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no addresses")),
        ))
    }
}

#[async_trait]
impl Fetcher for EngineFetcher {
    async fn get_into(
        &self,
        request: FetchRequest,
        sink: &mut (dyn AsyncWrite + Send + Unpin),
    ) -> Result<FetchHead, FetchError> {
        let deadline = Instant::now() + request.timeout;
        let mut url = url::Url::parse(&request.url)
            .map_err(|err| FetchError::with_source(FetchErrorKind::Other, err))?;
        let mut headers = request.headers;
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
            headers.push(("User-Agent".into(), "FreeTV/0.1".into()));
        }
        if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept")) {
            headers.push(("Accept".into(), "*/*".into()));
        }
        let gunzip = !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("accept-encoding") || k.eq_ignore_ascii_case("range"));
        if gunzip {
            headers.push(("Accept-Encoding".into(), "gzip".into()));
        }
        let tls = TlsSettings {
            trust: self.trust.clone(),
            skip_cert_verify: false,
        };
        let exchange = async {
            for _ in 0..MAX_REDIRECTS {
                let target = Target::from_url(&url)
                    .map_err(|e| FetchError::new(FetchErrorKind::Other, e.to_string()))?;
                let stream = self.dial(&target, request.via_proxy.as_deref()).await?;
                let mut conn = http_connect(stream, &target, &tls, &self.tasks)
                    .await
                    .map_err(|e| FetchError::new(FetchErrorKind::Connection, e.to_string()))?;
                let mut response = conn
                    .open(http::Method::GET, &headers, Bytes::new(), request.limit)
                    .await
                    .map_err(|e| FetchError::new(FetchErrorKind::Connection, e.to_string()))?;
                if is_redirect_status(response.status) {
                    if let Some(location) = response
                        .headers
                        .get(http::header::LOCATION)
                        .and_then(|v| v.to_str().ok())
                    {
                        let next_url = url
                            .join(location)
                            .map_err(|err| FetchError::with_source(FetchErrorKind::Other, err))?;
                        let next_target = Target::from_url(&next_url)
                            .map_err(|e| FetchError::new(FetchErrorKind::Other, e.to_string()))?;
                        if target.origin() != next_target.origin() {
                            strip_cross_origin(&mut headers, &target.origin(), &next_target.origin());
                        }
                        url = next_url;
                        continue;
                    }
                }
                let head_headers: Vec<(String, String)> = response
                    .headers
                    .iter()
                    .filter_map(|(k, v)| Some((k.to_string(), v.to_str().ok()?.to_owned())))
                    .collect();
                let is_gzip = gunzip
                    && response
                        .headers
                        .get(http::header::CONTENT_ENCODING)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| v.eq_ignore_ascii_case("gzip"));
                let mut decoder = is_gzip.then(|| MultiGzDecoder::new(Vec::new()));
                while let Some(mut piece) = response
                    .chunk()
                    .await
                    .map_err(|e| FetchError::new(FetchErrorKind::Connection, e.to_string()))?
                {
                    if let Some(dec) = &mut decoder {
                        while !piece.is_empty() {
                            let used = dec.write(&piece).map_err(FetchError::from_io)?;
                            piece.advance(used);
                            sink.write_all(dec.get_ref())
                                .await
                                .map_err(FetchError::from_io)?;
                            dec.get_mut().clear();
                        }
                    } else {
                        sink.write_all(&piece).await.map_err(FetchError::from_io)?;
                    }
                }
                if let Some(dec) = decoder {
                    let rest = dec.finish().map_err(FetchError::from_io)?;
                    sink.write_all(&rest).await.map_err(FetchError::from_io)?;
                }
                sink.flush().await.map_err(FetchError::from_io)?;
                return Ok(FetchHead {
                    status: response.status,
                    headers: head_headers,
                });
            }
            Err(FetchError::new(FetchErrorKind::Other, "too many redirects"))
        };
        tokio::time::timeout_at(deadline, exchange)
            .await
            .map_err(|_| FetchError::new(FetchErrorKind::Timeout, "download timed out"))?
    }
}

pub(super) struct RuleProviderEntry {
    pub(super) def: RuleProviderDef,
    pub(super) handle: Arc<RuleSetHandle>,
    pub(super) path: Option<PathBuf>,
}

fn behavior_of(behavior: RuleBehavior) -> Behavior {
    match behavior {
        RuleBehavior::Domain => Behavior::Domain,
        RuleBehavior::IpCidr => Behavior::IpCidr,
        RuleBehavior::Classical => Behavior::Classical,
    }
}

fn format_of(format: RuleFormat) -> Format {
    match format {
        RuleFormat::Yaml => Format::Yaml,
        RuleFormat::Text => Format::Text,
        RuleFormat::Mrs => Format::Mrs,
        RuleFormat::DomainSet => Format::DomainSet,
    }
}

pub(super) fn build_rule_providers(
    defs: Vec<RuleProviderDef>,
    store: &Arc<RuleSetStore>,
    home: &HomeDir,
) -> Result<Vec<RuleProviderEntry>, String> {
    let mut entries = Vec::with_capacity(defs.len());
    for def in defs {
        let handle = store.declare(&def.name, def.behavior.map(behavior_of));
        let path = match &def.source {
            RuleSource::File { path } => Some(
                confine_source(home, path)
                    .map_err(|err| format!("{err}: {path}"))?,
            ),
            RuleSource::Http(http) => {
                let rel = if http.path.is_empty() {
                    let digest = md5_hex(http.url.as_bytes());
                    format!("rules/{digest}")
                } else {
                    http.path.clone()
                };
                Some(
                    confine_source(home, &rel)
                        .map_err(|err| format!("{err}: {rel}"))?,
                )
            }
            RuleSource::Inline { .. } => None,
        };
        entries.push(RuleProviderEntry { def, handle, path });
    }
    Ok(entries)
}

fn md5_hex(bytes: &[u8]) -> String {
    use md5::{Digest as _, Md5};
    Md5::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) async fn load_rule_provider_initial(
    entry: &RuleProviderEntry,
    env: &CompileEnv,
    home: &Arc<HomeDir>,
    fetcher: &Arc<EngineFetcher>,
) -> Result<(), String> {
    let behavior = entry
        .def
        .behavior
        .map(behavior_of)
        .unwrap_or(Behavior::Classical);
    let format = entry.def.format.map(format_of).unwrap_or(Format::Yaml);
    match &entry.def.source {
        RuleSource::Inline { payload } => {
            let parsed = RuleSet::from_entries(behavior, payload, env);
            entry.handle.store(parsed.set);
            Ok(())
        }
        RuleSource::File { .. } => {
            let Some(path) = &entry.path else {
                return Ok(());
            };
            let bytes = home
                .read_bounded(path, DEFAULT_RESOURCE_LIMIT)
                .map_err(|err| err.to_string())?;
            let parsed = RuleSet::parse_bounded(behavior, format, &bytes, env, DEFAULT_MRS_INFLATE_LIMIT)
                .map_err(|err| err.to_string())?;
            entry.handle.store(parsed.set);
            Ok(())
        }
        RuleSource::Http(http) => {
            let Some(path) = &entry.path else {
                return Ok(());
            };
            if let Ok(bytes) = home.read_bounded(path, DEFAULT_RESOURCE_LIMIT) {
                if let Ok(parsed) =
                    RuleSet::parse_bounded(behavior, format, &bytes, env, DEFAULT_MRS_INFLATE_LIMIT)
                {
                    entry.handle.store(parsed.set);
                    return Ok(());
                }
            }
            let limit = http.limit().unwrap_or(DEFAULT_RESOURCE_LIMIT);
            let headers: Vec<(String, String)> = http
                .header
                .iter()
                .flat_map(|(k, vals)| vals.iter().map(move |v| (k.clone(), v.clone())))
                .collect();
            let req = FetchRequest {
                url: http.url.clone(),
                headers,
                via_proxy: Some(http.proxy.clone()).filter(|s| !s.is_empty()),
                limit,
                timeout: Duration::from_secs(20),
            };
            let (head, spilled) = download_spilled(fetcher.as_ref(), req, home, home.root())
                .await
                .map_err(|err| err.to_string())?;
            if !head.is_success() {
                return Err(format!("rule provider {} returned HTTP {}", entry.def.name, head.status));
            }
            let bytes = spilled.bytes_bounded(limit).map_err(|err| err.to_string())?;
            let parsed =
                RuleSet::parse_bounded(behavior, format, &bytes, env, DEFAULT_MRS_INFLATE_LIMIT)
                    .map_err(|err| err.to_string())?;
            let _ = spilled.store(home, path);
            entry.handle.store(parsed.set);
            Ok(())
        }
    }
}

pub(super) fn spawn_rule_provider_refresh(
    entries: Vec<RuleProviderEntry>,
    env: Arc<CompileEnv>,
    home: Arc<HomeDir>,
    fetcher: Arc<EngineFetcher>,
    tasks: &Tasks,
) {
    for entry in entries {
        if entry.def.interval == 0 || matches!(entry.def.source, RuleSource::Inline { .. }) {
            continue;
        }
        let interval = Duration::from_secs(u64::from(entry.def.interval));
        let env = env.clone();
        let home = home.clone();
        let fetcher = fetcher.clone();
        let stop = tasks.child_token();
        tasks.spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.tick().await;
            loop {
                tokio::select! {
                    _ = stop.cancelled() => return,
                    _ = ticker.tick() => {
                        let _ = load_rule_provider_initial(&entry, &env, &home, &fetcher).await;
                    }
                }
            }
        });
    }
}

fn geo_url(config: &GeoConfig, file: GeoFile) -> &str {
    match file {
        GeoFile::Mmdb => &config.mmdb_url,
        GeoFile::Asn => &config.asn_url,
        GeoFile::GeoSite => &config.geosite_url,
    }
}

fn geo_filename(file: GeoFile) -> &'static str {
    match file {
        GeoFile::Mmdb => "Country.mmdb",
        GeoFile::Asn => "ASN.mmdb",
        GeoFile::GeoSite => "GeoSite.dat",
    }
}

async fn download_geo_file_inner(
    file: GeoFile,
    url: &str,
    geodata_dir: &Path,
    fetcher: &EngineFetcher,
) -> Result<(), String> {
    let home = HomeDir::new(geodata_dir);
    let req = FetchRequest {
        url: url.to_owned(),
        headers: Vec::new(),
        via_proxy: None,
        limit: DEFAULT_GEO_LIMIT,
        timeout: Duration::from_secs(30),
    };
    let (head, spilled) = download_spilled(fetcher, req, &home, home.root())
        .await
        .map_err(|err| err.to_string())?;
    if !head.is_success() {
        return Err(format!("geo download HTTP {}", head.status));
    }
    let dest = geodata_dir.join(geo_filename(file));
    spilled.store(&home, &dest).map_err(|err| err.to_string())
}

async fn download_geo_file(
    file: GeoFile,
    geo_config: &GeoConfig,
    geodata_dir: &Path,
    fetcher: &EngineFetcher,
) -> Result<(), String> {
    let url = geo_url(geo_config, file);
    if url.trim().is_empty() {
        return Err("missing geo database URL".into());
    }
    let created_dir = !geodata_dir.exists();
    std::fs::create_dir_all(geodata_dir).map_err(|err| err.to_string())?;
    let result = Box::pin(download_geo_file_inner(file, url, geodata_dir, fetcher)).await;
    if result.is_err() && created_dir {
        let _ = std::fs::remove_dir(geodata_dir);
    }
    result
}

pub(super) async fn compile_route_program_with_geo(
    rules: &concord_config::rule::RuleLines,
    sub_rules: &indexmap::IndexMap<String, Vec<concord_config::rule::RuleDef>>,
    geo_store: &Arc<GeoStore>,
    rule_sets: &Arc<RuleSetStore>,
    geo_config: &GeoConfig,
    geodata_dir: &Path,
    fetcher: &EngineFetcher,
) -> Result<RouteProgram, String> {
    let mut attempted = Vec::new();
    for _ in 0..3 {
        let env = CompileEnv::new(geo_store.clone(), rule_sets.clone());
        match RouteProgram::compile_lines(rules, sub_rules, &env) {
            Ok(program) => {
                let missing: Vec<GeoFile> = program
                    .deferred_geo()
                    .iter()
                    .copied()
                    .filter(|file| !geo_store.exists(*file))
                    .collect();
                if missing.is_empty() {
                    return Ok(program);
                }
                let mut downloaded_any = false;
                let mut last_error = None;
                for file in missing {
                    if attempted.contains(&file) {
                        continue;
                    }
                    attempted.push(file);
                    match download_geo_file(file, geo_config, geodata_dir, fetcher).await {
                        Ok(()) => match geo_store.reload(file) {
                            Ok(()) => downloaded_any = true,
                            Err(reload_err) => {
                                let _ = std::fs::remove_file(geodata_dir.join(geo_filename(file)));
                                return Err(format!("missing geo database ({file}): {reload_err}"));
                            }
                        },
                        Err(err) => last_error = Some(format!("missing geo database ({file}): {err}")),
                    }
                }
                if !downloaded_any {
                    return Err(last_error.unwrap_or_else(|| "missing geo database: download failed".into()));
                }
            }
            Err(err) => {
                if let Some(missing) = err.missing_geo_file() {
                    if attempted.contains(&missing) {
                        return Err(format!("missing geo database ({missing}): download failed"));
                    }
                    attempted.push(missing);
                    if let Err(dl_err) =
                        download_geo_file(missing, geo_config, geodata_dir, fetcher).await
                    {
                        return Err(format!("missing geo database ({missing}): {dl_err}"));
                    }
                    if let Err(reload_err) = geo_store.reload(missing) {
                        let _ = std::fs::remove_file(geodata_dir.join(geo_filename(missing)));
                        return Err(format!("missing geo database ({missing}): {reload_err}"));
                    }
                    continue;
                }
                return Err(err.to_string());
            }
        }
    }
    Err("missing geo database: download failed".into())
}

fn missing_geo_in_dns(err: &concord_dns::DnsError) -> Option<GeoFile> {
    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        if let Some(GeoError::Missing { file, .. }) = cause.downcast_ref::<GeoError>() {
            return Some(*file);
        }
        source = cause.source();
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn create_profile_resolver_with_geo(
    dns_config: &DnsConfig,
    hosts: &HostsConfig,
    rule_env: Arc<dyn RuleEnv>,
    geo_store: &Arc<GeoStore>,
    geo_config: &GeoConfig,
    geodata_dir: &Path,
    fetcher: &EngineFetcher,
    trust: Arc<TrustStore>,
    sockets: Arc<dyn SocketFactory>,
    platform: Arc<NativePlatform>,
    tunnel: &Arc<OutboundsUpstreamTunnel>,
    tasks: Tasks,
) -> Result<Arc<Resolver>, String> {
    let mut attempted = Vec::new();
    for _ in 0..3 {
        match create_profile_resolver(
            dns_config,
            hosts,
            rule_env.clone(),
            trust.clone(),
            sockets.clone(),
            platform.clone(),
            tunnel,
            tasks.clone(),
        ) {
            Ok(resolver) => return Ok(resolver),
            Err(err) => {
                if let Some(missing) = missing_geo_in_dns(&err) {
                    if attempted.contains(&missing) {
                        return Err(format!("missing geo database ({missing}): download failed"));
                    }
                    attempted.push(missing);
                    if let Err(dl_err) =
                        download_geo_file(missing, geo_config, geodata_dir, fetcher).await
                    {
                        return Err(format!("missing geo database ({missing}): {dl_err}"));
                    }
                    if let Err(reload_err) = geo_store.reload(missing) {
                        let _ = std::fs::remove_file(geodata_dir.join(geo_filename(missing)));
                        return Err(format!("missing geo database ({missing}): {reload_err}"));
                    }
                    continue;
                }
                return Err(err.to_string());
            }
        }
    }
    Err("missing geo database: download failed".into())
}

#[allow(clippy::too_many_arguments)]
fn create_profile_resolver(
    dns_config: &DnsConfig,
    hosts: &HostsConfig,
    rule_env: Arc<dyn RuleEnv>,
    trust: Arc<TrustStore>,
    sockets: Arc<dyn SocketFactory>,
    platform: Arc<NativePlatform>,
    tunnel: &Arc<OutboundsUpstreamTunnel>,
    tasks: Tasks,
) -> Result<Arc<Resolver>, concord_dns::DnsError> {
    let mut cfg = dns_config.clone();
    cfg.enhanced_mode = EnhancedMode::RedirHost;
    let weak_tunnel: Weak<dyn UpstreamTunnel> =
        Arc::downgrade(tunnel) as Weak<dyn UpstreamTunnel>;
    Resolver::replacing(
        &cfg,
        hosts,
        ResolverDeps {
            sockets,
            trust,
            events: Arc::new(NullSink),
            platform,
            rules: rule_env,
            dialer: weak_tunnel,
            sock_opts: SockOpts::default(),
            ipv6: true,
            store_fake_ip: false,
            cache_entries: None,
            tasks,
            scripts: Arc::new(concord_common::scripts::ScriptSlot::default()),
            mesh: None,
            own_dialer: Weak::<NoUpstreamTunnel>::new(),
        },
        None,
        None,
    )
}

pub(super) fn build_dial_env(
    sockets: Arc<dyn SocketFactory>,
    resolver: Arc<dyn HostResolver>,
    nodes: Arc<dyn NodeDialer>,
    tcp_concurrent: bool,
    ipv6: bool,
) -> DialEnv {
    DialEnv {
        sockets,
        resolver,
        nodes,
        events: Arc::new(NullSink),
        sock_opts: SockOpts::default(),
        tcp_concurrent,
        ipv6,
        mesh: None,
    }
}
