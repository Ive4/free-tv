//! Distribution is a host operation. Downloads never inherit a plugin's credentials.
use super::*;
use super::distribution_collection::{self as collection, CollectionInclude, CollectionManifest};
use crate::{kazumi, m3u, miru, tvbox};
use crate::disk_cache::{Entry as CacheEntry, Kind as CacheKind, Metadata as CacheMetadata};
use reqwest::{header::HeaderMap, Method, StatusCode};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::LazyLock;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use url::Url;

pub(super) const JS_LIMIT: usize = 2 * 1024 * 1024;
const MANIFEST_LIMIT: usize = 1024 * 1024;
const TVBOX_LIMIT: usize = 4 * 1024 * 1024;
const MANIFEST_ENTRIES: usize = 500;
const TVBOX_ENTRIES: usize = 2000;
const PASTED_CONTENT: &str = "粘贴的内容";
const PHONE_SOURCE: &str = "来自手机";
const TRANSFER_CODE_LIMIT: usize = 8 * JS_LIMIT;

pub(crate) enum ImportInput {
    Locations(Vec<String>),
    Content(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PreviewMode {
    Auto,
    Source(ImportKind),
    Collection,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImportKind {
    Hpp,
    TvBox,
    Kazumi,
    Miru,
    M3u,
}

impl ImportKind {
    fn label(self) -> &'static str {
        match self {
            Self::Hpp => "FreeTV 插件",
            Self::TvBox => "TVBox 配置",
            Self::Kazumi => kazumi::LABEL,
            Self::Miru => miru::LABEL,
            Self::M3u => m3u::LABEL,
        }
    }

    fn document_limit(self) -> usize {
        match self {
            Self::Hpp | Self::Kazumi | Self::Miru | Self::M3u => JS_LIMIT,
            Self::TvBox => TVBOX_LIMIT,
        }
    }

    fn entry_limit(self) -> usize {
        match self {
            Self::Hpp | Self::Kazumi | Self::Miru | Self::M3u => MANIFEST_ENTRIES,
            Self::TvBox => TVBOX_ENTRIES,
        }
    }
}

/// A platform adapter for user-selected documents with opaque provider URIs.
/// Reads must stop at limit + 1 bytes. The core validates size and UTF-8.
pub trait DocumentReader: Send + Sync {
    fn read(&self, location: &str, limit: usize) -> Result<Vec<u8>>;
    fn resolve_relative(&self, _base: &str, _reference: &str) -> Result<String> {
        Err(PluginError::new(
            "UNSUPPORTED",
            "请先选择列表所在目录并授权，或分别选择插件文件",
        ))
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginOrigin {
    pub kind: String,
    pub location: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection_name: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginTransferFile {
    id: String,
    name: String,
    version: String,
    code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<PluginOrigin>,
}

fn transfer_kind(origin: &PluginOrigin) -> ImportKind {
    if tvbox::Origin::from_kind(&origin.kind).is_some() {
        ImportKind::TvBox
    } else {
        match origin.kind.as_str() {
            kazumi::KIND => ImportKind::Kazumi,
            miru::KIND => ImportKind::Miru,
            m3u::KIND => ImportKind::M3u,
            _ => ImportKind::Hpp,
        }
    }
}

fn portable_origin(mut origin: PluginOrigin) -> Option<PluginOrigin> {
    let remote_location = model::url(&origin.location, true, false).is_ok();
    if !remote_location {
        origin.location = PHONE_SOURCE.into();
    }
    origin.manifest = origin.manifest.filter(|url| model::url(url, true, false).is_ok());
    if origin.manifest.is_none() {
        origin.manifest_name = None;
    }
    origin.collection = origin.collection.filter(|url| model::url(url, true, false).is_ok());
    if origin.collection.is_none() {
        origin.collection_name = None;
    }
    if transfer_kind(&origin) == ImportKind::Hpp {
        origin.kind = if origin.manifest.is_some() {
            "manifest"
        } else if remote_location {
            "url"
        } else {
            return None;
        }.into();
    }
    Some(origin)
}
#[derive(Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub code: String,
    pub entry: IndexEntry,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VersionRelation {
    New,
    Upgrade,
    Same,
    Downgrade,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstalledSummary {
    pub version: String,
    pub status: String,
    pub enabled: bool,
    pub source_invalid: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_check: Option<SourceCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_location: Option<String>,
    pub same_origin: bool,
    pub has_site_override: bool,
    pub has_detected_site_change: bool,
    pub image_rule_count: usize,
    pub has_image_failure: bool,
    pub can_restore: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_code: Option<bool>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportItem {
    pub key: String,
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub source: String,
    pub installed_version: Option<String>,
    pub error: Option<PluginError>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ImportKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matches_installed_origin: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version_relation: Option<VersionRelation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_summary: Option<InstalledSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces_id: Option<String>,
}
#[derive(Clone, Serialize)]
pub struct ImportSourceGroup {
    pub id: String,
    pub name: String,
    pub location: String,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewLoadingState {
    pub completed_sources: usize,
    pub total_sources: usize,
    pub current_source: String,
    pub active: bool,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewProgress {
    pub revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<ImportPreview>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unchanged: bool,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    pub token: String,
    pub name: String,
    pub description: String,
    pub items: Vec<ImportItem>,
    pub updates_only: bool,
    pub subscriptions: Vec<SubscriptionPreview>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<ImportSourceGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loading: Option<PreviewLoadingState>,
}
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SubscriptionKind {
    Hpp,
    TvBox,
    Kazumi,
    Miru,
    M3u,
    Collection,
}

impl From<ImportKind> for SubscriptionKind {
    fn from(kind: ImportKind) -> Self {
        match kind {
            ImportKind::Hpp => Self::Hpp,
            ImportKind::TvBox => Self::TvBox,
            ImportKind::Kazumi => Self::Kazumi,
            ImportKind::Miru => Self::Miru,
            ImportKind::M3u => Self::M3u,
        }
    }
}

impl SubscriptionKind {
    pub(super) fn import_kind(self) -> Option<ImportKind> {
        match self {
            Self::Hpp => Some(ImportKind::Hpp),
            Self::TvBox => Some(ImportKind::TvBox),
            Self::Kazumi => Some(ImportKind::Kazumi),
            Self::Miru => Some(ImportKind::Miru),
            Self::M3u => Some(ImportKind::M3u),
            Self::Collection => None,
        }
    }

    pub(super) fn canonical_location(self, location: &str) -> Result<String> {
        let mut url = Url::parse(location).map_err(|_| PluginError::invalid("订阅地址无效"))?;
        if self == Self::Collection {
            if let Some(raw) = collection::github_collection_url(location) {
                return Ok(raw);
            }
            if let Some(canonical) = collection::canonical_raw_collection_url(&url) {
                url = canonical;
            }
        }
        url.set_fragment(None);
        Ok(url.into())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SubscriptionPreview {
    pub location: String,
    pub name: String,
    pub description: String,
    pub kind: SubscriptionKind,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOutcome {
    pub key: String,
    pub id: String,
    pub name: String,
    pub plugin: Option<PluginInfo>,
    pub error: Option<PluginError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub downgrade_blocked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replaced_id: Option<String>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportDowngradePending {
    pub token: String,
    pub keys: Vec<String>,
    pub install_only: bool,
}
#[derive(Serialize)]
pub struct ImportReport {
    pub items: Vec<ImportOutcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry: Option<ImportRetry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub downgrade: Option<ImportDowngradePending>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportRetry {
    token: String,
    selected: Vec<String>,
    allow_downgrade: bool,
    install_only: bool,
}
#[derive(Clone)]
pub(crate) struct ImportProgress {
    total: usize,
    completed: usize,
    failed: usize,
    current_name: String,
    installed: Vec<PluginInfo>,
    replaced_ids: Vec<String>,
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImportProgressSnapshot {
    total: usize,
    completed: usize,
    failed: usize,
    current_name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    installed: Vec<PluginInfo>,
    installed_total: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    replaced_ids: Vec<String>,
    replaced_total: usize,
}
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProgress {
    pub phase: String,
    pub total: usize,
    pub completed: usize,
    pub available: usize,
    pub installed: usize,
    pub deferred: usize,
    pub failed: usize,
    pub current_name: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct UpdateStatus {
    pub id: String,
    pub status: String,
    pub error: Option<PluginError>,
}
#[derive(Serialize)]
pub struct UpdateCheck {
    pub preview: ImportPreview,
    pub statuses: Vec<UpdateStatus>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Candidate {
    pub(super) info: ImportItem,
    pub(super) origin: PluginOrigin,
    pub(super) code: Option<String>,
    pub(super) expected: Option<(String, String)>,
    pub(super) revision: Option<String>,
    #[serde(default)]
    pub(super) replaces_id: Option<String>,
}
#[derive(Clone)]
pub(super) struct Pending {
    pub(super) created: Instant,
    pub(super) items: Vec<Candidate>,
    pub(super) updates_only: bool,
    pub(super) subscriptions: Vec<SubscriptionPreview>,
    pub(super) streaming: bool,
}
struct ActiveOperation {
    cancel: CancellationToken,
    progress: Option<ImportProgress>,
    update_progress: Option<UpdateProgress>,
    preview_revision: u64,
    preview: Option<ImportPreview>,
}
struct StreamingPendingGuard<'a> {
    state: &'a Distribution,
    token: Option<String>,
}
impl Drop for StreamingPendingGuard<'_> {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            self.state.finish_streaming_pending(&token, true);
        }
    }
}
#[derive(Default)]
pub(super) struct Distribution {
    pub(super) pending: Mutex<BTreeMap<String, Pending>>,
    active: Mutex<HashMap<String, ActiveOperation>>,
}
pub(super) struct Operation<'a> {
    state: &'a Distribution,
    id: String,
    pub(super) cancel: CancellationToken,
}
impl Drop for Operation<'_> {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.state.active.lock().unwrap().remove(&self.id);
    }
}
impl Operation<'_> {
    fn report_import(&self, progress: &ImportProgress) {
        self.state
            .active
            .lock()
            .unwrap()
            .get_mut(&self.id)
            .unwrap()
            .progress = Some(progress.clone());
    }
    pub(super) fn report_update(&self, progress: &UpdateProgress) {
        if let Some(operation) = self.state.active.lock().unwrap().get_mut(&self.id) {
            operation.update_progress = Some(progress.clone());
        }
    }
    fn report_preview(&self, preview: ImportPreview) {
        if let Some(operation) = self.state.active.lock().unwrap().get_mut(&self.id) {
            operation.preview_revision += 1;
            operation.preview = Some(preview);
        }
    }
}
impl Distribution {
    pub(super) fn begin(&self, id: &str) -> Result<Operation<'_>> {
        if id.is_empty() || id.len() > 128 {
            return Err(PluginError::invalid("requestId 无效"));
        }
        let mut active = self.active.lock().unwrap();
        if active.contains_key(id) {
            return Err(PluginError::invalid("requestId 已在使用"));
        }
        let cancel = CancellationToken::new();
        active.insert(
            id.into(),
            ActiveOperation {
                cancel: cancel.clone(),
                progress: None,
                update_progress: None,
                preview_revision: 0,
                preview: None,
            },
        );
        Ok(Operation {
            state: self,
            id: id.into(),
            cancel,
        })
    }
    pub(super) fn cancel(&self, id: &str) {
        if let Some(operation) = self.active.lock().unwrap().get(id) {
            operation.cancel.cancel();
        }
    }
    fn import_progress(
        &self,
        id: &str,
        installed_offset: usize,
        replaced_offset: usize,
    ) -> Option<ImportProgressSnapshot> {
        self.active
            .lock()
            .unwrap()
            .get(id)
            .and_then(|operation| operation.progress.as_ref())
            .map(|progress| {
                let installed_total = progress.installed.len();
                let replaced_total = progress.replaced_ids.len();
                let installed = progress
                    .installed
                    .get(installed_offset..)
                    .map(<[PluginInfo]>::to_vec)
                    .unwrap_or_default();
                let replaced_ids = progress
                    .replaced_ids
                    .get(replaced_offset..)
                    .map(<[String]>::to_vec)
                    .unwrap_or_default();
                ImportProgressSnapshot {
                    total: progress.total,
                    completed: progress.completed,
                    failed: progress.failed,
                    current_name: progress.current_name.clone(),
                    installed,
                    installed_total,
                    replaced_ids,
                    replaced_total,
                }
            })
    }
    fn update_progress(&self, id: &str) -> Option<UpdateProgress> {
        self.active
            .lock()
            .unwrap()
            .get(id)
            .and_then(|operation| operation.update_progress.clone())
    }
    fn preview_progress(&self, id: &str, since_revision: Option<u64>) -> Option<PreviewProgress> {
        let active = self.active.lock().unwrap();
        let operation = active.get(id)?;
        let preview = operation.preview.as_ref()?;
        if since_revision == Some(operation.preview_revision) {
            return Some(PreviewProgress {
                revision: operation.preview_revision,
                preview: None,
                unchanged: true,
            });
        }
        Some(PreviewProgress {
            revision: operation.preview_revision,
            preview: Some(preview.clone()),
            unchanged: false,
        })
    }
    pub(super) fn get_pending_candidate(&self, token: &str, key: &str) -> Result<Candidate> {
        let mut pending = self.pending.lock().unwrap();
        pending.retain(|_, p| p.streaming || p.created.elapsed() < Duration::from_secs(900));
        let entry = pending
            .get(token)
            .ok_or_else(|| PluginError::invalid("导入预览已过期，请重新读取"))?;
        entry
            .items
            .iter()
            .find(|c| c.info.key == key)
            .cloned()
            .ok_or_else(|| PluginError::invalid("找不到对应的待导入条目"))
    }
    pub(super) fn cache_candidate_code(&self, token: &str, key: &str, code: &str) {
        let mut pending = self.pending.lock().unwrap();
        let total: usize = pending
            .values()
            .flat_map(|p| &p.items)
            .map(|c| c.code.as_ref().map_or(0, String::len))
            .sum();
        if total + code.len() > 32 * JS_LIMIT {
            return;
        }
        if let Some(entry) = pending
            .get_mut(token)
            .filter(|p| p.streaming || p.created.elapsed() < Duration::from_secs(900))
        {
            if let Some(candidate) = entry
                .items
                .iter_mut()
                .find(|c| c.info.key == key && c.code.is_none())
            {
                candidate.code = Some(code.to_owned());
            }
        }
    }
    fn stage(
        &self,
        name: String,
        description: String,
        items: Vec<Candidate>,
        updates_only: bool,
        subscriptions: Vec<SubscriptionPreview>,
        groups: Vec<ImportSourceGroup>,
    ) -> ImportPreview {
        let preview_items = items.iter().map(|c| c.info.clone()).collect();
        let token = self.stage_pending(items, updates_only, subscriptions.clone());
        ImportPreview {
            token,
            name,
            description,
            items: preview_items,
            updates_only,
            subscriptions,
            groups,
            loading: None,
        }
    }
    fn evict_pending(pending: &mut BTreeMap<String, Pending>, new_bytes: usize) {
        pending.retain(|_, p| p.streaming || p.created.elapsed() < Duration::from_secs(900));
        while pending.len() >= 16
            || pending
                .values()
                .flat_map(|p| &p.items)
                .map(|c| c.code.as_ref().map_or(0, String::len))
                .sum::<usize>()
                + new_bytes
                > 32 * JS_LIMIT
        {
            if let Some(oldest) = pending
                .iter()
                .filter(|(_, p)| !p.streaming)
                .min_by_key(|(_, p)| p.created)
                .map(|(k, _)| k.clone())
            {
                pending.remove(&oldest);
            } else {
                break;
            }
        }
    }
    fn stage_pending(
        &self,
        items: Vec<Candidate>,
        updates_only: bool,
        subscriptions: Vec<SubscriptionPreview>,
    ) -> String {
        let mut pending = self.pending.lock().unwrap();
        // Keep staged code bounded; lists contain references and download only selected entries.
        let new_bytes = items
            .iter()
            .map(|c| c.code.as_ref().map_or(0, String::len))
            .sum::<usize>();
        Self::evict_pending(&mut pending, new_bytes);
        let token = uuid::Uuid::new_v4().to_string();
        pending.insert(
            token.clone(),
            Pending {
                created: Instant::now(),
                items,
                updates_only,
                subscriptions,
                streaming: false,
            },
        );
        token
    }
    fn create_streaming_pending(&self, updates_only: bool) -> String {
        let mut pending = self.pending.lock().unwrap();
        Self::evict_pending(&mut pending, 0);
        let token = uuid::Uuid::new_v4().to_string();
        pending.insert(
            token.clone(),
            Pending {
                created: Instant::now(),
                items: Vec::new(),
                updates_only,
                subscriptions: Vec::new(),
                streaming: true,
            },
        );
        token
    }
    fn append_streaming_pending(
        &self,
        token: &str,
        new_candidates: &[Candidate],
        new_subscriptions: &[SubscriptionPreview],
    ) -> bool {
        let mut pending = self.pending.lock().unwrap();
        let Some(entry) = pending.get_mut(token) else {
            return false;
        };
        entry.created = Instant::now();
        entry.items.extend(new_candidates.iter().cloned());
        for sub in new_subscriptions {
            if !entry
                .subscriptions
                .iter()
                .any(|existing| existing.kind == sub.kind && existing.location == sub.location)
            {
                entry.subscriptions.push(sub.clone());
            }
        }
        true
    }
    fn sync_streaming_matches(&self, token: &str, updates: &[(String, bool)]) {
        if updates.is_empty() {
            return;
        }
        let mut pending = self.pending.lock().unwrap();
        let Some(entry) = pending.get_mut(token) else {
            return;
        };
        let lookup: HashMap<&str, bool> = updates
            .iter()
            .map(|(key, value)| (key.as_str(), *value))
            .collect();
        for candidate in &mut entry.items {
            if let Some(&matched) = lookup.get(candidate.info.key.as_str()) {
                candidate.info.matches_installed_origin = Some(matched);
            }
        }
    }
    fn finish_streaming_pending(&self, token: &str, discard_if_empty: bool) {
        let mut pending = self.pending.lock().unwrap();
        let remove = if let Some(entry) = pending.get_mut(token) {
            entry.streaming = false;
            entry.created = Instant::now();
            discard_if_empty && entry.items.is_empty() && entry.subscriptions.is_empty()
        } else {
            false
        };
        if remove {
            pending.remove(token);
        }
    }
}

struct Document {
    text: String,
    final_location: String,
    byte_len: usize,
}
fn remote(location: &str) -> bool {
    location.split_once(':').is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")
    })
}
enum ImportList {
    Scripts {
        kind: ImportKind,
        name: Option<String>,
        description: String,
        entries: Vec<Value>,
    },
    TvBox(Value),
    Kazumi(Vec<Value>),
}

fn kazumi_share(value: &str) -> bool {
    value.trim_start().split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case(kazumi::KIND))
}

enum DetectedImport {
    Source(ImportKind),
    Collection(CollectionManifest),
}

fn detect_document(document: &Document) -> Result<DetectedImport> {
    let text = document.text.trim_start();
    if m3u::is_playlist(text) {
        return Ok(DetectedImport::Source(ImportKind::M3u));
    }
    if kazumi_share(text) {
        return Ok(DetectedImport::Source(ImportKind::Kazumi));
    }
    if miru::has_header(text) {
        return Ok(DetectedImport::Source(ImportKind::Miru));
    }
    if text.starts_with('<') || text.is_empty() {
        return Err(PluginError::invalid("未识别到可导入的内容，请检查地址是否指向插件或配置文件"));
    }
    if !text.starts_with(['{', '[']) {
        // The normal HPP metadata reader verifies module exports and limits.
        return Ok(DetectedImport::Source(ImportKind::Hpp));
    }
    let value: Value = serde_json::from_str(text)
        .map_err(|error| PluginError::invalid(format!("读取失败，JSON 格式有误：{error}")))?;
    if value["format"] == collection::FORMAT {
        return collection::parse_collection(value, document.byte_len).map(DetectedImport::Collection);
    }
    let mut kinds = Vec::new();
    if value["plugins"].is_array() {
        kinds.push(ImportKind::Hpp);
    }
    if value["sites"].is_array() {
        kinds.push(ImportKind::TvBox);
    }
    if miru::looks_like_index(&value) {
        kinds.push(ImportKind::Miru);
    }
    let entries = value.as_array().map(Vec::as_slice).unwrap_or_else(|| std::slice::from_ref(&value));
    if entries.iter().any(|entry| {
        entry["name"].is_string() && entry.get("version").is_some()
            && (entry["baseURL"].is_string() || entry.get("lastUpdate").is_some())
    }) {
        kinds.push(ImportKind::Kazumi);
    }
    match kinds.as_slice() {
        [kind] => Ok(DetectedImport::Source(*kind)),
        [] => Err(PluginError::invalid("无法识别来源类型，请检查内容，或选择已知的类型重新读取")),
        _ => Err(PluginError::invalid("内容符合多种格式，请手动选择来源类型后重新读取")),
    }
}

fn document_http_error(status: Value) -> PluginError {
    let mut error = PluginError::new("NETWORK", format!("下载失败：HTTP {status}"));
    error.details = Some(json!({"status":status}));
    error
}

fn failed_candidate(location: String, kind: Option<ImportKind>, error: PluginError) -> Candidate {
    Candidate {
        info: ImportItem {
            key: uuid::Uuid::new_v4().to_string(),
            id: String::new(),
            name: location.clone(),
            description: String::new(),
            version: String::new(),
            source: location.clone(),
            installed_version: None,
            error: Some(error),
            kind,
            group_id: None,
            matches_installed_origin: None,
            version_relation: None,
            installed_summary: None,
            replaces_id: None,
        },
        origin: PluginOrigin {
            kind: "file".into(),
            location,
            manifest: None,
            manifest_name: None,
            collection: None,
            collection_name: None,
        },
        code: None,
        expected: None,
        revision: None,
        replaces_id: None,
    }
}

pub(super) fn origin_address(origin: &PluginOrigin) -> &str {
    origin.manifest.as_deref().unwrap_or(&origin.location)
}

fn matches_installed_origin(entry: &IndexEntry, origin: &PluginOrigin) -> bool {
    let address = origin_address(origin);
    match &entry.origin {
        Some(saved) => {
            transfer_kind(saved) == transfer_kind(origin)
                && origin_address(saved) == address
                && (saved.collection.is_none()
                    || origin.collection.is_none()
                    || saved.collection == origin.collection)
        }
        None => entry.source.as_deref() == Some(address),
    }
}

fn same_provenance(entry: &IndexEntry, origin: &PluginOrigin) -> bool {
    if origin.kind == "paste" || origin.location == PHONE_SOURCE || origin.location.is_empty() {
        return false;
    }
    let Some(saved) = &entry.origin else {
        return matches_installed_origin(entry, origin);
    };
    saved.collection == origin.collection && matches_installed_origin(entry, origin)
}

#[allow(clippy::too_many_arguments)]
fn apply_collection_include_and_tag(
    collection_location: &str,
    collection_name: &str,
    group_name: String,
    address: String,
    kind: Option<ImportKind>,
    mut candidates: Vec<Candidate>,
    include: CollectionInclude,
    remaining: usize,
    staged_bytes: &mut usize,
) -> Result<(ImportSourceGroup, Vec<Candidate>)> {
    let over_limit = || PluginError::invalid("本次导入超过 2000 个条目，请拆分聚合清单");
    if let CollectionInclude::Ids(include) = include {
        let mut missing_ids: HashSet<&str> = include.iter().map(String::as_str).collect();
        candidates.retain(|row| missing_ids.contains(row.info.id.as_str()));
        for candidate in &candidates {
            missing_ids.remove(candidate.info.id.as_str());
        }
        if candidates.len() + missing_ids.len() > remaining {
            return Err(over_limit());
        }
        for id in include.iter().filter(|id| missing_ids.remove(id.as_str())) {
            let mut missing = failed_candidate(
                address.clone(),
                kind,
                PluginError::new("NOT_FOUND", format!("来源未提供插件 {id}")),
            );
            missing.info.name = id.clone();
            missing.info.id = id.clone();
            candidates.push(missing);
        }
    } else if candidates.len() > remaining {
        return Err(over_limit());
    }
    bound_staged_code(&mut candidates, staged_bytes, false);
    let id = uuid::Uuid::new_v4().to_string();
    for row in &mut candidates {
        row.info.group_id = Some(id.clone());
        row.origin.collection = Some(collection_location.to_owned());
        row.origin.collection_name = Some(collection_name.to_owned());
    }
    Ok((
        ImportSourceGroup {
            id,
            name: group_name,
            location: address,
        },
        candidates,
    ))
}

fn collection_base(document: &Document) -> &str {
    // Store the parsed URL inside the caller when needed; keep canonicalization identical.
    document.final_location.as_str()
}

fn make_preview_snapshot(
    token: &str,
    name: &str,
    description: &str,
    items: &[Candidate],
    subscriptions: &[SubscriptionPreview],
    groups: &[ImportSourceGroup],
    completed_sources: usize,
    total_sources: usize,
    current_source: &str,
    active: bool,
) -> ImportPreview {
    ImportPreview {
        token: token.to_owned(),
        name: name.to_owned(),
        description: description.to_owned(),
        items: items.iter().map(|c| c.info.clone()).collect(),
        updates_only: false,
        subscriptions: subscriptions.to_vec(),
        groups: groups.to_vec(),
        loading: active.then(|| PreviewLoadingState {
            completed_sources,
            total_sources,
            current_source: current_source.to_owned(),
            active: true,
        }),
    }
}

fn bound_staged_code(candidates: &mut [Candidate], bytes: &mut usize, pasted: bool) {
    for candidate in candidates {
        let size = candidate.code.as_ref().map_or(0, String::len);
        if size == 0 { continue; }
        if *bytes + size <= 32 * JS_LIMIT {
            *bytes += size;
            continue;
        }
        let message = match transfer_kind(&candidate.origin) {
            ImportKind::TvBox => Some("导入预览已满，请单独导入 TVBox 配置"),
            ImportKind::Kazumi => Some("导入预览已满，请分批导入 Kazumi 规则"),
            ImportKind::Miru if pasted => Some("导入预览已满，请分批导入 Miru 扩展"),
            _ => None,
        };
        if let Some(message) = message {
            candidate.info.error = Some(PluginError::invalid(message));
        }
        candidate.code = None;
    }
}

fn import_list(text: &str, kind: ImportKind) -> Result<Option<ImportList>> {
    if miru::has_header(text) && kind == ImportKind::Hpp {
        return Err(PluginError::invalid("请选择 Miru 扩展或自动识别"));
    }
    if kind == ImportKind::Miru {
        if miru::has_header(text) {
            return Ok(None);
        }
        let entries: Vec<Value> = serde_json::from_str(text)
            .map_err(|_| PluginError::invalid("Miru 来源需要扩展脚本或 JSON 索引数组"))?;
        if entries.len() > kind.entry_limit() {
            return Err(PluginError::invalid("Miru 索引超过 500 个条目"));
        }
        return Ok(Some(ImportList::Scripts {
            kind,
            name: Some(miru::LABEL.into()),
            description: String::new(),
            entries,
        }));
    }
    let (name, field, max_bytes) = match kind {
        ImportKind::Hpp => ("FreeTV 插件列表", "plugins", MANIFEST_LIMIT),
        ImportKind::TvBox => ("TVBox 配置", "sites", TVBOX_LIMIT),
        ImportKind::Kazumi => {
            let entries = kazumi::entries(text)?;
            if entries.len() > kind.entry_limit() {
                return Err(PluginError::invalid("Kazumi 规则超过 500 个条目"));
            }
            return Ok(Some(ImportList::Kazumi(entries)));
        }
        ImportKind::Miru | ImportKind::M3u => unreachable!(),
    };
    let list = match serde_json::from_str::<Value>(text) {
        Ok(list) => list,
        Err(e) if kind == ImportKind::TvBox || text.trim_start().starts_with('{') => {
            return Err(PluginError::invalid(format!("{name} JSON 无效：{e}")));
        }
        Err(_) => return Ok(None),
    };
    let entries = list[field]
        .as_array()
        .ok_or_else(|| PluginError::invalid(format!("{name}需要 {field} 数组")))?;
    if text.len() > max_bytes {
        return Err(PluginError::invalid(format!(
            "{name}超过 {} MiB",
            max_bytes / (1024 * 1024)
        )));
    }
    if entries.len() > kind.entry_limit() {
        return Err(PluginError::invalid(format!(
            "{name}超过 {} 个条目",
            kind.entry_limit()
        )));
    }
    Ok(Some(match kind {
        ImportKind::Hpp => ImportList::Scripts {
            kind,
            name: list["name"].as_str().map(String::from),
            description: list["description"].as_str().unwrap_or_default().into(),
            entries: entries.clone(),
        },
        ImportKind::TvBox => ImportList::TvBox(list),
        ImportKind::Kazumi | ImportKind::Miru | ImportKind::M3u => unreachable!(),
    }))
}
fn resolve_entry(
    base: &str,
    reference: &str,
    reader: Option<&dyn DocumentReader>,
) -> Result<String> {
    if remote(base) {
        let url = Url::parse(base)
            .and_then(|u| u.join(reference))
            .map_err(|_| PluginError::invalid("列表条目地址无效"))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(PluginError::invalid("远程列表只能引用 HTTP(S) 插件"));
        }
        return Ok(url.into());
    }
    if remote(reference) {
        return Ok(reference.into());
    }
    if matches!(base, PASTED_CONTENT | kazumi::PASTED) {
        return Err(PluginError::invalid("此条目使用相对地址，请读取列表原始地址或文件"));
    }
    if base.starts_with("content://") {
        return reader
            .ok_or_else(|| PluginError::new("UNSUPPORTED", "当前宿主不支持目录授权"))?
            .resolve_relative(base, reference);
    }
    let base = Url::from_file_path(base).map_err(|_| PluginError::invalid("本地列表路径无效"))?;
    base.join(reference)
        .map_err(|_| PluginError::invalid("本地条目路径无效"))?
        .to_file_path()
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|_| PluginError::invalid("本地列表条目只能使用文件或 HTTP(S) 地址"))
}

fn decode_extended_filename(value: &str) -> Option<String> {
    let mut parts = value.splitn(3, '\'');
    if !parts.next()?.eq_ignore_ascii_case("utf-8") {
        return None;
    }
    parts.next()?; // Optional language tag.
    let value = parts.next()?;
    let mut bytes = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            decoded.push(((high << 4) | low) as u8);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

fn proxy_subscription_name(response: &Value) -> Option<String> {
    if response["ok"] != true {
        return None;
    }
    let disposition = response["headers"]["content-disposition"].as_str()?;
    static PARAMETERS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#";\s*([^;=\s]+)\s*=\s*("(?:[^"\\]|\\.)*"|[^";]*)"#).unwrap()
    });
    static QUOTED_PAIR: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\\(.)").unwrap());
    let mut plain_name = None;
    for parameter in PARAMETERS.captures_iter(disposition) {
        let key = &parameter[1];
        let value = parameter[2].trim();
        let extended = key.eq_ignore_ascii_case("filename*");
        let filename = if extended {
            decode_extended_filename(value)
        } else if key.eq_ignore_ascii_case("filename") {
            Some(match value.strip_prefix('"').and_then(|name| name.strip_suffix('"')) {
                Some(name) => QUOTED_PAIR.replace_all(name, "$1").into_owned(),
                None => value.to_owned(),
            })
        } else {
            continue;
        };
        let Some(filename) = filename else { continue };
        let name = filename.rsplit(['/', '\\']).next().unwrap().trim();
        let name = match name.rsplit_once('.') {
            Some((stem, ext)) if matches!(ext.to_ascii_lowercase().as_str(), "yaml" | "yml" | "txt") => {
                stem.trim()
            }
            _ => name,
        };
        if matches!(name, "" | "." | "..") || name.chars().any(char::is_control) {
            continue;
        }
        if extended {
            return Some(name.to_owned());
        }
        plain_name = Some(name.to_owned());
    }
    plain_name
}

impl PluginManager {
    pub(crate) async fn prepare_proxy_subscription(&self, url: String) -> Result<Value> {
        let address = Url::parse(&url).map_err(|_| PluginError::invalid("代理订阅地址无效"))?;
        if address.scheme() != "https" {
            return Err(PluginError::invalid("代理订阅必须使用 HTTPS"));
        }
        let host = address.host_str().ok_or_else(|| PluginError::invalid("代理订阅缺少主机"))?;
        let network = &self.distribution_network;
        let cancel = CancellationToken::new();
        let cache = crate::network::HttpCacheMode::Bypass;
        let input = Transfer::from_json(json!({
            "url": url, "responseType": "bytes", "credentials": "omit",
            "headers": { "user-agent": "clash.meta" },
            "maxBytes": crate::proxy::MAX_PROFILE_BYTES, "timeoutMs": 15000, "retry": 0,
        }));
        let result = network.fetch(input, cancel, cache).await?;
        let response = result.json();
        if response["ok"] != true {
            return Err(PluginError::new("NETWORK", format!("代理订阅下载失败：HTTP {}", response["status"])));
        }
        let bytes = result.field("data").ok_or_else(|| PluginError::internal("代理订阅响应缺少内容"))?.bytes()?;
        let contents = String::from_utf8(bytes).map_err(|_| PluginError::invalid("代理订阅不是 UTF-8 文本"))?;
        let name = proxy_subscription_name(&response).unwrap_or_else(|| host.to_owned());
        crate::proxy::prepare(contents, name, Some(url)).await.map_err(PluginError::invalid)
    }

    pub(super) fn new_distribution_network(
        root: &std::path::Path,
        strict: Option<bool>,
        cooldown: Arc<Mutex<HashMap<String, Instant>>>,
    ) -> Result<Network> {
        Network::new(
            Meta::parse(
                json!({"id":"host.distribution","name":"插件分发","version":"0.0.1","protocol":1,"allowInsecureHttp":true}),
            )?,
            root.join(".distribution"),
            strict,
            cooldown,
        )
    }
    pub(crate) async fn probe_proxy(&self, input: &Value, target: &str) -> Result<Value> {
        let network = Self::new_distribution_network(&self.root, self.strict, self.cooldown.clone())?;
        crate::proxy::probe_options(&network, input, target).await.map_err(PluginError::invalid)
    }
    pub(crate) async fn test_proxy_nodes(&self, input: &Value) -> Result<Value> {
        let strict = self.strict.unwrap_or_else(crate::network_policy::strict_security);
        let request_id = match input.get("requestId").and_then(|v| (!v.is_null()).then_some(v)) {
            Some(value) => Some(value.as_str().ok_or_else(|| PluginError::invalid("requestId 无效"))?),
            None => None,
        };
        let op = match request_id {
            Some(id) => Some(self.distribution.begin(id)?),
            None => None,
        };
        let cancel = op
            .as_ref()
            .map(|operation| operation.cancel.clone())
            .unwrap_or_default();
        crate::proxy::test_nodes(input, strict, request_id, cancel)
            .await
            .map_err(PluginError::invalid)
    }
    async fn cached_document(
        &self,
        network: &Network,
        location: &str,
        limit: usize,
        cancel: &CancellationToken,
    ) -> Result<Option<(Vec<u8>, String)>> {
        let mut headers = HeaderMap::new();
        let Some(target) = network.cache_target(location, &headers) else { return Ok(None) };
        let kind = CacheKind::Plugins;
        let route = network.proxy_route();
        let Some(route_key) = network.cache_route_key(&route, &target).await else {
            return Ok(None);
        };
        headers.insert("cache-control", reqwest::header::HeaderValue::from_static("no-cache"));
        let identity = json!([target.as_str(), limit, network.strict(), route_key]);
        let Some(mut ticket) = self.disk_cache.start(kind, "host.distribution", identity, cancel).await? else {
            return Ok(None);
        };
        let old = ticket.entry.take();
        let validator = old.as_ref().and_then(|entry| entry.meta.validator());
        let (body, final_url, meta) = tokio::time::timeout(Duration::from_secs(15), async {
            let mut response = network.request_with_validator(
                &route,
                location, Method::GET, headers.clone(), None, false, true, crate::network::Queue::Api,
                cancel, validator,
            ).await?;
            let same_egress = response
                .extensions()
                .get::<crate::network::Egress>()
                .and_then(|egress| egress.path.as_deref())
                == Some(route_key.as_str());
            if response.status() == StatusCode::NOT_MODIFIED && !(Network::cacheable_response(&response, &target) && same_egress) {
                response = network.request_with_validator(
                    &route,
                    location, Method::GET, headers, None, false, true, crate::network::Queue::Api,
                    cancel, None,
                ).await?;
            }
            let same_egress = response
                .extensions()
                .get::<crate::network::Egress>()
                .and_then(|egress| egress.path.as_deref())
                == Some(route_key.as_str());
            let status = response.status();
            let eligible = Network::cacheable_response(&response, &target) && same_egress;
            let final_url = response.url().to_string();
            if status == StatusCode::NOT_MODIFIED && eligible {
                if let Some(entry) = old {
                    let meta = CacheMetadata::refreshed(response.headers(), Some(&entry.meta), kind);
                    return Ok((entry.body, final_url, meta));
                }
            }
            if !status.is_success() {
                return Err(document_http_error(json!(status.as_u16())));
            }
            let meta = if eligible && status == StatusCode::OK {
                CacheMetadata::refreshed(response.headers(), None, kind)
                    .filter(|meta| meta.validator().is_some())
            } else {
                None
            };
            let mut body = Vec::new();
            while let Some(chunk) = tokio::select! {
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                result = response.chunk() => result.map_err(|_| PluginError::new("NETWORK", "下载响应读取失败"))?,
            } {
                if chunk.len() > limit - body.len() {
                    return Err(PluginError::invalid("下载响应超过大小限制"));
                }
                body.extend_from_slice(&chunk);
            }
            Ok((body, final_url, meta))
        }).await.map_err(|_| PluginError::timeout())??;
        ticket.finish(meta.map(|meta| CacheEntry { meta, body: body.clone() })).await;
        Ok(Some((body, final_url)))
    }

    async fn load_document(
        &self,
        location: &str,
        kind: Option<ImportKind>,
        cancel: &CancellationToken,
    ) -> Result<Document> {
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let limit = kind.map_or(TVBOX_LIMIT, ImportKind::document_limit);
        if (kind == Some(ImportKind::Kazumi) && kazumi::is_paste(location)) || (kind.is_none() && kazumi_share(location)) {
            if location.len() > JS_LIMIT {
                return Err(PluginError::invalid("Kazumi 规则超过 2 MiB"));
            }
            return Ok(Document {
                text: location.into(),
                final_location: kazumi::PASTED.into(),
                byte_len: location.len(),
            });
        }
        let (bytes, final_location) = if remote(location) {
            let network = &self.distribution_network;
            if let Some(cached) = self.cached_document(network, location, limit, cancel).await? {
                cached
            } else {
                let response = network.fetch(Transfer::from_json(json!({"url":location,"responseType":"bytes","credentials":"omit","maxBytes":limit,"retry":0})), cancel.clone(), crate::network::HttpCacheMode::Bypass).await?;
                let meta = response.json();
                if meta["ok"] != true {
                    return Err(document_http_error(meta["status"].clone()));
                }
                let bytes = response.field("data")
                    .ok_or_else(|| PluginError::internal("下载缺少内容"))?.bytes()?;
                (bytes, meta["url"].as_str().unwrap_or(location).into())
            }
        } else if location.starts_with("content://") {
            let reader = self
                .document_reader
                .clone()
                .ok_or_else(|| PluginError::new("UNSUPPORTED", "当前宿主不支持文件提供者地址"))?;
            let owned = location.to_string();
            let read = tokio::task::spawn_blocking(move || reader.read(&owned, limit));
            let bytes = tokio::select! {
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                result = read => result.map_err(|_| PluginError::internal("读取所选文件失败"))??,
            };
            (bytes, location.into())
        } else {
            use tokio::io::AsyncReadExt;

            let read = async {
                let path = tokio::fs::canonicalize(location).await?;
                let mut bytes = Vec::new();
                tokio::fs::File::open(&path)
                    .await?
                    .take((limit + 1) as u64)
                    .read_to_end(&mut bytes)
                    .await?;
                Ok::<_, std::io::Error>((bytes, path.to_string_lossy().into_owned()))
            };
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                result = read => result?,
            }
        };
        let name = kind.map_or("来源文件", ImportKind::label);
        if bytes.len() > limit {
            return Err(PluginError::invalid(format!(
                "{name}超过 {} MiB",
                limit / (1024 * 1024)
            )));
        }
        let byte_len = bytes.len();
        let text = String::from_utf8(bytes)
            .map_err(|_| PluginError::invalid(format!("{name}必须为 UTF-8")))?;
        let text = match text.strip_prefix('\u{feff}') {
            Some(without_bom) => without_bom.to_owned(),
            None => text,
        };
        Ok(Document {
            text,
            final_location,
            byte_len,
        })
    }
    pub(super) async fn inspect_document(code: &str) -> Result<Meta> {
        let copy = code.to_string();
        tokio::task::spawn_blocking(move || runtime::inspect(&copy))
            .await
            .map_err(|_| PluginError::internal("插件检查失败"))?
    }
    async fn load_import_document(
        &self,
        location: &str,
        kind: Option<ImportKind>,
        cancel: &CancellationToken,
    ) -> Result<Document> {
        let document = self.load_document(location, kind, cancel).await?;
        if !matches!(kind, None | Some(ImportKind::Miru))
            || !remote(location)
            || !document.text.trim_start().starts_with('<')
        {
            return Ok(document);
        }
        let mut index = Url::parse(&document.final_location)
            .map_err(|_| PluginError::invalid("Miru 仓库地址无效"))?;
        let last = index.path_segments().and_then(|segments| segments.last()).unwrap_or_default();
        if last.contains('.') {
            return Ok(document);
        }
        index.path_segments_mut().expect("HTTP(S) URL has path segments")
            .pop_if_empty().push("index.json");
        let result = self.load_document(index.as_str(), Some(ImportKind::Miru), cancel).await;
        match result {
            Ok(index) if matches!(detect_document(&index), Ok(DetectedImport::Source(ImportKind::Miru))) => Ok(index),
            Err(error) if error.code == "CANCELLED" || kind == Some(ImportKind::Miru) => Err(error),
            _ => Ok(document),
        }
    }
    async fn load_repository_collection(
        &self,
        repository_url: &str,
        manifest_url: &str,
        cancel: &CancellationToken,
    ) -> Result<(String, Document)> {
        match self.load_document(manifest_url, None, cancel).await {
            Ok(document) => Ok((manifest_url.into(), document)),
            Err(error) if error.details.as_ref().is_some_and(|details| details["status"] == 404) => {
                let document = self.load_import_document(repository_url, None, cancel).await?;
                Ok((repository_url.into(), document))
            }
            Err(error) => Err(error),
        }
    }

    async fn document_candidates(
        &self,
        location: &str,
        document: Document,
        kind: ImportKind,
        cancel: &CancellationToken,
    ) -> Result<(String, String, Vec<Candidate>, bool)> {
        if document.byte_len > kind.document_limit() {
            return Err(PluginError::invalid(format!(
                "{}超过 {} MiB", kind.label(), kind.document_limit() / (1024 * 1024)
            )));
        }
        if kind == ImportKind::M3u {
            let item = self.m3u_candidate(location, &document, cancel).await?;
            let description = item.info.description.clone();
            return Ok((m3u::LABEL.into(), description, vec![item], remote(location)));
        }
        let list = import_list(&document.text, kind)?;
        let subscribable = remote(location) && list.is_some();
        let (name, description, candidates) = self.candidates(location, document, list, cancel).await?;
        Ok((name, description, candidates, subscribable))
    }

    async fn collection_candidates(
        &self,
        collection_location: &str,
        collection_name: &str,
        document: &Document,
        manifest: CollectionManifest,
        remaining_entries: usize,
        staged_bytes: &mut usize,
        cancel: &CancellationToken,
    ) -> Result<(Vec<ImportSourceGroup>, Vec<Candidate>)> {
        let mut groups = Vec::new();
        let mut items = Vec::new();
        let mut seen_sources = HashSet::new();
        let github_base = Url::parse(&document.final_location)
            .ok()
            .as_ref()
            .and_then(collection::canonical_raw_collection_url);
        let base = github_base
            .as_ref()
            .map_or(document.final_location.as_str(), Url::as_str);
        let over_limit = || PluginError::invalid("本次导入超过 2000 个条目，请拆分聚合清单");
        for source in manifest.sources {
            if cancel.is_cancelled() { return Err(PluginError::cancelled()); }
            let mut address = source.url.clone();
            let mut kind = None;
            let result: Result<_> = async {
                let source_kind = serde_json::from_value::<ImportKind>(json!(&source.kind))
                    .map_err(|_| PluginError::new("UNSUPPORTED", format!("不支持聚合来源类型 {}", source.kind)))?;
                kind = Some(source_kind);
                address = collection::collection_source_url(base, &source.url, self.strict == Some(false))?;
                let mut canonical = Url::parse(&address).expect("validated collection source URL");
                canonical.set_fragment(None);
                if !seen_sources.insert((source_kind, canonical)) {
                    return Err(PluginError::invalid("聚合清单包含重复的来源"));
                }
                if matches!(source.include, CollectionInclude::Invalid) {
                    return Err(PluginError::invalid("include 需要非空插件 ID 数组"));
                }
                let child = self.load_import_document(&address, kind, cancel).await?;
                collection::collection_source_url(&address, &child.final_location, self.strict == Some(false))?;
                let (mut name, _, candidates, _) = self.document_candidates(&address, child, source_kind, cancel).await?;
                if let [candidate] = candidates.as_slice() {
                    if candidate.origin.manifest.is_none() {
                        name.clone_from(&candidate.info.name);
                    }
                }
                Ok((name, candidates, source.include))
            }.await;
            let (name, mut candidates, include) = match result {
                Ok(result) => result,
                Err(error) if error.code == "CANCELLED" => return Err(error),
                Err(error) => (
                    address.clone(),
                    vec![failed_candidate(address.clone(), kind, error)],
                    CollectionInclude::All,
                ),
            };
            let remaining = remaining_entries.saturating_sub(items.len());
            let (group, candidates) = apply_collection_include_and_tag(
                collection_location,
                collection_name,
                name,
                address,
                kind,
                candidates,
                include,
                remaining,
                staged_bytes,
            )?;
            groups.push(group);
            items.extend(candidates);
        }
        Ok((groups, items))
    }
    async fn candidates(
        &self,
        location: &str,
        document: Document,
        list: Option<ImportList>,
        cancel: &CancellationToken,
    ) -> Result<(String, String, Vec<Candidate>)> {
        let manifest = match list {
            Some(ImportList::TvBox(list)) => {
                return self
                    .tvbox_candidates(location, &document.final_location, list, None, cancel)
                    .await;
            }
            Some(ImportList::Kazumi(entries)) => {
                let items = self
                    .kazumi_candidates(location, &document.final_location, entries, None, cancel)
                    .await?;
                return Ok((kazumi::LABEL.into(), String::new(), items));
            }
            Some(ImportList::Scripts { kind, name, description, entries }) => {
                Some((kind, name, description, entries))
            }
            None => None,
        };
        let installed = self.plugins.read().await.clone();
        if let Some((kind, list_name, list_description, entries)) = manifest {
            let mut items = vec![];
            let mut package_counts = HashMap::new();
            if kind == ImportKind::Miru {
                for entry in &entries {
                    if let Ok((package, _, _)) = miru::identity(entry) {
                        *package_counts.entry(package.to_owned()).or_insert(0) += 1;
                    }
                }
            }
            for entry in entries {
                if cancel.is_cancelled() {
                    return Err(PluginError::cancelled());
                }
                let mut id = entry["id"].as_str().unwrap_or("").to_string();
                let mut name = entry["name"].as_str().unwrap_or("").to_string();
                let mut version = entry["version"].as_str().unwrap_or("").to_string();
                let base = document.final_location.clone();
                let reader = self.document_reader.clone();
                let reference = if kind == ImportKind::Miru {
                    miru::identity(&entry).and_then(|(package, normalized, label)| {
                        id = miru::source_id(package);
                        name = label.chars().take(60).collect();
                        version = normalized;
                        if package_counts[package] > 1 {
                            return Err(PluginError::invalid("Miru 索引包含重复的 package"));
                        }
                        miru::script_reference(&entry)
                    })
                } else {
                    let identity = json!({"id":id,"name":name,"version":version,"protocol":1});
                    Meta::parse(identity).and_then(|_| {
                        entry["url"].as_str().filter(|url| !url.is_empty()).map(String::from)
                            .ok_or_else(|| PluginError::invalid("列表条目缺少 url"))
                    })
                };
                let parsed = match reference {
                    Err(error) => Err(error),
                    Ok(reference) => {
                        let resolve = tokio::task::spawn_blocking(move || {
                            resolve_entry(&base, &reference, reader.as_deref())
                        });
                        tokio::select! {
                            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                            result = resolve => result.map_err(|_| PluginError::internal("解析列表条目失败"))?,
                        }
                    }
                };
                let (source, error) = match parsed {
                    Ok(v) => (v, None),
                    Err(e) => (String::new(), Some(e)),
                };
                let installed_version = if let Some(p) = installed.get(&id) {
                    Some(p.lock().await.entry.meta.version.clone())
                } else {
                    None
                };
                items.push(Candidate {
                    info: ImportItem {
                        key: uuid::Uuid::new_v4().to_string(),
                        id: id.clone(),
                        name,
                        description: entry["description"].as_str().unwrap_or("").into(),
                        version: version.clone(),
                        source: source.clone(),
                        error,
                        installed_version,
                        kind: Some(kind),
                        group_id: None,
                        matches_installed_origin: None,
                        version_relation: None,
                        installed_summary: None,
                        replaces_id: None,
                    },
                    origin: PluginOrigin {
                        kind: if kind == ImportKind::Miru { miru::KIND } else { "manifest" }.into(),
                        location: source,
                        manifest: (location != PASTED_CONTENT).then(|| location.into()),
                        manifest_name: list_name.clone(),
                        collection: None,
                        collection_name: None,
                    },
                    code: None,
                    expected: Some((id, version)),
                    revision: None,
                    replaces_id: None,
                });
            }
            Ok((list_name.unwrap_or_else(|| "插件列表".into()), list_description, items))
        } else {
            let miru = miru::has_header(&document.text);
            let meta = Self::inspect_document(&document.text).await?;
            let installed_version = if let Some(p) = installed.get(&meta.id) {
                Some(p.lock().await.entry.meta.version.clone())
            } else {
                None
            };
            let item = Candidate {
                info: ImportItem {
                    key: uuid::Uuid::new_v4().to_string(),
                    id: meta.id.clone(),
                    name: meta.name.clone(),
                    description: meta.description.clone(),
                    version: meta.version.clone(),
                    source: location.into(),
                    installed_version,
                    error: None,
                    kind: Some(if miru { ImportKind::Miru } else { ImportKind::Hpp }),
                    group_id: None,
                    matches_installed_origin: None,
                    version_relation: None,
                    installed_summary: None,
                    replaces_id: None,
                },
                origin: PluginOrigin {
                    kind: if miru { miru::KIND } else if remote(location) { "url" } else if location == PASTED_CONTENT { "paste" } else { "file" }.into(),
                    location: location.into(),
                    manifest: None,
                    manifest_name: None,
                    collection: None,
                    collection_name: None,
                },
                code: Some(document.text),
                expected: Some((meta.id, meta.version)),
                revision: None,
                replaces_id: None,
            };
            Ok((meta.name, meta.description, vec![item]))
        }
    }

    async fn find_duplicate_m3u(
        &self,
        installed: &std::collections::BTreeMap<String, Arc<tokio::sync::Mutex<Installed>>>,
        new_id: &str,
        playlist: &m3u::Playlist,
    ) -> Option<String> {
        let new_channels: HashSet<(String, String)> = playlist.channel_identities().into_iter().collect();
        if new_channels.is_empty() {
            return None;
        }
        let mut exact = Vec::new();
        let mut strong = Vec::new();
        for (id, plugin) in installed {
            if id == new_id {
                continue;
            }
            let p = plugin.lock().await;
            if p.entry.origin.as_ref().is_none_or(|o| o.kind != m3u::KIND) {
                continue;
            }
            drop(p);
            let Ok(raw) = std::fs::read_to_string(self.root.join(id).join("plugin.js")) else {
                continue;
            };
            let Some(old_list) = m3u::channels_from_code(&raw) else {
                continue;
            };
            let old_channels: HashSet<(String, String)> = old_list.into_iter().collect();
            if old_channels.is_empty() {
                continue;
            }
            let common = new_channels.intersection(&old_channels).count();
            let max_len = new_channels.len().max(old_channels.len());
            if common == new_channels.len() && common == old_channels.len() {
                exact.push(id.clone());
            } else if common * 5 >= max_len * 4 {
                strong.push(id.clone());
            }
        }
        if exact.len() == 1 {
            return exact.pop();
        }
        if exact.is_empty() && strong.len() == 1 {
            return strong.pop();
        }
        None
    }

    async fn find_duplicate_tvbox(
        &self,
        installed: &std::collections::BTreeMap<String, Arc<tokio::sync::Mutex<Installed>>>,
        new_id: &str,
        site: &tvbox::Site,
        label: &str,
    ) -> Option<String> {
        let mut strong = Vec::new();
        let mut fallback = Vec::new();
        for (id, plugin) in installed {
            if id == new_id {
                continue;
            }
            let p = plugin.lock().await;
            if p.entry.origin.as_ref().is_none_or(|o| tvbox::Origin::from_kind(&o.kind).is_none()) {
                continue;
            }
            let old_name = p.entry.meta.name.trim().to_owned();
            drop(p);
            let Ok(raw) = std::fs::read_to_string(self.root.join(id).join("plugin.js")) else {
                continue;
            };
            let Ok(old_site) = tvbox::Site::from_code(&raw) else {
                continue;
            };
            match site.duplicate_match_tier(&old_site, label, &old_name) {
                2 => strong.push(id.clone()),
                1 => fallback.push(id.clone()),
                _ => {}
            }
        }
        if strong.len() == 1 {
            return strong.pop();
        }
        if strong.is_empty() && fallback.len() == 1 {
            return fallback.pop();
        }
        None
    }

    async fn find_duplicate_kazumi(
        &self,
        installed: &std::collections::BTreeMap<String, Arc<tokio::sync::Mutex<Installed>>>,
        new_id: &str,
        name: &str,
        base_url: Option<&str>,
    ) -> Option<String> {
        let normalized_name = name.trim().to_lowercase();
        if normalized_name.is_empty() {
            return None;
        }
        let mut strong = Vec::new();
        let mut fallback = Vec::new();
        for (id, plugin) in installed {
            if id == new_id {
                continue;
            }
            let p = plugin.lock().await;
            if p.entry.origin.as_ref().is_none_or(|o| o.kind != kazumi::KIND) {
                continue;
            }
            if p.entry.meta.name.trim().to_lowercase() != normalized_name {
                continue;
            }
            drop(p);
            if let Some(base) = base_url {
                if let Ok(raw) = std::fs::read_to_string(self.root.join(id).join("plugin.js")) {
                    if let Ok(rule) = kazumi::from_code(&raw) {
                        if rule["baseURL"].as_str() == Some(base) {
                            strong.push(id.clone());
                            continue;
                        }
                    }
                }
            }
            fallback.push(id.clone());
        }
        if strong.len() == 1 {
            return strong.pop();
        }
        if strong.is_empty() && fallback.len() == 1 {
            return fallback.pop();
        }
        None
    }

    async fn m3u_candidate(
        &self,
        location: &str,
        document: &Document,
        cancel: &CancellationToken,
    ) -> Result<Candidate> {
        if cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let playlist = m3u::parse(&document.text, &document.final_location)?;
        let identity = if location == PASTED_CONTENT { &document.text } else { location };
        let id = m3u::source_id(identity);
        let mut version = "1.0.0".to_owned();
        let mut installed_version = None;
        let mut revision = None;
        let mut replaces_id = None;
        let installed = self.plugins.read().await.clone();
        let existing = if let Some(existing) = installed.get(&id) {
            Some((id.as_str(), existing))
        } else {
            replaces_id = self.find_duplicate_m3u(&installed, &id, &playlist).await;
            replaces_id.as_deref().and_then(|old_id| installed.get(old_id).map(|p| (old_id, p)))
        };
        if let Some((existing_id, existing)) = existing {
            let existing = existing.lock().await;
            version.clone_from(&existing.entry.meta.version);
            installed_version = Some(version.clone());
            revision = Some(existing.revision.clone());
            let current = std::fs::read_to_string(self.root.join(existing_id).join("plugin.js"))?;
            let generated = playlist.code(&id, &version);
            let same_body = if existing_id == id {
                current.lines().take(2).eq(generated.lines().take(2))
            } else {
                current.lines().nth(1) == generated.lines().nth(1)
            };
            if !same_body {
                let [major, minor, patch] = model::version(&version)?;
                version = format!("{major}.{minor}.{}", patch + 1);
            }
        }
        let code = playlist.code(&id, &version);
        if code.len() > JS_LIMIT {
            return Err(PluginError::invalid("M3U 列表的频道数据超过 2 MiB"));
        }
        Ok(Candidate {
            info: ImportItem {
                key: uuid::Uuid::new_v4().to_string(),
                id: id.clone(),
                name: m3u::LABEL.into(),
                description: playlist.description(),
                version: version.clone(),
                source: location.into(),
                installed_version,
                error: None,
                kind: Some(ImportKind::M3u),
                group_id: None,
                matches_installed_origin: None,
                version_relation: None,
                installed_summary: None,
                replaces_id: replaces_id.clone(),
            },
            origin: PluginOrigin {
                kind: m3u::KIND.into(),
                location: location.into(),
                manifest: None,
                manifest_name: None,
                collection: None,
                collection_name: None,
            },
            code: Some(code),
            expected: Some((id, version)),
            revision,
            replaces_id,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn tvbox_site_candidate(
        &self,
        location: &str,
        base: &str,
        flags: &Value,
        manifest_name: &str,
        entry: &Value,
        counts: &HashMap<&str, usize>,
        installed: &BTreeMap<String, Arc<tokio::sync::Mutex<Installed>>>,
    ) -> Candidate {
        let key = entry["key"].as_str().unwrap_or_default();
        let id = tvbox::source_id(location, key);
        let label: String = entry["name"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .chars()
            .take(60)
            .collect();
        let mut candidate = Candidate {
            info: ImportItem {
                key: uuid::Uuid::new_v4().to_string(),
                id: id.clone(),
                name: if label.is_empty() {
                    "TVBox 来源".into()
                } else {
                    label.clone()
                },
                description: String::new(),
                version: String::new(),
                source: String::new(),
                installed_version: None,
                error: None,
                kind: Some(ImportKind::TvBox),
                group_id: None,
                matches_installed_origin: None,
                version_relation: None,
                installed_summary: None,
                replaces_id: None,
            },
            origin: PluginOrigin {
                kind: tvbox::Origin::Feed.kind().into(),
                location: String::new(),
                manifest: Some(location.into()),
                manifest_name: Some(manifest_name.into()),
                collection: None,
                collection_name: None,
            },
            code: None,
            expected: None,
            revision: None,
            replaces_id: None,
        };
        let result: Result<()> = async {
            if key.trim().is_empty() || key.chars().any(char::is_control) || label.is_empty() {
                return Err(PluginError::invalid("TVBox 来源需要有效的 key 和 name"));
            }
            if counts.get(key).copied().unwrap_or(0) > 1 {
                return Err(PluginError::invalid("TVBox 配置包含重复的来源 key"));
            }
            let site = tvbox::Site::parse(entry, base, flags)?;
            candidate.info.description = site.description().into();
            candidate.info.source = site.api.clone();
            candidate.origin.kind = site.origin().kind().into();
            candidate.origin.location = site.api.clone();
            let mut version = "1.0.0".to_string();
            let mut code = site.code(&id, &label, &version);
            let mut dup_id = None;
            let existing = if let Some(existing) = installed.get(&id) {
                Some((id.as_str(), existing))
            } else {
                dup_id = self.find_duplicate_tvbox(installed, &id, &site, &label).await;
                dup_id.as_deref().and_then(|old_id| installed.get(old_id).map(|p| (old_id, p)))
            };
            if let Some((existing_id, existing)) = existing {
                let existing = existing.lock().await;
                version.clone_from(&existing.entry.meta.version);
                candidate.info.installed_version = Some(version.clone());
                candidate.revision = Some(existing.revision.clone());
                code = site.code(&id, &label, &version);
                let current = std::fs::read_to_string(self.root.join(existing_id).join("plugin.js"))?;
                // Only the saved metadata and site config affect subscription versions.
                let same_body = if existing_id == id {
                    current.lines().take(2).eq(code.lines().take(2))
                } else {
                    current.lines().nth(1) == code.lines().nth(1) && existing.entry.meta.name == label
                };
                candidate.replaces_id = dup_id.clone();
                candidate.info.replaces_id = dup_id;
                if !same_body {
                    let [major, minor, patch] = model::version(&version)?;
                    version = format!("{major}.{minor}.{}", patch + 1);
                    code = site.code(&id, &label, &version);
                }
            }
            if code.len() > JS_LIMIT {
                return Err(PluginError::invalid("该 TVBox 站点的配置超过 2 MiB"));
            }
            candidate.info.version = version.clone();
            candidate.expected = Some((id, version));
            candidate.code = Some(code);
            Ok(())
        }
        .await;
        candidate.info.error = result.err();
        candidate
    }

    async fn tvbox_candidates(
        &self,
        location: &str,
        base: &str,
        list: Value,
        only_id: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<(String, String, Vec<Candidate>)> {
        let name = list["name"].as_str().unwrap_or("TVBox 配置");
        let sites = list["sites"].as_array().unwrap();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for entry in sites {
            if let Some(key) = entry["key"].as_str() {
                *counts.entry(key).or_insert(0) += 1;
            }
        }
        let installed = self.plugins.read().await.clone();
        let mut items = Vec::new();
        for entry in sites {
            if cancel.is_cancelled() {
                return Err(PluginError::cancelled());
            }
            let key = entry["key"].as_str().unwrap_or_default();
            if only_id.is_some_and(|requested| requested != tvbox::source_id(location, key)) {
                continue;
            }
            items.push(
                self.tvbox_site_candidate(
                    location,
                    base,
                    &list["flags"],
                    name,
                    entry,
                    &counts,
                    &installed,
                )
                .await,
            );
        }
        Ok((
            name.into(),
            list["description"].as_str().unwrap_or_default().into(),
            items,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn kazumi_entry_candidate(
        &self,
        location: &str,
        base: &str,
        index: usize,
        mut entry: Value,
        grouped: bool,
        counts: &HashMap<String, usize>,
        installed: &BTreeMap<String, Arc<tokio::sync::Mutex<Installed>>>,
        cancel: &CancellationToken,
    ) -> Result<Candidate> {
        let name = entry["name"].as_str().unwrap_or_default().trim().to_owned();
        let id = kazumi::source_id(location, &name);
        let indexed = entry.get("baseURL").is_none() && entry.get("lastUpdate").is_some();
        let mut candidate = Candidate {
            info: ImportItem {
                key: uuid::Uuid::new_v4().to_string(),
                id: id.clone(),
                name: if name.is_empty() {
                    format!("Kazumi 规则 {}", index + 1)
                } else {
                    name.chars().take(60).collect()
                },
                description: kazumi::LABEL.into(),
                version: String::new(),
                source: location.into(),
                installed_version: None,
                error: None,
                kind: Some(ImportKind::Kazumi),
                group_id: None,
                matches_installed_origin: None,
                version_relation: None,
                installed_summary: None,
                replaces_id: None,
            },
            origin: PluginOrigin {
                kind: kazumi::KIND.into(),
                location: location.into(),
                manifest: grouped.then(|| location.into()),
                manifest_name: grouped.then(|| kazumi::LABEL.into()),
                collection: None,
                collection_name: None,
            },
            code: None,
            expected: None,
            revision: None,
            replaces_id: None,
        };
        let result = async {
            let (_, version) = kazumi::identity(&entry)?;
            if counts.get(&name.to_lowercase()).copied().unwrap_or(0) > 1 {
                return Err(PluginError::invalid("Kazumi 列表包含重复的规则名称"));
            }
            let mut base_url = None;
            if indexed {
                let reference = kazumi::index_file(&name)?;
                let reader = self.document_reader.clone();
                let base = base.to_owned();
                let resolve = tokio::task::spawn_blocking(move || {
                    resolve_entry(&base, &reference, reader.as_deref())
                });
                let resolved = tokio::select! {
                    _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                    result = resolve => result.map_err(|_| PluginError::internal("解析 Kazumi 索引条目失败"))??,
                };
                candidate.info.source = resolved.clone();
                candidate.origin.location = resolved;
            } else {
                kazumi::validate(&mut entry)?;
                base_url = entry["baseURL"].as_str().map(str::to_owned);
                let code = kazumi::code(&entry, &id, &name, &version);
                if code.len() > JS_LIMIT {
                    return Err(PluginError::invalid("该 Kazumi 规则超过 2 MiB"));
                }
                candidate.code = Some(code);
            }
            let mut dup_id = None;
            let existing = if let Some(existing) = installed.get(&id) {
                Some(existing)
            } else {
                dup_id = self.find_duplicate_kazumi(installed, &id, &name, base_url.as_deref()).await;
                dup_id.as_deref().and_then(|old_id| installed.get(old_id))
            };
            if let Some(existing) = existing {
                let existing = existing.lock().await;
                candidate.info.installed_version = Some(existing.entry.meta.version.clone());
                candidate.revision = Some(existing.revision.clone());
                candidate.replaces_id = dup_id.clone();
                candidate.info.replaces_id = dup_id;
            }
            candidate.info.version = version.clone();
            candidate.expected = Some((id, version));
            Ok(())
        }
        .await;
        if matches!(&result, Err(e) if e.code == "CANCELLED") {
            return Err(PluginError::cancelled());
        }
        candidate.info.error = result.err();
        Ok(candidate)
    }

    async fn kazumi_candidates(
        &self,
        location: &str,
        base: &str,
        entries: Vec<Value>,
        only_id: Option<&str>,
        cancel: &CancellationToken,
    ) -> Result<Vec<Candidate>> {
        let list = entries.len() > 1;
        let installed = self.plugins.read().await.clone();
        let mut counts = HashMap::new();
        for entry in &entries {
            if let Some(name) = entry["name"].as_str() {
                *counts.entry(name.trim().to_lowercase()).or_insert(0) += 1;
            }
        }
        let mut items = Vec::new();
        for (index, entry) in entries.into_iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(PluginError::cancelled());
            }
            let name = entry["name"].as_str().unwrap_or_default().trim().to_owned();
            if only_id.is_some_and(|requested| requested != kazumi::source_id(location, &name)) {
                continue;
            }
            let indexed = entry.get("baseURL").is_none() && entry.get("lastUpdate").is_some();
            items.push(
                self.kazumi_entry_candidate(
                    location,
                    base,
                    index,
                    entry,
                    list || indexed,
                    &counts,
                    &installed,
                    cancel,
                )
                .await?,
            );
        }
        Ok(items)
    }

    pub(super) async fn candidate_code(
        &self,
        candidate: &Candidate,
        cancel: &CancellationToken,
    ) -> Result<String> {
        if let Some(code) = &candidate.code {
            return Ok(code.clone());
        }
        if candidate.origin.kind != kazumi::KIND {
            return self.load_script(&candidate.origin, cancel).await;
        }
        let document = self
            .load_document(&candidate.origin.location, Some(ImportKind::Kazumi), cancel)
            .await?;
        let mut rule: Value = serde_json::from_str(&document.text)
            .map_err(|e| PluginError::invalid(format!("Kazumi 规则 JSON 无效：{e}")))?;
        let (name, version) = kazumi::identity(&rule)?;
        let name = name.to_owned();
        let location = candidate
            .origin
            .manifest
            .as_deref()
            .unwrap_or(&candidate.origin.location);
        let id = kazumi::source_id(location, &name);
        if candidate.expected.as_ref() != Some(&(id.clone(), version.clone())) {
            return Err(PluginError::invalid("Kazumi 规则名称或版本与索引不一致"));
        }
        kazumi::validate(&mut rule)?;
        let code = kazumi::code(&rule, &id, &name, &version);
        if code.len() > JS_LIMIT {
            return Err(PluginError::invalid("该 Kazumi 规则超过 2 MiB"));
        }
        Ok(code)
    }

    async fn load_script(&self, origin: &PluginOrigin, cancel: &CancellationToken) -> Result<String> {
        let miru = origin.kind == miru::KIND;
        let kind = if miru { ImportKind::Miru } else { ImportKind::Hpp };
        let document = self.load_document(&origin.location, Some(kind), cancel).await?;
        if miru != miru::has_header(&document.text) {
            return Err(PluginError::invalid("插件文件与来源格式不一致"));
        }
        Ok(document.text)
    }

    pub async fn export_plugin_files(&self, ids: &[String]) -> Result<Vec<PluginTransferFile>> {
        if ids.is_empty() || ids.len() > MANIFEST_ENTRIES {
            return Err(PluginError::invalid("请选择 1 至 500 个插件"));
        }
        let _mutation = self.mutation.lock().await;
        let mut remaining = TRANSFER_CODE_LIMIT;
        let mut seen = std::collections::HashSet::new();
        let mut files = Vec::with_capacity(ids.len());
        for id in ids {
            if !seen.insert(id) {
                return Err(PluginError::invalid("选中了重复的插件"));
            }
            let installed = self.get(id).await?;
            let installed = installed.lock().await;
            let meta = &installed.entry.meta;
            let code = std::fs::read_to_string(self.root.join(&meta.id).join("plugin.js"))?;
            if code.len() > JS_LIMIT || code.len() > remaining {
                return Err(PluginError::invalid("本次发送的插件超过大小上限，请分批发送"));
            }
            remaining -= code.len();
            let origin = installed.entry.origin.clone().or_else(|| {
                installed.entry.source.as_ref().map(|location| PluginOrigin {
                    kind: "url".into(),
                    location: location.clone(),
                    manifest: None,
                    manifest_name: None,
                    collection: None,
                    collection_name: None,
                })
            });
            files.push(PluginTransferFile {
                id: meta.id.clone(),
                name: meta.name.clone(),
                version: meta.version.clone(),
                code,
                origin: origin.and_then(portable_origin),
            });
        }
        Ok(files)
    }

    pub async fn prepare_plugin_transfer(
        &self,
        files: Vec<PluginTransferFile>,
    ) -> Result<impl FnOnce() -> ImportPreview + '_> {
        if files.is_empty() || files.len() > MANIFEST_ENTRIES {
            return Err(PluginError::invalid("请选择 1 至 500 个插件"));
        }
        let mut remaining = TRANSFER_CODE_LIMIT;
        let mut seen = std::collections::HashSet::new();
        let installed = self.plugins.read().await.clone();
        let mut items = Vec::with_capacity(files.len());
        for PluginTransferFile { id, name, version, code, origin } in files {
            if code.is_empty() || code.len() > JS_LIMIT || code.len() > remaining {
                return Err(PluginError::invalid("接收的插件文件为空或超过大小上限"));
            }
            if id.is_empty() || id.len() > 64 || name.trim().is_empty() || name.chars().count() > 60
                || !seen.insert(id.clone())
            {
                return Err(PluginError::invalid("接收的插件标识重复或元信息无效"));
            }
            model::version(&version)?;
            remaining -= code.len();
            let (installed_version, revision) = if let Some(existing) = installed.get(&id) {
                let existing = existing.lock().await;
                (Some(existing.entry.meta.version.clone()), Some(existing.revision.clone()))
            } else {
                (None, None)
            };
            let origin = origin.and_then(portable_origin).unwrap_or_else(|| PluginOrigin {
                kind: "paste".into(),
                location: PHONE_SOURCE.into(),
                manifest: None,
                manifest_name: None,
                collection: None,
                collection_name: None,
            });
            items.push(Candidate {
                info: ImportItem {
                    key: uuid::Uuid::new_v4().to_string(),
                    id: id.clone(),
                    name,
                    description: String::new(),
                    version: version.clone(),
                    source: PHONE_SOURCE.into(),
                    installed_version,
                    error: None,
                    kind: Some(transfer_kind(&origin)),
                    group_id: None,
                    matches_installed_origin: None,
                    version_relation: None,
                    installed_summary: None,
                    replaces_id: None,
                },
                origin,
                code: Some(code),
                expected: Some((id, version)),
                revision,
                replaces_id: None,
            });
        }
        self.populate_installed_context(&mut items).await;
        Ok(move || self.distribution.stage("手机插件".into(), String::new(), items, false, vec![], vec![]))
    }

    pub async fn preview_import(
        &self,
        kind: ImportKind,
        locations: Vec<String>,
        request_id: &str,
    ) -> Result<ImportPreview> {
        self.preview_input(PreviewMode::Source(kind), ImportInput::Locations(locations), request_id).await
    }

    pub(super) async fn sync_candidates(
        &self,
        location: &str,
        kind: ImportKind,
        cancel: &CancellationToken,
    ) -> Result<Vec<Candidate>> {
        let document = self.load_import_document(location, Some(kind), cancel).await?;
        if document.byte_len > kind.document_limit() {
            return Err(PluginError::invalid("插件来源超过读取大小上限"));
        }
        let list = import_list(&document.text, kind)?;
        let (_, _, candidates) = self.candidates(location, document, list, cancel).await?;
        Ok(candidates)
    }

    async fn load_preview_document(
        &self,
        location: &str,
        mut mode: PreviewMode,
        pasted: bool,
        cancel: &CancellationToken,
    ) -> Result<(Document, DetectedImport)> {
        let kind = match mode {
            PreviewMode::Source(kind) => Some(kind),
            _ => None,
        };
        let loopback = self.strict == Some(false);
        let document = if pasted {
            if location.len() > kind.map_or(TVBOX_LIMIT, ImportKind::document_limit) {
                return Err(PluginError::invalid("粘贴的内容超过读取大小上限"));
            }
            Document {
                text: location.trim().trim_start_matches('\u{feff}').into(),
                byte_len: location.len(),
                final_location: PASTED_CONTENT.into(),
            }
        } else if mode == PreviewMode::Collection {
            collection::collection_source_url(location, location, loopback)?;
            self.load_document(location, None, cancel).await?
        } else if let Some(manifest_url) = (mode == PreviewMode::Auto)
            .then(|| collection::github_collection_url(location)).flatten()
        {
            let (loaded_from, document) = self.load_repository_collection(location, &manifest_url, cancel).await?;
            if loaded_from == manifest_url {
                mode = PreviewMode::Collection;
            }
            document
        } else {
            self.load_import_document(location, kind, cancel).await?
        };
        let detected = match kind {
            Some(kind) => DetectedImport::Source(kind),
            None => detect_document(&document)?,
        };
        if matches!(&detected, DetectedImport::Collection(_)) {
            collection::collection_source_url(location, location, loopback)?;
            collection::collection_source_url(location, &document.final_location, loopback)?;
        } else if mode == PreviewMode::Collection {
            return Err(PluginError::invalid("来源地址未提供有效的聚合清单"));
        }
        Ok((document, detected))
    }

    pub(crate) async fn preview_input(
        &self,
        mode: PreviewMode,
        input: ImportInput,
        request_id: &str,
    ) -> Result<ImportPreview> {
        self.preview_input_with_options(mode, input, request_id, false, 1)
            .await
    }

    pub(crate) async fn preview_input_with_options(
        &self,
        mode: PreviewMode,
        input: ImportInput,
        request_id: &str,
        progressive: bool,
        concurrency: usize,
    ) -> Result<ImportPreview> {
        let (locations, pasted) = match input {
            ImportInput::Locations(locations) => (locations, false),
            ImportInput::Content(content) => (vec![content], true),
        };
        if locations.is_empty() || locations.len() > 500 {
            return Err(PluginError::invalid("一次选择 1 至 500 个文件或地址"));
        }
        let op = self.distribution.begin(request_id)?;
        let concurrency = concurrency.clamp(1, 8);
        let mut name = "读取预览".to_owned();
        let mut description = String::new();
        let mut items = vec![];
        let mut subscriptions: Vec<SubscriptionPreview> = vec![];
        let mut groups = vec![];
        let mut staged_bytes = 0;
        let single = locations.len() == 1;
        let mut total_sources = locations.len();
        let mut completed_sources = 0usize;
        let mut streaming_guard = StreamingPendingGuard {
            state: &self.distribution,
            token: progressive
                .then(|| (locations.len() > 1).then(|| self.distribution.create_streaming_pending(false)))
                .flatten(),
        };
        let requested_kind = match mode {
            PreviewMode::Source(kind) => Some(kind),
            _ => None,
        };
        let entry_limit = requested_kind.map_or(TVBOX_ENTRIES, ImportKind::entry_limit);
        for location in locations {
            if op.cancel.is_cancelled() {
                return Err(PluginError::cancelled());
            }
            let location = if mode == PreviewMode::Auto && !pasted {
                collection::github_shorthand_homepage(&location)
                    .filter(|_| Path::new(&location).try_exists().is_ok_and(|exists| !exists))
                    .unwrap_or(location)
            } else {
                location
            };
            let result = match self.load_preview_document(&location, mode, pasted, &op.cancel).await {
                Ok((document, DetectedImport::Collection(manifest))) => {
                    let kind = SubscriptionKind::Collection;
                    let location = kind.canonical_location(&location)?;
                    if subscriptions
                        .iter()
                        .any(|sub| sub.kind == kind && sub.location == location)
                    {
                        total_sources = total_sources.saturating_sub(1);
                        continue;
                    }
                    let collection_name = manifest.name.clone();
                    let subscription = SubscriptionPreview {
                        location: location.clone(),
                        name: collection_name.clone(),
                        description: String::new(),
                        kind,
                    };
                    subscriptions.push(subscription.clone());
                    if single {
                        name.clone_from(&collection_name);
                    }
                    if !progressive {
                        let (mut source_groups, mut candidates) = self
                            .collection_candidates(
                                &location,
                                &collection_name,
                                &document,
                                manifest,
                                entry_limit - items.len(),
                                &mut staged_bytes,
                                &op.cancel,
                            )
                            .await?;
                        groups.append(&mut source_groups);
                        items.append(&mut candidates);
                        continue;
                    }
                    let token = streaming_guard
                        .token
                        .get_or_insert_with(|| self.distribution.create_streaming_pending(false))
                        .clone();
                    if !self
                        .distribution
                        .append_streaming_pending(&token, &[], std::slice::from_ref(&subscription))
                    {
                        return Err(PluginError::cancelled());
                    }
                    total_sources = total_sources.saturating_sub(1) + manifest.sources.len();
                    let github_base = Url::parse(&document.final_location)
                        .ok()
                        .as_ref()
                        .and_then(collection::canonical_raw_collection_url);
                    let base = github_base
                        .as_ref()
                        .map_or(collection_base(&document), Url::as_str)
                        .to_owned();
                    let mut seen_sources = HashSet::new();
                    let mut valid_sources = Vec::new();
                    let mut early_failed = Vec::new();
                    for source in manifest.sources {
                        let mut address = source.url.clone();
                        let mut kind = None;
                        let validated: Result<(String, ImportKind, CollectionInclude)> = (|| {
                            let source_kind = serde_json::from_value::<ImportKind>(json!(&source.kind))
                                .map_err(|_| {
                                    PluginError::new(
                                        "UNSUPPORTED",
                                        format!("不支持聚合来源类型 {}", source.kind),
                                    )
                                })?;
                            kind = Some(source_kind);
                            address = collection::collection_source_url(
                                &base,
                                &source.url,
                                self.strict == Some(false),
                            )?;
                            let mut canonical =
                                Url::parse(&address).expect("validated collection source URL");
                            canonical.set_fragment(None);
                            if !seen_sources.insert((source_kind, canonical)) {
                                return Err(PluginError::invalid("聚合清单包含重复的来源"));
                            }
                            if matches!(source.include, CollectionInclude::Invalid) {
                                return Err(PluginError::invalid("include 需要非空插件 ID 数组"));
                            }
                            Ok((address.clone(), source_kind, source.include))
                        })();
                        match validated {
                            Ok(valid) => valid_sources.push(valid),
                            Err(error) => early_failed.push((address, kind, error)),
                        }
                    }
                    for (address, kind, error) in early_failed {
                        let remaining = entry_limit.saturating_sub(items.len());
                        let (group, mut candidates) = apply_collection_include_and_tag(
                            &location,
                            &collection_name,
                            address.clone(),
                            address.clone(),
                            kind,
                            vec![failed_candidate(address, kind, error)],
                            CollectionInclude::All,
                            remaining,
                            &mut staged_bytes,
                        )?;
                        if !self
                            .distribution
                            .append_streaming_pending(&token, &candidates, &[])
                        {
                            return Err(PluginError::cancelled());
                        }
                        groups.push(group);
                        items.append(&mut candidates);
                        completed_sources += 1;
                    }
                    let initial_current = valid_sources
                        .first()
                        .map(|(addr, _, _)| addr.as_str())
                        .unwrap_or("");
                    op.report_preview(make_preview_snapshot(
                        &token,
                        &name,
                        &description,
                        &items,
                        &subscriptions,
                        &groups,
                        completed_sources,
                        total_sources,
                        initial_current,
                        true,
                    ));
                    let child_cancel = op.cancel.child_token();
                    let mut source_stream = stream::iter(valid_sources)
                        .map(|(address, source_kind, include)| {
                            let child_cancel = child_cancel.clone();
                            async move {
                                let fetched = async {
                                    let child = self
                                        .load_import_document(&address, Some(source_kind), &child_cancel)
                                        .await?;
                                    collection::collection_source_url(
                                        &address,
                                        &child.final_location,
                                        self.strict == Some(false),
                                    )?;
                                    let (mut group_name, _, candidates, _) = self
                                        .document_candidates(
                                            &address,
                                            child,
                                            source_kind,
                                            &child_cancel,
                                        )
                                        .await?;
                                    if let [candidate] = candidates.as_slice() {
                                        if candidate.origin.manifest.is_none() {
                                            group_name.clone_from(&candidate.info.name);
                                        }
                                    }
                                    Ok::<_, PluginError>((group_name, candidates, include))
                                }
                                .await;
                                (address, source_kind, fetched)
                            }
                        })
                        .buffer_unordered(concurrency);
                    while let Some((address, source_kind, fetched)) = source_stream.next().await {
                        if op.cancel.is_cancelled() {
                            child_cancel.cancel();
                            return Err(PluginError::cancelled());
                        }
                        let (group_name, candidates, include) = match fetched {
                            Ok(result) => result,
                            Err(error) if error.code == "CANCELLED" => {
                                child_cancel.cancel();
                                return Err(error);
                            }
                            Err(error) => (
                                address.clone(),
                                vec![failed_candidate(address.clone(), Some(source_kind), error)],
                                CollectionInclude::All,
                            ),
                        };
                        let remaining = entry_limit.saturating_sub(items.len());
                        let (group, mut candidates) = match apply_collection_include_and_tag(
                            &location,
                            &collection_name,
                            group_name,
                            address,
                            Some(source_kind),
                            candidates,
                            include,
                            remaining,
                            &mut staged_bytes,
                        ) {
                            Ok(value) => value,
                            Err(error) => {
                                child_cancel.cancel();
                                return Err(error);
                            }
                        };
                        if items
                            .iter()
                            .any(|c| c.info.error.is_none() && c.info.matches_installed_origin.is_none())
                        {
                            if let Err(error) =
                                self.populate_matches_installed_origin(&mut items, &op.cancel).await
                            {
                                child_cancel.cancel();
                                return Err(error);
                            }
                            let updates: Vec<(String, bool)> = items
                                .iter()
                                .filter_map(|c| {
                                    c.info
                                        .matches_installed_origin
                                        .map(|matched| (c.info.key.clone(), matched))
                                })
                                .collect();
                            self.distribution.sync_streaming_matches(&token, &updates);
                        }
                        if let Err(error) = self
                            .populate_matches_installed_origin(&mut candidates, &op.cancel)
                            .await
                        {
                            child_cancel.cancel();
                            return Err(error);
                        }
                        self.populate_installed_context(&mut candidates).await;
                        if !self
                            .distribution
                            .append_streaming_pending(&token, &candidates, &[])
                        {
                            child_cancel.cancel();
                            return Err(PluginError::cancelled());
                        }
                        let current_name = group.name.clone();
                        groups.push(group);
                        items.append(&mut candidates);
                        completed_sources += 1;
                        op.report_preview(make_preview_snapshot(
                            &token,
                            &name,
                            &description,
                            &items,
                            &subscriptions,
                            &groups,
                            completed_sources,
                            total_sources,
                            &current_name,
                            true,
                        ));
                    }
                    continue;
                }
                Ok((document, DetectedImport::Source(kind))) => async {
                    let location = if pasted {
                        match kind {
                            ImportKind::Hpp | ImportKind::Miru | ImportKind::M3u => PASTED_CONTENT.into(),
                            ImportKind::Kazumi => kazumi::PASTED.into(),
                            ImportKind::TvBox => {
                                let hash = format!("{:x}", Sha256::digest(document.text.as_bytes()));
                                format!("{PASTED_CONTENT} · {}", &hash[..12])
                            }
                        }
                    } else if remote(&location) {
                        location.clone()
                    } else {
                        document.final_location.clone()
                    };
                    let (name, description, items, subscribe) = self
                        .document_candidates(&location, document, kind, &op.cancel)
                        .await?;
                    Ok((name, description, items, subscribe, kind))
                }.await,
                Err(error) => Err(error),
            };
            let mut new_subscription = None;
            let mut added_candidates = match result {
                Ok((n, d, mut candidates, subscribe, kind)) => {
                    if subscribe {
                        let sub = SubscriptionPreview {
                            location: location.clone(),
                            name: n.clone(),
                            description: d.clone(),
                            kind: kind.into(),
                        };
                        subscriptions.push(sub.clone());
                        new_subscription = Some(sub);
                    }
                    if single {
                        name = n;
                        description = d;
                    }
                    bound_staged_code(&mut candidates, &mut staged_bytes, pasted);
                    candidates
                }
                Err(e) if e.code == "CANCELLED" => return Err(e),
                Err(e) => {
                    let location = if pasted {
                        PASTED_CONTENT.into()
                    } else if kazumi_share(&location) || (requested_kind == Some(ImportKind::Kazumi) && kazumi::is_paste(&location)) {
                        kazumi::PASTED.into()
                    } else {
                        location
                    };
                    vec![failed_candidate(location, requested_kind, e)]
                }
            };
            if items.len() + added_candidates.len() > entry_limit {
                return Err(PluginError::invalid(format!(
                    "本次导入超过 {} 个条目",
                    entry_limit
                )));
            }
            if let Some(token) = streaming_guard.token.clone() {
                if !groups.is_empty() {
                    self.populate_matches_installed_origin(&mut added_candidates, &op.cancel)
                        .await?;
                }
                self.populate_installed_context(&mut added_candidates).await;
                let subs = new_subscription.into_iter().collect::<Vec<_>>();
                if !self
                    .distribution
                    .append_streaming_pending(&token, &added_candidates, &subs)
                {
                    return Err(PluginError::cancelled());
                }
                let current_name = added_candidates
                    .first()
                    .map(|c| c.info.name.clone())
                    .unwrap_or_default();
                items.append(&mut added_candidates);
                completed_sources += 1;
                op.report_preview(make_preview_snapshot(
                    &token,
                    &name,
                    &description,
                    &items,
                    &subscriptions,
                    &groups,
                    completed_sources,
                    total_sources,
                    &current_name,
                    true,
                ));
            } else {
                items.append(&mut added_candidates);
                completed_sources += 1;
            }
        }
        if let Some(token) = streaming_guard.token.take() {
            if !groups.is_empty()
                && items
                    .iter()
                    .any(|c| c.info.error.is_none() && c.info.matches_installed_origin.is_none())
            {
                self.populate_matches_installed_origin(&mut items, &op.cancel)
                    .await?;
                let updates: Vec<(String, bool)> = items
                    .iter()
                    .filter_map(|c| {
                        c.info
                            .matches_installed_origin
                            .map(|matched| (c.info.key.clone(), matched))
                    })
                    .collect();
                self.distribution.sync_streaming_matches(&token, &updates);
            }
            if op.cancel.is_cancelled() {
                self.distribution.finish_streaming_pending(&token, true);
                return Err(PluginError::cancelled());
            }
            self.distribution.finish_streaming_pending(&token, false);
            return Ok(make_preview_snapshot(
                &token,
                &name,
                &description,
                &items,
                &subscriptions,
                &groups,
                completed_sources,
                total_sources,
                "",
                false,
            ));
        }
        if !groups.is_empty() {
            self.populate_matches_installed_origin(&mut items, &op.cancel)
                .await?;
        }
        if op.cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        self.populate_installed_context(&mut items).await;
        Ok(self
            .distribution
            .stage(name, description, items, false, subscriptions, groups))
    }

    async fn populate_matches_installed_origin(
        &self,
        candidates: &mut [Candidate],
        cancel: &CancellationToken,
    ) -> Result<()> {
        let installed = self.plugins.read().await.clone();
        for candidate in candidates
            .iter_mut()
            .filter(|candidate| candidate.info.error.is_none())
        {
            if cancel.is_cancelled() {
                return Err(PluginError::cancelled());
            }
            let matches = if let Some(plugin) = installed
                .get(&candidate.info.id)
                .or_else(|| candidate.replaces_id.as_ref().and_then(|old| installed.get(old)))
            {
                let plugin = plugin.lock().await;
                matches_installed_origin(&plugin.entry, &candidate.origin)
            } else {
                false
            };
            candidate.info.matches_installed_origin = Some(matches);
        }
        Ok(())
    }

    pub(super) fn installed_summary_from_guard(
        &self,
        p: &Installed,
        origin: &PluginOrigin,
        candidate_code: Option<&str>,
    ) -> InstalledSummary {
        let info = self.info(p);
        let can_restore = self.root.join(&info.meta.id).join("plugin.previous.json").exists();
        let origin_location = p
            .entry
            .origin
            .as_ref()
            .map(|o| origin_address(o).to_owned())
            .or_else(|| p.entry.source.clone());
        InstalledSummary {
            version: info.meta.version,
            status: info.status,
            enabled: info.enabled,
            source_invalid: info.source_invalid,
            source_check: info.source_check,
            origin_location,
            same_origin: same_provenance(&p.entry, origin),
            has_site_override: info.site_override.is_some(),
            has_detected_site_change: info.detected_site_change.is_some(),
            image_rule_count: info.image_rules.len(),
            has_image_failure: info.image_diagnostics.as_ref().is_some_and(|d| d.recent_failure),
            can_restore,
            same_code: candidate_code.map(|code| crate::disk_cache::digest(code) == p.code_digest),
        }
    }

    pub(super) async fn populate_installed_context(&self, candidates: &mut [Candidate]) {
        let installed = self.plugins.read().await.clone();
        for candidate in candidates.iter_mut() {
            if candidate.info.error.is_some() || candidate.info.id.is_empty() {
                continue;
            }
            let Some(plugin) = installed
                .get(&candidate.info.id)
                .or_else(|| candidate.replaces_id.as_ref().and_then(|old| installed.get(old)))
            else {
                candidate.info.version_relation = Some(VersionRelation::New);
                candidate.info.installed_summary = None;
                continue;
            };
            let p = plugin.lock().await;
            let installed_ver = p.entry.meta.version.clone();
            if candidate.info.installed_version.is_none() {
                candidate.info.installed_version = Some(installed_ver.clone());
            }
            if let (Ok(next), Ok(cur)) = (
                model::version(&candidate.info.version),
                model::version(&installed_ver),
            ) {
                candidate.info.version_relation = Some(match next.cmp(&cur) {
                    std::cmp::Ordering::Less => VersionRelation::Downgrade,
                    std::cmp::Ordering::Greater => VersionRelation::Upgrade,
                    std::cmp::Ordering::Equal => VersionRelation::Same,
                });
            }
            candidate.info.installed_summary = Some(self.installed_summary_from_guard(
                &p,
                &candidate.origin,
                candidate.code.as_deref(),
            ));
        }
    }
    pub async fn subscription_save(
        &self,
        token: &str,
        location: &str,
    ) -> Result<super::updater::UpdateState> {
        self.subscriptions_save(token, &[location.to_owned()]).await
    }

    pub(crate) async fn subscriptions_save(
        &self,
        token: &str,
        locations: &[String],
    ) -> Result<super::updater::UpdateState> {
        if locations.is_empty() || locations.len() > 500 {
            return Err(PluginError::invalid("一次保存 1 至 500 个订阅"));
        }
        let _mutation = self.mutation.lock().await;
        let subscriptions = {
            let pending = self.distribution.pending.lock().unwrap();
            let preview = pending
                .get(token)
                .filter(|p| p.streaming || p.created.elapsed() < Duration::from_secs(900))
                .ok_or_else(|| PluginError::invalid("只能保存当前预览中的远程来源"))?;
            locations
                .iter()
                .map(|location| {
                    preview
                        .subscriptions
                        .iter()
                        .find(|s| {
                            &s.location == location
                                || (s.kind == SubscriptionKind::Collection
                                    && s.kind
                                        .canonical_location(location)
                                        .is_ok_and(|canonical| canonical == s.location))
                        })
                        .cloned()
                        .ok_or_else(|| PluginError::invalid("只能保存当前预览中的远程来源"))
                })
                .collect::<Result<Vec<_>>>()?
        };
        self.updater.subscriptions_save(subscriptions)?;
        Ok(self.update_state())
    }
    pub fn discard_import(&self, token: &str) {
        self.distribution.pending.lock().unwrap().remove(token);
    }
    pub(crate) fn update_progress(&self, request_id: &str) -> Option<UpdateProgress> {
        self.distribution.update_progress(request_id)
    }
    pub(crate) fn import_progress(
        &self,
        request_id: &str,
        installed_offset: usize,
        replaced_offset: usize,
    ) -> Option<ImportProgressSnapshot> {
        self.distribution
            .import_progress(request_id, installed_offset, replaced_offset)
    }
    pub(crate) fn preview_progress(
        &self,
        request_id: &str,
        since_revision: Option<u64>,
    ) -> Option<PreviewProgress> {
        self.distribution.preview_progress(request_id, since_revision)
    }
    pub async fn apply_import(
        &self,
        token: &str,
        selected: Vec<String>,
        allow_downgrade: bool,
        install_only: bool,
        request_id: &str,
    ) -> Result<ImportReport> {
        self.apply_import_with_options(
            token,
            selected,
            allow_downgrade,
            HashSet::new(),
            install_only,
            false,
            false,
            8,
            request_id,
        )
        .await
    }

    pub async fn apply_import_with_concurrency(
        &self,
        token: &str,
        selected: Vec<String>,
        allow_downgrade: bool,
        install_only: bool,
        concurrency: usize,
        request_id: &str,
    ) -> Result<ImportReport> {
        self.apply_import_with_options(
            token,
            selected,
            allow_downgrade,
            HashSet::new(),
            install_only,
            false,
            false,
            concurrency,
            request_id,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn apply_import_with_options(
        &self,
        token: &str,
        selected: Vec<String>,
        allow_downgrade: bool,
        allow_downgrade_keys: HashSet<String>,
        install_only: bool,
        preserve_unselected: bool,
        keep_preview: bool,
        concurrency: usize,
        request_id: &str,
    ) -> Result<ImportReport> {
        let op = self.distribution.begin(request_id)?;
        let (updates_only, candidates, remaining_unselected) = {
            let mut staged = self.distribution.pending.lock().unwrap();
            let pending = staged
                .get_mut(token)
                .filter(|p| p.streaming || p.created.elapsed() < Duration::from_secs(900))
                .ok_or_else(|| PluginError::invalid("导入预览已过期，请重新读取"))?;
            if selected.is_empty()
                || selected
                    .iter()
                    .any(|k| !pending.items.iter().any(|c| &c.info.key == k))
            {
                return Err(PluginError::invalid("请选择有效的插件条目"));
            }
            if pending.items.iter().any(|candidate| candidate.info.group_id.is_some()) {
                let mut ids = HashSet::new();
                let mut replaced = HashSet::new();
                for candidate in pending.items.iter().filter(|candidate| selected.contains(&candidate.info.key)) {
                    if !candidate.info.id.is_empty() && !ids.insert(&candidate.info.id) {
                        return Err(PluginError::invalid("同一个插件 ID 只能选择一个来源"));
                    }
                    if let Some(old_id) = &candidate.replaces_id {
                        if !replaced.insert(old_id) {
                            return Err(PluginError::invalid("同一个已安装来源只能选择一个替代条目"));
                        }
                    }
                }
            }
            if keep_preview {
                pending.created = Instant::now();
                let selected_set: HashSet<&str> = selected.iter().map(String::as_str).collect();
                let candidates = pending
                    .items
                    .iter()
                    .filter(|c| selected_set.contains(c.info.key.as_str()))
                    .cloned()
                    .collect();
                (pending.updates_only, candidates, Vec::new())
            } else {
                let pending = staged.remove(token).unwrap();
                let selected_set: HashSet<&str> = selected.iter().map(String::as_str).collect();
                let mut candidates = Vec::new();
                let mut remaining_unselected = Vec::new();
                for c in pending.items {
                    if selected_set.contains(c.info.key.as_str()) {
                        candidates.push(c);
                    } else if preserve_unselected {
                        remaining_unselected.push(c);
                    }
                }
                (pending.updates_only, candidates, remaining_unselected)
            }
        };
        let total = candidates.len();
        let concurrency = concurrency.clamp(1, 32);
        let progress = Mutex::new(ImportProgress {
            total,
            completed: 0,
            failed: 0,
            current_name: String::new(),
            installed: Vec::new(),
            replaced_ids: Vec::new(),
        });
        op.report_import(&progress.lock().unwrap());
        let mut slots: Vec<
            Option<(
                Candidate,
                Option<String>,
                Option<String>,
                Option<String>,
                Result<(PluginInfo, Option<String>)>,
            )>,
        > = (0..total).map(|_| None).collect();
        let mut stream = stream::iter(candidates.into_iter().enumerate())
            .map(|(index, candidate)| {
                let op = &op;
                let progress = &progress;
                let allow_downgrade_keys = &allow_downgrade_keys;
                async move {
                    if !op.cancel.is_cancelled() {
                        let mut guard = progress.lock().unwrap();
                        guard.current_name.clone_from(&candidate.info.name);
                        op.report_import(&guard);
                    }
                    let mut downloaded_code: Option<String> = None;
                    let mut existing_version: Option<String> = None;
                    let mut resolved_version: Option<String> = None;
                    let result = async {
                        if op.cancel.is_cancelled() {
                            return Err(PluginError::cancelled());
                        }
                        if let Some(e) = &candidate.info.error {
                            return Err(e.clone());
                        }
                        let code = self.candidate_code(&candidate, &op.cancel).await?;
                        let meta = Self::inspect_document(&code).await?;
                        if candidate
                            .expected
                            .as_ref()
                            .is_some_and(|(id, version)| id != &meta.id || version != &meta.version)
                        {
                            return Err(PluginError::invalid(if candidate.origin.kind == miru::KIND {
                                "Miru 扩展的包名或版本与索引不一致"
                            } else {
                                "文件的 id 或 version 与列表不一致"
                            }));
                        }
                        if op.cancel.is_cancelled() {
                            return Err(PluginError::cancelled());
                        }
                        resolved_version = Some(meta.version.clone());
                        if candidate.code.is_none() {
                            downloaded_code = Some(code.clone());
                        }
                        existing_version = {
                            let plugins = self.plugins.read().await;
                            match plugins
                                .get(&meta.id)
                                .or_else(|| {
                                    candidate
                                        .replaces_id
                                        .as_ref()
                                        .and_then(|old_id| plugins.get(old_id))
                                })
                                .cloned()
                            {
                                Some(p) => Some(p.lock().await.entry.meta.version.clone()),
                                None => None,
                            }
                        };
                        let item_allow_downgrade = !updates_only
                            && (allow_downgrade || allow_downgrade_keys.contains(&candidate.info.key));
                        let origin = (candidate.origin.kind != "paste").then_some(&candidate.origin);
                        self.install_staged_for_batch(
                            code,
                            meta,
                            origin.map(|origin| origin.manifest.as_ref().unwrap_or(&origin.location).clone()),
                            origin.cloned(),
                            item_allow_downgrade,
                            if updates_only {
                                None
                            } else {
                                Some(!install_only)
                            },
                            candidate.revision.as_deref(),
                            candidate.replaces_id.as_deref(),
                            &op.cancel,
                        )
                        .await
                    }
                    .await;
                    let cancelled = result.as_ref().is_err_and(|error| error.code == "CANCELLED");
                    if !cancelled {
                        let mut guard = progress.lock().unwrap();
                        guard.completed += 1;
                        let is_err = match &result {
                            Err(_) => true,
                            Ok((plugin, replaced_id)) => {
                                guard.installed.push(plugin.clone());
                                if let Some(old_id) = replaced_id {
                                    guard.replaced_ids.push(old_id.clone());
                                }
                                plugin.error.is_some()
                            }
                        };
                        if is_err {
                            guard.failed += 1;
                        }
                        op.report_import(&guard);
                    }
                    (index, candidate, downloaded_code, existing_version, resolved_version, result)
                }
            })
            .buffer_unordered(concurrency);
        while let Some((index, candidate, downloaded_code, existing_version, resolved_version, result)) =
            stream.next().await
        {
            slots[index] = Some((
                candidate,
                downloaded_code,
                existing_version,
                resolved_version,
                result,
            ));
        }
        let mut items = Vec::with_capacity(total);
        let mut failed_candidates = Vec::new();
        let mut downgrade_candidates = Vec::new();
        let mut downgrade_bytes = 0usize;
        let mut any_installed = false;
        for slot in slots.into_iter().flatten() {
            let (mut candidate, downloaded_code, existing_version, resolved_version, result) = slot;
            let (plugin, replaced_id, error) = match result {
                Ok((p, replaced)) => {
                    any_installed = true;
                    (Some(p), replaced, None)
                }
                Err(e) => (None, None, Some(e)),
            };
            let cancelled = error.as_ref().is_some_and(|error| error.code == "CANCELLED");
            let downgrade_blocked = error.as_ref().is_some_and(|error| {
                error
                    .details
                    .as_ref()
                    .and_then(|d| d["reason"].as_str())
                    == Some("downgrade")
            });
            let can_retry = !cancelled
                && !downgrade_blocked
                && error.is_some()
                && candidate.info.error.is_none();
            let outcome_version = plugin
                .as_ref()
                .map(|p| p.meta.version.clone())
                .or_else(|| {
                    error
                        .as_ref()
                        .and_then(|e| e.details.as_ref())
                        .and_then(|d| d["candidateVersion"].as_str())
                        .map(str::to_owned)
                })
                .or(resolved_version)
                .or_else(|| (!candidate.info.version.is_empty()).then(|| candidate.info.version.clone()));
            let previous_version = error
                .as_ref()
                .and_then(|e| e.details.as_ref())
                .and_then(|d| d["installedVersion"].as_str())
                .map(str::to_owned)
                .or(existing_version);
            items.push(ImportOutcome {
                key: candidate.info.key.clone(),
                id: candidate.info.id.clone(),
                name: candidate.info.name.clone(),
                plugin,
                error,
                version: outcome_version,
                previous_version,
                downgrade_blocked,
                replaced_id,
            });
            if downgrade_blocked && !updates_only {
                if candidate.code.is_none() {
                    if let Some(code) = downloaded_code {
                        if downgrade_bytes + code.len() <= 32 * JS_LIMIT {
                            downgrade_bytes += code.len();
                            candidate.code = Some(code);
                        }
                    }
                } else if let Some(code) = &candidate.code {
                    downgrade_bytes += code.len();
                }
                downgrade_candidates.push(candidate);
            } else if can_retry {
                failed_candidates.push(candidate);
            }
        }
        if any_installed {
            let _mutation = self.mutation.lock().await;
            self.save().await?;
        }
        if !remaining_unselected.is_empty() {
            for candidate in remaining_unselected {
                if !downgrade_candidates
                    .iter()
                    .any(|c| c.info.key == candidate.info.key)
                {
                    downgrade_candidates.push(candidate);
                }
            }
        }
        if !downgrade_candidates.is_empty() {
            self.populate_installed_context(&mut downgrade_candidates).await;
        }
        let retry = (!failed_candidates.is_empty()).then(|| {
            let selected = failed_candidates.iter().map(|c| c.info.key.clone()).collect();
            let token = self.distribution.stage_pending(failed_candidates, updates_only, vec![]);
            ImportRetry {
                token,
                selected,
                allow_downgrade,
                install_only,
            }
        });
        let downgrade = (!downgrade_candidates.is_empty()).then(|| {
            let keys = downgrade_candidates.iter().map(|c| c.info.key.clone()).collect();
            let token = self.distribution.stage_pending(downgrade_candidates, false, vec![]);
            ImportDowngradePending {
                token,
                keys,
                install_only,
            }
        });
        Ok(ImportReport {
            items,
            retry,
            downgrade,
        })
    }
    fn update_origin(entry: &IndexEntry) -> Option<PluginOrigin> {
        let collection_managed = entry
            .origin
            .as_ref()
            .is_some_and(|origin| origin.collection.is_some());
        if !collection_managed {
            if let Some(url) = &entry.meta.update_url {
                return Some(PluginOrigin {
                    kind: "url".into(),
                    location: url.clone(),
                    manifest: None,
                    manifest_name: None,
                    collection: None,
                    collection_name: None,
                });
            }
        }
        entry
            .origin
            .clone()
            .filter(|o| remote(o.manifest.as_ref().unwrap_or(&o.location)))
            .or_else(|| {
                entry.meta.update_url.as_ref().map(|url| PluginOrigin {
                    kind: "url".into(),
                    location: url.clone(),
                    manifest: None,
                    manifest_name: None,
                    collection: None,
                    collection_name: None,
                })
            })
            .or_else(|| {
                entry
                    .source
                    .as_ref()
                    .filter(|s| remote(s))
                    .map(|url| PluginOrigin {
                        kind: "url".into(),
                        location: url.clone(),
                        manifest: None,
                        manifest_name: None,
                        collection: None,
                        collection_name: None,
                    })
            })
    }
    fn preserve_collection(candidate: &mut Candidate, entry: &IndexEntry) {
        if let Some(origin) = &entry.origin {
            if candidate.origin.collection.is_none() {
                candidate.origin.collection.clone_from(&origin.collection);
                candidate.origin.collection_name.clone_from(&origin.collection_name);
            }
        }
    }
    fn build_script_update_candidate(
        id: &str,
        entry: &IndexEntry,
        revision: String,
        meta: Meta,
        code: String,
        next_origin: PluginOrigin,
    ) -> Candidate {
        // updateUrl selects bytes; it does not replace the original installation provenance.
        let mut candidate = Candidate {
            info: ImportItem {
                key: uuid::Uuid::new_v4().to_string(),
                id: id.into(),
                name: meta.name,
                description: meta.description,
                version: meta.version.clone(),
                source: next_origin.location.clone(),
                installed_version: Some(entry.meta.version.clone()),
                error: None,
                kind: (next_origin.kind == miru::KIND).then_some(ImportKind::Miru),
                group_id: None,
                matches_installed_origin: None,
                version_relation: Some(VersionRelation::Upgrade),
                installed_summary: None,
                replaces_id: None,
            },
            origin: if entry.meta.update_url.is_some()
                && entry.origin.as_ref().is_none_or(|o| o.collection.is_none())
            {
                entry.origin.clone().unwrap_or(next_origin)
            } else {
                next_origin
            },
            expected: Some((id.into(), meta.version)),
            code: Some(code),
            revision: Some(revision),
            replaces_id: None,
        };
        Self::preserve_collection(&mut candidate, entry);
        candidate
    }
    async fn update_single_candidate(
        &self,
        id: &str,
        entry: &IndexEntry,
        revision: &str,
        origin: &PluginOrigin,
        downloaded_bytes: &AtomicUsize,
        cancel: &CancellationToken,
    ) -> Result<Option<Candidate>> {
        if tvbox::Origin::from_kind(&origin.kind).is_some() {
            return Err(PluginError::invalid("缺少原始 TVBox 配置地址"));
        }
        if origin.kind == m3u::KIND {
            let document = self
                .load_document(&origin.location, Some(ImportKind::M3u), cancel)
                .await?;
            let mut candidate = self
                .m3u_candidate(&origin.location, &document, cancel)
                .await?;
            if candidate.info.id != id {
                return Err(PluginError::invalid("M3U 来源标识已变化"));
            }
            if model::version(&candidate.info.version)? <= model::version(&entry.meta.version)? {
                return Ok(None);
            }
            candidate.revision = Some(revision.into());
            Self::preserve_collection(&mut candidate, entry);
            return Ok(Some(candidate));
        }
        if downloaded_bytes.load(Ordering::Relaxed) >= 32 * JS_LIMIT {
            return Err(PluginError::invalid(
                "暂存更新已满，请安装本批更新后再次检查",
            ));
        }
        let code = self.load_script(origin, cancel).await?;
        let meta = Self::inspect_document(&code).await?;
        if meta.id != id {
            return Err(PluginError::invalid("更新文件的插件 ID 不一致"));
        }
        if model::version(&meta.version)? <= model::version(&entry.meta.version)? {
            return Ok(None);
        }
        downloaded_bytes.fetch_add(code.len(), Ordering::Relaxed);
        Ok(Some(Self::build_script_update_candidate(
            id,
            entry,
            revision.into(),
            meta,
            code,
            origin.clone(),
        )))
    }
    pub async fn check_updates(&self, ids: Vec<String>, request_id: &str) -> Result<UpdateCheck> {
        let _work = self
            .updater
            .work
            .try_lock()
            .map_err(|_| PluginError::new("RATE_LIMITED", "已有插件更新检查或安装正在运行"))?;
        let (mut items, statuses) = self.collect_updates(ids, request_id, false).await?;
        self.capture_updates(&items).await?;
        self.populate_installed_context(&mut items).await;
        Ok(UpdateCheck {
            preview: self.distribution.stage(
                "插件更新".into(),
                "选择要安装的更新。替换时会停止该插件的播放。".into(),
                items,
                true,
                vec![],
                vec![],
            ),
            statuses,
        })
    }
    pub(super) async fn collect_updates(
        &self,
        ids: Vec<String>,
        request_id: &str,
        automatic: bool,
    ) -> Result<(Vec<Candidate>, Vec<UpdateStatus>)> {
        const UPDATE_CONCURRENCY: usize = 4;
        const STAGING_FULL_MSG: &str = "暂存更新已满，请安装本批更新后再次检查";

        struct UpdateTarget {
            index: usize,
            id: String,
            name: String,
            entry: IndexEntry,
            revision: String,
            origin: PluginOrigin,
        }
        enum UpdateGroup {
            TvBox(String, Vec<UpdateTarget>),
            Kazumi(String, Vec<UpdateTarget>),
            ScriptList(ImportKind, String, Vec<UpdateTarget>),
            Single(UpdateTarget),
        }

        let mut seen_ids = HashSet::new();
        let ids: Vec<String> = ids
            .into_iter()
            .filter(|id| seen_ids.insert(id.clone()))
            .collect();
        let op = self.distribution.begin(request_id)?;
        let progress = Mutex::new(UpdateProgress {
            phase: "checking".into(),
            total: ids.len(),
            ..Default::default()
        });
        op.report_update(&progress.lock().unwrap());

        let record_progress = |name: &str, status: &str| {
            let mut guard = progress.lock().unwrap();
            guard.completed += 1;
            if !name.is_empty() {
                guard.current_name = name.into();
            }
            match status {
                "available" => guard.available += 1,
                "failed" => guard.failed += 1,
                _ => {}
            }
            op.report_update(&guard);
        };
        let status_for_err = |e: PluginError| {
            let status = if e.code == "UNSUPPORTED" {
                "noSource"
            } else {
                "failed"
            };
            (status, Some(e))
        };

        let mut slots: Vec<Option<(Option<Candidate>, UpdateStatus)>> =
            (0..ids.len()).map(|_| None).collect();
        let mut tvbox_groups: BTreeMap<String, Vec<UpdateTarget>> = BTreeMap::new();
        let mut kazumi_groups: BTreeMap<String, Vec<UpdateTarget>> = BTreeMap::new();
        let mut script_groups: BTreeMap<(ImportKind, String), Vec<UpdateTarget>> = BTreeMap::new();
        let mut singles: Vec<UpdateTarget> = Vec::new();

        for (index, id) in ids.iter().enumerate() {
            if op.cancel.is_cancelled() {
                return Err(PluginError::cancelled());
            }
            let plugin = match self.get(id).await {
                Ok(plugin) => plugin,
                Err(e) => {
                    let (status, error) = status_for_err(e);
                    record_progress(id, status);
                    slots[index] = Some((
                        None,
                        UpdateStatus {
                            id: id.clone(),
                            status: status.into(),
                            error,
                        },
                    ));
                    continue;
                }
            };
            let (entry, revision) = {
                let p = plugin.lock().await;
                (p.entry.clone(), p.revision.clone())
            };
            let name = entry.meta.name.clone();
            let Some(origin) = Self::update_origin(&entry) else {
                let (status, error) = status_for_err(PluginError::new("UNSUPPORTED", "没有更新地址"));
                record_progress(&name, status);
                slots[index] = Some((
                    None,
                    UpdateStatus {
                        id: id.clone(),
                        status: status.into(),
                        error,
                    },
                ));
                continue;
            };
            let target = UpdateTarget {
                index,
                id: id.clone(),
                name,
                entry,
                revision,
                origin,
            };
            if tvbox::Origin::from_kind(&target.origin.kind).is_some() {
                if let Some(manifest) = target.origin.manifest.clone() {
                    tvbox_groups.entry(manifest).or_default().push(target);
                } else {
                    singles.push(target);
                }
            } else if target.origin.kind == kazumi::KIND {
                let manifest = target
                    .origin
                    .manifest
                    .clone()
                    .unwrap_or_else(|| target.origin.location.clone());
                kazumi_groups.entry(manifest).or_default().push(target);
            } else if target.origin.kind == "manifest" {
                if let Some(manifest) = target.origin.manifest.clone() {
                    script_groups
                        .entry((ImportKind::Hpp, manifest))
                        .or_default()
                        .push(target);
                } else {
                    singles.push(target);
                }
            } else if target.origin.kind == miru::KIND && target.origin.manifest.is_some() {
                let manifest = target.origin.manifest.clone().unwrap();
                script_groups
                    .entry((ImportKind::Miru, manifest))
                    .or_default()
                    .push(target);
            } else {
                singles.push(target);
            }
        }

        let mut groups = Vec::with_capacity(
            tvbox_groups.len() + kazumi_groups.len() + script_groups.len() + singles.len(),
        );
        for (manifest, targets) in tvbox_groups {
            groups.push(UpdateGroup::TvBox(manifest, targets));
        }
        for (manifest, targets) in kazumi_groups {
            groups.push(UpdateGroup::Kazumi(manifest, targets));
        }
        for ((kind, manifest), targets) in script_groups {
            groups.push(UpdateGroup::ScriptList(kind, manifest, targets));
        }
        for target in singles {
            groups.push(UpdateGroup::Single(target));
        }

        let installed = self.plugins.read().await.clone();
        let downloaded_bytes = AtomicUsize::new(0);
        let reserve_targets = |targets: Vec<UpdateTarget>| -> Result<(
            Vec<UpdateTarget>,
            Vec<(usize, Option<Candidate>, UpdateStatus)>,
        )> {
            if !automatic {
                return Ok((targets, Vec::new()));
            }
            let pairs: Vec<(&str, &str)> = targets
                .iter()
                .map(|t| {
                    (
                        t.id.as_str(),
                        t.origin.manifest.as_deref().unwrap_or(&t.origin.location),
                    )
                })
                .collect();
            let allowed = self
                .updater
                .reserve_batch(&pairs, crate::store::now(), true)?;
            let mut active = Vec::new();
            let mut skipped = Vec::new();
            for (target, ok) in targets.into_iter().zip(allowed) {
                if ok {
                    active.push(target);
                } else {
                    record_progress(&target.name, "skipped");
                    skipped.push((
                        target.index,
                        None,
                        UpdateStatus {
                            id: target.id,
                            status: "skipped".into(),
                            error: None,
                        },
                    ));
                }
            }
            Ok((active, skipped))
        };
        let fail_all = |targets: Vec<UpdateTarget>, err: PluginError| {
            targets
                .into_iter()
                .map(|t| {
                    let (status, error) = status_for_err(err.clone());
                    record_progress(&t.name, status);
                    (
                        t.index,
                        None,
                        UpdateStatus {
                            id: t.id,
                            status: status.into(),
                            error,
                        },
                    )
                })
                .collect::<Vec<_>>()
        };

        let mut work = stream::iter(groups)
            .map(|group| {
                let op = &op;
                let installed = &installed;
                let downloaded_bytes = &downloaded_bytes;
                let record_progress = &record_progress;
                async move {
                    if op.cancel.is_cancelled() {
                        return Err(PluginError::cancelled());
                    }
                    if automatic && !self.updater.policy().check_on_startup {
                        return Ok(Vec::new());
                    }
                    let (targets, mut results) = match group {
                        UpdateGroup::TvBox(manifest, targets) => {
                            let (active, skipped) = reserve_targets(targets)?;
                            if active.is_empty() {
                                return Ok(skipped);
                            }
                            let doc = match self
                                .load_document(&manifest, Some(ImportKind::TvBox), &op.cancel)
                                .await
                            {
                                Ok(doc) => doc,
                                Err(e) if e.code == "CANCELLED" => return Err(e),
                                Err(e) => {
                                    let mut out = skipped;
                                    out.extend(fail_all(active, e));
                                    return Ok(out);
                                }
                            };
                            let list = match import_list(&doc.text, ImportKind::TvBox) {
                                Ok(Some(ImportList::TvBox(list))) => list,
                                Ok(_) => {
                                    let mut out = skipped;
                                    out.extend(fail_all(
                                        active,
                                        PluginError::invalid("来源地址已不再提供 TVBox 配置"),
                                    ));
                                    return Ok(out);
                                }
                                Err(e) => {
                                    let mut out = skipped;
                                    out.extend(fail_all(active, e));
                                    return Ok(out);
                                }
                            };
                            let manifest_name = list["name"].as_str().unwrap_or("TVBox 配置");
                            let sites = list["sites"].as_array().unwrap();
                            let mut counts: HashMap<&str, usize> = HashMap::new();
                            let mut by_id: HashMap<String, Vec<usize>> = HashMap::new();
                            for (site_idx, site) in sites.iter().enumerate() {
                                let key = site["key"].as_str().unwrap_or_default();
                                if let Some(k) = site["key"].as_str() {
                                    *counts.entry(k).or_insert(0) += 1;
                                }
                                by_id
                                    .entry(tvbox::source_id(&manifest, key))
                                    .or_default()
                                    .push(site_idx);
                            }
                            let mut out = skipped;
                            for target in active {
                                if op.cancel.is_cancelled() {
                                    return Err(PluginError::cancelled());
                                }
                                let res: Result<Option<Candidate>> = async {
                                    let Some(site_indices) = by_id.get(&target.id) else {
                                        return Err(PluginError::new(
                                            "NOT_FOUND",
                                            "TVBox 配置已不包含该片源",
                                        ));
                                    };
                                    if site_indices.len() > 1 {
                                        return Err(PluginError::invalid(
                                            "TVBox 配置包含重复的来源 key",
                                        ));
                                    }
                                    let mut candidate = self
                                        .tvbox_site_candidate(
                                            &manifest,
                                            &doc.final_location,
                                            &list["flags"],
                                            manifest_name,
                                            &sites[site_indices[0]],
                                            &counts,
                                            installed,
                                        )
                                        .await;
                                    if let Some(error) = candidate.info.error.take() {
                                        return Err(error);
                                    }
                                    if model::version(&candidate.info.version)?
                                        <= model::version(&target.entry.meta.version)?
                                    {
                                        return Ok(None);
                                    }
                                    candidate.revision = Some(target.revision);
                                    Self::preserve_collection(&mut candidate, &target.entry);
                                    Ok(Some(candidate))
                                }
                                .await;
                                match res {
                                    Ok(Some(candidate)) => {
                                        record_progress(&target.name, "available");
                                        out.push((
                                            target.index,
                                            Some(candidate),
                                            UpdateStatus {
                                                id: target.id,
                                                status: "available".into(),
                                                error: None,
                                            },
                                        ));
                                    }
                                    Ok(None) => {
                                        record_progress(&target.name, "current");
                                        out.push((
                                            target.index,
                                            None,
                                            UpdateStatus {
                                                id: target.id,
                                                status: "current".into(),
                                                error: None,
                                            },
                                        ));
                                    }
                                    Err(e) if e.code == "CANCELLED" => return Err(e),
                                    Err(e) => {
                                        let (status, error) = status_for_err(e);
                                        record_progress(&target.name, status);
                                        out.push((
                                            target.index,
                                            None,
                                            UpdateStatus {
                                                id: target.id,
                                                status: status.into(),
                                                error,
                                            },
                                        ));
                                    }
                                }
                            }
                            return Ok(out);
                        }
                        UpdateGroup::Kazumi(manifest, targets) => {
                            let (active, skipped) = reserve_targets(targets)?;
                            if active.is_empty() {
                                return Ok(skipped);
                            }
                            let doc = match self
                                .load_document(&manifest, Some(ImportKind::Kazumi), &op.cancel)
                                .await
                            {
                                Ok(doc) => doc,
                                Err(e) if e.code == "CANCELLED" => return Err(e),
                                Err(e) => {
                                    let mut out = skipped;
                                    out.extend(fail_all(active, e));
                                    return Ok(out);
                                }
                            };
                            let entries = match kazumi::entries(&doc.text) {
                                Ok(entries) if entries.len() > ImportKind::Kazumi.entry_limit() => {
                                    let mut out = skipped;
                                    out.extend(fail_all(
                                        active,
                                        PluginError::invalid("Kazumi 规则超过 500 个条目"),
                                    ));
                                    return Ok(out);
                                }
                                Ok(entries) => entries,
                                Err(e) => {
                                    let mut out = skipped;
                                    out.extend(fail_all(active, e));
                                    return Ok(out);
                                }
                            };
                            let grouped = entries.len() > 1;
                            let mut counts: HashMap<String, usize> = HashMap::new();
                            let mut by_id: HashMap<String, Vec<usize>> = HashMap::new();
                            for (entry_idx, entry) in entries.iter().enumerate() {
                                let name = entry["name"].as_str().unwrap_or_default().trim();
                                if let Some(raw_name) = entry["name"].as_str() {
                                    *counts.entry(raw_name.trim().to_lowercase()).or_insert(0) += 1;
                                }
                                by_id
                                    .entry(kazumi::source_id(&manifest, name))
                                    .or_default()
                                    .push(entry_idx);
                            }
                            let mut out = skipped;
                            for target in active {
                                if op.cancel.is_cancelled() {
                                    return Err(PluginError::cancelled());
                                }
                                let res: Result<Option<Candidate>> = async {
                                    let Some(entry_idx) =
                                        by_id.get(&target.id).and_then(|v| v.first().copied())
                                    else {
                                        return Err(PluginError::new(
                                            "NOT_FOUND",
                                            "列表已不包含该 Kazumi 规则",
                                        ));
                                    };
                                    let entry = entries[entry_idx].clone();
                                    let indexed = entry.get("baseURL").is_none()
                                        && entry.get("lastUpdate").is_some();
                                    let mut candidate = self
                                        .kazumi_entry_candidate(
                                            &manifest,
                                            &doc.final_location,
                                            entry_idx,
                                            entry,
                                            grouped || indexed,
                                            &counts,
                                            installed,
                                            &op.cancel,
                                        )
                                        .await?;
                                    if let Some(error) = candidate.info.error.take() {
                                        return Err(error);
                                    }
                                    if model::version(&candidate.info.version)?
                                        <= model::version(&target.entry.meta.version)?
                                    {
                                        return Ok(None);
                                    }
                                    if candidate.code.is_none()
                                        && downloaded_bytes.load(Ordering::Relaxed) >= 32 * JS_LIMIT
                                    {
                                        return Err(PluginError::invalid(STAGING_FULL_MSG));
                                    }
                                    let was_none = candidate.code.is_none();
                                    let code = self.candidate_code(&candidate, &op.cancel).await?;
                                    if was_none {
                                        downloaded_bytes.fetch_add(code.len(), Ordering::Relaxed);
                                    }
                                    candidate.code = Some(code);
                                    candidate.revision = Some(target.revision);
                                    Self::preserve_collection(&mut candidate, &target.entry);
                                    Ok(Some(candidate))
                                }
                                .await;
                                match res {
                                    Ok(Some(candidate)) => {
                                        record_progress(&target.name, "available");
                                        out.push((
                                            target.index,
                                            Some(candidate),
                                            UpdateStatus {
                                                id: target.id,
                                                status: "available".into(),
                                                error: None,
                                            },
                                        ));
                                    }
                                    Ok(None) => {
                                        record_progress(&target.name, "current");
                                        out.push((
                                            target.index,
                                            None,
                                            UpdateStatus {
                                                id: target.id,
                                                status: "current".into(),
                                                error: None,
                                            },
                                        ));
                                    }
                                    Err(e) if e.code == "CANCELLED" => return Err(e),
                                    Err(e) => {
                                        let (status, error) = status_for_err(e);
                                        record_progress(&target.name, status);
                                        out.push((
                                            target.index,
                                            None,
                                            UpdateStatus {
                                                id: target.id,
                                                status: status.into(),
                                                error,
                                            },
                                        ));
                                    }
                                }
                            }
                            return Ok(out);
                        }
                        UpdateGroup::ScriptList(kind, manifest, targets) => {
                            let (active, skipped) = reserve_targets(targets)?;
                            if active.is_empty() {
                                return Ok(skipped);
                            }
                            let doc = match self
                                .load_import_document(&manifest, Some(kind), &op.cancel)
                                .await
                            {
                                Ok(doc) => doc,
                                Err(e) if e.code == "CANCELLED" => return Err(e),
                                Err(e) => {
                                    let mut out = skipped;
                                    out.extend(fail_all(active, e));
                                    return Ok(out);
                                }
                            };
                            let list = match import_list(&doc.text, kind) {
                                Ok(Some(list @ ImportList::Scripts { .. })) => Some(list),
                                Ok(_) => {
                                    let mut out = skipped;
                                    out.extend(fail_all(
                                        active,
                                        PluginError::invalid("来源列表已不再是 JSON 插件列表"),
                                    ));
                                    return Ok(out);
                                }
                                Err(e) => {
                                    let mut out = skipped;
                                    out.extend(fail_all(active, e));
                                    return Ok(out);
                                }
                            };
                            let candidates = match self
                                .candidates(&manifest, doc, list, &op.cancel)
                                .await
                            {
                                Ok((_, _, candidates)) => candidates,
                                Err(e) if e.code == "CANCELLED" => return Err(e),
                                Err(e) => {
                                    let mut out = skipped;
                                    out.extend(fail_all(active, e));
                                    return Ok(out);
                                }
                            };
                            let mut by_id: HashMap<String, Vec<Candidate>> = HashMap::new();
                            for candidate in candidates {
                                by_id
                                    .entry(candidate.info.id.clone())
                                    .or_default()
                                    .push(candidate);
                            }
                            let mut out = skipped;
                            for target in active {
                                if op.cancel.is_cancelled() {
                                    return Err(PluginError::cancelled());
                                }
                                let res: Result<Option<Candidate>> = async {
                                    let Some(mut matching) = by_id.remove(&target.id) else {
                                        return Err(PluginError::new(
                                            "NOT_FOUND",
                                            "来源列表已不包含该插件",
                                        ));
                                    };
                                    if matching.len() > 1 {
                                        return Err(PluginError::invalid("来源列表包含重复插件 ID"));
                                    }
                                    let candidate = matching.pop().unwrap();
                                    if let Some(error) = candidate.info.error {
                                        return Err(error);
                                    }
                                    if model::version(&candidate.info.version)?
                                        <= model::version(&target.entry.meta.version)?
                                    {
                                        return Ok(None);
                                    }
                                    if downloaded_bytes.load(Ordering::Relaxed) >= 32 * JS_LIMIT {
                                        return Err(PluginError::invalid(STAGING_FULL_MSG));
                                    }
                                    let next_origin = candidate.origin;
                                    let code = self.load_script(&next_origin, &op.cancel).await?;
                                    let meta = Self::inspect_document(&code).await?;
                                    if meta.id != target.id
                                        || meta.version != candidate.info.version
                                    {
                                        return Err(PluginError::invalid(
                                            "更新文件的 id 或 version 与来源列表不一致",
                                        ));
                                    }
                                    downloaded_bytes.fetch_add(code.len(), Ordering::Relaxed);
                                    Ok(Some(Self::build_script_update_candidate(
                                        &target.id,
                                        &target.entry,
                                        target.revision,
                                        meta,
                                        code,
                                        next_origin,
                                    )))
                                }
                                .await;
                                match res {
                                    Ok(Some(candidate)) => {
                                        record_progress(&target.name, "available");
                                        out.push((
                                            target.index,
                                            Some(candidate),
                                            UpdateStatus {
                                                id: target.id,
                                                status: "available".into(),
                                                error: None,
                                            },
                                        ));
                                    }
                                    Ok(None) => {
                                        record_progress(&target.name, "current");
                                        out.push((
                                            target.index,
                                            None,
                                            UpdateStatus {
                                                id: target.id,
                                                status: "current".into(),
                                                error: None,
                                            },
                                        ));
                                    }
                                    Err(e) if e.code == "CANCELLED" => return Err(e),
                                    Err(e) => {
                                        let (status, error) = status_for_err(e);
                                        record_progress(&target.name, status);
                                        out.push((
                                            target.index,
                                            None,
                                            UpdateStatus {
                                                id: target.id,
                                                status: status.into(),
                                                error,
                                            },
                                        ));
                                    }
                                }
                            }
                            return Ok(out);
                        }
                        UpdateGroup::Single(target) => reserve_targets(vec![target])?,
                    };
                    let Some(target) = targets.into_iter().next() else {
                        return Ok(results);
                    };
                    match self
                        .update_single_candidate(
                            &target.id,
                            &target.entry,
                            &target.revision,
                            &target.origin,
                            downloaded_bytes,
                            &op.cancel,
                        )
                        .await
                    {
                        Ok(Some(candidate)) => {
                            record_progress(&target.name, "available");
                            results.push((
                                target.index,
                                Some(candidate),
                                UpdateStatus {
                                    id: target.id,
                                    status: "available".into(),
                                    error: None,
                                },
                            ));
                        }
                        Ok(None) => {
                            record_progress(&target.name, "current");
                            results.push((
                                target.index,
                                None,
                                UpdateStatus {
                                    id: target.id,
                                    status: "current".into(),
                                    error: None,
                                },
                            ));
                        }
                        Err(e) if e.code == "CANCELLED" => return Err(e),
                        Err(e) => {
                            let (status, error) = status_for_err(e);
                            record_progress(&target.name, status);
                            results.push((
                                target.index,
                                None,
                                UpdateStatus {
                                    id: target.id,
                                    status: status.into(),
                                    error,
                                },
                            ));
                        }
                    }
                    Ok(results)
                }
            })
            .buffer_unordered(UPDATE_CONCURRENCY);

        while let Some(batch) = work.next().await {
            for (index, candidate, status) in batch? {
                slots[index] = Some((candidate, status));
            }
        }
        if op.cancel.is_cancelled() {
            return Err(PluginError::cancelled());
        }

        let mut items = Vec::new();
        let mut statuses = Vec::new();
        let mut staged_bytes = 0usize;
        for (candidate, mut status) in slots.into_iter().flatten() {
            if let Some(candidate) = candidate {
                let size = candidate.code.as_ref().map_or(0, String::len);
                if staged_bytes + size > 32 * JS_LIMIT {
                    status.status = "failed".into();
                    status.error = Some(PluginError::invalid(STAGING_FULL_MSG));
                } else {
                    staged_bytes += size;
                    items.push(candidate);
                }
            }
            statuses.push(status);
        }
        self.updater.checks_set(statuses.clone())?;
        Ok((items, statuses))
    }
    pub async fn restore_previous(&self, id: &str) -> Result<PluginInfo> {
        // A snapshot is a host-written file, and restoration never rewinds storage or upstream effects.
        let plugin = self.get(id).await?;
        let revision = plugin.lock().await.revision.clone();
        let snapshot: Snapshot = serde_json::from_slice(&std::fs::read(
            self.root.join(id).join("plugin.previous.json"),
        )?)
        .map_err(|_| PluginError::invalid("恢复文件损坏"))?;
        let meta = Self::inspect_document(&snapshot.code).await?;
        if meta.id != id {
            return Err(PluginError::invalid("恢复文件身份不一致"));
        }
        self.install_code(
            snapshot.code,
            snapshot.entry.source,
            snapshot.entry.origin,
            true,
            None,
            Some(&revision),
            true,
            None,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_proxy_subscription_names_from_download_filenames() {
        for (header, expected) in [
            ("attachment;filename*=UTF-8''Example", Some("Example")),
            (
                "attachment; filename=plain.yml; FILENAME*=UTF-8'zh'%E6%B5%8B%E8%AF%95+Nodes.YAML",
                Some("测试+Nodes"),
            ),
            (r#"attachment; filename="Example; nodes.txt""#, Some("Example; nodes")),
            ("attachment; filename*=UTF-8''%FF; filename=plain.yml", Some("plain")),
            ("attachment; filename*=UTF-8''bad%0Aname", None),
            ("attachment", None),
        ] {
            let response = json!({"ok": true, "headers": {"content-disposition": header}});
            assert_eq!(proxy_subscription_name(&response).as_deref(), expected, "{header}");
        }
        assert!(proxy_subscription_name(&json!({"ok": true, "headers": {}})).is_none());
    }

    #[tokio::test]
    async fn collection_github_aliases_resolve_the_same_relative_sources() {
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::with_mode(root.path().into(), Some(false)).unwrap();
        let external = "https://Other.example/Mixed/Get.json";
        let manifest = json!({
            "format": "freetv-collection",
            "version": 1,
            "name": "Fixture",
            "sources": [
                {"type":"tvbox","url":"Sources/TVBox.json","include":[]},
                {"type":"kazumi","url":"Sources/Kazumi.json","include":[]},
                {"type":"hpp","url":external,"include":[]},
            ]
        });
        for final_location in [
            "https://raw.githubusercontent.com/Example/FreeTV/HEAD/collection.json",
            "https://raw.githubusercontent.com/example/freetv/HEAD/collection.json",
        ] {
            let document = Document {
                text: String::new(),
                byte_len: 0,
                final_location: final_location.into(),
            };
            let (groups, _) = manager
                .collection_candidates(
                    final_location,
                    "Example",
                    &document,
                    collection::parse_collection(manifest.clone(), 0).unwrap(),
                    10,
                    &mut 0,
                    &CancellationToken::new(),
                )
                .await
                .unwrap();
            let locations: Vec<_> = groups.iter().map(|group| group.location.as_str()).collect();
            assert_eq!(
                locations,
                [
                    "https://raw.githubusercontent.com/example/freetv/HEAD/Sources/TVBox.json",
                    "https://raw.githubusercontent.com/example/freetv/HEAD/Sources/Kazumi.json",
                    external,
                ]
            );
        }
    }

    #[tokio::test]
    async fn collection_github_probe_only_falls_back_on_404() {
        use axum::{extract::State, routing::get, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Notify;

        let hits = Arc::new(AtomicUsize::new(0));
        let slow_started = Arc::new(Notify::new());
        let router = Router::new()
            .route("/repo", get(|State((hits, _)): State<(Arc<AtomicUsize>, Arc<Notify>)>| async move {
                hits.fetch_add(1, Ordering::Relaxed);
                "<!doctype html>"
            }))
            .route("/repo/index.json", get(|| async {
                r#"[{"package":"fixture.miru","name":"Fixture","version":"1.0.0","type":"bangumi","url":"fixture.js"}]"#
            }))
            .route("/forbidden", get(|| async { StatusCode::FORBIDDEN }))
            .route("/slow", get(|State((_, started)): State<(Arc<AtomicUsize>, Arc<Notify>)>| async move {
                started.notify_one();
                std::future::pending::<StatusCode>().await
            }))
            .with_state((hits.clone(), slow_started.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::with_mode(root.path().into(), Some(false)).unwrap();
        let repo = format!("{base}/repo");
        let cancel = CancellationToken::new();

        let forbidden = format!("{base}/forbidden");
        let error = manager.load_repository_collection(&repo, &forbidden, &cancel).await.err().unwrap();
        assert_eq!(error.code, "NETWORK");
        assert_eq!(error.details.unwrap()["status"], 403);
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let slow = format!("{base}/slow");
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(manager.load_repository_collection(&repo, &slow, &cancel), async {
                slow_started.notified().await;
                cancel.cancel();
            })
        }).await.unwrap();
        assert_eq!(result.err().unwrap().code, "CANCELLED");
        assert_eq!(hits.load(Ordering::Relaxed), 0);

        let (location, document) = manager.load_repository_collection(
            &repo, &format!("{base}/missing"), &CancellationToken::new(),
        ).await.unwrap();
        assert_eq!(location, repo);
        assert_eq!(document.final_location, format!("{repo}/index.json"));
        assert!(matches!(detect_document(&document), Ok(DetectedImport::Source(ImportKind::Miru))));
        assert_eq!(hits.load(Ordering::Relaxed), 1);
        server.abort();
    }

    #[tokio::test]
    async fn cancelled_install_waiting_for_mutation_does_not_replace_plugin() {
        let root = tempfile::tempdir().unwrap();
        let manager = PluginManager::with_mode(root.path().into(), Some(false)).unwrap();
        let cancel = CancellationToken::new();
        // Another plugin operation owns the mutation lock while this import is queued.
        let guard = manager.mutation.lock().await;
        let task = manager.install_code(
            include_str!("../tests/fixtures/synthetic.js").into(),
            None,
            None,
            false,
            Some(true),
            None,
            false,
            Some(&cancel),
        );
        tokio::pin!(task);
        // Poll once to enter the wait before cancelling; no timing assumptions or sleeps.
        assert!(futures_util::poll!(task.as_mut()).is_pending());
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("cancelled import must finish without waiting for another mutation")
            .err()
            .unwrap();
        assert_eq!(result.code, "CANCELLED");
        assert!(manager.list().await.is_empty());
        assert!(!root.path().join("fixture.source/plugin.js").exists());
        drop(guard);
    }
}
