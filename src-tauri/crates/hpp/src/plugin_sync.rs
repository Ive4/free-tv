use super::{
    distribution::{PluginOrigin, SubscriptionPreview, JS_LIMIT},
    ImportKind, IndexEntry, PluginManager,
};
use crate::{
    model,
    webdav::{decode_backup, encode_backup, is_encrypted_backup, Connection, WebDav},
    PluginError, Result,
};
use reqwest::header::HeaderValue;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const LEGACY_CONFIG_VERSION: u32 = 1;
const SOURCES_CONFIG_VERSION: u32 = 2;
const FULL_CONFIG_VERSION: u32 = 3;
const PREVIEW_LIFETIME: Duration = Duration::from_secs(900);
const MAX_RESTORE_BYTES: usize = 64 * 1024 * 1024;
const MAX_RESTORE_SOURCES: usize = 500;

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum SyncMode {
    #[default]
    Merge,
    Overwrite,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Configuration {
    version: u32,
    plugins: BTreeMap<String, PluginPreference>,
    groups: BTreeMap<String, bool>,
    order: Vec<String>,
    subscriptions: Vec<RemoteSource>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    lookup_legacy: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PluginPreference {
    enabled: bool,
    settings: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<RemoteSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshot: Option<PluginSnapshot>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PluginSnapshot {
    code: String,
    source: Option<String>,
    origin: Option<PluginOrigin>,
    endpoint: Value,
    source_invalid: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    site_override: Option<super::SiteOverride>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    site_auto_adjust: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    image_rules: Vec<crate::repair::ImageRepairRule>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RemoteSource {
    location: String,
    kind: ImportKind,
}

struct LocalConfiguration {
    configuration: Configuration,
    entries: BTreeMap<String, IndexEntry>,
    group_keys: BTreeMap<String, String>,
    local_collections: BTreeSet<String>,
}

struct PreparedInstall {
    code: String,
    meta: model::Meta,
    source: Option<String>,
    origin: Option<PluginOrigin>,
}

#[derive(Default)]
struct Changes {
    entries: BTreeMap<String, IndexEntry>,
    enabled: Vec<Value>,
    groups: BTreeMap<String, Value>,
    settings: Vec<Value>,
    subscriptions: Vec<SubscriptionPreview>,
    updated_subscriptions: Vec<String>,
    removed_subscriptions: Vec<String>,
    missing: Vec<String>,
    order: Option<Vec<String>>,
}

enum Operation {
    Upload {
        dav: WebDav,
        body: Vec<u8>,
        etag: Option<HeaderValue>,
    },
    Download {
        remote: Configuration,
        baseline: [u8; 32],
        mode: SyncMode,
        missing: Vec<String>,
    },
}

struct Pending {
    token: String,
    created: Instant,
    operation: Operation,
}

#[derive(Default)]
pub(super) struct PluginSync(Mutex<Option<Pending>>);

fn expired() -> PluginError {
    PluginError::invalid("同步预览已失效，请重新读取")
}

impl PluginSync {
    fn stage(&self, operation: Operation) -> String {
        let token = uuid::Uuid::new_v4().to_string();
        *self.0.lock().unwrap() = Some(Pending {
            token: token.clone(),
            created: Instant::now(),
            operation,
        });
        token
    }

    fn take(&self, token: &str) -> Result<Operation> {
        let mut pending = self.0.lock().unwrap();
        if pending.as_ref().is_none_or(|p| p.token != token) {
            return Err(expired());
        }
        let pending = pending.take().unwrap();
        if pending.created.elapsed() >= PREVIEW_LIFETIME {
            return Err(expired());
        }
        Ok(pending.operation)
    }

    fn discard(&self, token: &str) {
        let mut pending = self.0.lock().unwrap();
        if pending.as_ref().is_some_and(|p| p.token == token) {
            pending.take();
        }
    }
}

fn subscription_url(location: &str) -> Option<url::Url> {
    let url = remote_url(location)?;
    (url.query().is_none() && url.fragment().is_none()).then_some(url)
}

fn remote_url(location: &str) -> Option<url::Url> {
    model::url(location, true, false).ok()?;
    url::Url::parse(location).ok()
}

fn plugin_source(entry: &IndexEntry) -> Option<RemoteSource> {
    let from_import = entry
        .origin
        .as_ref()
        .map(|origin| {
            let kind = match origin.kind.as_str() {
                crate::kazumi::KIND => ImportKind::Kazumi,
                crate::miru::KIND => ImportKind::Miru,
                crate::m3u::KIND => ImportKind::M3u,
                kind if crate::tvbox::Origin::from_kind(kind).is_some() => ImportKind::TvBox,
                _ => ImportKind::Hpp,
            };
            (origin.manifest.as_deref().unwrap_or(&origin.location), kind)
        })
        .or_else(|| {
            entry
                .source
                .as_deref()
                .map(|location| (location, ImportKind::Hpp))
        });
    from_import
        .into_iter()
        .chain(
            entry
                .meta
                .update_url
                .as_deref()
                .map(|location| (location, ImportKind::Hpp)),
        )
        .find_map(|(location, kind)| {
            subscription_url(location)?;
            // Adapted plugin IDs depend on the original input URL.
            Some(RemoteSource {
                location: location.into(),
                kind,
            })
        })
}

fn syncable_type(definition: &Value) -> bool {
    matches!(
        definition["type"].as_str(),
        Some("switch" | "number" | "select")
    )
}

fn syncable_setting(definition: &Value, value: &Value) -> bool {
    syncable_type(definition) && model::validate_setting(definition, value).is_ok()
}

fn merge_order(destination: &[String], source: Vec<String>) -> Vec<String> {
    let source_ids: BTreeSet<_> = source.iter().map(String::as_str).collect();
    let mut prioritized = source.iter();
    let mut order: Vec<_> = destination
        .iter()
        .map(|id| {
            if source_ids.contains(id.as_str()) {
                prioritized.next().unwrap()
            } else {
                id
            }
        })
        .cloned()
        .collect();
    order.extend(prioritized.cloned());
    order
}

impl Configuration {
    fn parse(body: &[u8], password: &str) -> Result<Self> {
        let encrypted = is_encrypted_backup(body);
        let body = decode_backup(body, password)?;
        let mut config: Self = serde_json::from_slice(&body)
            .map_err(|_| PluginError::invalid("WebDAV 上的插件配置格式无效"))?;
        if !matches!(
            config.version,
            LEGACY_CONFIG_VERSION | SOURCES_CONFIG_VERSION | FULL_CONFIG_VERSION
        ) {
            return Err(PluginError::new(
                "UNSUPPORTED",
                "WebDAV 插件配置版本不受支持",
            ));
        }
        if config.full() != encrypted
            || (config.lookup_legacy && !config.full())
            || config.plugins.values().any(|plugin| {
                plugin.snapshot.as_ref().is_some_and(|snapshot| {
                    !config.full()
                        || snapshot.code.len() > JS_LIMIT
                        || !(snapshot.endpoint.is_null()
                            || model::validate_result(
                                "endpoints.list",
                                json!([snapshot.endpoint]),
                                true,
                            )
                            .is_ok())
                        || snapshot.site_override.as_ref().is_some_and(|ov| {
                            super::endpoints::validate_site_origin(&ov.url, true, false).is_err()
                                || ov.from_origin.as_deref().is_some_and(|from| {
                                    super::endpoints::validate_site_origin(from, true, false).is_err()
                                })
                        })
                        || crate::repair::validate_image_rules(&snapshot.image_rules, true, false).is_err()
                })
            })
        {
            return Err(PluginError::invalid("完整插件备份格式无效"));
        }
        if config.plugins.keys().any(|id| {
            id.is_empty()
                || id.len() > 64
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
        }) || config.groups.keys().any(|id| {
            id.len() != 64
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
        }) {
            return Err(PluginError::invalid("WebDAV 插件配置中的标识无效"));
        }
        let order: BTreeSet<_> = config.order.iter().collect();
        if order.len() != config.plugins.len()
            || order.len() != config.order.len()
            || !config.plugins.keys().all(|id| order.contains(id))
        {
            return Err(PluginError::invalid("WebDAV 插件配置中的顺序无效"));
        }
        if config
            .plugins
            .values()
            .filter_map(|plugin| plugin.source.as_ref())
            .any(|source| {
                config.version == LEGACY_CONFIG_VERSION
                    || subscription_url(&source.location).is_none()
            })
        {
            return Err(PluginError::invalid(
                "WebDAV 插件配置包含不可同步的插件地址",
            ));
        }
        let mut locations = BTreeSet::new();
        let parse_url = if config.full() {
            remote_url
        } else {
            subscription_url
        };
        for subscription in &mut config.subscriptions {
            let url = parse_url(&subscription.location)
                .ok_or_else(|| PluginError::invalid("WebDAV 插件配置包含不可同步的订阅地址"))?;
            subscription.location = url.to_string();
            if !locations.insert(subscription.location.clone()) {
                return Err(PluginError::invalid("WebDAV 插件配置包含重复的订阅地址"));
            }
        }
        Ok(config)
    }

    fn merge_from(&mut self, source: Configuration, entries: &BTreeMap<String, IndexEntry>) {
        // An installed plugin supplies the schema for settings already in the remote file.
        for (id, plugin) in &mut self.plugins {
            if let Some(entry) = entries.get(id).filter(|_| plugin.snapshot.is_none()) {
                plugin.settings.retain(|key, value| {
                    entry
                        .meta
                        .settings
                        .iter()
                        .find(|definition| definition["key"] == *key)
                        .is_none_or(|definition| syncable_setting(definition, value))
                });
            }
        }
        for (id, plugin) in source.plugins {
            if plugin.snapshot.is_some() {
                self.plugins.insert(id, plugin);
                continue;
            }
            match self.plugins.entry(id) {
                std::collections::btree_map::Entry::Occupied(mut existing) => {
                    let existing = existing.get_mut();
                    existing.enabled = plugin.enabled;
                    existing.settings.extend(plugin.settings);
                    if plugin.source.is_some() {
                        existing.source = plugin.source;
                    }
                }
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(plugin);
                }
            }
        }
        self.groups.extend(source.groups);
        self.order = merge_order(&self.order, source.order);
        let subscriptions: BTreeMap<_, _> = self
            .subscriptions
            .drain(..)
            .chain(source.subscriptions)
            .map(|sub| (sub.location.clone(), sub))
            .collect();
        self.subscriptions = subscriptions.into_values().collect();
    }

    fn full(&self) -> bool {
        self.version == FULL_CONFIG_VERSION
    }

    fn update_version(&mut self, full: bool) {
        self.lookup_legacy = full && self.can_lookup_legacy();
        self.version = if full {
            FULL_CONFIG_VERSION
        } else if self.plugins.values().any(|plugin| plugin.source.is_some()) {
            SOURCES_CONFIG_VERSION
        } else {
            LEGACY_CONFIG_VERSION
        };
    }

    fn can_lookup_legacy(&self) -> bool {
        (self.version == LEGACY_CONFIG_VERSION || self.lookup_legacy)
            && !self.subscriptions.is_empty()
    }
}

impl LocalConfiguration {
    async fn capture(manager: &PluginManager, order: &[String], full: bool) -> Self {
        let entries = manager.index_entries().await;
        let mut plugins = BTreeMap::new();
        let mut groups = BTreeMap::new();
        let mut group_keys = BTreeMap::new();
        let mut legacy_tvbox_lists = BTreeSet::new();
        for (id, entry) in &entries {
            if let Some((kind, address)) = entry.group_key() {
                // Match the same imported list without serializing its address or local path.
                let key = format!("{:x}", Sha256::digest(format!("{kind}\0{address}")));
                groups.insert(key.clone(), !entry.group_disabled);
                group_keys.insert(id.clone(), key);
                if kind == "tvbox" {
                    legacy_tvbox_lists.insert(address);
                }
            }
            let settings = entry
                .meta
                .settings
                .iter()
                .filter_map(|definition| {
                    let key = definition["key"].as_str().unwrap();
                    let value = entry.settings.get(key)?;
                    ((full || syncable_type(definition))
                        && model::validate_setting(definition, value).is_ok())
                    .then(|| (key.into(), value.clone()))
                })
                .collect();
            plugins.insert(
                id.clone(),
                PluginPreference {
                    enabled: entry.enabled,
                    settings,
                    source: plugin_source(entry),
                    snapshot: None,
                },
            );
        }
        let mut local_collections = BTreeSet::new();
        let subscriptions = manager
            .update_state()
            .subscriptions
            .into_iter()
            .filter_map(|subscription| {
                let location = if full {
                    remote_url(&subscription.location)?
                } else {
                    subscription_url(&subscription.location)?
                }
                .to_string();
                let kind = match subscription.kind {
                    Some(kind) => match kind.import_kind() {
                        Some(kind) => kind,
                        None => {
                            local_collections.insert(location);
                            return None;
                        }
                    },
                    None if legacy_tvbox_lists.contains(&location) => ImportKind::TvBox,
                    None => ImportKind::Hpp,
                };
                Some(RemoteSource { location, kind })
            })
            .collect();
        // The host's default order is the installed index order, followed only when not customized.
        let mut seen = BTreeSet::new();
        let order = order
            .iter()
            .filter(|id| entries.contains_key(*id))
            .chain(entries.keys())
            .filter(|id| seen.insert(*id))
            .cloned()
            .collect();
        Self {
            configuration: Configuration {
                version: if full {
                    FULL_CONFIG_VERSION
                } else {
                    LEGACY_CONFIG_VERSION
                },
                plugins,
                groups,
                order,
                subscriptions,
                lookup_legacy: false,
            },
            entries,
            group_keys,
            local_collections,
        }
    }

    fn add_snapshots(&mut self, manager: &PluginManager) -> Result<()> {
        let mut remaining = MAX_RESTORE_BYTES;
        for (id, entry) in &self.entries {
            let code = std::fs::read_to_string(manager.root.join(id).join("plugin.js")).map_err(
                |error| PluginError::internal(format!("无法读取插件 {id} 的文件：{error}")),
            )?;
            if code.len() > JS_LIMIT || code.len() > remaining {
                return Err(PluginError::new("WEBDAV_SIZE", "插件备份超出大小上限"));
            }
            remaining -= code.len();
            self.configuration.plugins.get_mut(id).unwrap().snapshot = Some(PluginSnapshot {
                code,
                source: entry.source.clone(),
                origin: entry.origin.clone(),
                endpoint: entry.endpoint.clone(),
                source_invalid: entry.source_invalid,
                site_override: entry.site_override.clone(),
                site_auto_adjust: entry.site_auto_adjust,
                image_rules: entry.image_rules.clone(),
            });
        }
        Ok(())
    }

    fn fingerprint(&self) -> [u8; 32] {
        // A plugin update can change a setting's options or default without changing stored values.
        let entries: Vec<_> = self
            .entries
            .values()
            .map(|entry| {
                (
                    &entry.meta.name,
                    &entry.meta.version,
                    &entry.meta.settings,
                    &entry.source,
                    &entry.origin,
                    &entry.endpoint,
                    &entry.site_override,
                    entry.site_auto_adjust,
                    &entry.image_rules,
                    entry.source_invalid,
                )
            })
            .collect();
        let state = serde_json::to_vec(&(
            &self.configuration,
            &self.group_keys,
            &self.local_collections,
            entries,
        ))
        .unwrap();
        Sha256::digest(state).into()
    }

    fn changes(&self, remote: &Configuration, stored_order: &[String], mode: SyncMode) -> Changes {
        let mut changes = Changes::default();
        for (id, current) in &self.entries {
            let mut entry = current.clone();
            if let Some((key, enabled)) = self
                .group_keys
                .get(id)
                .and_then(|key| remote.groups.get(key).map(|enabled| (key, *enabled)))
            {
                if enabled == current.group_disabled {
                    entry.group_disabled = !enabled;
                    changes.groups.entry(key.clone()).or_insert_with(|| {
                        let name = current
                            .origin
                            .as_ref()
                            .and_then(|origin| {
                                origin
                                    .collection_name
                                    .as_deref()
                                    .or(origin.manifest_name.as_deref())
                            })
                            .filter(|name| !name.is_empty())
                            .unwrap_or(&current.meta.name);
                        json!({"name": name, "enabled": enabled})
                    });
                }
            }
            if let Some(preference) = remote.plugins.get(id) {
                let name = &current.meta.name;
                if current.enabled != preference.enabled {
                    entry.enabled = preference.enabled;
                    changes
                        .enabled
                        .push(json!({"id": id, "name": name, "enabled": entry.enabled}));
                }
                let full = preference.snapshot.is_some();
                if let Some(snapshot) = &preference.snapshot {
                    entry.endpoint = snapshot.endpoint.clone();
                    entry.source_invalid = snapshot.source_invalid;
                    entry.site_override = snapshot.site_override.clone();
                    entry.site_auto_adjust = snapshot.site_auto_adjust;
                    entry.image_rules = snapshot.image_rules.clone();
                    entry.detected_site_change = None;
                }
                let mut count = 0;
                for definition in &current.meta.settings {
                    let key = definition["key"].as_str().unwrap();
                    if !full && !syncable_type(definition) {
                        continue;
                    }
                    match preference.settings.get(key) {
                        Some(value)
                            if model::validate_setting(definition, value).is_ok()
                                && Some(value) != current.settings.get(key) =>
                        {
                            entry.settings.insert(key.into(), value.clone());
                            count += 1;
                        }
                        None if mode == SyncMode::Overwrite => {
                            if entry.settings.remove(key).is_some() {
                                count += 1;
                            }
                        }
                        _ => {}
                    }
                }
                if count > 0 {
                    changes
                        .settings
                        .push(json!({"id": id, "name": name, "count": count}));
                }
            }
            if entry.enabled != current.enabled
                || entry.group_disabled != current.group_disabled
                || entry.settings != current.settings
                || entry.endpoint != current.endpoint
                || entry.site_override != current.site_override
                || entry.site_auto_adjust != current.site_auto_adjust
                || entry.image_rules != current.image_rules
                || entry.source_invalid != current.source_invalid
            {
                changes.entries.insert(id.clone(), entry);
            }
        }
        changes.missing = remote
            .plugins
            .keys()
            .filter(|id| !self.entries.contains_key(*id))
            .cloned()
            .collect();
        let existing: BTreeMap<_, _> = self
            .configuration
            .subscriptions
            .iter()
            .map(|sub| (sub.location.as_str(), sub.kind))
            .collect();
        for sub in &remote.subscriptions {
            if self.local_collections.contains(&sub.location) {
                continue;
            }
            match existing.get(sub.location.as_str()) {
                Some(kind) if *kind == sub.kind => continue,
                Some(_) => changes.updated_subscriptions.push(sub.location.clone()),
                None => {}
            }
            // Already canonical and checked by Configuration::parse.
            let url = url::Url::parse(&sub.location).unwrap();
            changes.subscriptions.push(SubscriptionPreview {
                location: sub.location.clone(),
                kind: sub.kind.into(),
                name: url.host_str().unwrap().into(),
                description: String::new(),
            });
        }
        if mode == SyncMode::Overwrite {
            let incoming: BTreeSet<_> = remote
                .subscriptions
                .iter()
                .map(|sub| sub.location.as_str())
                .collect();
            changes.removed_subscriptions = existing
                .keys()
                .filter(|location| !incoming.contains(*location))
                .map(|location| (*location).to_owned())
                .collect();
        }

        // Reorder the matching plugins in their current slots. Keep local-only plugins in place.
        let matching = remote
            .order
            .iter()
            .filter(|id| self.entries.contains_key(*id))
            .cloned()
            .collect();
        let mut order = merge_order(&self.configuration.order, matching);
        if order != self.configuration.order {
            order.extend(
                stored_order
                    .iter()
                    .filter(|id| !self.entries.contains_key(*id))
                    .cloned(),
            );
            changes.order = Some(order);
        }
        changes
    }
}

impl PluginManager {
    async fn prepare_sync_installs(
        &self,
        remote: &Configuration,
        missing: &[String],
        cancel: &CancellationToken,
    ) -> (BTreeMap<String, PreparedInstall>, BTreeMap<String, String>) {
        let mut sources = BTreeMap::<&RemoteSource, BTreeSet<&str>>::new();
        let legacy = remote.can_lookup_legacy();
        let mut legacy_ids = BTreeSet::new();
        let mut failures = BTreeMap::new();
        let mut prepared = BTreeMap::new();
        let mut remaining_bytes = MAX_RESTORE_BYTES;
        for id in missing {
            let plugin = &remote.plugins[id];
            if let Some(snapshot) = &plugin.snapshot {
                match Self::inspect_document(&snapshot.code).await {
                    Ok(meta) if meta.id == *id => {
                        remaining_bytes -= snapshot.code.len();
                        prepared.insert(
                            id.clone(),
                            PreparedInstall {
                                code: snapshot.code.clone(),
                                meta,
                                source: snapshot.source.clone(),
                                origin: snapshot.origin.clone(),
                            },
                        );
                    }
                    Ok(_) => {
                        failures.insert(id.clone(), "备份中的文件与插件 ID 不一致".into());
                    }
                    Err(error) => {
                        failures.insert(id.clone(), error.message);
                    }
                }
                continue;
            }
            if let Some(source) = &plugin.source {
                sources.entry(source).or_default().insert(id.as_str());
            } else if legacy {
                legacy_ids.insert(id.as_str());
            } else {
                continue;
            }
            failures.insert(id.clone(), "来源中未找到匹配的插件".into());
        }
        let sources = sources.iter().map(|(source, ids)| (*source, ids)).chain(
            remote
                .subscriptions
                .iter()
                .filter(|_| legacy)
                .map(|source| (source, &legacy_ids)),
        );

        for (source, ids) in sources.take(MAX_RESTORE_SOURCES) {
            if ids.iter().all(|id| prepared.contains_key(*id)) {
                continue;
            }
            let candidates = match self
                .sync_candidates(&source.location, source.kind, cancel)
                .await
            {
                Ok(candidates) => candidates,
                Err(error) => {
                    for &id in ids {
                        if !prepared.contains_key(id) {
                            failures.insert(id.into(), error.message.clone());
                        }
                    }
                    continue;
                }
            };
            let mut matching = BTreeMap::new();
            for candidate in candidates {
                let id = candidate.info.id.clone();
                if ids.contains(id.as_str()) && !prepared.contains_key(id.as_str()) {
                    matching
                        .entry(id)
                        .and_modify(|slot| *slot = None)
                        .or_insert(Some(candidate));
                }
            }
            for (id, candidate) in matching {
                let install = async {
                    let candidate =
                        candidate.ok_or_else(|| PluginError::invalid("来源包含重复的插件 ID"))?;
                    if let Some(error) = candidate.info.error {
                        return Err(error);
                    }
                    if candidate.code.is_none()
                        && subscription_url(&candidate.origin.location).is_none()
                    {
                        return Err(PluginError::invalid("插件文件地址不适合自动安装"));
                    }
                    let code = self.candidate_code(&candidate, cancel).await?;
                    if code.len() > remaining_bytes {
                        return Err(PluginError::invalid("本次恢复已达到插件文件大小上限"));
                    }
                    let meta = Self::inspect_document(&code).await?;
                    if meta.id != id
                        || candidate
                            .expected
                            .as_ref()
                            .is_some_and(|(id, version)| id != &meta.id || version != &meta.version)
                    {
                        return Err(PluginError::invalid("文件的插件 ID 或版本与来源不一致"));
                    }
                    Ok(PreparedInstall {
                        code,
                        meta,
                        source: Some(
                            candidate
                                .origin
                                .manifest
                                .as_ref()
                                .unwrap_or(&candidate.origin.location)
                                .clone(),
                        ),
                        origin: Some(candidate.origin),
                    })
                }
                .await;
                match install {
                    Ok(install) => {
                        remaining_bytes -= install.code.len();
                        failures.remove(&id);
                        prepared.insert(id, install);
                    }
                    Err(error) => {
                        failures.insert(id, error.message);
                    }
                }
            }
        }
        (prepared, failures)
    }

    pub(crate) async fn sync_operation(&self, action: &str, params: &Value) -> Result<Value> {
        let connection = || {
            let connection: Connection = serde_json::from_value(params.clone())
                .map_err(|_| PluginError::invalid("请输入有效的 WebDAV 连接设置"))?;
            WebDav::new(connection)
        };
        let order = || {
            serde_json::from_value::<Vec<String>>(params["order"].clone())
                .map_err(|_| PluginError::invalid("插件顺序无效"))
        };
        let mode = || {
            params
                .get("mode")
                .map(|value| {
                    serde_json::from_value::<SyncMode>(value.clone())
                        .map_err(|_| PluginError::invalid("请选择合并或覆盖"))
                })
                .transpose()
                .map(|mode| mode.unwrap_or_default())
        };
        let token = || params["token"].as_str().ok_or_else(expired);
        let password = || {
            params["backupPassword"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        match action {
            "test" => {
                connection()?
                    .test(params["createDirectory"].as_bool().unwrap_or(false))
                    .await?
            }
            "upload.prepare" => {
                let dav = connection()?;
                let order = order()?;
                let mode = mode()?;
                let password = password();
                let full = !password.is_empty();
                let file = dav.read().await?;
                let exists = file.is_some();
                let (etag, remote) = match file {
                    Some(file) => {
                        let etag = file.etag.ok_or_else(|| {
                            PluginError::new("WEBDAV_ETAG", "服务器未提供可用于安全覆盖的文件版本")
                        })?;
                        let remote = if mode == SyncMode::Merge {
                            let pass = password.clone();
                            Some(
                                tokio::task::spawn_blocking(move || {
                                    Configuration::parse(&file.body, &pass)
                                })
                                .await
                                .map_err(|_| PluginError::internal("无法读取插件备份"))?
                                .map_err(|err| {
                                    if err.code == "WEBDAV_BACKUP_PASSWORD" {
                                        return err;
                                    }
                                    PluginError::new(
                                        &err.code,
                                        format!("{}。可选择覆盖来替换远端文件", err.message),
                                    )
                                })?,
                            )
                        } else {
                            None
                        };
                        (Some(etag), remote)
                    }
                    None => (None, None),
                };
                let _mutation = self.mutation.lock().await;
                let mut local = LocalConfiguration::capture(self, &order, full).await;
                if full {
                    local.add_snapshots(self)?;
                }
                let (mut configuration, added_groups, kept_groups) = match remote {
                    Some(mut remote) => {
                        let added = local
                            .configuration
                            .groups
                            .keys()
                            .filter(|key| !remote.groups.contains_key(*key))
                            .count();
                        let kept = remote
                            .groups
                            .keys()
                            .filter(|key| !local.configuration.groups.contains_key(*key))
                            .count();
                        remote.merge_from(local.configuration, &local.entries);
                        (remote, added, kept)
                    }
                    None => (local.configuration, 0, 0),
                };
                drop(_mutation);
                configuration.update_version(full);
                let body = serde_json::to_vec(&configuration)
                    .map_err(|_| PluginError::internal("无法生成插件配置"))?;
                let body = encode_backup(body, password).await?;
                let token = self.sync.stage(Operation::Upload { dav, body, etag });
                return Ok(
                    json!({"token": token, "exists": exists, "addedGroups": added_groups, "keptGroups": kept_groups}),
                );
            }
            "upload" => {
                let Operation::Upload { dav, body, etag } = self.sync.take(token()?)? else {
                    return Err(expired());
                };
                dav.write(body, etag.as_ref()).await?;
            }
            "download" => {
                let dav = connection()?;
                let order = order()?;
                let mode = mode()?;
                let file = dav.read().await?.ok_or_else(|| {
                    PluginError::new("NOT_FOUND", "此 WebDAV 目录还没有 FreeTV 插件配置")
                })?;
                let password = password();
                let remote = tokio::task::spawn_blocking(move || {
                    Configuration::parse(&file.body, &password)
                })
                .await
                .map_err(|_| PluginError::internal("无法读取插件备份"))??;
                let _mutation = self.mutation.lock().await;
                let local = LocalConfiguration::capture(self, &order, remote.full()).await;
                let changes = local.changes(&remote, &order, mode);
                let install: Vec<_> = changes
                    .missing
                    .iter()
                    .filter_map(|id| {
                        let plugin = &remote.plugins[id];
                        let location = if plugin.snapshot.is_some() {
                            "备份内的插件文件"
                        } else {
                            &plugin.source.as_ref()?.location
                        };
                        Some(json!({"id": id, "location": location}))
                    })
                    .collect();
                let lookup = !changes.missing.is_empty() && remote.can_lookup_legacy();
                let token = self.sync.stage(Operation::Download {
                    remote,
                    baseline: local.fingerprint(),
                    mode,
                    missing: changes.missing.clone(),
                });
                return Ok(json!({
                    "token": token, "enabled": changes.enabled, "groups": changes.groups.into_values().collect::<Vec<_>>(),
                    "settings": changes.settings,
                    "subscriptions": changes.subscriptions.into_iter().filter(|sub| !changes.updated_subscriptions.contains(&sub.location)).map(|sub| sub.location).collect::<Vec<_>>(),
                    "updatedSubscriptions": changes.updated_subscriptions,
                    "removedSubscriptions": changes.removed_subscriptions,
                    "missing": changes.missing, "install": install, "lookup": lookup,
                    "orderChanged": changes.order.is_some(),
                }));
            }
            "apply" => {
                let order = order()?;
                let Operation::Download {
                    remote,
                    baseline,
                    mode,
                    missing,
                } = self.sync.take(token()?)?
                else {
                    return Err(expired());
                };
                let cancel = CancellationToken::new();
                let (prepared, mut failures) =
                    self.prepare_sync_installs(&remote, &missing, &cancel).await;
                let _playback = self.playback_gate.write().await;
                let _mutation = self.mutation.lock().await;
                let local = LocalConfiguration::capture(self, &order, remote.full()).await;
                if local.fingerprint() != baseline {
                    return Err(PluginError::invalid("本机插件配置已变化，请重新拉取"));
                }
                let mut installed = Vec::new();
                for (
                    id,
                    PreparedInstall {
                        code,
                        meta,
                        source,
                        origin,
                    },
                ) in prepared
                {
                    match self
                        .install_code_locked(
                            code,
                            meta,
                            source,
                            origin,
                            false,
                            Some(false),
                            None,
                            false,
                            &cancel,
                        )
                        .await
                    {
                        Ok(_) => installed.push(id),
                        Err(error) => {
                            failures.insert(id, error.message);
                        }
                    }
                }
                let local = if installed.is_empty() {
                    local
                } else {
                    LocalConfiguration::capture(self, &order, remote.full()).await
                };
                let changes = local.changes(&remote, &order, mode);
                let changed = !changes.entries.is_empty()
                    || !changes.subscriptions.is_empty()
                    || !changes.removed_subscriptions.is_empty()
                    || changes.order.is_some();
                self.commit_entries_with(changes.entries, |entries| {
                    self.updater.commit_sync_subscriptions(
                        changes.subscriptions,
                        &changes.removed_subscriptions,
                        || {
                            if entries.is_empty() {
                                Ok(())
                            } else {
                                self.save_index(entries)
                            }
                        },
                    )
                })
                .await
                .map_err(|error| {
                    if installed.is_empty() {
                        error
                    } else {
                        PluginError::new(
                            &error.code,
                            format!(
                                "已安装 {} 个插件。应用配置失败，请重新拉取。{}",
                                installed.len(),
                                error.message
                            ),
                        )
                    }
                })?;
                let unavailable: Vec<_> = changes
                    .missing
                    .into_iter()
                    .filter(|id| !failures.contains_key(id))
                    .collect();
                let failures: Vec<_> = failures
                    .into_iter()
                    .map(|(id, message)| json!({"id": id, "message": message}))
                    .collect();
                let mut result = json!({
                    "changed": changed,
                    "installed": installed,
                    "failures": failures,
                    "unavailable": unavailable,
                });
                if let Some(order) = changes.order {
                    result["order"] = json!(order);
                }
                return Ok(result);
            }
            "discard" => self.sync.discard(token()?),
            _ => return Err(PluginError::new("UNSUPPORTED", "未知插件同步操作")),
        }
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn collection_v3_capture_excludes_aggregate_root() {
        let dir = tempfile::tempdir().unwrap();
        let ordinary_url = "https://source.example/ordinary.json";
        let child_url = "https://source.example/child.json";
        std::fs::write(
            dir.path().join("updates.json"),
            json!({"subscriptions":[
                {"id":"ordinary","location":ordinary_url,"name":"Ordinary","description":"","kind":"hpp"},
                {"id":"collection","location":"https://source.example/collection.json",
                 "name":"Collection","description":"","kind":"collection"}
            ]}).to_string(),
        )
        .unwrap();
        let manager = PluginManager::with_mode(dir.path().into(), Some(false)).unwrap();
        let code = include_str!("../tests/fixtures/synthetic.js");
        let meta = crate::runtime::inspect(code).unwrap();
        manager
            .install_code_locked(
                code.into(),
                meta,
                Some(child_url.into()),
                Some(PluginOrigin {
                    kind: "hpp".into(),
                    location: "https://source.example/plugin.js".into(),
                    manifest: Some(child_url.into()),
                    manifest_name: Some("Child".into()),
                    collection: None,
                    collection_name: None,
                }),
                false,
                Some(false),
                None,
                false,
                &CancellationToken::new(),
            )
            .await
            .unwrap();

        let mut local = LocalConfiguration::capture(&manager, &[], true).await;
        local.add_snapshots(&manager).unwrap();
        let backup = serde_json::to_value(local.configuration).unwrap();
        assert_eq!(backup["version"], 3);
        assert_eq!(
            backup["subscriptions"],
            json!([{"location":ordinary_url,"kind":"hpp"}])
        );
        assert_eq!(
            backup["plugins"]["fixture.source"]["source"]["location"],
            child_url
        );
        assert_eq!(
            backup["plugins"]["fixture.source"]["snapshot"]["origin"]["manifest"],
            child_url
        );
    }
}
