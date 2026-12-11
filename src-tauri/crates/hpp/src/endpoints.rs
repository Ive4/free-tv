use super::*;
use crate::{model, network_policy};
use futures_util::{stream, StreamExt};
use std::time::Duration;
use url::Url;

fn parse_http_origin(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    (matches!(url.scheme(), "http" | "https") && url.has_host())
        .then(|| url.origin().ascii_serialization())
}

pub(crate) fn validate_site_origin(raw: &str, allow_http: bool, strict: bool) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::invalid("请输入站点地址"));
    }
    model::url(trimmed, allow_http, false)?;
    let url = network_policy::parse_target_with_mode(trimmed, strict)
        .map_err(PluginError::invalid)?;
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(PluginError::invalid(
            "站点地址需要纯域名地址，如 https://example.com",
        ));
    }
    Ok(url.origin().ascii_serialization())
}

pub(super) fn derive_base_site_origin(entry: &IndexEntry, source: &str) -> Option<String> {
    if let Some(origin) = entry.endpoint["url"].as_str().and_then(parse_http_origin) {
        return Some(origin);
    }
    if let Some(origin) = &entry.origin {
        if origin.kind == crate::kazumi::KIND {
            if let Ok(rule) = crate::kazumi::from_code(source) {
                if let Some(origin) = rule["baseURL"].as_str().and_then(parse_http_origin) {
                    return Some(origin);
                }
            }
        } else if origin.kind == crate::miru::KIND {
            if let Ok((_, config)) = crate::miru::metadata(source) {
                if let Some(origin) = config["webSite"].as_str().and_then(parse_http_origin) {
                    return Some(origin);
                }
            }
        } else if origin.kind == "tvbox" {
            if let Ok(site) = crate::tvbox::Site::from_code(source) {
                if matches!(site.origin(), crate::tvbox::Origin::Feed) {
                    if let Some(origin) = parse_http_origin(&site.api) {
                        return Some(origin);
                    }
                }
            }
        }
    }
    if let Some(referer) = entry
        .meta
        .default_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("referer"))
        .and_then(|(_, v)| parse_http_origin(v))
    {
        return Some(referer);
    }
    if let Some(domain) = entry.meta.link_domains.first() {
        if let Some(origin) = parse_http_origin(&format!("https://{domain}")) {
            return Some(origin);
        }
    }
    None
}

pub(super) fn effective_site_origin(entry: &IndexEntry, base: Option<&str>) -> Option<String> {
    entry
        .site_override
        .as_ref()
        .map(|ov| ov.url.clone())
        .or_else(|| entry.endpoint["url"].as_str().map(str::to_owned))
        .or_else(|| base.map(str::to_owned))
}

pub(super) fn site_rewrite_pair(entry: &IndexEntry, base: Option<&str>) -> Option<(String, Url)> {
    let override_site = entry.site_override.as_ref()?;
    let from = override_site
        .from_origin
        .as_deref()
        .or_else(|| entry.endpoint["url"].as_str())
        .or(base)?;
    if from == override_site.url {
        return None;
    }
    let to = Url::parse(&override_site.url).ok()?;
    Some((from.to_owned(), to))
}

pub(super) fn effective_endpoint(entry: &IndexEntry) -> Value {
    let mut endpoint = entry.endpoint.clone();
    if let (Some(override_site), Some(obj)) = (&entry.site_override, endpoint.as_object_mut()) {
        obj.insert("url".into(), json!(override_site.url));
    }
    endpoint
}

pub(super) fn rewrite_url_origin(raw: &str, from_origin: &str, to_origin: &Url) -> Option<String> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed).ok()?;
    if parsed.origin().ascii_serialization() != from_origin {
        return None;
    }
    let to_ascii = to_origin.origin().ascii_serialization();
    let scheme_end = trimmed.find("://")? + 3;
    let after_scheme = &trimmed[scheme_end..];
    let path_start = after_scheme
        .find(['/', '?', '#'])
        .map_or(trimmed.len(), |idx| scheme_end + idx);
    Some(format!("{to_ascii}{}", &trimmed[path_start..]))
}

pub(super) fn rewrite_kazumi_rule(rule: &mut Value, from_origin: &str, to_origin: &Url) {
    for field in ["baseURL", "searchURL"] {
        if let Some(current) = rule.get(field).and_then(Value::as_str) {
            if let Some(rewritten) = rewrite_url_origin(current, from_origin, to_origin) {
                rule[field] = json!(rewritten);
            }
        }
    }
    if let Some(categories) = rule
        .get_mut("hghubCatalog")
        .and_then(|c| c.get_mut("categories"))
        .and_then(Value::as_array_mut)
    {
        for cat in categories {
            if let Some(current) = cat.get("url").and_then(Value::as_str) {
                if let Some(rewritten) = rewrite_url_origin(current, from_origin, to_origin) {
                    cat["url"] = json!(rewritten);
                }
            }
        }
    }
}

fn resolved_from_origin(
    entry: &IndexEntry,
    base: Option<&str>,
    explicit_from: Option<String>,
) -> Option<String> {
    explicit_from
        .or_else(|| entry.site_override.as_ref().and_then(|ov| ov.from_origin.clone()))
        .or_else(|| entry.endpoint["url"].as_str().map(str::to_owned))
        .or_else(|| base.map(str::to_owned))
}

impl PluginManager {
    pub(super) async fn reconcile_detected_site_change(&self, id: &str) -> Result<bool> {
        let detected = {
            let p = self.get(id).await?;
            let p = p.lock().await;
            p.network.take_detected_redirect()
        };
        let Some(detected) = detected else {
            return Ok(false);
        };
        self.reconcile_site_change(id, detected).await
    }

    pub(super) async fn reconcile_site_change(
        &self,
        id: &str,
        detected: DetectedSiteChange,
    ) -> Result<bool> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let applied = {
            let mut p = plugin.lock().await;
            if p.retired || !p.entry.effective_enabled() {
                return Ok(false);
            }
            let Ok(valid_to) = validate_site_origin(
                &detected.to_origin,
                p.entry.meta.allow_insecure_http,
                p.network.strict(),
            ) else {
                return Ok(false);
            };
            let active = effective_site_origin(&p.entry, p.base_site_origin.as_deref());
            if active.as_deref() == Some(valid_to.as_str()) {
                return Ok(false);
            }
            let loop_guard = p.entry.site_override.as_ref().is_some_and(|ov| {
                ov.auto && ov.from_origin.as_deref() == Some(valid_to.as_str())
            });
            let auto_apply = p.entry.site_auto_adjust
                && !loop_guard
                && (matches!(detected.status, 301 | 308)
                    || detected.final_status.is_some_and(|s| (200..300).contains(&s)));
            if auto_apply {
                let from = resolved_from_origin(&p.entry, p.base_site_origin.as_deref(), None)
                    .or_else(|| Some(detected.from_origin.clone()));
                self.apply_site_locked(id, &mut p, from, valid_to, true)
                    .await;
                true
            } else {
                p.entry.detected_site_change = Some(DetectedSiteChange {
                    to_origin: valid_to,
                    ..detected
                });
                false
            }
        };
        self.save().await?;
        Ok(applied)
    }

    async fn apply_site_locked(
        &self,
        id: &str,
        p: &mut Installed,
        from_origin: Option<String>,
        target_origin: String,
        auto: bool,
    ) {
        let base = p
            .entry
            .endpoint["url"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| p.base_site_origin.clone());
        let from = from_origin.or(base);
        if from.as_deref() == Some(target_origin.as_str()) {
            p.entry.site_override = None;
        } else {
            p.entry.site_override = Some(SiteOverride {
                from_origin: from,
                url: target_origin,
                auto,
                updated_at: crate::store::now(),
            });
        }
        p.entry.detected_site_change = None;
        p.revision = uuid::Uuid::new_v4().to_string();
        p.error = None;
        self.sessions.release_plugin(id);
        self.image_diagnostics.clear(id);
        if let Some(w) = p.worker.take() {
            w.stop();
        }
        Self::sync_site_state(p);
        if p.entry.effective_enabled() {
            if let Err(e) = self.initialize(p, false).await {
                p.error = Some(e);
            }
        }
    }

    pub async fn site_set(
        &self,
        id: &str,
        url: &str,
        from_origin: Option<&str>,
    ) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let info = {
            let mut p = plugin.lock().await;
            let strict = p.network.strict();
            let allow_http = p.entry.meta.allow_insecure_http;
            let target_origin = validate_site_origin(url, allow_http, strict)?;
            let explicit_from = from_origin
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|raw| validate_site_origin(raw, allow_http, strict))
                .transpose()?;
            let from = resolved_from_origin(&p.entry, p.base_site_origin.as_deref(), explicit_from);
            let has_endpoints = !p.entry.endpoint.is_null()
                || self
                    .methods(&p)
                    .is_some_and(|m| m.iter().any(|name| name == "endpoints.list"));
            if !has_endpoints && from.is_none() {
                return Err(PluginError::invalid(
                    "该插件未声明默认站点，请填写原站点地址",
                ));
            }
            self.apply_site_locked(id, &mut p, from, target_origin, false)
                .await;
            self.info(&p)
        };
        self.save().await?;
        Ok(info)
    }

    pub async fn site_reset(&self, id: &str) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let info = {
            let mut p = plugin.lock().await;
            p.entry.site_override = None;
            p.entry.detected_site_change = None;
            p.revision = uuid::Uuid::new_v4().to_string();
            p.error = None;
            self.sessions.release_plugin(id);
        self.image_diagnostics.clear(id);
            if let Some(w) = p.worker.take() {
                w.stop();
            }
            Self::sync_site_state(&p);
            if p.entry.effective_enabled() {
                if let Err(e) = self.initialize(&mut p, false).await {
                    p.error = Some(e);
                }
            }
            self.info(&p)
        };
        self.save().await?;
        Ok(info)
    }

    pub async fn site_set_auto_adjust(&self, id: &str, enabled: bool) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let info = {
            let mut p = plugin.lock().await;
            p.entry.site_auto_adjust = enabled;
            self.info(&p)
        };
        self.save().await?;
        Ok(info)
    }

    pub async fn site_apply_detected(&self, id: &str) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let info = {
            let mut p = plugin.lock().await;
            let detected = p
                .entry
                .detected_site_change
                .clone()
                .ok_or_else(|| PluginError::invalid("当前没有待应用的站点变更"))?;
            let valid_to = validate_site_origin(
                &detected.to_origin,
                p.entry.meta.allow_insecure_http,
                p.network.strict(),
            )?;
            let from = resolved_from_origin(&p.entry, p.base_site_origin.as_deref(), None)
                .or(Some(detected.from_origin));
            self.apply_site_locked(id, &mut p, from, valid_to, false)
                .await;
            self.info(&p)
        };
        self.save().await?;
        Ok(info)
    }

    pub async fn site_dismiss_detected(&self, id: &str) -> Result<PluginInfo> {
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let info = {
            let mut p = plugin.lock().await;
            p.entry.detected_site_change = None;
            self.info(&p)
        };
        self.save().await?;
        Ok(info)
    }

    pub async fn site_detect(&self, id: &str, request_id: String) -> Result<Value> {
        let op = self.distribution.begin(&request_id)?;
        let (network, active_origin, allow_http) = {
            let plugin = self.get(id).await?;
            let p = plugin.lock().await;
            let active = effective_site_origin(&p.entry, p.base_site_origin.as_deref())
                .ok_or_else(|| PluginError::invalid("该插件没有可检测的站点地址，请先手动填写"))?;
            (p.network.clone(), active, p.entry.meta.allow_insecure_http)
        };
        let probe_url = format!("{}/", active_origin.trim_end_matches('/'));
        let started = Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(8),
            network.probe_url(&probe_url, &op.cancel),
        )
        .await;
        if op.cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let mut item = json!({
            "url": active_origin,
            "latencyMs": started.elapsed().as_millis() as u64,
            "applied": false,
        });
        let mut applied = false;
        match result {
            Ok(Ok((response, redirect_status))) => {
                let status = response.status().as_u16();
                let final_url = response.url().as_str().to_owned();
                let final_origin = response.url().origin().ascii_serialization();
                item["status"] = json!(status);
                item["ok"] = json!(response.status().is_success());
                if let Some(rs) = redirect_status.filter(|_| final_origin != active_origin) {
                    item["finalUrl"] = json!(final_url);
                    item["redirectedOrigin"] = json!(final_origin);
                    item["redirectStatus"] = json!(rs);
                    if let Ok(valid_to) =
                        validate_site_origin(&final_origin, allow_http, network.strict())
                    {
                        let detected = DetectedSiteChange {
                            from_origin: active_origin.clone(),
                            to_origin: valid_to,
                            status: rs,
                            final_status: Some(status),
                            detected_at: crate::store::now(),
                        };
                        applied = self.reconcile_site_change(id, detected).await?;
                    }
                }
            }
            Ok(Err(e)) => {
                item["ok"] = json!(false);
                item["error"] = json!(e.message);
            }
            Err(_) => {
                item["ok"] = json!(false);
                item["error"] = json!("探测超时");
            }
        }
        item["applied"] = json!(applied);
        let info = {
            let plugin = self.get(id).await?;
            let p = plugin.lock().await;
            self.info(&p)
        };
        item["plugin"] = json!(info);
        Ok(item)
    }

    pub async fn endpoint_list(
        &self,
        id: &str,
        refresh: bool,
        request_id: String,
    ) -> Result<Value> {
        let revision = self.revision(id).await?;
        let endpoints = self
            .call(id, "endpoints.list", json!({"refresh":refresh}), request_id)
            .await?;
        let selected = {
            let plugin = self.get(id).await?;
            let p = plugin.lock().await;
            endpoints
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .find(|e| e["id"] == p.entry.endpoint["id"])
                        .or_else(|| a.first())
                })
                .ok_or_else(|| PluginError::internal("线路列表为空，保留原线路"))?
                .clone()
        };
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        {
            let mut p = plugin.lock().await;
            if p.revision != revision || !p.entry.effective_enabled() {
                return Err(PluginError::cancelled());
            }
            if p.entry.endpoint != selected {
                let before_effective = effective_endpoint(&p.entry);
                p.entry.endpoint = selected;
                if p.entry.site_override.as_ref().is_some_and(|ov| {
                    p.entry.endpoint["url"].as_str() == Some(ov.url.as_str())
                }) {
                    p.entry.site_override = None;
                }
                let source = std::fs::read_to_string(
                    self.root.join(&p.entry.meta.id).join("plugin.js"),
                )
                .unwrap_or_default();
                p.base_site_origin = derive_base_site_origin(&p.entry, &source);
                Self::sync_site_state(&p);
                let next_effective = effective_endpoint(&p.entry);
                if before_effective != next_effective {
                    self.sessions.release_plugin(id);
        self.image_diagnostics.clear(id);
                    if let Some(w) = p.worker.take() {
                        w.stop_and_wait().await?;
                    }
                    p.revision = uuid::Uuid::new_v4().to_string();
                    if let Err(e) = self.initialize(&mut p, false).await {
                        p.error = Some(e);
                    }
                }
            }
        }
        self.save().await?;
        Ok(endpoints)
    }

    pub async fn endpoint_probe(&self, id: &str, request_id: String) -> Result<Value> {
        let op = self.distribution.begin(&request_id)?;
        let listing = self.call(id, "endpoints.list", json!({"refresh":false}), request_id);
        let endpoints = tokio::select! { _=op.cancel.cancelled()=>return Err(PluginError::cancelled()), result=listing=>result? };
        let (network, current_id, has_override) = {
            let plugin = self.get(id).await?;
            let p = plugin.lock().await;
            (
                p.network.clone(),
                p.entry.endpoint["id"].as_str().map(str::to_owned),
                p.entry.site_override.is_some(),
            )
        };
        let results = stream::iter(endpoints.as_array().unwrap().iter().cloned().enumerate().map(
            |(index, e)| {
                let network = network.clone();
                let cancel = op.cancel.clone();
                let current_id = current_id.clone();
                async move {
                    let started = Instant::now();
                    let raw_url = e["url"].as_str().unwrap_or_default();
                    let url = format!("{}/", raw_url.trim_end_matches('/'));
                    let result = tokio::time::timeout(
                        Duration::from_secs(8),
                        network.probe_url(&url, &cancel),
                    )
                    .await;
                    let mut item = json!({
                        "id": e["id"],
                        "url": e["url"],
                        "latencyMs": started.elapsed().as_millis() as u64,
                    });
                    let mut detected = None;
                    match result {
                        Ok(Ok((response, redirect_status))) => {
                            let status = response.status().as_u16();
                            let final_origin = response.url().origin().ascii_serialization();
                            item["status"] = json!(status);
                            item["ok"] = json!(response.status().is_success());
                            if let Some(rs) =
                                redirect_status.filter(|_| final_origin != raw_url)
                            {
                                item["finalUrl"] = json!(response.url().as_str());
                                item["redirectedOrigin"] = json!(final_origin);
                                item["redirectStatus"] = json!(rs);
                                if !has_override
                                    && e["id"].as_str() == current_id.as_deref()
                                {
                                    detected = Some(DetectedSiteChange {
                                        from_origin: raw_url.to_owned(),
                                        to_origin: final_origin,
                                        status: rs,
                                        final_status: Some(status),
                                        detected_at: crate::store::now(),
                                    });
                                }
                            }
                        }
                        Ok(Err(e)) => {
                            item["ok"] = json!(false);
                            item["error"] = json!(e.message);
                        }
                        Err(_) => {
                            item["ok"] = json!(false);
                            item["error"] = json!("探测超时");
                        }
                    }
                    (index, item, detected)
                }
            },
        ))
        .buffer_unordered(4)
        .collect::<Vec<_>>()
        .await;
        if op.cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let mut results = results;
        results.sort_by_key(|(i, _, _)| *i);
        let pending_change = results.iter().find_map(|(_, _, change)| change.clone());
        if let Some(change) = pending_change {
            let _ = self.reconcile_site_change(id, change).await;
        }
        Ok(json!(results
            .into_iter()
            .map(|(_, v, _)| v)
            .collect::<Vec<_>>()))
    }
}