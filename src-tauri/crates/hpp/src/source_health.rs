use super::{IndexEntry, PluginManager};
use crate::{diagnostics::{PlaybackDiagnosis, Stage}, media::PlaybackSelection, store, PluginError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    path::Path,
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Available,
    Review,
    Unavailable,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCheck {
    state: State,
    checked_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    network_error: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(default)]
    evidence: Vec<Evidence>,
    #[serde(default)]
    needs_query: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) diagnosis: Option<PlaybackDiagnosis>,
}

impl SourceCheck {
    pub(crate) fn is_available(&self) -> bool {
        self.state == State::Available
    }

    pub(crate) fn is_unavailable(&self) -> bool {
        self.state == State::Unavailable
    }

    pub(crate) fn duration_ms(&self) -> Option<u64> {
        self.duration_ms
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Evidence {
    label: String,
    message: String,
    ok: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCheckUpdate {
    pub revision: String,
    pub check: SourceCheck,
}

#[derive(Deserialize, Serialize)]
struct Record {
    #[serde(default)]
    version: u8,
    fingerprint: String,
    #[serde(default)]
    resolver_routes: BTreeMap<String, String>,
    check: SourceCheck,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AvailabilityChange {
    Invalid,
    Restore,
    Undo,
    ManualInvalid,
    ManualUndo,
}

#[derive(Deserialize)]
pub struct SourceTarget {
    id: String,
    revision: String,
}

const FILE: &str = "source-check.json";
const CHECK_VERSION: u8 = 3;
const DEFAULT_SEARCH_QUERIES: &[&str] = &["的", "a"];

pub(super) struct SavedCheck {
    code_hash: [u8; 32],
    record: Option<Record>,
}

impl SavedCheck {
    pub(super) fn open(dir: &Path, code: &str) -> Self {
        Self {
            code_hash: Sha256::digest(code.as_bytes()).into(),
            record: std::fs::read(dir.join(FILE))
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok()),
        }
    }

    fn fingerprint(&self, entry: &IndexEntry, route: &str) -> String {
        let config = json!([entry.settings, entry.endpoint, entry.site_override, route]).to_string();
        format!(
            "{:x}",
            Sha256::new()
                .chain_update(self.code_hash)
                .chain_update(config)
                .finalize()
        )
    }

    pub(super) fn current(&self, entry: &IndexEntry, route: &str) -> Option<SourceCheck> {
        self.record
            .as_ref()
            .filter(|record| {
                record.version == CHECK_VERSION && record.fingerprint == self.fingerprint(entry, route)
            })
            .map(|record| record.check.clone())
    }

    pub(super) fn resolver_routes(&self) -> Option<&BTreeMap<String, String>> {
        self.record.as_ref().map(|record| &record.resolver_routes)
    }

    fn save(&mut self, dir: &Path, fingerprint: String, resolver_routes: BTreeMap<String, String>, check: SourceCheck) -> Result<()> {
        let record = Record {
            version: CHECK_VERSION,
            fingerprint,
            resolver_routes,
            check,
        };
        let bytes = serde_json::to_vec(&record)
            .map_err(|_| PluginError::internal("无法保存来源检测结果"))?;
        store::atomic_write(&dir.join(FILE), &bytes)?;
        self.record = Some(record);
        Ok(())
    }

    fn clear(&mut self, dir: &Path) {
        self.record = None;
        let _ = std::fs::remove_file(dir.join(FILE));
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Content {
    Video,
    Home,
    Feed,
    Live,
    Article,
}

struct Samples {
    entries: Vec<(String, Result<()>, bool)>,
    items: HashSet<(Content, String)>,
    resolvers: BTreeMap<String, String>,
    needs_query: bool,
    diagnosis: PlaybackDiagnosis,
}

fn http_status(error: &PluginError) -> Option<u64> {
    error
        .details
        .as_ref()
        .and_then(|details| details["status"].as_u64())
}

fn definite(error: &PluginError, content: bool) -> bool {
    let status = http_status(error);
    error.code == "UPSTREAM_CHANGED"
        || (content && error.code == "NOT_FOUND")
        || (error.code == "UPSTREAM_ERROR"
            && (status == Some(410) || (content && status == Some(404))))
}

fn is_network_error(error: &PluginError) -> bool {
    matches!(error.code.as_str(), "TIMEOUT" | "NETWORK" | "RATE_LIMITED")
}

fn parse_queries(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split([',', '，', '\n']) {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !out.iter().any(|item| item == trimmed) {
            out.push(trimmed.to_owned());
            if out.len() == 3 {
                break;
            }
        }
    }
    out
}

fn inconclusive(message: &str) -> PluginError {
    PluginError::new("UNSUPPORTED", message)
}

impl Samples {
    fn result(mut self, duration_ms: u64) -> Result<SourceCheck> {
        if let Some(error) = self
            .entries
            .iter()
            .filter_map(|(_, r, _)| r.as_ref().err())
            .find(|e| e.code == "CANCELLED")
        {
            return Err(error.clone());
        }
        if self.diagnosis.progress() == 0 {
            if let Some(error) = self.entries.iter().find_map(|(_, result, _)| result.as_ref().err()) {
                self.diagnosis.fail(Stage::Plugin, error);
            }
        }
        let passed = self.entries.iter().any(|(_, r, _)| r.is_ok());
        let (state, reason, network_error) = if passed {
            (State::Available, None, false)
        } else {
            let primary = self
                .entries
                .iter()
                .filter(|(_, _, content)| *content)
                .find_map(|(_, r, _)| r.as_ref().err())
                .or_else(|| self.entries.iter().find_map(|(_, r, _)| r.as_ref().err()));
            let message = primary
                .map(|error| error.message.clone())
                .unwrap_or_else(|| "没有可验证的内容样本".into());
            let all_network = !self.entries.is_empty()
                && self
                    .entries
                    .iter()
                    .all(|(_, r, _)| r.as_ref().is_err_and(is_network_error));
            (State::Unavailable, Some(message), all_network)
        };
        let evidence = self
            .entries
            .into_iter()
            .map(|(label, result, _)| {
                let ok = result.is_ok();
                Evidence {
                    label,
                    message: result.err().map_or_else(
                        || "抽查通过".into(),
                        |error| error.message.chars().take(240).collect(),
                    ),
                    ok,
                }
            })
            .collect();
        Ok(SourceCheck {
            state,
            checked_at: store::now(),
            duration_ms: Some(duration_ms),
            network_error,
            reason: reason.map(|text| text.chars().take(240).collect()),
            evidence,
            needs_query: self.needs_query,
            diagnosis: (self.diagnosis.progress() > 0).then_some(self.diagnosis),
        })
    }

    async fn page(
        &mut self,
        manager: &Arc<PluginManager>,
        id: &str,
        request_id: &str,
        label: &str,
        kind: Content,
        page: Result<Value>,
    ) -> bool {
        let page = match page {
            Ok(page) => page,
            Err(error) => {
                self.entries.push((label.into(), Err(error), false));
                return false;
            }
        };
        let items = page["items"].as_array().unwrap();
        let items = if matches!(kind, Content::Home) {
            items
                .iter()
                .flat_map(|section| section["items"].as_array().unwrap().iter())
                .collect::<Vec<_>>()
        } else {
            items.iter().collect()
        };
        if items.is_empty() {
            self.entries
                .push((label.into(), Err(inconclusive("列表没有返回样本")), false));
        }
        let identity = match kind {
            Content::Home | Content::Feed => Content::Video,
            _ => kind,
        };
        for item in items.into_iter().take(2) {
            if self.items.len() == 3 {
                break;
            }
            let item_id = item["id"].as_str().unwrap();
            if !self.items.insert((identity, item_id.into())) {
                continue;
            }
            let title = item.get("title").unwrap_or(&item["name"]).as_str().unwrap();
            let mut diagnosis = PlaybackDiagnosis::new(request_id);
            let result = manager.probe_content(id, kind, item, request_id, &mut self.resolvers, &mut diagnosis).await;
            if let Err(error) = &result {
                if diagnosis.progress() == 0 {
                    diagnosis.fail(Stage::Plugin, error);
                }
            }
            if diagnosis.progress() >= self.diagnosis.progress() {
                self.diagnosis = diagnosis;
            }
            let passed = result.is_ok();
            self.entries.push((title.into(), result, true));
            if passed {
                return true;
            }
        }
        false
    }
}

impl PluginManager {
    pub async fn set_source_availability(
        &self,
        mode: AvailabilityChange,
        targets: Vec<SourceTarget>,
    ) -> Result<()> {
        if targets.is_empty() {
            return Err(PluginError::invalid("请选择要修改的片源"));
        }
        let _mutation = self.mutation.lock().await;
        let mut entries = BTreeMap::new();
        let mut clear_stale_available = Vec::new();
        for target in targets {
            let plugin = self.get(&target.id).await?;
            let p = plugin.lock().await;
            if p.revision != target.revision
                || !p.entry.effective_enabled()
                || p.entry.meta.kind == "resolver"
            {
                return Err(PluginError::invalid("片源已变化，请刷新插件列表"));
            }
            let invalid = matches!(
                mode,
                AvailabilityChange::Invalid | AvailabilityChange::ManualInvalid
            );
            if p.entry.source_invalid == invalid {
                continue;
            }
            let expected = match mode {
                AvailabilityChange::Restore => Some(State::Available),
                AvailabilityChange::Invalid | AvailabilityChange::Undo => Some(State::Unavailable),
                AvailabilityChange::ManualInvalid | AvailabilityChange::ManualUndo => None,
            };
            let resolver_routes = if let Some(expected) = expected {
                if !p
                    .source_health
                    .current(&p.entry, &p.network.proxy_fingerprint())
                    .is_some_and(|check| check.state == expected)
                {
                    return Err(PluginError::invalid(
                        "片源检测结果已变化，请重新检测后再操作",
                    ));
                }
                p.source_health.resolver_routes().cloned()
            } else {
                if matches!(mode, AvailabilityChange::ManualInvalid)
                    && p.source_health
                        .current(&p.entry, &p.network.proxy_fingerprint())
                        .is_some_and(|check| check.state == State::Available)
                {
                    clear_stale_available.push(target.id.clone());
                }
                None
            };
            let entry = IndexEntry { source_invalid: invalid, ..p.entry.clone() };
            drop(p);
            if expected.is_some() && !self.check_resolver_routes(resolver_routes.as_ref()).await {
                return Err(PluginError::invalid("解析器代理已变化，请重新检测后再操作"));
            }
            entries.insert(target.id, entry);
        }
        self.commit_entries(entries).await?;
        for id in clear_stale_available {
            if let Ok(plugin) = self.get(&id).await {
                plugin.lock().await.source_health.clear(&self.root.join(&id));
            }
        }
        Ok(())
    }

    async fn check_resolver_routes(&self, expected: Option<&BTreeMap<String, String>>) -> bool {
        for (id, route) in expected.into_iter().flatten() {
            let Ok(resolver) = self.get(id).await else { return false };
            if resolver.lock().await.network.proxy_fingerprint() != *route {
                return false;
            }
        }
        true
    }

    pub async fn set_source_check_query(
        &self,
        id: &str,
        query: Option<&str>,
    ) -> Result<Option<String>> {
        let normalized = query.map(str::trim).filter(|value| !value.is_empty());
        if normalized.is_some_and(|value| value.chars().count() > 200) {
            return Err(PluginError::invalid("检测片名不能超过 200 字"));
        }
        let _mutation = self.mutation.lock().await;
        let plugin = self.get(id).await?;
        let p = plugin.lock().await;
        if p.entry.meta.kind == "resolver" {
            return Err(PluginError::invalid("只能为内容源保存检测片名"));
        }
        let next = normalized.map(str::to_owned);
        if p.entry.source_check_query == next {
            return Ok(next);
        }
        let entry = IndexEntry {
            source_check_query: next.clone(),
            ..p.entry.clone()
        };
        drop(p);
        let mut entries = BTreeMap::new();
        entries.insert(id.to_owned(), entry);
        self.commit_entries(entries).await?;
        Ok(next)
    }

    pub async fn check_source(
        self: &Arc<Self>,
        id: &str,
        request_id: &str,
        query: Option<&str>,
        timeout: Duration,
    ) -> Result<SourceCheckUpdate> {
        let operation = self.distribution.begin(request_id)?;
        let query = query.map(str::trim).filter(|value| !value.is_empty());
        if query.is_some_and(|value| value.chars().count() > 200) {
            return Err(PluginError::invalid("检测片名不能超过 200 字"));
        }
        let started = tokio::time::Instant::now();
        let deadline = started + timeout;
        let proxy_generation = crate::proxy::generation();
        let (revision, mut route, mut site_override, methods, load_error, saved_query) = {
            let plugin = self.get(id).await?;
            let mut p = plugin.lock().await;
            if !p.entry.effective_enabled() || p.entry.meta.kind == "resolver" {
                return Err(PluginError::invalid("只能检测未禁用的内容源"));
            }
            let loaded = tokio::select! {
                biased;
                _ = operation.cancel.cancelled() => return Err(PluginError::cancelled()),
                result = tokio::time::timeout_at(deadline, self.initialize_if_needed(&mut p)) => result,
            };
            let info = self.info(&p);
            let error = if loaded.is_err() { Some(PluginError::timeout()) } else { info.error };
            (
                info.revision,
                p.network.proxy_fingerprint(),
                p.entry.site_override.clone(),
                info.methods,
                error,
                p.entry.source_check_query.clone(),
            )
        };
        let mut revision = revision;
        let search_queries = query
            .map(parse_queries)
            .or_else(|| saved_query.as_deref().map(parse_queries))
            .filter(|list| !list.is_empty())
            .unwrap_or_else(|| {
                DEFAULT_SEARCH_QUERIES
                    .iter()
                    .map(|item| (*item).to_owned())
                    .collect()
            });
        let mut rechecked = false;
        let mut site_rechecked = false;
        loop {
            let mut samples = Samples {
                entries: vec![],
                items: HashSet::new(),
                resolvers: BTreeMap::new(),
                needs_query: false,
                diagnosis: PlaybackDiagnosis::new(request_id),
            };
            if let Some(error) = &load_error {
                samples
                    .entries
                    .push(("来源初始化".into(), Err(error.clone()), false));
            } else {
                tokio::select! {
                    biased;
                    _ = operation.cancel.cancelled() => return Err(PluginError::cancelled()),
                    result = tokio::time::timeout_at(deadline,
                        self.sample_source(id, request_id, &methods, &search_queries, &mut samples)) => {
                        if result.is_err() {
                            samples.entries.push(("检测超时".into(), Err(PluginError::timeout()), false));
                        }
                    }
                }
            }
            let resolver_routes = std::mem::take(&mut samples.resolvers);
            let duration_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
            let check = samples.result(duration_ms)?;
            let _mutation = self.mutation.lock().await;
            if !self.check_resolver_routes(Some(&resolver_routes)).await {
                return Err(PluginError::cancelled());
            }
            let mut p = self.get(id).await?.lock_owned().await;
            if !p.entry.effective_enabled() || operation.cancel.is_cancelled()
                || crate::proxy::generation() != proxy_generation
            {
                return Err(PluginError::cancelled());
            }
            if p.revision != revision {
                if p.entry.site_override != site_override
                    && p.entry.site_override.as_ref().is_some_and(|ov| ov.auto)
                    && !site_rechecked
                    && tokio::time::Instant::now() < deadline
                {
                    revision = p.revision.clone();
                    site_override = p.entry.site_override.clone();
                    site_rechecked = true;
                    continue;
                }
                return Err(PluginError::cancelled());
            }
            let current_route = p.network.proxy_fingerprint();
            if current_route != route && !rechecked && tokio::time::Instant::now() < deadline {
                route = current_route;
                rechecked = true;
                continue;
            }
            let fingerprint = p.source_health.fingerprint(&p.entry, &current_route);
            p.source_health
                .save(&self.root.join(id), fingerprint, resolver_routes, check.clone())?;
            if let Some(diagnosis) = &check.diagnosis {
                self.diagnostics.save(diagnosis.clone(), None);
            }
            return Ok(SourceCheckUpdate { revision, check });
        }
    }

    async fn sample_source(
        self: &Arc<Self>,
        id: &str,
        request_id: &str,
        methods: &[String],
        queries: &[String],
        samples: &mut Samples,
    ) {
        let call = |method, args| self.call(id, method, args, request_id.to_owned());
        let has = |method: &str| methods.iter().any(|name| name == method);
        if has("catalog.getCategories") {
            let ticket = self
                .content_ticket(id, "catalog.getCategories", &json!({}))
                .await;
            match call("catalog.getCategories", json!({})).await {
                Ok(tree) => {
                    if let Some(snapshot) = ticket {
                        self.save_content_snapshot(snapshot, id, tree.clone()).await;
                    }
                    let categories = tree
                        .as_array()
                        .unwrap()
                        .iter()
                        .flat_map(|category| {
                            category["children"]
                                .as_array()
                                .filter(|items| !items.is_empty())
                                .map(Vec::as_slice)
                                .unwrap_or_else(|| std::slice::from_ref(category))
                        })
                        .take(2);
                    for cat in categories {
                        let page =
                            call("catalog.list", json!({"categoryId":cat["id"],"limit":2})).await;
                        if samples
                            .page(
                                self,
                                id,
                                request_id,
                                cat["label"].as_str().unwrap(),
                                Content::Video,
                                page,
                            )
                            .await
                        {
                            return;
                        }
                    }
                }
                Err(error) => samples.entries.push(("分类目录".into(), Err(error), false)),
            }
        }
        for (method, label, kind) in [
            ("home.getSections", "推荐分区", Content::Home),
            ("feed.list", "信息流", Content::Feed),
            ("live.listChannels", "直播频道", Content::Live),
            ("articles.list", "图文列表", Content::Article),
        ] {
            if samples.items.len() == 3 {
                return;
            }
            if !has(method) {
                continue;
            }
            let page = call(method, json!({"limit":2})).await;
            if samples.page(self, id, request_id, label, kind, page).await {
                return;
            }
        }
        if has("search.search") && samples.items.len() < 3 {
            samples.needs_query = true;
            for query in queries {
                if samples.items.len() == 3 {
                    break;
                }
                let page = call("search.search", json!({"query":query,"limit":2})).await;
                let label = format!("搜索（{query}）");
                if samples
                    .page(self, id, request_id, &label, Content::Video, page)
                    .await
                {
                    return;
                }
            }
        }
    }

    async fn probe_content(
        self: &Arc<Self>,
        id: &str,
        kind: Content,
        item: &Value,
        request_id: &str,
        resolvers: &mut BTreeMap<String, String>,
        diagnosis: &mut PlaybackDiagnosis,
    ) -> Result<()> {
        let item_id = &item["id"];
        if matches!(kind, Content::Article) {
            self.call(
                id,
                "articles.getDetail",
                json!({"id":item_id}),
                request_id.into(),
            )
            .await?;
            diagnosis.pass(Stage::Plugin, "插件已返回图文内容");
            return Ok(());
        }
        if matches!(kind, Content::Live) {
            return self
                .probe_options(
                    id,
                    "live.resolve",
                    json!({"channelId":item_id,"reason":"preload"}),
                    resolvers,
                    request_id,
                    diagnosis,
                )
                .await;
        }
        if matches!(kind, Content::Feed) && !item["entryEpisodeId"].is_null() {
            return self.probe_options(id, "media.resolvePlayback",
                json!({"mediaId":item_id,"episodeId":item["entryEpisodeId"],"reason":"preload"}), resolvers, request_id, diagnosis).await;
        }
        let detail = self
            .call(
                id,
                "media.getDetail",
                json!({"id":item_id}),
                request_id.into(),
            )
            .await?;
        let playlists = detail["playlists"].as_array().unwrap();
        let mut results = Vec::new();
        for playlist in playlists.iter().take(2) {
            let playlist_id = &playlist["id"];
            let mut episodes = playlist["episodes"].clone();
            if episodes.as_array().unwrap().is_empty() && playlist["next"].as_str().is_some() {
                match self.call(id, "media.listEpisodes", json!({
                    "mediaId":item_id,"playlistId":playlist_id,"cursor":playlist["next"],"limit":2
                }), request_id.into()).await {
                    Ok(page) => episodes = page["items"].clone(),
                    Err(error) => { results.push(error); continue; }
                }
            }
            let Some(episode) = episodes
                .as_array()
                .unwrap()
                .iter()
                .find(|episode| episode["locked"] != true)
            else {
                results.push(inconclusive("样本没有可验证的分集"));
                continue;
            };
            match self.probe_options(id, "media.resolvePlayback", json!({
                "mediaId":item_id, "playlistId":playlist_id,"episodeId":episode["id"],"reason":"preload"
            }), resolvers, request_id, diagnosis).await {
                Ok(()) => return Ok(()),
                Err(error) => results.push(error),
            }
        }
        if playlists.len() > 2 {
            return Err(inconclusive("还有未抽查的播放列表"));
        }
        Err(representative_error(results))
    }

    async fn probe_options(
        self: &Arc<Self>, id: &str, method: &str, args: Value, resolvers: &mut BTreeMap<String, String>,
        request_id: &str, diagnosis: &mut PlaybackDiagnosis,
    ) -> Result<()> {
        let mut options = VecDeque::from([(None::<String>, 0)]);
        let mut results = Vec::new();
        let mut has_unchecked = false;
        while let Some((server, stream_index)) = options.pop_front() {
            let mut attempt = PlaybackDiagnosis::new(request_id);
            let mut args = args.clone();
            if let Some(server) = &server {
                args["serverId"] = json!(server);
            }
            let result = self
                .prepare_diagnosed(
                    id,
                    method,
                    args,
                    PlaybackSelection {
                        stream_index,
                        ..Default::default()
                    },
                    &uuid::Uuid::new_v4().to_string(),
                    &mut attempt,
                )
                .await;
            let choices = match &result {
                Ok(prepared) => Some(&prepared.choices),
                Err(error) => error.playback_choices.as_ref(),
            };
            if let Some(choices) = choices {
                if let Some(resolver) = choices["resolverRoute"]["selectedId"].as_str()
                    .filter(|resolver| !resolvers.contains_key(*resolver))
                {
                    let plugin = self.get(resolver).await?;
                    let route = plugin.lock().await.network.proxy_fingerprint();
                    resolvers.insert(resolver.into(), route);
                }
                let streams = choices["source"]["streams"].as_array().map_or(0, Vec::len);
                if stream_index == 0 {
                    options.extend((1..streams.min(3)).map(|index| (server.clone(), index)));
                }
                has_unchecked |= streams > 3
                    || choices["resolver"]["streams"]
                        .as_array()
                        .is_some_and(|streams| streams.len() > 1)
                    || choices["resolver"]["servers"]
                        .as_array()
                        .is_some_and(|servers| servers.len() > 1);
                if results.is_empty() {
                    let default = choices["source"]["serverId"].as_str();
                    if let Some(servers) = choices["source"]["servers"].as_array() {
                        options.extend(
                            servers
                                .iter()
                                .filter_map(|server| server["id"].as_str())
                                .filter(|server| Some(*server) != default)
                                .map(|server| (Some(server.into()), 0)),
                        );
                    }
                }
            }
            let result = match result {
                Ok(prepared) => {
                    let result = self.probe_prepared(&prepared).await;
                    match &result {
                        Ok(()) => attempt.pass(Stage::Media, "抽查已读取媒体"),
                        Err(error) => attempt.fail(Stage::Media, error),
                    }
                    result
                }
                Err(error) => Err(error),
            };
            if attempt.progress() >= diagnosis.progress() {
                *diagnosis = attempt;
            }
            match result {
                Ok(()) => return Ok(()),
                Err(error)
                    if matches!(
                        error.code.as_str(),
                        "CANCELLED"
                            | "AUTH_REQUIRED"
                            | "AUTH_EXPIRED"
                            | "CONTENT_LOCKED"
                            | "RATE_LIMITED"
                    ) || matches!(http_status(&error), Some(401 | 403 | 429 | 503)) =>
                {
                    return Err(error)
                }
                Err(error) => results.push(error),
            }
            if results.len() == 3 {
                break;
            }
        }
        if has_unchecked || !options.is_empty() {
            return Err(inconclusive("还有未抽查的播放线路"));
        }
        Err(representative_error(results))
    }
}

fn representative_error(errors: Vec<PluginError>) -> PluginError {
    errors
        .iter()
        .find(|error| error.code == "CANCELLED")
        .or_else(|| errors.iter().find(|error| !definite(error, true)))
        .cloned()
        .or_else(|| errors.into_iter().next())
        .unwrap_or_else(|| inconclusive("没有可验证的播放样本"))
}
