use base64::{engine::general_purpose, Engine as _};
use concord_config::{
    raw::{parse_raw_with_key, RawConfig},
    rule::{parse_rule, Cond, RuleLines},
    share_link::decode_link,
    Map,
};
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt::Write as _,
    net::{IpAddr, SocketAddr},
};

pub(super) const LINK_GROUP: &str = "GLOBAL";
pub(super) const DEFAULT_PROXY_TEST_URL: &str = "https://cp.cloudflare.com/generate_204";
pub(super) const DEFAULT_DNS_BOOTSTRAP: [&str; 4] = [
    "https://223.5.5.5/dns-query#h3=false",
    "https://1.12.12.12/dns-query#h3=false",
    "https://1.1.1.1/dns-query#h3=false",
    "https://8.8.8.8/dns-query#h3=false",
];

const RESERVED_ADAPTER_NAMES: [&str; 7] = [
    "DIRECT",
    "GLOBAL",
    "REJECT",
    "REJECT-DROP",
    "PASS",
    "PASS-RULE",
    "COMPATIBLE",
];

const STRIPPED_GENERAL_KEYS: &[&str] = &[
    "port",
    "socks-port",
    "mixed-port",
    "tproxy-port",
    "redir-port",
    "tproxy-sni",
    "listeners",
    "allow-lan",
    "allow-inbound-loopback",
    "disallow-inbound-private",
    "bind-address",
    "authentication",
    "skip-auth-prefixes",
    "lan-allowed-ips",
    "lan-disallowed-ips",
    "max-connections",
    "tcp-keepalive",
    "tcp-keepalive-idle",
    "tcp-keepalive-interval",
    "tcp-keepalive-probes",
    "external-controller",
    "external-controller-tls",
    "external-controller-unix",
    "external-controller-pipe",
    "external-controller-cors",
    "external-ui",
    "external-ui-name",
    "external-ui-url",
    "secret",
    "interface-name",
    "routing-mark",
    "find-process-mode",
];

pub(super) type HedgeOptions = BTreeMap<String, (bool, Option<u64>)>;

pub(super) struct PreprocessedMeta {
    pub(super) strict: bool,
    pub(super) dns_enabled: bool,
    pub(super) group_order: Vec<String>,
    pub(super) auto_groups: HashSet<String>,
    pub(super) hedge_options: HedgeOptions,
    pub(super) explicit_group_urls: HashMap<String, (String, Option<String>)>,
}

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

pub(super) fn deduplicate_share_link_names(links: &str) -> String {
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
                if let Ok(mut json) = serde_json::from_str::<Value>(&decoded) {
                    if let Some(obj) = json.as_object_mut() {
                        let str_field = |key: &str| match obj.get(key) {
                            Some(Value::String(s)) => s.clone(),
                            Some(Value::Number(n)) => n.to_string(),
                            Some(Value::Bool(b)) => b.to_string(),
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
                            obj.insert("ps".to_owned(), Value::String(unique));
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

pub(super) fn parse_raw_input(contents: &str) -> Result<(RawConfig, bool), String> {
    if let Ok(raw) = parse_raw_with_key(contents.as_bytes(), None) {
        return Ok((raw, false));
    }
    let links = share_link_input(contents)
        .ok_or("无法读取代理配置，请选择 Clash/Mihomo YAML 或节点链接列表")?;
    let deduplicated = deduplicate_share_link_names(&links);
    let mut proxies = Vec::new();
    let mut names = Vec::new();
    let mut seen: HashSet<String> = RESERVED_ADAPTER_NAMES.into_iter().map(str::to_owned).collect();
    for line in deduplicated.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        for mut map in decode_link(line) {
            let raw_name = map
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("node")
                .to_owned();
            let (unique, changed) = allocate_unique_name(&raw_name, &mut seen);
            if changed {
                map.insert("name".into(), Value::String(unique.clone()));
            }
            names.push(Value::String(unique));
            proxies.push(map);
        }
    }
    if proxies.is_empty() {
        return Err("节点列表没有当前内核可读取的有效节点".into());
    }
    let mut raw = RawConfig::default();
    raw.general_mut().insert("mode".into(), json!("global"));
    raw.proxies = proxies;
    let mut group = Map::new();
    group.insert("name".into(), Value::String(LINK_GROUP.into()));
    group.insert("type".into(), Value::String("auto".into()));
    group.insert("proxies".into(), Value::Array(names));
    raw.proxy_groups.push(group);
    Ok((raw, true))
}

fn collect_proxy_names(raw: &RawConfig) -> Vec<String> {
    raw.proxies
        .iter()
        .filter_map(|node| node.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

fn collect_adapter_names(raw: &RawConfig) -> BTreeSet<String> {
    let mut adapters: BTreeSet<String> = RESERVED_ADAPTER_NAMES
        .into_iter()
        .map(str::to_owned)
        .collect();
    for node in &raw.proxies {
        if let Some(name) = node.get("name").and_then(Value::as_str) {
            adapters.insert(name.to_owned());
        }
    }
    for group in &raw.proxy_groups {
        if let Some(name) = group.get("name").and_then(Value::as_str) {
            adapters.insert(name.to_owned());
        }
    }
    adapters
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            pi += 1;
            star_ti = ti;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn expand_wildcards(entries: Vec<Value>, proxy_names: &[String], group_names: &[String]) -> Vec<Value> {
    let mut out = Vec::with_capacity(entries.len());
    let mut seen = HashSet::new();
    for item in entries {
        let Some(text) = item.as_str() else {
            out.push(item);
            continue;
        };
        if !text.contains('*') && !text.contains('?') {
            if seen.insert(text.to_owned()) {
                out.push(item);
            }
            continue;
        }
        let mut matched = false;
        for candidate in proxy_names.iter().chain(group_names.iter()) {
            if glob_match(text, candidate) {
                matched = true;
                if seen.insert(candidate.clone()) {
                    out.push(Value::String(candidate.clone()));
                }
            }
        }
        if !matched && seen.insert(text.to_owned()) {
            out.push(item);
        }
    }
    out
}

fn normalize_hysteria_rate(text: &str) -> String {
    let trimmed = text.trim();
    let digits_len = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return trimmed.to_owned();
    }
    let (digits, rest) = trimmed.split_at(digits_len);
    let unit = rest.trim();
    let bytes = unit.as_bytes();
    if bytes.len() == 4
        && matches!(bytes[0].to_ascii_uppercase(), b'K' | b'M' | b'G' | b'T')
        && bytes[1].eq_ignore_ascii_case(&b'b')
        && bytes[2].eq_ignore_ascii_case(&b'p')
        && bytes[3].eq_ignore_ascii_case(&b's')
    {
        return format!(
            "{digits} {}{}ps",
            bytes[0].to_ascii_uppercase() as char,
            bytes[1] as char
        );
    }
    if bytes.len() == 3
        && bytes[0].eq_ignore_ascii_case(&b'b')
        && bytes[1].eq_ignore_ascii_case(&b'p')
        && bytes[2].eq_ignore_ascii_case(&b's')
    {
        return format!("{digits} {}ps", bytes[0] as char);
    }
    trimmed.to_owned()
}

pub(super) fn sanitize_raw_config(raw: &mut RawConfig, _has_share_links: bool) -> PreprocessedMeta {
    let strict = raw
        .extra
        .remove("strict")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    // Remove FreeTV/mihomo extension keys ignored by Concord.
    raw.extra.remove("flclash-require-provider-payloads");
    let global_client_fingerprint = raw
        .extra
        .remove("global-client-fingerprint")
        .and_then(|v| v.as_str().map(str::trim).map(str::to_owned))
        .filter(|s| !s.is_empty());
    if let Some(Value::Object(geodata)) = raw.extra.remove("geodata") {
        if let Some(Value::Object(urls)) = geodata.get("url") {
            for key in ["mmdb", "asn", "geosite"] {
                let already_set = raw
                    .geox_url
                    .get(key)
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                if !already_set {
                    if let Some(url) = urls
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        raw.geox_url.insert(key.into(), Value::String(url.to_owned()));
                    }
                }
            }
        }
    }

    let general = raw.general_mut();
    for key in STRIPPED_GENERAL_KEYS {
        general.remove(*key);
    }
    raw.tun_mut().insert("enable".into(), Value::Bool(false));
    raw.ntp_mut().insert("enable".into(), Value::Bool(false));
    raw.mesh.clear();
    raw.mitm.insert("enable".into(), Value::Bool(false));
    raw.profile.insert("store-selected".into(), Value::Bool(false));
    raw.profile.insert("store-fake-ip".into(), Value::Bool(false));

    for node in &mut raw.proxies {
        node.remove("interface-name");
        node.remove("routing-mark");
        let node_type = node
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        if let Some(ref fp) = global_client_fingerprint {
            let supports_fp = matches!(
                node_type.as_deref(),
                Some(
                    "vmess"
                        | "vless"
                        | "trojan"
                        | "hysteria"
                        | "hysteria2"
                        | "tuic"
                        | "anytls"
                        | "ss"
                        | "snell"
                        | "gost-relay"
                        | "naive"
                )
            );
            let has_fp = node
                .get("client-fingerprint")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if supports_fp && !has_fp {
                node.insert("client-fingerprint".into(), Value::String(fp.clone()));
            }
        }
        if matches!(node_type.as_deref(), Some("hysteria" | "hysteria2")) {
            for field in ["up", "down"] {
                if let Some(Value::String(rate)) = node.get_mut(field) {
                    *rate = normalize_hysteria_rate(rate);
                }
            }
        }
    }
    for provider in raw.proxy_providers.values_mut() {
        if let Some(Value::Object(override_map)) = provider.get_mut("override") {
            override_map.remove("interface-name");
            override_map.remove("routing-mark");
        }
    }

    let proxy_names = collect_proxy_names(raw);
    let group_order: Vec<String> = raw
        .proxy_groups
        .iter()
        .filter_map(|g| g.get("name").and_then(Value::as_str).map(str::to_owned))
        .collect();
    let adapters = collect_adapter_names(raw);
    let domain_rule_providers: BTreeSet<String> = raw
        .rule_providers
        .iter()
        .filter(|(_, map)| {
            !map.get("behavior")
                .and_then(Value::as_str)
                .is_some_and(|b| b.eq_ignore_ascii_case("ipcidr"))
        })
        .map(|(name, _)| name.clone())
        .collect();

    let mut auto_groups = HashSet::new();
    let mut hedge_options = HedgeOptions::new();
    let mut explicit_group_urls = HashMap::new();

    for group in &mut raw.proxy_groups {
        group.remove("interface-name");
        group.remove("routing-mark");
        group.remove("chain-url");
        let hedge_dial = group.remove("hedge-dial").and_then(|v| v.as_bool());
        let hedge_delay_ms = group.remove("hedge-delay-ms").and_then(|v| v.as_u64());
        let Some(name) = group.get("name").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        if let Some(Value::Array(items)) = group.remove("proxies") {
            let expanded = expand_wildcards(items, &proxy_names, &group_order);
            group.insert("proxies".into(), Value::Array(expanded));
        }
        let raw_type = group
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_auto = raw_type == "auto";
        if is_auto {
            auto_groups.insert(name.clone());
            hedge_options.insert(name.clone(), (hedge_dial.unwrap_or(true), hedge_delay_ms));
            group.insert("type".into(), Value::String("url-test".into()));
        } else if matches!(raw_type.as_str(), "url-test" | "fallback") {
            hedge_options.insert(name.clone(), (hedge_dial.unwrap_or(false), hedge_delay_ms));
        }
        let checks_members = is_auto
            || matches!(
                raw_type.as_str(),
                "url-test" | "fallback" | "load-balance" | "smart"
            );
        if checks_members {
            let explicit_url = group
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|u| !u.is_empty())
                .map(str::to_owned);
            let expected = group
                .get("expected-status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(url) = explicit_url {
                explicit_group_urls.insert(name.clone(), (url, expected));
            } else {
                group.insert("url".into(), Value::String(DEFAULT_PROXY_TEST_URL.into()));
                if expected.is_some() {
                    explicit_group_urls
                        .insert(name.clone(), (DEFAULT_PROXY_TEST_URL.into(), expected));
                }
            }
            if !group.contains_key("lazy") {
                group.insert("lazy".into(), Value::Bool(true));
            }
        }
    }

    let dns_enabled = raw
        .dns()
        .get("enable")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    normalize_dns(raw.dns_mut(), &adapters, &domain_rule_providers);

    if !strict {
        let sub_rule_names: BTreeSet<String> = raw.sub_rules.keys().cloned().collect();
        let rule_provider_names: BTreeSet<String> = raw.rule_providers.keys().cloned().collect();
        raw.rules = normalize_rule_lines(
            &raw.rules,
            &adapters,
            &sub_rule_names,
            &rule_provider_names,
        );
        let mut normalized_subs = indexmap::IndexMap::with_capacity(raw.sub_rules.len());
        for (sub_name, lines) in std::mem::take(&mut raw.sub_rules) {
            let mut next = Vec::with_capacity(lines.len());
            for line in lines {
                if let Some(clean) = normalize_single_rule(
                    &line,
                    &adapters,
                    &sub_rule_names,
                    &rule_provider_names,
                ) {
                    next.push(clean);
                }
            }
            normalized_subs.insert(sub_name, next);
        }
        raw.sub_rules = normalized_subs;
    } else {
        raw.rules = strip_leading_dots_in_rule_lines(&raw.rules);
    }

    PreprocessedMeta {
        strict,
        dns_enabled,
        group_order,
        auto_groups,
        hedge_options,
        explicit_group_urls,
    }
}

fn strip_domain_suffix_leading_dot(line: &str) -> Cow<'_, str> {
    let mut parts = line.splitn(4, ',');
    let Some(kind) = parts.next() else {
        return Cow::Borrowed(line);
    };
    if !kind.trim().eq_ignore_ascii_case("DOMAIN-SUFFIX") {
        return Cow::Borrowed(line);
    }
    let Some(payload) = parts.next() else {
        return Cow::Borrowed(line);
    };
    let trimmed_payload = payload.trim();
    if let Some(stripped) = trimmed_payload.strip_prefix('.') {
        if !stripped.is_empty() {
            let mut out = String::with_capacity(line.len());
            out.push_str(kind.trim());
            out.push(',');
            out.push_str(stripped);
            if let Some(rest) = parts.next() {
                out.push(',');
                out.push_str(rest);
                if let Some(tail) = parts.next() {
                    out.push(',');
                    out.push_str(tail);
                }
            }
            return Cow::Owned(out);
        }
    }
    Cow::Borrowed(line)
}

fn strip_leading_dots_in_rule_lines(lines: &RuleLines) -> RuleLines {
    let mut out = RuleLines::default();
    for line in lines.iter() {
        out.push(&strip_domain_suffix_leading_dot(line));
    }
    out
}

fn cond_rule_sets_valid(cond: &Cond, rule_providers: &BTreeSet<String>) -> bool {
    match cond {
        Cond::RuleSet(name) => rule_providers.contains(name),
        Cond::And(items) | Cond::Or(items) => items
            .iter()
            .all(|item| cond_rule_sets_valid(item, rule_providers)),
        Cond::Not(inner) | Cond::SubRule(inner) | Cond::Flagged { cond: inner, .. } => {
            cond_rule_sets_valid(inner, rule_providers)
        }
        _ => true,
    }
}

fn normalize_single_rule(
    line: &str,
    adapters: &BTreeSet<String>,
    sub_rules: &BTreeSet<String>,
    rule_providers: &BTreeSet<String>,
) -> Option<String> {
    let normalized = strip_domain_suffix_leading_dot(line);
    let parsed = parse_rule(&normalized).ok()?;
    if !cond_rule_sets_valid(&parsed.cond, rule_providers) {
        return None;
    }
    if matches!(parsed.cond, Cond::SubRule(_)) {
        if !sub_rules.contains(&parsed.target) && !adapters.contains(&parsed.target) {
            return None;
        }
    } else if !adapters.contains(&parsed.target) {
        return None;
    }
    Some(normalized.into_owned())
}

fn normalize_rule_lines(
    lines: &RuleLines,
    adapters: &BTreeSet<String>,
    sub_rules: &BTreeSet<String>,
    rule_providers: &BTreeSet<String>,
) -> RuleLines {
    let mut out = RuleLines::default();
    for line in lines.iter() {
        if let Some(clean) = normalize_single_rule(line, adapters, sub_rules, rule_providers) {
            out.push(&clean);
        }
    }
    out
}

pub(super) fn normalize_dns(
    dns: &mut Map,
    adapters: &BTreeSet<String>,
    domain_rule_providers: &BTreeSet<String>,
) {
    let enabled = dns.get("enable").and_then(Value::as_bool).unwrap_or(false);
    let prefer_h3 = dns
        .get("prefer-h3")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    dns.remove("listen");
    dns.remove("nftset");
    dns.insert("enhanced-mode".into(), Value::String("redir-host".into()));
    dns.insert("store-fake-ip".into(), Value::Bool(false));

    let default_list = match dns.remove("default-nameserver") {
        Some(Value::Array(items)) => {
            let mut list: Vec<String> = items
                .into_iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .map(|s| normalize_dns_url(&s, adapters, true, prefer_h3))
                .filter(|s| nameserver_is_ip_literal(s))
                .collect();
            if list.is_empty() && enabled {
                list = DEFAULT_DNS_BOOTSTRAP
                    .iter()
                    .map(|s| (*s).to_owned())
                    .collect();
            }
            list
        }
        _ if enabled => DEFAULT_DNS_BOOTSTRAP
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
        _ => Vec::new(),
    };
    if !default_list.is_empty() {
        dns.insert(
            "default-nameserver".into(),
            Value::Array(default_list.iter().cloned().map(Value::String).collect()),
        );
    }

    for key in [
        "nameserver",
        "fallback",
        "proxy-server-nameserver",
        "direct-nameserver",
    ] {
        if let Some(Value::Array(items)) = dns.remove(key) {
            let normalized: Vec<Value> = items
                .into_iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .map(|s| Value::String(normalize_dns_url(&s, adapters, false, prefer_h3)))
                .collect();
            if !normalized.is_empty() {
                dns.insert(key.into(), Value::Array(normalized));
            }
        }
    }

    let respect_rules = dns
        .get("respect-rules")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if enabled && respect_rules && !dns.contains_key("proxy-server-nameserver") && !default_list.is_empty() {
        dns.insert(
            "proxy-server-nameserver".into(),
            Value::Array(default_list.into_iter().map(Value::String).collect()),
        );
    }

    for policy_key in ["nameserver-policy", "proxy-server-nameserver-policy"] {
        if let Some(Value::Object(policy)) = dns.remove(policy_key) {
            let mut next = Map::new();
            for (k, v) in policy {
                let Some(filtered_key) = filter_policy_key(&k, domain_rule_providers) else {
                    continue;
                };
                let mapped = match v {
                    Value::String(url) => {
                        Value::String(normalize_dns_url(&url, adapters, false, prefer_h3))
                    }
                    Value::Array(urls) => Value::Array(
                        urls.into_iter()
                            .filter_map(|item| item.as_str().map(str::to_owned))
                            .map(|url| {
                                Value::String(normalize_dns_url(&url, adapters, false, prefer_h3))
                            })
                            .collect(),
                    ),
                    other => other,
                };
                next.insert(filtered_key, mapped);
            }
            if !next.is_empty() {
                dns.insert(policy_key.into(), Value::Object(next));
            }
        }
    }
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
    let is_https = has_ascii_prefix_ignore_case(trimmed, "https://");
    let is_quic = has_ascii_prefix_ignore_case(trimmed, "quic://");
    let is_encrypted = is_https || has_ascii_prefix_ignore_case(trimmed, "tls://") || is_quic;

    let (base, opt_frag) = match trimmed.split_once('#') {
        Some((head, frag)) => (head.trim(), Some(frag)),
        None => (trimmed, None),
    };
    let Some(frag) = opt_frag else {
        return base.to_owned();
    };
    let mut proxy: Option<String> = None;
    let mut params: Vec<String> = Vec::new();
    for part in frag.split('&') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((k, v)) = part.split_once('=') {
            let k = k.trim();
            let v = v.trim();
            if k.eq_ignore_ascii_case("h3") {
                if let Some(norm) = normalize_h3_value(v) {
                    params.push(format!("h3={norm}"));
                }
            } else if k.eq_ignore_ascii_case("proxy") {
                if !is_default && adapters.contains(v) && proxy.is_none() {
                    proxy = Some(v.to_owned());
                }
            } else if !v.is_empty() {
                params.push(format!("{k}={v}"));
            }
        } else if !is_default && adapters.contains(part) && proxy.is_none() {
            proxy = Some(part.to_owned());
        }
    }

    if is_quic && proxy.is_some() && !nameserver_is_ip_literal(base) {
        proxy = None;
    }
    let proxied_hostname = is_https && proxy.is_some() && !nameserver_is_ip_literal(base);
    if proxied_hostname {
        params.retain(|p| !p.starts_with("h3=true") && !p.starts_with("h3=prefer"));
        if prefer_h3 && !params.iter().any(|p| p.starts_with("h3=")) {
            params.push("h3=false".to_owned());
        }
    }

    let mut out = base.to_owned();
    let mut parts = Vec::new();
    if let Some(p) = proxy {
        parts.push(percent_encode_proxy_name(&p));
    }
    if is_encrypted || !params.is_empty() {
        parts.extend(params);
    }
    if !parts.is_empty() {
        out.push('#');
        out.push_str(&parts.join("&"));
    }
    out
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

pub(super) fn percent_encode_proxy_name(name: &str) -> String {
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

pub(super) fn is_exempt_kind(kind: concord_common::OutboundKind) -> bool {
    use concord_common::OutboundKind;
    matches!(
        kind,
        OutboundKind::Direct
            | OutboundKind::Compatible
            | OutboundKind::Reject
            | OutboundKind::RejectDrop
            | OutboundKind::Pass
            | OutboundKind::PassRule
    )
}

pub(super) fn describe_build_error(error: &(impl std::fmt::Display + ?Sized)) -> &'static str {
    let message = format!("{error:#}").to_ascii_lowercase();
    if message.contains("escapes the home directory")
        || message.contains("outside the home directory")
        || message.contains("crosses a symlink")
        || message.contains("keeps etags")
        || message.contains("escapes the provider directory")
    {
        "配置中的 provider 路径超出应用私有目录，请检查配置"
    } else if message.contains("missing geo database")
        || message.contains("geo download")
        || message.contains("地理规则库")
        || message.contains("can't find mmdb")
        || message.contains("can't find asn")
        || message.contains("can't find geosite")
        || message.contains("mmdb invalid")
        || message.contains("asn.mmdb invalid")
        || message.contains("geosite.dat invalid")
        || message.contains("failed to load geoip")
        || message.contains("failed to load geolite2-asn")
        || message.contains("requires a loaded geosite")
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
    } else if message.contains("not supported by this core")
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

pub(super) fn redact_summary(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(160));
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
    for c in raw.chars() {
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

pub(super) fn log_redacted_build_error(category: &str, error: &(impl std::fmt::Display + ?Sized)) {
    let summary = redact_summary(&format!("{error:#}"));
    tracing::warn!(category, summary = %summary, "builtin proxy config build failed");
}
