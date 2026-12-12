use crate::{
    kazumi,
    manager::{endpoints, PluginOrigin},
    media::image,
    model, network, runtime, tvbox, PluginError, PluginInfo, PluginManager, Result,
};
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    sync::Mutex,
};
use url::Url;

const MAX_RULES: usize = 16;
const MAX_PROMPT_SOURCE_BYTES: usize = 64 * 1024;
const MAX_OUTCOMES: usize = 32;
const MAX_SAMPLES: usize = 5;

fn default_true() -> bool {
    true
}

fn default_pkcs7() -> String {
    "pkcs7".to_owned()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageAesOverride {
    pub key: String,
    pub iv: String,
    #[serde(default = "default_pkcs7")]
    pub padding: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageRepairRule {
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub host_pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aes_cbc: Option<ImageAesOverride>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub strip_referer: bool,
    #[serde(default = "default_true")]
    pub fallback_original: bool,
}

fn valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn normalize_host_pattern(raw: &str) -> Result<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed == "*" {
        return Ok(trimmed);
    }
    if let Some(domain) = trimmed.strip_prefix("*.") {
        if !valid_hostname(domain) {
            return Err(PluginError::invalid("图片规则域名通配符格式无效"));
        }
        return Ok(trimmed);
    }
    if !valid_hostname(&trimmed) {
        return Err(PluginError::invalid("图片规则域名格式无效"));
    }
    Ok(trimmed)
}

pub(crate) fn validate_image_rules(
    rules: &[ImageRepairRule],
    allow_http: bool,
    strict: bool,
) -> Result<Vec<ImageRepairRule>> {
    if rules.len() > MAX_RULES {
        return Err(PluginError::invalid("图片修复规则数量不能超过 16 条"));
    }
    let mut out = Vec::with_capacity(rules.len());
    let mut seen_ids = BTreeSet::new();
    for raw in rules {
        let mut rule = raw.clone();
        rule.id = rule.id.trim().to_owned();
        if rule.id.is_empty() || !seen_ids.insert(rule.id.clone()) {
            rule.id = uuid::Uuid::new_v4().to_string();
            seen_ids.insert(rule.id.clone());
        }
        rule.host_pattern = normalize_host_pattern(&rule.host_pattern)?;
        rule.rewrite_host = match rule.rewrite_host.as_deref().map(str::trim) {
            Some(host) if !host.is_empty() => {
                let candidate = if host.contains("://") {
                    host.to_owned()
                } else {
                    format!("https://{host}")
                };
                Some(endpoints::validate_site_origin(
                    &candidate, allow_http, strict,
                )?)
            }
            _ => None,
        };
        if let Some(aes) = rule.aes_cbc.as_mut() {
            aes.key = aes.key.trim().to_owned();
            aes.iv = aes.iv.trim().to_owned();
            aes.padding = aes.padding.trim().to_ascii_lowercase();
            if aes.padding.is_empty() {
                aes.padding = "pkcs7".to_owned();
            }
            if !matches!(aes.padding.as_str(), "pkcs7" | "none") {
                return Err(PluginError::invalid("图片 AES padding 必须为 pkcs7 或 none"));
            }
            let key = base64::engine::general_purpose::STANDARD
                .decode(&aes.key)
                .map_err(|_| PluginError::invalid("图片 AES key 需要合法的 Base64"))?;
            if !matches!(key.len(), 16 | 24 | 32) {
                return Err(PluginError::invalid("图片 AES key 解码后长度必须为 16/24/32 字节"));
            }
            let iv = base64::engine::general_purpose::STANDARD
                .decode(&aes.iv)
                .map_err(|_| PluginError::invalid("图片 AES iv 需要合法的 Base64"))?;
            if iv.len() != 16 {
                return Err(PluginError::invalid("图片 AES iv 解码后长度必须为 16 字节"));
            }
        }
        let mut clean_headers = BTreeMap::new();
        for (k, v) in &rule.headers {
            let key = k.trim();
            if key.is_empty() {
                continue;
            }
            if key.eq_ignore_ascii_case("cookie") || key.eq_ignore_ascii_case("authorization") {
                return Err(PluginError::invalid(
                    "图片规则不允许设置 Cookie 或 Authorization",
                ));
            }
            clean_headers.insert(key.to_owned(), v.trim().to_owned());
        }
        if !clean_headers.is_empty() {
            network::headers(&json!(clean_headers))?;
        }
        rule.headers = clean_headers;
        if rule.rewrite_host.is_none()
            && rule.aes_cbc.is_none()
            && rule.headers.is_empty()
            && !rule.strip_referer
        {
            return Err(PluginError::invalid(
                "每条图片修复规则至少需要设置域名替换、AES 解密或请求头规则之一",
            ));
        }
        out.push(rule);
    }
    Ok(out)
}

pub(crate) fn match_host(pattern: &str, host: &str) -> bool {
    let host = host.trim().to_ascii_lowercase();
    if pattern == "*" {
        return true;
    }
    if let Some(domain) = pattern.strip_prefix("*.") {
        return host == domain
            || (host.len() > domain.len() + 1 && host.ends_with(&format!(".{domain}")));
    }
    host == pattern.to_ascii_lowercase()
}

fn rewrite_origin(raw_url: &str, target_origin: &str) -> Option<String> {
    let parsed = Url::parse(raw_url).ok()?;
    let target = Url::parse(target_origin).ok()?;
    let scheme_end = raw_url.find("://")? + 3;
    let after_scheme = &raw_url[scheme_end..];
    let path_start = after_scheme
        .find(['/', '?', '#'])
        .map_or(raw_url.len(), |idx| scheme_end + idx);
    let _ = (parsed, target.host_str()?);
    Some(format!(
        "{}{}",
        target.origin().ascii_serialization(),
        &raw_url[path_start..]
    ))
}

pub(crate) fn apply_rules_to_asset(rules: &[ImageRepairRule], asset: &Value) -> Value {
    if rules.is_empty() {
        return asset.clone();
    }
    let Some(raw_url) = asset["url"].as_str() else {
        return asset.clone();
    };
    let Ok(parsed_url) = Url::parse(raw_url) else {
        return asset.clone();
    };
    let Some(host) = parsed_url.host_str() else {
        return asset.clone();
    };
    let Some(rule) = rules
        .iter()
        .find(|rule| rule.enabled && match_host(&rule.host_pattern, host))
    else {
        return asset.clone();
    };

    let mut out = asset.clone();
    let mut merged_headers = asset
        .get("headers")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if rule.strip_referer {
        merged_headers.retain(|k, _| !k.eq_ignore_ascii_case("referer"));
    }
    for (k, v) in &rule.headers {
        merged_headers.retain(|existing, _| !existing.eq_ignore_ascii_case(k));
        merged_headers.insert(k.clone(), Value::String(v.clone()));
    }
    if merged_headers.is_empty() {
        if let Some(obj) = out.as_object_mut() {
            obj.remove("headers");
        }
    } else {
        out["headers"] = Value::Object(merged_headers.clone());
    }

    let aes_transform = rule.aes_cbc.as_ref().map(|aes| {
        json!({
            "type": "aes-cbc",
            "key": aes.key,
            "iv": aes.iv,
            "padding": aes.padding,
        })
    });

    if let Some(target_origin) = &rule.rewrite_host {
        let original_url = raw_url.to_owned();
        let original_transform = asset.get("transform").filter(|v| !v.is_null()).cloned();
        if let Some(rewritten) = rewrite_origin(&original_url, target_origin) {
            out["url"] = Value::String(rewritten);
        }
        if let Some(tx) = &aes_transform {
            out["transform"] = tx.clone();
        }
        if rule.fallback_original {
            let mut orig_candidate = json!({ "url": original_url });
            if !merged_headers.is_empty() {
                orig_candidate["headers"] = Value::Object(merged_headers);
            }
            if let Some(tx) = aes_transform.or(original_transform) {
                orig_candidate["transform"] = tx;
            }
            let existing_fallbacks = out
                .get("fallbacks")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let mut combined = Vec::with_capacity(4);
            combined.push(orig_candidate);
            for item in existing_fallbacks {
                if combined.len() >= 4 {
                    break;
                }
                let item_url = item.as_str().or_else(|| item["url"].as_str());
                let item_tx = if item.is_object() {
                    item.get("transform").filter(|v| !v.is_null())
                } else {
                    None
                };
                let dup = combined.iter().any(|existing| {
                    existing["url"].as_str() == item_url
                        && existing.get("transform").filter(|v| !v.is_null()) == item_tx
                });
                if !dup {
                    combined.push(item);
                }
            }
            out["fallbacks"] = Value::Array(combined);
        }
    } else if let Some(tx) = aes_transform {
        out["transform"] = tx;
    }

    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImageIssueKind {
    EncryptedOrNonImage,
    HtmlResponse,
    DecryptFailed,
    Forbidden,
    NotFound,
    UpstreamError,
    Network,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageFailureSample {
    pub kind: ImageIssueKind,
    pub host: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head_hex: Option<String>,
    pub at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageDiagnosticsSummary {
    pub ok_count: u32,
    pub fail_count: u32,
    pub recent_failure: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dominant_kind: Option<ImageIssueKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub samples: Vec<ImageFailureSample>,
    pub updated_at: u64,
}

#[derive(Default)]
struct PluginImageStats {
    ok_count: u32,
    fail_count: u32,
    outcomes: VecDeque<Option<ImageIssueKind>>,
    samples: VecDeque<ImageFailureSample>,
    updated_at: u64,
}

impl PluginImageStats {
    fn summary(&self) -> Option<ImageDiagnosticsSummary> {
        if self.ok_count == 0 && self.fail_count == 0 {
            return None;
        }
        let recent_fail_window = self
            .outcomes
            .iter()
            .rev()
            .take(5)
            .filter(|item| item.is_some())
            .count();
        let recent_failure =
            self.fail_count > 0 && (self.ok_count == 0 || recent_fail_window >= 2);
        let mut counts: BTreeMap<ImageIssueKind, usize> = BTreeMap::new();
        for kind in self.outcomes.iter().flatten() {
            *counts.entry(*kind).or_default() += 1;
        }
        let dominant_kind = counts
            .into_iter()
            .max_by_key(|(kind, count)| (*count, *kind))
            .map(|(kind, _)| kind)
            .or_else(|| self.samples.back().map(|sample| sample.kind));
        let mut affected_hosts = Vec::new();
        for sample in self.samples.iter().rev() {
            if !sample.host.is_empty() && !affected_hosts.contains(&sample.host) {
                affected_hosts.push(sample.host.clone());
            }
        }
        let samples: Vec<_> = self.samples.iter().rev().cloned().collect();
        let summary = dominant_kind.map(|kind| {
            let sample = samples
                .iter()
                .find(|s| s.kind == kind)
                .or_else(|| samples.first());
            describe_issue(kind, sample)
        });
        Some(ImageDiagnosticsSummary {
            ok_count: self.ok_count,
            fail_count: self.fail_count,
            recent_failure,
            dominant_kind,
            summary,
            affected_hosts,
            samples,
            updated_at: self.updated_at,
        })
    }
}

fn describe_issue(kind: ImageIssueKind, sample: Option<&ImageFailureSample>) -> String {
    let host = sample
        .map(|s| s.host.as_str())
        .filter(|h| !h.is_empty())
        .unwrap_or("图床");
    match kind {
        ImageIssueKind::EncryptedOrNonImage => {
            let ct = sample
                .and_then(|s| s.content_type.as_deref())
                .filter(|s| !s.is_empty())
                .unwrap_or("binary/octet-stream");
            format!("{host} 返回非图片二进制数据（{ct}），疑似加密图床变更或缺少解密配置")
        }
        ImageIssueKind::DecryptFailed => {
            format!("{host} 图片 AES 解密失败，疑似上游更换密钥或未识别明密文")
        }
        ImageIssueKind::Forbidden => {
            let code = sample.and_then(|s| s.status).unwrap_or(403);
            format!("{host} 返回 HTTP {code}，疑似防盗链限制（可尝试补齐或移除 Referer）")
        }
        ImageIssueKind::HtmlResponse => {
            format!("{host} 返回网页而非图片，疑似触发反爬拦截或图片地址失效")
        }
        ImageIssueKind::NotFound => {
            let code = sample.and_then(|s| s.status).unwrap_or(404);
            format!("{host} 返回 HTTP {code}，图片地址可能已失效或图床路径变更")
        }
        ImageIssueKind::UpstreamError => {
            let code = sample.and_then(|s| s.status).unwrap_or(502);
            format!("{host} 返回 HTTP {code}，上游图床服务异常")
        }
        ImageIssueKind::Network => {
            format!("{host} 图片请求失败，疑似网络或代理链路异常")
        }
    }
}

#[derive(Default)]
pub(crate) struct ImageTracker(Mutex<HashMap<String, PluginImageStats>>);

impl ImageTracker {
    pub(crate) fn record_ok(&self, plugin_id: &str) {
        let mut map = self.0.lock().unwrap();
        let entry = map.entry(plugin_id.to_owned()).or_default();
        entry.ok_count = entry.ok_count.saturating_add(1);
        if entry.outcomes.len() >= MAX_OUTCOMES {
            entry.outcomes.pop_front();
        }
        entry.outcomes.push_back(None);
        entry.updated_at = crate::store::now();
    }

    pub(crate) fn record_failure(&self, plugin_id: &str, mut sample: ImageFailureSample) {
        if sample.at == 0 {
            sample.at = crate::store::now();
        }
        let mut map = self.0.lock().unwrap();
        let entry = map.entry(plugin_id.to_owned()).or_default();
        entry.fail_count = entry.fail_count.saturating_add(1);
        if entry.outcomes.len() >= MAX_OUTCOMES {
            entry.outcomes.pop_front();
        }
        entry.outcomes.push_back(Some(sample.kind));
        entry
            .samples
            .retain(|existing| !(existing.host == sample.host && existing.kind == sample.kind));
        if entry.samples.len() >= MAX_SAMPLES {
            entry.samples.pop_front();
        }
        entry.updated_at = sample.at;
        entry.samples.push_back(sample);
    }

    pub(crate) fn summary(&self, plugin_id: &str) -> Option<ImageDiagnosticsSummary> {
        self.0.lock().unwrap().get(plugin_id)?.summary()
    }

    pub(crate) fn clear(&self, plugin_id: &str) {
        self.0.lock().unwrap().remove(plugin_id);
    }

    pub(crate) fn clear_all(&self) {
        self.0.lock().unwrap().clear();
    }
}

pub(crate) fn make_failure_sample(
    kind: ImageIssueKind,
    raw_url: &str,
    status: Option<u16>,
    content_type: Option<&str>,
    head_bytes: Option<&[u8]>,
) -> ImageFailureSample {
    let host = Url::parse(raw_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    ImageFailureSample {
        kind,
        host,
        url: image::sanitize_url(raw_url),
        status,
        content_type: content_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        head_hex: head_bytes
            .filter(|bytes| !bytes.is_empty())
            .map(image::head_hex),
        at: crate::store::now(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepairRulesPayload {
    #[serde(default)]
    site_url: Option<String>,
    #[serde(default)]
    from_origin: Option<String>,
    #[serde(default)]
    proxy_mode: Option<crate::proxy::PluginMode>,
    #[serde(default)]
    clear_image_rules: bool,
    #[serde(default)]
    image_rules: Option<Vec<ImageRepairRule>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodePatchReplacement {
    find: String,
    replace: String,
    #[serde(default)]
    replace_all: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodePatchPayload {
    replacements: Vec<CodePatchReplacement>,
}

enum ParsedRepair {
    RepairRules(RepairRulesPayload),
    CodePatch(CodePatchPayload),
    FullSource(String),
    KazumiRule(Value),
}

struct CodeBlock {
    lang: String,
    body: String,
}

fn extract_fenced_blocks(input: &str) -> Vec<CodeBlock> {
    let mut blocks = Vec::new();
    let mut lines = input.lines();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if let Some(fence_rest) = trimmed.strip_prefix("```") {
            let lang = fence_rest.trim().to_ascii_lowercase();
            let mut body = Vec::new();
            let mut closed = false;
            for inner in lines.by_ref() {
                if inner.trim_start().starts_with("```") {
                    closed = true;
                    break;
                }
                body.push(inner);
            }
            if closed && !body.is_empty() {
                blocks.push(CodeBlock {
                    lang,
                    body: body.join("\n"),
                });
            }
        }
    }
    blocks
}

fn try_parse_json_repair(
    raw: &str,
    plugin_id: &str,
    origin_kind: Option<&str>,
) -> Result<Option<ParsedRepair>> {
    let Ok(val) = serde_json::from_str::<Value>(raw.trim()) else {
        return Ok(None);
    };
    let Some(obj) = val.as_object() else {
        return Ok(None);
    };
    if let Some(target_id) = obj.get("pluginId").and_then(Value::as_str) {
        if target_id != plugin_id {
            return Err(PluginError::invalid(format!(
                "修复方案的目标插件为 {target_id}，与当前插件 {plugin_id} 不一致"
            )));
        }
    }
    let kind = obj.get("kind").and_then(Value::as_str);
    if kind == Some("repair-rules")
        || (kind.is_none()
            && (obj.contains_key("siteUrl")
                || obj.contains_key("proxyMode")
                || obj.contains_key("imageRules")
                || obj.contains_key("clearImageRules")))
    {
        let payload: RepairRulesPayload = serde_json::from_value(val)
            .map_err(|e| PluginError::invalid(format!("修复规则 JSON 格式无效：{e}")))?;
        return Ok(Some(ParsedRepair::RepairRules(payload)));
    }
    if kind == Some("code-patch") || (kind.is_none() && obj.contains_key("replacements")) {
        let payload: CodePatchPayload = serde_json::from_value(val)
            .map_err(|e| PluginError::invalid(format!("源码补丁 JSON 格式无效：{e}")))?;
        if payload.replacements.is_empty() {
            return Err(PluginError::invalid("源码补丁 replacements 不能为空"));
        }
        return Ok(Some(ParsedRepair::CodePatch(payload)));
    }
    if origin_kind == Some(kazumi::KIND)
        && (obj.contains_key("baseURL")
            || obj.contains_key("searchURL")
            || obj.contains_key("searchList"))
    {
        return Ok(Some(ParsedRepair::KazumiRule(val)));
    }
    Ok(None)
}

fn looks_like_plugin_source(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.contains("export const meta")
        || trimmed.contains("export let meta")
        || trimmed.contains("export var meta")
        || trimmed.contains("export {")
        || trimmed.contains("// ==MiruExtension==")
}

fn parse_repair_input(
    input: &str,
    plugin_id: &str,
    origin_kind: Option<&str>,
) -> Result<ParsedRepair> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(PluginError::invalid("请先粘贴修复方案或插件源码"));
    }
    let blocks = extract_fenced_blocks(trimmed);

    for lang in ["freetv-repair", "freetv-patch"] {
        for block in blocks.iter().filter(|b| b.lang == lang) {
            if let Some(parsed) = try_parse_json_repair(&block.body, plugin_id, origin_kind)? {
                return Ok(parsed);
            }
            return Err(PluginError::invalid(format!("代码块 ```{lang} 无法解析为有效修复 JSON")));
        }
    }

    for block in blocks
        .iter()
        .filter(|b| matches!(b.lang.as_str(), "json" | ""))
    {
        if let Some(parsed) = try_parse_json_repair(&block.body, plugin_id, origin_kind)? {
            return Ok(parsed);
        }
    }

    for block in blocks
        .iter()
        .filter(|b| matches!(b.lang.as_str(), "js" | "javascript" | "mjs" | ""))
    {
        if looks_like_plugin_source(&block.body) {
            return Ok(ParsedRepair::FullSource(block.body.clone()));
        }
    }

    if let Some(parsed) = try_parse_json_repair(trimmed, plugin_id, origin_kind)? {
        return Ok(parsed);
    }
    if looks_like_plugin_source(trimmed) {
        return Ok(ParsedRepair::FullSource(trimmed.to_owned()));
    }
    Err(PluginError::invalid(
        "未能识别修复内容：请粘贴 freetv-repair / freetv-patch JSON、Kazumi 规则或完整插件 JS 代码",
    ))
}

fn apply_code_patch(source: &str, replacements: &[CodePatchReplacement]) -> Result<(String, Vec<String>)> {
    let mut updated = source.to_owned();
    let mut changes = Vec::with_capacity(replacements.len());
    for (idx, item) in replacements.iter().enumerate() {
        if item.find.is_empty() {
            return Err(PluginError::invalid(format!("第 {} 条补丁 find 不能为空", idx + 1)));
        }
        let count = updated.matches(&item.find).count();
        if count == 0 {
            return Err(PluginError::invalid(format!(
                "第 {} 条补丁未在当前源码中找到匹配片段",
                idx + 1
            )));
        }
        if !item.replace_all && count > 1 {
            return Err(PluginError::invalid(format!(
                "第 {} 条补丁在源码中匹配到 {} 处，请扩大上下文或设置 replaceAll: true",
                idx + 1,
                count
            )));
        }
        if item.replace_all {
            updated = updated.replace(&item.find, &item.replace);
            changes.push(format!("替换代码片段 #{}（共 {count} 处）", idx + 1));
        } else {
            updated = updated.replacen(&item.find, &item.replace, 1);
            changes.push(format!("替换代码片段 #{}", idx + 1));
        }
    }
    Ok((updated, changes))
}

fn truncate_utf8_prefix(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    (&text[..end], true)
}

fn merge_image_rules(
    existing: &[ImageRepairRule],
    incoming: &[ImageRepairRule],
) -> Vec<ImageRepairRule> {
    let mut merged = existing.to_vec();
    for rule in incoming {
        if let Some(slot) = merged.iter_mut().find(|current| {
            (!rule.id.is_empty() && current.id == rule.id)
                || current.host_pattern == rule.host_pattern
        }) {
            *slot = rule.clone();
        } else {
            merged.push(rule.clone());
        }
    }
    merged
}

impl PluginManager {
    pub async fn build_ai_prompt(
        &self,
        id: &str,
        problem: Option<&str>,
        include_source: bool,
    ) -> Result<Value> {
        let plugin = self.get(id).await?;
        let (info, logs, strict, origin_kind, raw_endpoint) = {
            let p = plugin.lock().await;
            let info = self.info(&p);
            let logs = p.logs.lock().unwrap().snapshot();
            let origin_kind = p.entry.origin.as_ref().map(|o| o.kind.clone());
            (info, logs, p.network.strict(), origin_kind, p.entry.endpoint.clone())
        };
        let _ = strict;
        let raw_code = std::fs::read_to_string(self.root.join(id).join("plugin.js"))?;
        let source_bytes = raw_code.len();
        let (source_kind, source_body) = match origin_kind.as_deref() {
            Some(kazumi::KIND) => match kazumi::from_code(&raw_code) {
                Ok(rule) => (
                    "kazumi",
                    serde_json::to_string_pretty(&rule).unwrap_or_else(|_| raw_code.clone()),
                ),
                Err(_) => ("kazumi", raw_code.clone()),
            },
            Some(kind) if tvbox::Origin::from_kind(kind).is_some() => ("tvbox", raw_code.clone()),
            Some(crate::miru::KIND) => ("miru", raw_code.clone()),
            _ => ("hpp", raw_code.clone()),
        };

        let (source_slice, truncated) = truncate_utf8_prefix(&source_body, MAX_PROMPT_SOURCE_BYTES);

        let mut prompt = String::new();
        prompt.push_str("# FreeTV 插件问题定位与修复请求\n\n");
        prompt.push_str("## 1. 插件基本信息\n");
        prompt.push_str(&format!("- 插件名称：{}\n", info.meta.name));
        prompt.push_str(&format!("- 插件 ID：`{}`\n", info.meta.id));
        prompt.push_str(&format!("- 当前版本：`{}`\n", info.meta.version));
        prompt.push_str(&format!("- 插件类型：{source_kind} ({})\n", info.meta.kind));
        prompt.push_str(&format!("- 当前状态：{}\n", info.status));
        if let Some(site) = info
            .site_override
            .as_ref()
            .map(|ov| ov.url.as_str())
            .or(info.site_base_url.as_deref())
        {
            prompt.push_str(&format!("- 当前站点：{site}\n"));
        }
        if let Some(ep_url) = raw_endpoint["url"].as_str() {
            let ep_id = raw_endpoint["id"].as_str().unwrap_or("");
            let ep_label = raw_endpoint["label"].as_str().unwrap_or("");
            prompt.push_str(&format!(
                "- 已选线路（endpoint）：id=`{ep_id}`, label=`{ep_label}`, url={ep_url}\n"
            ));
        }
        if let Some(ov) = &info.site_override {
            let from = ov.from_origin.as_deref().unwrap_or("-");
            prompt.push_str(&format!(
                "- 站点覆写（siteOverride）：{from} -> {}\n",
                ov.url
            ));
        }
        prompt.push_str(&format!("- 代理模式：{:?}\n", info.proxy_mode));
        if !info.methods.is_empty() {
            prompt.push_str(&format!("- 已实现能力：{}\n", info.methods.join(", ")));
        }

        if let Some(desc) = problem.map(str::trim).filter(|s| !s.is_empty()) {
            prompt.push_str("\n## 2. 用户反馈的现象\n");
            prompt.push_str(desc);
            prompt.push('\n');
        }

        prompt.push_str("\n## 3. 宿主诊断与错误证据\n");
        let mut has_issues = false;
        if let Some(err) = &info.error {
            has_issues = true;
            prompt.push_str(&format!("- 插件运行错误：`{}` {}\n", err.code, err.message));
        }
        if let Some(change) = &info.detected_site_change {
            has_issues = true;
            prompt.push_str(&format!(
                "- 检测到站点跳转：HTTP {} {} -> {}\n",
                change.status, change.from_origin, change.to_origin
            ));
        }
        if let Some(check) = &info.source_check {
            let check_json = serde_json::to_value(check).unwrap_or(Value::Null);
            let state = check_json["state"].as_str().unwrap_or("");
            if state != "available" {
                has_issues = true;
            }
            prompt.push_str(&format!(
                "- 来源检测状态：{}{}\n",
                state,
                check_json["reason"]
                    .as_str()
                    .map(|r| format!("（{r}）"))
                    .unwrap_or_default()
            ));
            if let Some(evidences) = check_json["evidence"].as_array() {
                for ev in evidences {
                    prompt.push_str(&format!(
                        "  - [{}] {}：{}\n",
                        if ev["ok"] == true { "通过" } else { "失败" },
                        ev["label"].as_str().unwrap_or(""),
                        ev["message"].as_str().unwrap_or("")
                    ));
                }
            }
            if let Some(diag) = &check.diagnosis {
                prompt.push_str(&format!(
                    "- 播放链路诊断：`{}`\n",
                    serde_json::to_string(&diag.attachment_steps()).unwrap_or_default()
                ));
            }
        }
        if let Some(img) = &info.image_diagnostics {
            if img.recent_failure || img.fail_count > 0 {
                has_issues = true;
            }
            prompt.push_str(&format!(
                "- 图片加载被动统计：成功 {} 次 / 失败 {} 次\n",
                img.ok_count, img.fail_count
            ));
            if let Some(summary) = &img.summary {
                prompt.push_str(&format!("- 图片失败归因：{summary}\n"));
            }
            if !img.affected_hosts.is_empty() {
                prompt.push_str(&format!(
                    "- 受影响图片域名：{}\n",
                    img.affected_hosts.join(", ")
                ));
            }
            for sample in &img.samples {
                prompt.push_str(&format!(
                    "  - 样本：kind={:?}, host={}, url={}, status={}, contentType={}, headHex={}\n",
                    sample.kind,
                    sample.host,
                    sample.url,
                    sample
                        .status
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "-".into()),
                    sample.content_type.as_deref().unwrap_or("-"),
                    sample.head_hex.as_deref().unwrap_or("-")
                ));
            }
        }
        if !info.image_rules.is_empty() {
            prompt.push_str(&format!(
                "- 当前已配置图片修复规则：{}\n",
                serde_json::to_string(&info.image_rules).unwrap_or_default()
            ));
        }

        let recent_logs: Vec<_> = logs.into_iter().rev().take(20).collect();
        if !recent_logs.is_empty() {
            prompt.push_str("\n### 最近插件日志（最多 20 条）\n```json\n");
            for entry in recent_logs.into_iter().rev() {
                prompt.push_str(&entry.to_string());
                prompt.push('\n');
            }
            prompt.push_str("```\n");
        }

        prompt.push_str("\n## 4. FreeTV 图片与修复协议参考\n");
        prompt.push_str(
            "- 图片引用支持 `ImageRef = string | { url, headers?, transform?, fallbacks? }`（`fallbacks` 最多 3 个候选地址，主地址非图片或失败时宿主自动降级）。\n\
             - 字节变换：`transform: { type: \"aes-cbc\", key, iv, padding?: \"pkcs7\" | \"none\" }`，其中 `key`/`iv` 必须为 Base64；宿主在图片 `aes-cbc` 前会自动嗅探明文图并直通、解密后自动落磁盘缓存。\n",
        );

        if include_source {
            let lang = if source_kind == "kazumi" { "json" } else { "js" };
            prompt.push_str("\n## 5. 当前插件源码\n");
            if truncated {
                prompt.push_str(&format!(
                    "（源码共 {source_bytes} 字节，已截取前 {MAX_PROMPT_SOURCE_BYTES} 字节）\n"
                ));
            }
            prompt.push_str(&format!("```{lang}\n{source_slice}\n```\n"));
        }

        prompt.push_str("\n## 6. 输出格式约定（便于一键回填修复）\n");
        if source_kind == "kazumi" {
            prompt.push_str("请优先输出下面两种格式之一（可直接粘贴回 FreeTV 回填）：\n\n");
        } else {
            prompt.push_str("请优先输出下面三种格式之一（可直接粘贴回 FreeTV 回填）：\n\n");
        }
        prompt.push_str("### 方式 A：优先使用通用规则修复（推荐用于改域名、图床替换、图片 AES 解密、防盗链请求头、代理模式）\n");
        prompt.push_str(
            "```freetv-repair\n{\n  \"kind\": \"repair-rules\",\n  \"pluginId\": \"",
        );
        prompt.push_str(&info.meta.id);
        prompt.push_str("\",\n  \"siteUrl\": \"https://new-site.example\",\n  \"proxyMode\": \"default\",\n  \"imageRules\": [\n    {\n      \"hostPattern\": \"pic.example\",\n      \"rewriteHost\": \"https://plain.example\",\n      \"aesCbc\": { \"key\": \"<Base64>\", \"iv\": \"<Base64>\", \"padding\": \"pkcs7\" },\n      \"headers\": { \"Referer\": \"https://site.example/\" },\n      \"stripReferer\": false,\n      \"fallbackOriginal\": true\n    }\n  ]\n}\n```\n",
        );
        prompt.push_str("（上面字段按需保留；`key`/`iv` 需 Base64；`headers` 不含 Cookie/Authorization。）\n\n");
        if raw_endpoint["id"].as_str().is_some()
            || info.methods.iter().any(|method| method == "endpoints.list")
        {
            prompt.push_str(
                "注意：宿主会按 `endpoint.id` 持久化用户当前选中的线路。若当前 `endpoint` 本身无效（例如指向仅返回 HTML 跳转页而非 API 的域名，导致接口 404 或非 JSON），仅调整 `endpoints.list()` 的数组顺序不会切换掉已选 `endpoint.id`；请使用方式 A 的 `siteUrl` 覆写，或在 `endpoints.list()` 中删除/修正该无效 `id`。\n\n",
            );
        }
        if source_kind == "kazumi" {
            prompt.push_str("### 方式 B：完整 Kazumi 规则 JSON（```json ... ```）或完整 JS 模块（保持 `meta.id` 不变）\n");
        } else {
            prompt.push_str("### 方式 B：精确源码补丁（需要改解析逻辑/接口签名时）\n");
            prompt.push_str("```freetv-patch\n{\n  \"kind\": \"code-patch\",\n  \"pluginId\": \"");
            prompt.push_str(&info.meta.id);
            prompt.push_str(
                "\",\n  \"replacements\": [\n    { \"find\": \"精确原代码\", \"replace\": \"新代码\", \"replaceAll\": false }\n  ]\n}\n```\n\n",
            );
            prompt.push_str("### 方式 C：完整自包含插件 JS 模块（```js ... ```，保持 `export const meta.id` 不变）\n");
        }

        Ok(json!({
            "prompt": prompt,
            "sourceKind": source_kind,
            "sourceBytes": source_bytes,
            "truncated": truncated,
            "hasIssues": has_issues,
        }))
    }

    pub async fn preview_repair(&self, id: &str, input: &str) -> Result<Value> {
        let plugin = self.get(id).await?;
        let (allow_http, strict, current_version, origin_kind, has_endpoints, base_site, current_rules) = {
            let p = plugin.lock().await;
            (
                p.entry.meta.allow_insecure_http,
                p.network.strict(),
                p.entry.meta.version.clone(),
                p.entry.origin.as_ref().map(|o| o.kind.clone()),
                !p.entry.endpoint.is_null()
                    || self
                        .methods(&p)
                        .is_some_and(|m| m.iter().any(|name| name == "endpoints.list")),
                p.entry
                    .site_override
                    .as_ref()
                    .and_then(|ov| ov.from_origin.clone())
                    .or_else(|| p.entry.endpoint["url"].as_str().map(str::to_owned))
                    .or_else(|| p.base_site_origin.clone()),
                p.entry.image_rules.clone(),
            )
        };
        let parsed = parse_repair_input(input, id, origin_kind.as_deref())?;
        match parsed {
            ParsedRepair::RepairRules(payload) => {
                let mut changes = Vec::new();
                if let Some(site_url) = payload.site_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    let target = endpoints::validate_site_origin(site_url, allow_http, strict)?;
                    let from = payload
                        .from_origin
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(|raw| endpoints::validate_site_origin(raw, allow_http, strict))
                        .transpose()?
                        .or(base_site);
                    if !has_endpoints && from.is_none() {
                        return Err(PluginError::invalid(
                            "该插件未声明默认站点，请在规则中填写 fromOrigin",
                        ));
                    }
                    changes.push(format!("更新站点地址为 {target}"));
                }
                if let Some(mode) = payload.proxy_mode {
                    changes.push(format!("设置代理模式为 {mode:?}"));
                }
                if payload.clear_image_rules {
                    changes.push("清空现有图片修复规则".to_owned());
                }
                if let Some(rules) = &payload.image_rules {
                    let validated = validate_image_rules(rules, allow_http, strict)?;
                    let merged = if payload.clear_image_rules {
                        validated.clone()
                    } else {
                        merge_image_rules(&current_rules, &validated)
                    };
                    if merged.len() > MAX_RULES {
                        return Err(PluginError::invalid("合并后图片修复规则数量超过 16 条上限"));
                    }
                    for rule in &validated {
                        changes.push(describe_rule_change(rule));
                    }
                }
                if changes.is_empty() {
                    return Err(PluginError::invalid("修复规则不包含任何有效变更"));
                }
                Ok(json!({
                    "mode": "repair-rules",
                    "changes": changes,
                    "warnings": [],
                    "needsDowngradeConfirm": false,
                }))
            }
            ParsedRepair::CodePatch(payload) => {
                let raw = std::fs::read_to_string(self.root.join(id).join("plugin.js"))?;
                let (patched, changes) = apply_code_patch(&raw, &payload.replacements)?;
                let copy = patched.clone();
                let meta = tokio::task::spawn_blocking(move || runtime::inspect(&copy))
                    .await
                    .map_err(|_| PluginError::internal("插件检查失败"))??;
                if meta.id != id {
                    return Err(PluginError::invalid(format!(
                        "补丁修改了插件 ID（{}），与原插件 {id} 不一致",
                        meta.id
                    )));
                }
                let downgrade = model::version(&meta.version)? < model::version(&current_version)?;
                let mut warnings = Vec::new();
                if downgrade {
                    warnings.push(format!(
                        "目标版本 {} 低于当前版本 {}，应用时需确认允许降级",
                        meta.version, current_version
                    ));
                }
                Ok(json!({
                    "mode": "code-patch",
                    "newVersion": meta.version,
                    "needsDowngradeConfirm": downgrade,
                    "changes": changes,
                    "warnings": warnings,
                }))
            }
            ParsedRepair::FullSource(code) => {
                let copy = code.clone();
                let meta = tokio::task::spawn_blocking(move || runtime::inspect(&copy))
                    .await
                    .map_err(|_| PluginError::internal("插件检查失败"))??;
                if meta.id != id {
                    return Err(PluginError::invalid(format!(
                        "源码里的 meta.id 为 {}，与当前插件 {id} 不一致",
                        meta.id
                    )));
                }
                let downgrade = model::version(&meta.version)? < model::version(&current_version)?;
                let mut warnings = Vec::new();
                if downgrade {
                    warnings.push(format!(
                        "源码版本 {} 低于当前版本 {}，应用时需确认允许降级",
                        meta.version, current_version
                    ));
                }
                Ok(json!({
                    "mode": "full-source",
                    "newVersion": meta.version,
                    "needsDowngradeConfirm": downgrade,
                    "changes": [format!("替换插件源码（版本 v{} -> v{}）", current_version, meta.version)],
                    "warnings": warnings,
                }))
            }
            ParsedRepair::KazumiRule(mut rule) => {
                kazumi::validate(&mut rule)?;
                let (name, version) = match kazumi::identity(&rule) {
                    Ok((n, v)) => (n.to_owned(), v),
                    Err(_) => (
                        rule["name"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(id)
                            .to_owned(),
                        current_version.clone(),
                    ),
                };
                let downgrade = model::version(&version)? < model::version(&current_version)?;
                let mut warnings = Vec::new();
                if downgrade {
                    warnings.push(format!(
                        "目标版本 {version} 低于当前版本 {current_version}，应用时需确认允许降级"
                    ));
                }
                let _ = kazumi::code(&rule, id, &name, &version);
                Ok(json!({
                    "mode": "kazumi-rule",
                    "newVersion": version,
                    "needsDowngradeConfirm": downgrade,
                    "changes": [format!("更新 Kazumi 规则：{name}")],
                    "warnings": warnings,
                }))
            }
        }
    }

    pub async fn apply_repair(
        &self,
        id: &str,
        input: &str,
        allow_downgrade: bool,
    ) -> Result<Value> {
        let plugin = self.get(id).await?;
        let (origin, source, origin_kind, meta_name, current_version) = {
            let p = plugin.lock().await;
            (
                p.entry.origin.clone(),
                p.entry.source.clone(),
                p.entry.origin.as_ref().map(|o| o.kind.clone()),
                p.entry.meta.name.clone(),
                p.entry.meta.version.clone(),
            )
        };
        let parsed = parse_repair_input(input, id, origin_kind.as_deref())?;
        match parsed {
            ParsedRepair::RepairRules(payload) => {
                let (allow_http, strict, has_endpoints, base_site, current_rules) = {
                    let p = plugin.lock().await;
                    (
                        p.entry.meta.allow_insecure_http,
                        p.network.strict(),
                        !p.entry.endpoint.is_null()
                            || self
                                .methods(&p)
                                .is_some_and(|m| m.iter().any(|name| name == "endpoints.list")),
                        p.entry
                            .site_override
                            .as_ref()
                            .and_then(|ov| ov.from_origin.clone())
                            .or_else(|| p.entry.endpoint["url"].as_str().map(str::to_owned))
                            .or_else(|| p.base_site_origin.clone()),
                        p.entry.image_rules.clone(),
                    )
                };
                let site_url = payload
                    .site_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(raw_site) = site_url {
                    endpoints::validate_site_origin(raw_site, allow_http, strict)?;
                }
                let from_origin = payload
                    .from_origin
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                if let Some(raw_from) = from_origin {
                    endpoints::validate_site_origin(raw_from, allow_http, strict)?;
                }
                if site_url.is_some() && !has_endpoints && from_origin.is_none() && base_site.is_none() {
                    return Err(PluginError::invalid(
                        "该插件未声明默认站点，请在规则中填写 fromOrigin",
                    ));
                }
                let next_image_rules = if payload.clear_image_rules || payload.image_rules.is_some() {
                    let validated = payload
                        .image_rules
                        .as_deref()
                        .map(|rules| validate_image_rules(rules, allow_http, strict))
                        .transpose()?
                        .unwrap_or_default();
                    let next = if payload.clear_image_rules {
                        validated
                    } else {
                        merge_image_rules(&current_rules, &validated)
                    };
                    if next.len() > MAX_RULES {
                        return Err(PluginError::invalid("合并后图片修复规则数量超过 16 条上限"));
                    }
                    Some(next)
                } else {
                    None
                };
                if site_url.is_none() && payload.proxy_mode.is_none() && next_image_rules.is_none() {
                    return Err(PluginError::invalid("修复规则不包含任何有效变更"));
                }

                let mut applied_parts = Vec::new();
                if let Some(raw_site) = site_url {
                    self.site_set(id, raw_site, from_origin).await?;
                    applied_parts.push("站点地址".to_owned());
                }
                if let Some(mode) = payload.proxy_mode {
                    self.set_proxy_mode(id, mode).await?;
                    applied_parts.push("代理模式".to_owned());
                }
                if let Some(next) = next_image_rules {
                    self.set_image_rules(id, next).await?;
                    applied_parts.push("图片修复规则".to_owned());
                }
                self.image_diagnostics.clear(id);
                let info = {
                    let p = plugin.lock().await;
                    let mut info = self.info(&p);
                    info.can_restore = self.root.join(id).join("plugin.previous.json").exists();
                    info
                };
                Ok(json!({
                    "mode": "repair-rules",
                    "summary": format!("已应用通用修复：{}", applied_parts.join("、")),
                    "plugin": info,
                }))
            }
            ParsedRepair::CodePatch(payload) => {
                let raw = std::fs::read_to_string(self.root.join(id).join("plugin.js"))?;
                let (patched, changes) = apply_code_patch(&raw, &payload.replacements)?;
                let info = self
                    .install_repaired_code(id, patched, source, origin, allow_downgrade)
                    .await?;
                Ok(json!({
                    "mode": "code-patch",
                    "summary": format!("已应用源码补丁：{}", changes.join("；")),
                    "plugin": info,
                }))
            }
            ParsedRepair::FullSource(code) => {
                let info = self
                    .install_repaired_code(id, code, source, origin, allow_downgrade)
                    .await?;
                Ok(json!({
                    "mode": "full-source",
                    "summary": format!("已回填插件源码（v{}）", info.meta.version),
                    "plugin": info,
                }))
            }
            ParsedRepair::KazumiRule(mut rule) => {
                kazumi::validate(&mut rule)?;
                let (name, version) = match kazumi::identity(&rule) {
                    Ok((n, v)) => (n.to_owned(), v),
                    Err(_) => (
                        rule["name"]
                            .as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&meta_name)
                            .to_owned(),
                        current_version,
                    ),
                };
                let code = kazumi::code(&rule, id, &name, &version);
                let info = self
                    .install_repaired_code(id, code, source, origin, allow_downgrade)
                    .await?;
                Ok(json!({
                    "mode": "kazumi-rule",
                    "summary": format!("已回填 Kazumi 规则：{name}"),
                    "plugin": info,
                }))
            }
        }
    }

    async fn install_repaired_code(
        &self,
        id: &str,
        code: String,
        source: Option<String>,
        origin: Option<PluginOrigin>,
        allow_downgrade: bool,
    ) -> Result<PluginInfo> {
        let cancel = tokio_util::sync::CancellationToken::new();
        let _mutation = self.mutation.lock().await;
        let copy = code.clone();
        let meta = tokio::task::spawn_blocking(move || runtime::inspect(&copy))
            .await
            .map_err(|_| PluginError::internal("插件检查失败"))??;
        if meta.id != id {
            return Err(PluginError::invalid(format!(
                "修复源码的 meta.id 为 {}，与当前插件 {id} 不一致",
                meta.id
            )));
        }
        let info = self
            .install_code_locked_with_backup(
                code,
                meta,
                source,
                origin,
                allow_downgrade,
                None,
                None,
                false,
                true,
                &cancel,
            )
            .await?;
        self.image_diagnostics.clear(id);
        Ok(info)
    }

    pub async fn set_image_rules(
        &self,
        id: &str,
        rules: Vec<ImageRepairRule>,
    ) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let info = {
            let mut p = plugin.lock().await;
            let validated = validate_image_rules(
                &rules,
                p.entry.meta.allow_insecure_http,
                p.network.strict(),
            )?;
            p.entry.image_rules = validated;
            p.revision = uuid::Uuid::new_v4().to_string();
            self.sessions.release_plugin(id);
            self.image_diagnostics.clear(id);
            let mut info = self.info(&p);
            info.can_restore = self.root.join(id).join("plugin.previous.json").exists();
            info
        };
        self.save().await?;
        Ok(info)
    }

    pub async fn clear_image_rules(&self, id: &str) -> Result<PluginInfo> {
        self.set_image_rules(id, Vec::new()).await
    }

    pub(crate) fn clear_image_diagnostics(&self, id: &str) {
        self.image_diagnostics.clear(id);
    }
}

fn describe_rule_change(rule: &ImageRepairRule) -> String {
    let mut effects = Vec::new();
    if let Some(host) = &rule.rewrite_host {
        effects.push(format!("域名替换为 {host}"));
    }
    if rule.aes_cbc.is_some() {
        effects.push("AES-CBC 图片解密".to_owned());
    }
    if rule.strip_referer {
        effects.push("移除 Referer".to_owned());
    }
    if !rule.headers.is_empty() {
        let keys: Vec<_> = rule.headers.keys().cloned().collect();
        effects.push(format!("覆写请求头（{}）", keys.join(", ")));
    }
    format!("图片规则 [{}]：{}", rule.host_pattern, effects.join(" + "))
}
