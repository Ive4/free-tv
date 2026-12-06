use super::Builtin;
use futures_util::{stream::FuturesUnordered, StreamExt};
use meow_common::{AdapterType, MeowError, Metadata, ProxyAdapter, ProxyConn};
use meow_config::raw::RawConfig;
use meow_tunnel::{tunnel::RouteTable, Tunnel};
use std::{
    collections::BTreeMap,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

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

pub(super) struct Dial {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) cancel: CancellationToken,
    candidates: Vec<Candidate>,
    addresses: Vec<SocketAddr>,
    choices: Arc<Mutex<Choices>>,
    sequence: u64,
    receipt: super::DialReceipt,
    profile: String,
}

impl Dial {
    pub(super) async fn connect(&self) -> Result<Box<dyn ProxyConn>, MeowError> {
        let stop = Instant::now() + Duration::from_secs(8);
        let mut last = MeowError::NoProxyAvailable;
        for (index, candidate) in self.candidates.iter().enumerate() {
            let adapter = &candidate.adapter;
            if rejected(adapter.as_ref()) {
                return Err(MeowError::Proxy(
                    "destination rejected by the selected group".into(),
                ));
            }
            let deadline = if index == 0 && self.candidates.len() > 1 {
                stop - Duration::from_secs(4)
            } else {
                stop
            };
            let dial = self.dial_addresses(adapter.as_ref());
            match tokio::time::timeout_at(deadline, dial)
                .await
                .unwrap_or_else(|_| Err(io::Error::from(io::ErrorKind::TimedOut).into()))
            {
                Ok(conn) => {
                    self.record(&candidate.members, true);
                    let identity = if !adapter.has_configured_dialer()
                        && !matches!(
                            adapter.adapter_type(),
                            AdapterType::Selector
                                | AdapterType::Fallback
                                | AdapterType::UrlTest
                                | AdapterType::LoadBalance
                                | AdapterType::Relay
                        ) {
                        Some(if adapter.adapter_type() == AdapterType::Direct {
                            "direct".into()
                        } else {
                            format!("builtin:{}:{}", self.profile, adapter.name())
                        })
                    } else {
                        None
                    };
                    *self.receipt.lock().unwrap() = super::DialOutcome::Connected(identity);
                    return Ok(conn);
                }
                Err(error) if retryable(&error) => {
                    self.record(&candidate.members, false);
                    last = error;
                }
                Err(error) => return Err(error),
            }
        }
        *self.receipt.lock().unwrap() = super::DialOutcome::Failed;
        Err(last)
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

impl Engine {
    pub(super) fn revision(&self) -> u64 {
        self.choices.lock().unwrap().revision
    }

    pub(super) async fn build(profile: &Builtin) -> Result<Self, String> {
        let raw = meow_config::parse_raw_yaml(&profile.yaml)
            .map_err(|_| "无法读取 Clash/Mihomo YAML 配置")?;
        if raw.proxy_providers.as_ref().is_some_and(|v| !v.is_empty())
            || raw.rule_providers.as_ref().is_some_and(|v| !v.is_empty())
        {
            return Err("请导入节点和规则均在文件内的 YAML，内置代理不读取外部 provider".into());
        }
        let needs_geo = |rule: &String| {
            rule.split(',').any(|token| {
                matches!(
                    token
                        .trim_matches(|c: char| c.is_whitespace() || c == '(' || c == ')')
                        .to_ascii_uppercase()
                        .as_str(),
                    "GEOIP" | "SRC-GEOIP" | "GEOSITE" | "IP-ASN" | "SRC-IP-ASN"
                )
            })
        };
        if raw.rules.iter().flatten().any(needs_geo)
            || raw
                .sub_rules
                .iter()
                .flat_map(|rules| rules.values().flatten())
                .any(needs_geo)
        {
            return Err("该配置依赖外部地理规则库，请导入自包含的规则".into());
        }
        let dns_enabled = raw.dns.as_ref().and_then(|dns| dns.enable).unwrap_or(false);
        if let Some(dns) = raw.dns.as_ref().filter(|_| dns_enabled) {
            let geodata_policy = dns
                .nameserver_policy
                .iter()
                .chain(&dns.proxy_server_nameserver_policy)
                .flat_map(|policy| policy.keys().map(String::as_str))
                .chain(
                    dns.response_rules
                        .iter()
                        .flatten()
                        .map(|rule| rule.matcher.as_str()),
                )
                .flat_map(|key| key.split(','))
                .any(|key| key.trim().to_ascii_lowercase().starts_with("geosite:"));
            let geoip_fallback = dns
                .fallback
                .as_ref()
                .is_some_and(|servers| !servers.is_empty())
                && dns
                    .fallback_filter
                    .as_ref()
                    .and_then(|filter| filter.geoip)
                    .unwrap_or(true);
            if geodata_policy || geoip_fallback {
                return Err("DNS 配置依赖外部地理规则库，请导入自包含的规则".into());
            }
        }
        let dns = raw.dns.map(|mut dns| {
            dns.listen = None;
            dns.nftset = None;
            dns.enhanced_mode = Some("redir-host".into());
            dns.store_fake_ip = Some(false);
            dns
        });
        let groups = raw
            .proxy_groups
            .as_ref()
            .into_iter()
            .flatten()
            .map(|group| group.name.clone())
            .collect::<Vec<_>>();
        let mut raw = RawConfig {
            mode: raw.mode,
            strict: Some(true),
            ipv6: raw.ipv6,
            proxies: raw.proxies,
            proxy_groups: raw.proxy_groups,
            rules: raw.rules,
            sub_rules: raw.sub_rules,
            dns,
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
        let config = meow_config::build_config(raw, None)
            .await
            .map_err(|_| "配置包含不支持的节点或规则，请检查配置")?;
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
    ) -> Result<(reqwest::ClientBuilder, super::DialReceipt), String> {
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
        let receipt = super::DialReceipt::default();
        let dial = Dial {
            host: host.to_owned(),
            port: first.port(),
            cancel: CancellationToken::new(),
            candidates,
            addresses: matching_addresses,
            choices: self.choices.clone(),
            sequence,
            receipt: receipt.clone(),
            profile: profile.id.clone(),
        };
        let ingress = self
            .ingress
            .get_or_try_init(|| async { super::ingress::Ingress::bind().await.map(Arc::new) })
            .await?;
        Ok((ingress.configure(builder, Arc::new(dial))?, receipt))
    }
}
