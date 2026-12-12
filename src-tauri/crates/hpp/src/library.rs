//! Host-owned library, independent of plugin storage and installation lifetime.
use crate::{
    library_sync::{Following, HistoryRecord, LibraryField, LibrarySyncSnapshot, LocalSyncState, Revision},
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

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackedEpisodes {
    playlist_id: Option<String>,
    known: BTreeSet<String>,
    pending: BTreeMap<String, EpisodeUpdate>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct EpisodeUpdate {
    index: u64,
    label: String,
    at: u64,
}

impl TrackedEpisodes {
    pub(crate) fn mark_seen(&mut self, playlist_id: Option<&str>, episode_id: &str) -> bool {
        self.playlist_id.as_deref() == playlist_id && self.pending.remove(episode_id).is_some()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let usable_id = |id: &String| !id.is_empty() && id.len() <= 256;
        if !self.playlist_id.iter().chain(self.known.iter()).all(usable_id)
            || self.pending.iter().any(|(id, update)| {
                !self.known.contains(id) || update.index == 0 || update.label.is_empty()
                    || update.label.chars().count() > 200
            })
        {
            return Err(PluginError::invalid("远端片库追更分集无效"));
        }
        Ok(())
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        if self.playlist_id != other.playlist_id {
            return;
        }
        for (id, update) in &other.pending {
            let replace = if let Some(current) = self.pending.get(id) {
                (update.at, update.index, &update.label) > (current.at, current.index, &current.label)
            } else {
                !self.known.contains(id)
            };
            if replace {
                self.pending.insert(id.clone(), update.clone());
            }
        }
        self.pending.retain(|id, _| !other.known.contains(id) || other.pending.contains_key(id));
        self.known.extend(other.known.iter().cloned());
    }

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
pub(crate) fn key(parts: &[&str]) -> String {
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

pub(crate) fn validate_synced_entry(key: &str, item: &Value) -> Result<()> {
    let identity: (String, String) = serde_json::from_str(key)
        .map_err(|_| PluginError::invalid("远端片库条目标识无效"))?;
    if [&identity.0, &identity.1].into_iter().any(|part| part.is_empty() || part.len() > 256)
        || serde_json::to_string(&identity).unwrap() != key || ident(item, "id")? != identity.1
        || !item["title"].as_str().is_some_and(|title| !title.is_empty())
    {
        return Err(PluginError::invalid("远端片库条目无效"));
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum LibraryFlag {
    Favorite,
    Tracking,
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

    fn flag_revision(&self, key: &str, flag: LibraryFlag) -> Option<Revision> {
        let (field, versions) = match flag {
            LibraryFlag::Favorite => ("favorite", &self.sync.favorites),
            LibraryFlag::Tracking => ("tracking", &self.sync.following),
        };
        versions.get(key).cloned().or_else(|| {
            let entry = self.entries.get(key)?;
            (entry[field] == true).then(|| Revision::legacy(&json!({"at":entry["updatedAt"],"value":true})))
        })
    }

    fn edit_flag(&mut self, key: &str, flag: LibraryFlag) {
        if let Some(previous) = self.flag_revision(key, flag) {
            self.sync.observe(&previous);
        }
        let revision = self.sync.next_revision();
        match flag {
            LibraryFlag::Favorite => self.sync.favorites.insert(key.to_owned(), revision),
            LibraryFlag::Tracking => self.sync.following.insert(key.to_owned(), revision),
        };
    }

    fn synced_entry(&mut self, key: &str, item: &Value) -> &mut Value {
        self.entries.entry(key.to_owned()).or_insert_with(|| {
            let (plugin, media): (String, String) = serde_json::from_str(key).unwrap();
            json!({"pluginId":plugin,"mediaId":media,"item":sync_item(item),"favorite":false,"tracking":false,"updatedAt":now()})
        })
    }

    fn following(&self, key: &str) -> Following {
        Following {
            enabled: self.entries.get(key).is_some_and(|entry| entry["tracking"] == true),
            baseline: self.tracking.get(key).cloned(),
        }
    }

    fn clear_tracking(entry: &mut Value) {
        let entry = entry.as_object_mut().unwrap();
        entry.remove("trackingPlaylistId");
        entry.remove("trackingUpdate");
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
        for revision in remote.revisions() {
            data.sync.observe(revision);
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
        for (owner, entry) in &data.entries {
            if let Some(revision) = data.flag_revision(owner, LibraryFlag::Favorite) {
                snapshot.favorites.insert(owner.clone(), LibraryField {
                    revision, item: sync_item(&entry["item"]), value: entry["favorite"] == true,
                });
            }
            if let Some(revision) = data.flag_revision(owner, LibraryFlag::Tracking) {
                snapshot.following.insert(owner.clone(), LibraryField {
                    revision, item: sync_item(&entry["item"]), value: data.following(owner),
                });
            }
        }
        Ok(snapshot)
    }

    pub(crate) fn apply_sync(&self, snapshot: &LibrarySyncSnapshot) -> Result<LibrarySyncReport> {
        let mut lock = self.data.lock().map_err(|_| PluginError::internal("片库锁不可用"))?;
        let mut data = lock.clone();
        let mut affected = BTreeSet::new();
        let mut changed = 0;
        for revision in snapshot.revisions() {
            data.sync.observe(revision);
        }
        for (progress_id, incoming) in &snapshot.history {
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
        for (owner, incoming) in &snapshot.favorites {
            if data.flag_revision(owner, LibraryFlag::Favorite).is_some_and(|local| local >= incoming.revision) {
                continue;
            }
            data.synced_entry(owner, &incoming.item)["favorite"] = json!(incoming.value);
            data.sync.favorites.insert(owner.clone(), incoming.revision.clone());
            changed += 1;
        }
        for (owner, incoming) in &snapshot.following {
            let revision = data.flag_revision(owner, LibraryFlag::Tracking);
            if revision.as_ref().is_some_and(|local| *local > incoming.revision) {
                continue;
            }
            let mut following = incoming.value.clone();
            if revision.as_ref() == Some(&incoming.revision) {
                let existing = data.following(owner);
                following.merge_baseline(&existing);
                if following == existing {
                    continue;
                }
            }
            let entry = data.synced_entry(owner, &incoming.item);
            entry["tracking"] = json!(following.enabled);
            Data::clear_tracking(entry);
            if let Some(baseline) = following.baseline {
                if let Some(playlist) = &baseline.playlist_id {
                    entry["trackingPlaylistId"] = json!(playlist);
                }
                baseline.write_badge(entry);
                data.tracking.insert(owner.clone(), baseline);
            } else {
                data.tracking.remove(owner);
            }
            data.sync.following.insert(owner.clone(), incoming.revision.clone());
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

    pub(crate) fn migrate_plugin(&self, from_id: &str, to_id: &str) -> Result<bool> {
        if from_id == to_id || from_id.is_empty() || to_id.is_empty() {
            return Ok(false);
        }
        let mut lock = self
            .data
            .lock()
            .map_err(|_| PluginError::internal("片库锁不可用"))?;
        let mut data = lock.clone();
        let mut changed = false;

        let rekey_owner = |owner_key: &str| -> Option<(String, String)> {
            let (plugin, media): (String, String) = serde_json::from_str(owner_key).ok()?;
            (plugin == from_id).then(|| (key(&[to_id, &media]), media))
        };

        let old_entries: Vec<(String, Value)> = data
            .entries
            .iter()
            .filter_map(|(k, v)| rekey_owner(k).map(|_| (k.clone(), v.clone())))
            .collect();
        for (old_key, mut old_entry) in old_entries {
            let Some((new_key, _)) = rekey_owner(&old_key) else { continue };
            changed = true;
            data.entries.remove(&old_key);
            old_entry["pluginId"] = json!(to_id);
            if let Some(last) = old_entry.get_mut("lastProgress").and_then(Value::as_object_mut) {
                last.insert("pluginId".into(), json!(to_id));
            }
            let had_fav = old_entry["favorite"] == true;
            let had_track = old_entry["tracking"] == true;
            match data.entries.get_mut(&new_key) {
                Some(existing) => {
                    if old_entry["updatedAt"].as_u64().unwrap_or(0)
                        > existing["updatedAt"].as_u64().unwrap_or(0)
                    {
                        existing["item"] = old_entry["item"].clone();
                        existing["updatedAt"] = old_entry["updatedAt"].clone();
                        if old_entry.get("lastProgress").is_some() {
                            existing["lastProgress"] = old_entry["lastProgress"].clone();
                        }
                    }
                    if had_fav {
                        existing["favorite"] = json!(true);
                    }
                    if had_track {
                        existing["tracking"] = json!(true);
                    }
                }
                None => {
                    data.entries.insert(new_key.clone(), old_entry);
                }
            }
            if had_fav {
                data.edit_flag(&new_key, LibraryFlag::Favorite);
            }
            if had_track {
                data.edit_flag(&new_key, LibraryFlag::Tracking);
            }
            if data.sync.favorites.contains_key(&old_key) {
                data.edit_flag(&old_key, LibraryFlag::Favorite);
            }
            if data.sync.following.contains_key(&old_key) {
                data.edit_flag(&old_key, LibraryFlag::Tracking);
            }
        }

        let old_progress: Vec<(String, Value)> = data
            .progress
            .iter()
            .filter_map(|(k, v)| {
                let (plugin, _, _, _) = history_identity(k).ok()?;
                (plugin == from_id).then(|| (k.clone(), v.clone()))
            })
            .collect();
        for (old_pkey, mut record) in old_progress {
            let Ok((_, media, playlist, episode)) = history_identity(&old_pkey) else {
                continue;
            };
            changed = true;
            data.progress.remove(&old_pkey);
            let new_pkey =
                serde_json::to_string(&json!([to_id, media, playlist, episode])).unwrap();
            record["pluginId"] = json!(to_id);
            let replace = data.progress.get(&new_pkey).is_none_or(|existing| {
                record["at"].as_u64().unwrap_or(0) >= existing["at"].as_u64().unwrap_or(0)
            });
            if replace {
                data.progress.insert(new_pkey.clone(), record);
            }
            data.edit_history(new_pkey);
            if data.sync.history.contains_key(&old_pkey) {
                data.edit_history(old_pkey);
            }
        }

        let old_tracking: Vec<(String, TrackedEpisodes)> = data
            .tracking
            .iter()
            .filter_map(|(k, v)| rekey_owner(k).map(|_| (k.clone(), v.clone())))
            .collect();
        for (old_key, state) in old_tracking {
            let Some((new_key, _)) = rekey_owner(&old_key) else { continue };
            changed = true;
            data.tracking.remove(&old_key);
            match data.tracking.get_mut(&new_key) {
                Some(existing) => existing.merge(&state),
                None => {
                    data.tracking.insert(new_key.clone(), state);
                }
            }
            if let (Some(state), Some(entry)) =
                (data.tracking.get(&new_key), data.entries.get_mut(&new_key))
            {
                state.write_badge(entry);
            }
        }

        let mut next_associations = BTreeMap::new();
        let mut assoc_changed = false;
        for (k, group) in &data.associations {
            let new_k = rekey_owner(k).map_or_else(|| k.clone(), |(nk, _)| {
                assoc_changed = true;
                nk
            });
            let mut new_group = BTreeSet::new();
            for member in group {
                if let Some((nm, _)) = rekey_owner(member) {
                    assoc_changed = true;
                    new_group.insert(nm);
                } else {
                    new_group.insert(member.clone());
                }
            }
            next_associations
                .entry(new_k)
                .and_modify(|existing: &mut BTreeSet<String>| existing.extend(new_group.clone()))
                .or_insert(new_group);
        }
        if assoc_changed {
            changed = true;
            data.associations = next_associations;
        }

        if changed {
            atomic_write(&self.path, &serde_json::to_vec(&data).unwrap())?;
            *lock = data;
        }
        Ok(changed)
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
                for (f, kind) in [("favorite", LibraryFlag::Favorite), ("tracking", LibraryFlag::Tracking)] {
                    if let Some(value) = flag(p, f)? {
                        data.edit_flag(&k, kind);
                        entry[f] = json!(value);
                    }
                }
                if !entry["tracking"].as_bool().unwrap_or(false) {
                    data.tracking.remove(&k);
                    Data::clear_tracking(&mut entry);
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
                if data.tracking.get(&k).is_none_or(|state| state.playlist_id.as_deref() != playlist_id)
                    || !data.entries.get(&k).is_some_and(|entry| entry["tracking"] == true)
                {
                    data.edit_flag(&k, LibraryFlag::Tracking);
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
                    if let Some(state) = data.tracking.get_mut(&k) {
                        if completed && state.mark_seen(playlist, episode) { state.write_badge(e); }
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
