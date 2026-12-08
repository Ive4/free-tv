//! Host-owned library, independent of plugin storage and installation lifetime.
use crate::{
    library_sync::{HistoryRecord, LibrarySyncSnapshot, LocalSyncState, Revision},
    model,
    store::{atomic_write, now},
    PluginError, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Mutex,
};

#[derive(Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Data {
    entries: BTreeMap<String, Value>,
    progress: BTreeMap<String, Value>,
    #[serde(default)]
    associations: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    tracking: BTreeMap<String, TrackedEpisodes>,
    #[serde(default)]
    sync: LocalSyncState,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TrackedEpisodes {
    playlist_id: Option<String>,
    known: BTreeSet<String>,
    pending: BTreeMap<String, EpisodeUpdate>,
}

#[derive(Clone, Deserialize, Serialize)]
struct EpisodeUpdate {
    index: u64,
    label: String,
    at: u64,
}

impl TrackedEpisodes {
    fn write_badge(&self, entry: &mut Value) {
        if let Some(update) = self.pending.values().max_by_key(|update| (update.at, update.index)) {
            entry["trackingUpdate"] = json!({"label":update.label,"at":update.at});
        } else {
            entry.as_object_mut().unwrap().remove("trackingUpdate");
        }
    }
}
pub struct Library {
    path: PathBuf,
    data: Mutex<Data>,
    pub(crate) sync_gate: tokio::sync::Mutex<()>,
}
pub(crate) struct LibrarySyncReport {
    pub(crate) last_success_at: u64,
    pub(crate) changed: usize,
}
fn key(parts: &[&str]) -> String {
    serde_json::to_string(parts).unwrap()
}
fn ident<'a>(v: &'a Value, k: &str) -> Result<&'a str> {
    v[k].as_str()
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .ok_or_else(|| PluginError::invalid(format!("{k} 标识无效")))
}
fn flag(v: &Value, k: &str) -> Result<Option<bool>> {
    v.get(k)
        .map(|v| {
            v.as_bool()
                .ok_or_else(|| PluginError::invalid(format!("{k} 必须为布尔值")))
        })
        .transpose()
}
fn progress_key(p: &Value) -> Result<String> {
    let playlist = if p.get("playlistId").is_some() {
        Some(ident(p, "playlistId")?)
    } else {
        None
    };
    Ok(serde_json::to_string(&json!([
        ident(p, "pluginId")?,
        ident(p, "mediaId")?,
        playlist,
        ident(p, "episodeId")?
    ]))
    .unwrap())
}

fn history_identity(key: &str) -> Result<(String, String, Option<String>, String)> {
    let identity: (String, String, Option<String>, String) = serde_json::from_str(key)
        .map_err(|_| PluginError::invalid("远端片库分集标识无效"))?;
    if [&identity.0, &identity.1, &identity.3].into_iter().chain(identity.2.iter())
        .any(|part| part.is_empty() || part.len() > 256)
        || serde_json::to_string(&identity).unwrap() != key
    {
        return Err(PluginError::invalid("远端片库分集标识无效"));
    }
    Ok(identity)
}

fn sync_item(item: &Value) -> Value {
    let mut item = item.clone();
    model::keep(item.as_object_mut().unwrap(), &["id", "title", "type", "year"]);
    item
}

pub(crate) fn validate_synced_progress(key: &str, record: &HistoryRecord) -> Result<()> {
    let (_, media_id, _, _) = history_identity(key)?;
    match (&record.progress, &record.item) {
        (None, None) => Ok(()),
        (Some(progress), Some(item))
            if progress_key(progress)? == key
                && ident(item, "id")? == media_id
                && item["title"].as_str().is_some_and(|title| !title.is_empty())
                && progress["positionSec"].as_f64().is_some_and(|seconds| seconds.is_finite() && seconds >= 0.0)
                && progress["at"].as_u64().is_some() =>
        {
            if progress.get("durationSec").is_some_and(|value| {
                !value.as_f64().is_some_and(|seconds| seconds.is_finite() && seconds >= 0.0)
            }) {
                return Err(PluginError::invalid("远端片库片长无效"));
            }
            flag(progress, "completed")?;
            Ok(())
        }
        _ => Err(PluginError::invalid("远端片库播放进度无效")),
    }
}

impl Data {
    fn history_revision(&self, key: &str) -> Option<Revision> {
        self.sync.history.get(key).cloned()
            .or_else(|| self.progress.get(key).map(Revision::legacy))
    }

    fn edit_history(&mut self, key: String) {
        if let Some(previous) = self.history_revision(&key) {
            self.sync.observe(&previous);
        }
        let revision = self.sync.next_revision();
        self.sync.history.insert(key, revision);
    }
}

impl Library {
    pub fn open(path: PathBuf) -> Result<Self> {
        let data = if path.exists() {
            serde_json::from_slice(&std::fs::read(&path)?)
                .map_err(|_| PluginError::internal("本地片库损坏，原文件已保留"))?
        } else {
            Data::default()
        };
        Ok(Self {
            path,
            data: Mutex::new(data),
            sync_gate: tokio::sync::Mutex::new(()),
        })
    }

    pub(crate) fn sync_snapshot(&self, remote: &LibrarySyncSnapshot) -> Result<LibrarySyncSnapshot> {
        let mut data = self.data.lock().map_err(|_| PluginError::internal("片库锁不可用"))?;
        for record in remote.history.values() {
            data.sync.observe(&record.revision);
        }
        let mut snapshot = LibrarySyncSnapshot::default();
        for (key, revision) in &data.sync.history {
            if !data.progress.contains_key(key) {
                snapshot.history.insert(key.clone(), HistoryRecord {
                    revision: revision.clone(), progress: None, item: None,
                });
            }
        }
        for (progress_id, progress) in &data.progress {
            let owner = key(&[ident(progress, "pluginId")?, ident(progress, "mediaId")?]);
            let item = sync_item(&data.entries[&owner]["item"]);
            snapshot.history.insert(progress_id.clone(), HistoryRecord {
                revision: data.history_revision(progress_id).unwrap(),
                progress: Some(progress.clone()), item: Some(item),
            });
        }
        Ok(snapshot)
    }

    pub(crate) fn apply_sync(&self, snapshot: &LibrarySyncSnapshot) -> Result<LibrarySyncReport> {
        let mut lock = self.data.lock().map_err(|_| PluginError::internal("片库锁不可用"))?;
        let mut data = lock.clone();
        let mut affected = BTreeSet::new();
        let mut changed = 0;
        for (progress_id, incoming) in &snapshot.history {
            data.sync.observe(&incoming.revision);
            if data.history_revision(progress_id).is_some_and(|current| current >= incoming.revision) {
                continue;
            }
            let (plugin, media, _, _) = history_identity(progress_id)?;
            let owner = key(&[&plugin, &media]);
            if let Some(progress) = &incoming.progress {
                data.entries.entry(owner.clone()).or_insert_with(|| json!({
                    "pluginId":plugin,"mediaId":media,"item":sync_item(incoming.item.as_ref().unwrap()),
                    "favorite":false,"tracking":false,"updatedAt":now(),
                }));
                let mut progress = progress.clone();
                model::keep(progress.as_object_mut().unwrap(), &[
                    "pluginId", "mediaId", "playlistId", "episodeId", "positionSec", "durationSec", "completed", "at",
                ]);
                data.progress.insert(progress_id.clone(), progress);
            } else {
                data.progress.remove(progress_id);
            }
            data.sync.history.insert(progress_id.clone(), incoming.revision.clone());
            affected.insert(owner);
            changed += 1;
        }
        if !affected.is_empty() {
            let mut newest: BTreeMap<String, (&Value, Revision)> = BTreeMap::new();
            for (progress_id, progress) in &data.progress {
                let owner = key(&[ident(progress, "pluginId")?, ident(progress, "mediaId")?]);
                if affected.contains(&owner) {
                    let revision = data.history_revision(progress_id).unwrap();
                    if newest.get(&owner).is_none_or(|(_, previous)| revision > *previous) {
                        newest.insert(owner, (progress, revision));
                    }
                }
            }
            for owner in affected {
                if let Some(entry) = data.entries.get_mut(&owner) {
                    if let Some((progress, _)) = newest.get(&owner) {
                        entry["lastProgress"] = (*progress).clone();
                    } else {
                        entry.as_object_mut().unwrap().remove("lastProgress");
                    }
                }
            }
        }
        let last_success_at = now();
        data.sync.last_success_at = Some(last_success_at);
        atomic_write(&self.path, &serde_json::to_vec(&data).unwrap())?;
        *lock = data;
        Ok(LibrarySyncReport { last_success_at, changed })
    }

    pub fn operation(&self, action: &str, p: &Value) -> Result<Value> {
        let mut lock = self
            .data
            .lock()
            .map_err(|_| PluginError::internal("片库锁不可用"))?;
        let mut data = lock.clone();
        let out = match action {
            "list" => json!(data.entries.values().collect::<Vec<_>>()),
            "get" => data
                .entries
                .get(&key(&[ident(p, "pluginId")?, ident(p, "mediaId")?]))
                .cloned()
                .unwrap_or(Value::Null),
            "sources.get" => {
                let k = key(&[ident(p, "pluginId")?, ident(p, "mediaId")?]);
                json!(data
                    .associations
                    .get(&k)
                    .into_iter()
                    .flatten()
                    .filter(|other| **other != k)
                    .filter_map(|other| data.entries.get(other))
                    .collect::<Vec<_>>())
            }
            "sources.link" => {
                // Validate the entire pair before changing either entry or its associations.
                let pair = ["from", "to"].map(|side| -> Result<(String, &str, Value)> {
                    let plugin = ident(&p[side], "pluginId")?;
                    let item = model::media_item(p[side]["item"].clone(), true)
                        .map_err(|_| PluginError::invalid(format!("{side} 片库条目无效")))?;
                    let k = key(&[plugin, ident(&item, "id")?]);
                    Ok((k, plugin, item))
                });
                let [from, to] = pair;
                let from = from?;
                let to = to?;
                if from.0 == to.0 {
                    return Err(PluginError::invalid("不能关联同一个来源条目"));
                }
                let mut group = BTreeSet::from([from.0.clone(), to.0.clone()]);
                for k in [&from.0, &to.0] {
                    if let Some(existing) = data.associations.get(k) {
                        group.extend(existing.iter().cloned());
                    }
                }
                for (k, plugin, item) in [from, to] {
                    let entry = data.entries.entry(k).or_insert_with(|| json!({
                        "pluginId":plugin,"mediaId":item["id"],"favorite":false,"tracking":false,"updatedAt":now()
                    }));
                    entry["item"] = item;
                }
                for k in &group {
                    data.associations.insert(k.clone(), group.clone());
                }
                Value::Null
            }
            "put" => {
                let plugin = ident(p, "pluginId")?;
                let item = model::media_item(p["item"].clone(), true)
                    .map_err(|_| PluginError::invalid("片库条目无效"))?;
                let id = ident(&item, "id")?;
                let k = key(&[plugin, id]);
                let mut entry=data.entries.get(&k).cloned().unwrap_or_else(||json!({"pluginId":plugin,"mediaId":id,"favorite":false,"tracking":false,"updatedAt":now()}));
                entry["item"] = item;
                entry["updatedAt"] = json!(now());
                for f in ["favorite", "tracking"] {
                    if let Some(value) = flag(p, f)? {
                        entry[f] = json!(value);
                    }
                }
                if !entry["tracking"].as_bool().unwrap_or(false) {
                    data.tracking.remove(&k);
                    entry.as_object_mut().unwrap().remove("trackingPlaylistId");
                    entry.as_object_mut().unwrap().remove("trackingUpdate");
                }
                if let Some(v) = p.get("latestLabel") {
                    entry["latestLabel"] = json!(v
                        .as_str()
                        .ok_or_else(|| PluginError::invalid("latestLabel 必须为文本"))?
                        .chars()
                        .take(200)
                        .collect::<String>());
                }
                data.entries.insert(k, entry.clone());
                entry
            }
            "tracking.sync" => {
                let plugin = ident(p, "pluginId")?;
                let item = model::media_item(p["item"].clone(), true)
                    .map_err(|_| PluginError::invalid("片库条目无效"))?;
                let media = ident(&item, "id")?;
                let playlist_id = p.get("playlistId").map(|_| ident(p, "playlistId")).transpose()?;
                let episodes = p["episodes"].as_array()
                    .filter(|episodes| playlist_id.is_some() || episodes.is_empty())
                    .ok_or_else(|| PluginError::invalid("追更分集列表无效"))?;
                let enable = flag(p, "enable")?.unwrap_or(false);
                let k = key(&[plugin, media]);
                if !enable && !data.entries.get(&k).is_some_and(|entry| entry["tracking"] == true) {
                    return Ok(json!(0));
                }
                let entry = data.entries.entry(k.clone()).or_insert_with(|| json!({
                    "pluginId":plugin,"mediaId":media,"favorite":false,"updatedAt":now()
                }));
                let legacy_count = entry["item"]["episodeCount"].as_u64();
                let previous = data.tracking.get(&k);
                let continuing = previous.is_some_and(|state| state.playlist_id.as_deref() == playlist_id);
                let first_main_playlist = previous.is_some_and(|state| state.playlist_id.is_none());
                let legacy_tracking = previous.is_none() && !enable;
                let state = data.tracking.entry(k).or_default();
                if !continuing {
                    *state = TrackedEpisodes { playlist_id: playlist_id.map(str::to_owned), ..Default::default() };
                }
                let detected_at = now();
                let mut added = 0;
                for episode in episodes {
                    let id = ident(episode, "id")?;
                    let index = episode["index"].as_u64().filter(|index| *index > 0)
                        .ok_or_else(|| PluginError::invalid("追更分集序号无效"))?;
                    let label = episode["label"].as_str().filter(|label| !label.is_empty())
                        .ok_or_else(|| PluginError::invalid("追更分集名称无效"))?;
                    let at = episode.get("at").map(|value| value.as_u64()
                        .ok_or_else(|| PluginError::invalid("追更分集时间无效"))).transpose()?.unwrap_or(detected_at);
                    let unseen = state.known.insert(id.to_owned());
                    let released_after_follow = continuing || first_main_playlist
                        || (legacy_tracking && legacy_count.is_some_and(|count| index > count));
                    if !unseen || !released_after_follow { continue; }
                    let progress_key = serde_json::to_string(&json!([plugin, media, playlist_id, id])).unwrap();
                    if data.progress.get(&progress_key).is_some_and(|progress| progress["completed"] == true) { continue; }
                    state.pending.insert(id.to_owned(), EpisodeUpdate { index, label: label.chars().take(200).collect(), at });
                    added += 1;
                }
                entry["tracking"] = json!(true);
                entry["item"] = item;
                if let Some(id) = playlist_id {
                    entry["trackingPlaylistId"] = json!(id);
                } else {
                    entry.as_object_mut().unwrap().remove("trackingPlaylistId");
                }
                state.write_badge(entry);
                json!(added)
            }
            "progress.set" => {
                let plugin = ident(p, "pluginId")?;
                let media = ident(p, "mediaId")?;
                let playlist = if p.get("playlistId").is_some() {
                    Some(ident(p, "playlistId")?)
                } else {
                    None
                };
                let episode = ident(p, "episodeId")?;
                for field in ["positionSec", "durationSec"] {
                    if (field == "positionSec" || p.get(field).is_some())
                        && !p[field].as_f64().is_some_and(|n| n.is_finite() && n >= 0.0)
                    {
                        return Err(PluginError::invalid(format!("{field} 必须为非负秒数")));
                    }
                }
                let k = key(&[plugin, media]);
                let mut progress = json!({"pluginId":plugin,"mediaId":media,"episodeId":episode,"positionSec":p["positionSec"],"at":now()});
                if let Some(playlist) = playlist {
                    progress["playlistId"] = json!(playlist);
                }
                if let Some(v) = p.get("durationSec") {
                    progress["durationSec"] = v.clone();
                }
                let progress_key = progress_key(p)?;
                let completed = flag(p, "completed")?.unwrap_or(false);
                if completed || data.progress.get(&progress_key).is_some_and(|old| old["completed"] == true) {
                    progress["completed"] = json!(true);
                }
                if let Some(e) = data.entries.get_mut(&k) {
                    e["lastProgress"] = progress.clone();
                    e["updatedAt"] = json!(now());
                    if let Some(state) = data.tracking.get_mut(&k)
                        .filter(|state| completed && state.playlist_id.as_deref() == playlist)
                    {
                        if state.pending.remove(episode).is_some() { state.write_badge(e); }
                    }
                } else {
                    return Err(PluginError::invalid("请先保存片库条目"));
                }
                data.edit_history(progress_key.clone());
                data.progress.insert(progress_key, progress.clone());
                progress
            }
            "progress.get" => data
                .progress
                .get(&progress_key(p)?)
                .cloned()
                .unwrap_or(Value::Null),
            "history.clear" => {
                let keys = data.progress.keys().cloned().collect::<Vec<_>>();
                for key in keys { data.edit_history(key); }
                data.progress.clear();
                for e in data.entries.values_mut() {
                    e.as_object_mut().unwrap().remove("lastProgress");
                }
                Value::Null
            }
            "history.remove" => {
                let items = p["items"].as_array()
                    .ok_or_else(|| PluginError::invalid("items 必须为作品数组"))?;
                if items.is_empty() || items.len() > 500 {
                    return Err(PluginError::invalid("一次选择 1–500 部作品"));
                }
                let selected = items.iter().map(|item| {
                    Ok(key(&[ident(item, "pluginId")?, ident(item, "mediaId")?]))
                }).collect::<Result<BTreeSet<_>>>()?;
                let keys = data.progress.iter().filter(|(_, progress)| {
                    selected.contains(&key(&[progress["pluginId"].as_str().unwrap(), progress["mediaId"].as_str().unwrap()]))
                }).map(|(key, _)| key.clone()).collect::<Vec<_>>();
                for key in keys {
                    data.edit_history(key.clone());
                    data.progress.remove(&key);
                }
                for k in selected {
                    if let Some(entry) = data.entries.get_mut(&k) {
                        entry.as_object_mut().unwrap().remove("lastProgress");
                    }
                }
                Value::Null
            }
            "sync.status" => json!({"lastSuccessAt":data.sync.last_success_at}),
            _ => return Err(PluginError::new("UNSUPPORTED", "未知片库操作")),
        };
        if !matches!(action, "list" | "get" | "progress.get" | "sources.get" | "sync.status") {
            atomic_write(&self.path, &serde_json::to_vec(&data).unwrap())?;
            *lock = data;
        }
        Ok(out)
    }
}
