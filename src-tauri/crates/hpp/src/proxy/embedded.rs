use super::{Builtin, ConnectAction};
use base64::{engine::general_purpose, Engine as _};
use futures_util::{stream::FuturesUnordered, StreamExt};
use meow_common::{AdapterType, MeowError, Metadata, ProxyAdapter, ProxyConn};
use meow_config::{
    proxy_provider::ProxyProvider,
    raw::{RawConfig, RawGeoDataConfig},
    Config,
};
use meow_proxy::SelectorGroup;
use meow_tunnel::{tunnel::RouteTable, Tunnel};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    error::Error,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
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
        Arc::new(SelectorGroup::new(LINK_GROUP, nodes)),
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
    members: Vec<(String, String)>,
}

pub(super) struct Engine {
    tunnel: Tunnel,
    dns: bool,
    pub(super) groups: Vec<serde_json::Value>,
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
        let mut last = MeowError::NoProxyAvailable;
        for (index, candidate) in self.candidates.iter().enumerate().skip(start) {
            let adapter = &candidate.adapter;
            if rejected(adapter.as_ref()) {
                return Err(MeowError::Proxy(
                    "destination rejected by the selected group".into(),
                ));
            }
            let deadline = if index == 0 && self.candidates.len() > 1 {
                self.deadline - Duration::from_secs(4)
            } else {
                self.deadline
            };
            let dial = self.dial_addresses(adapter.as_ref());
            match tokio::time::timeout_at(deadline, dial)
                .await
                .unwrap_or_else(|_| Err(io::Error::from(io::ErrorKind::TimedOut).into()))
            {
                Ok(conn) => {
                    *self.state.lock().unwrap() = DialState::Tunneled(index);
                    return Ok(conn);
                }
                Err(error) if retryable(&error) => {
                    self.record(&candidate.members, false);
                    last = error;
                }
                Err(error) => return Err(error),
            }
        }
        *self.state.lock().unwrap() = DialState::Failed;
        Err(last)
    }

    pub(super) fn connect_action(&self, error: &reqwest::Error) -> ConnectAction {
        if !error.is_connect() {
            return ConnectAction::Stop;
        }
        let mut state = self.state.lock().unwrap();
        match *state {
            DialState::Failed => ConnectAction::SwitchRoute,
            DialState::Tunneled(index) if error.is_timeout() || peer_closed(error) => {
                self.record(&self.candidates[index].members, false);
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
                | AdapterType::LoadBalance
        )
}

fn collect_candidates(
    adapter: Arc<dyn ProxyAdapter>,
    table: &RouteTable,
    pins: &BTreeMap<String, String>,
    choices: &Choices,
    path: &mut Vec<(String, String)>,
    candidates: &mut Vec<Candidate>,
) {
    if !selectable(adapter.as_ref()) {
        candidates.push(Candidate {
            adapter,
            members: path.clone(),
        });
        return;
    }
    let group = adapter.name();
    let Some(mut names) = table.proxies.get(group).and_then(|group| group.members()) else {
        return;
    };
    if let Some(pinned) = pins.get(group) {
        names.retain(|name| name == pinned);
    } else if adapter.adapter_type() == AdapterType::LoadBalance {
        candidates.push(Candidate {
            adapter,
            members: path.clone(),
        });
        return;
    } else {
        let preferred = choices.winners.get(group).map(|(node, _)| node.as_str());
        names.sort_by_key(|node| {
            let failed = choices
                .failed
                .get(&(group.to_owned(), node.clone()))
                .is_some_and(|(_, retry_after)| *retry_after > Instant::now());
            (failed, preferred.is_some_and(|selected| selected != node))
        });
    }
    for name in names {
        if candidates.len() == 2 || path.iter().any(|(group, _)| group == &name) {
            break;
        }
        if let Some(member) = table.proxies.get(name.as_str()) {
            path.push((group.to_owned(), name));
            collect_candidates(member.clone(), table, pins, choices, path, candidates);
            path.pop();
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

    pub(super) async fn build(profile: &Builtin) -> Result<Self, String> {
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
        let mut config = meow_config::build_config(raw, None)
            .await
            .map_err(|_| "配置包含不支持的节点或规则，请检查配置")?;
        // Meow can build an inactive GeoSite rule or DNS filter when a download fails.
        if (config.geo_needs.geosite && !meow_config::geosite_db_present(&config.geodata))
            || (config.geo_needs.mmdb && !geodata_dir.join("Country.mmdb").is_file())
        {
            return Err("未能下载配置所需的地理规则库，请检查网络后重试".into());
        }
        if let Some((links, count)) = share_links {
            install_link_group(&mut config, &links, count).await?;
            groups.push(LINK_GROUP.into());
        }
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
        tunnel.set_mode(config.general.mode);
        tunnel.set_resolver(config.dns.resolver, dns_enabled);
        tunnel.set_dns_outbound_cell(config.provider_dns_cell);
        tunnel.update_routing(
            config.proxies,
            config.rules,
            config.sub_rules,
            config.dialer_registry,
        );
        Ok(Self {
            tunnel,
            dns: dns_enabled,
            groups,
            ingress: Default::default(),
            choices: Default::default(),
        })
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
            let mut candidates = Vec::with_capacity(2);
            collect_candidates(
                selected.adapter,
                &selected.route,
                &profile.nodes,
                &choices,
                &mut Vec::new(),
                &mut candidates,
            );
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
