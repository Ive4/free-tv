use crate::{
    library::{Library, TrackedEpisodes},
    store::now,
    webdav::{decode_backup, encode_backup, is_encrypted_backup, Connection, WebDav},
    PluginError, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Revision {
    time_ms: u64,
    sequence: u64,
    device_id: String,
}

impl Revision {
    pub(crate) fn legacy(progress: &Value) -> Self {
        Self {
            time_ms: progress["at"].as_u64().unwrap_or_default(),
            sequence: 0,
            device_id: format!(
                "legacy-{}",
                crate::disk_cache::digest(&progress.to_string())
            ),
        }
    }

    pub(crate) fn valid(&self) -> bool {
        !self.device_id.is_empty()
            && self.device_id.len() <= 100
            && self.time_ms <= 9_007_199_254_740_991
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct LocalSyncState {
    device_id: String,
    clock: (u64, u64),
    pub(crate) history: BTreeMap<String, Revision>,
    pub(crate) favorites: BTreeMap<String, Revision>,
    pub(crate) following: BTreeMap<String, Revision>,
    pub(crate) last_success_at: Option<u64>,
}

impl LocalSyncState {
    pub(crate) fn observe(&mut self, revision: &Revision) {
        self.clock = self.clock.max((revision.time_ms, revision.sequence));
    }

    pub(crate) fn next_revision(&mut self) -> Revision {
        let time_ms = now();
        if time_ms > self.clock.0 {
            self.clock = (time_ms, 0);
        } else if let Some(sequence) = self.clock.1.checked_add(1) {
            self.clock.1 = sequence;
        } else {
            self.clock = (self.clock.0 + 1, 0);
        }
        if self.device_id.is_empty() {
            self.device_id = uuid::Uuid::new_v4().to_string();
        }
        Revision {
            time_ms: self.clock.0,
            sequence: self.clock.1,
            device_id: self.device_id.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryRecord {
    pub(crate) revision: Revision,
    pub(crate) progress: Option<Value>,
    pub(crate) item: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LibraryField<T> {
    pub(crate) revision: Revision,
    pub(crate) item: Value,
    pub(crate) value: T,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Following {
    pub(crate) enabled: bool,
    pub(crate) baseline: Option<TrackedEpisodes>,
}

impl Following {
    pub(crate) fn merge_baseline(&mut self, other: &Self) {
        if self.enabled && other.enabled {
            match (&mut self.baseline, &other.baseline) {
                (Some(state), Some(other)) => state.merge(other),
                (slot @ None, Some(baseline)) => *slot = Some(baseline.clone()),
                _ => (),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LibrarySyncSnapshot {
    version: u8,
    pub(crate) history: BTreeMap<String, HistoryRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) favorites: BTreeMap<String, LibraryField<bool>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) following: BTreeMap<String, LibraryField<Following>>,
}

impl Default for LibrarySyncSnapshot {
    fn default() -> Self {
        Self {
            version: 1,
            history: BTreeMap::new(),
            favorites: BTreeMap::new(),
            following: BTreeMap::new(),
        }
    }
}

impl LibrarySyncSnapshot {
    pub(crate) fn revisions(&self) -> impl Iterator<Item = &Revision> {
        self.history
            .values()
            .map(|record| &record.revision)
            .chain(self.favorites.values().map(|record| &record.revision))
            .chain(self.following.values().map(|record| &record.revision))
    }

    fn decode(bytes: &[u8], password: &str) -> Result<Self> {
        if !is_encrypted_backup(bytes) {
            return Err(PluginError::invalid("远端片库必须采用加密同步格式"));
        }
        let data = decode_backup(bytes, password)?;
        let snapshot: Self = serde_json::from_slice(&data)
            .map_err(|_| PluginError::invalid("远端片库文件格式无效"))?;
        if snapshot.version != 1 {
            return Err(PluginError::new("UNSUPPORTED", "远端片库版本暂不支持"));
        }
        if !snapshot.revisions().all(Revision::valid) {
            return Err(PluginError::invalid("远端片库操作版本无效"));
        }
        for (key, record) in &snapshot.history {
            crate::library::validate_synced_progress(key, record)?;
        }
        for (key, record) in &snapshot.favorites {
            crate::library::validate_synced_entry(key, &record.item)?;
        }
        for (key, record) in &snapshot.following {
            crate::library::validate_synced_entry(key, &record.item)?;
            if let Some(baseline) = &record.value.baseline {
                if !record.value.enabled {
                    return Err(PluginError::invalid("已取消追更的条目不能包含追更列表"));
                }
                baseline.validate()?;
            }
        }
        Ok(snapshot)
    }

    fn merge(mut self, remote: &Self) -> Self {
        for (key, incoming) in &remote.history {
            if self
                .history
                .get(key)
                .is_none_or(|local| incoming.revision >= local.revision)
            {
                self.history.insert(key.clone(), incoming.clone());
            }
        }
        for (key, incoming) in &remote.favorites {
            if self
                .favorites
                .get(key)
                .is_none_or(|local| incoming.revision >= local.revision)
            {
                self.favorites.insert(key.clone(), incoming.clone());
            }
        }
        for (key, incoming) in &remote.following {
            let mut merged = incoming.clone();
            if let Some(local) = self.following.get(key) {
                if local.revision > incoming.revision {
                    continue;
                }
                if local.revision == incoming.revision {
                    merged.value.merge_baseline(&local.value);
                }
            }
            self.following.insert(key.clone(), merged);
        }
        for progress in self
            .history
            .values()
            .filter_map(|record| record.progress.as_ref())
        {
            if progress["completed"] == true {
                let owner = crate::library::key(&[
                    progress["pluginId"].as_str().unwrap(),
                    progress["mediaId"].as_str().unwrap(),
                ]);
                if let Some(baseline) = self
                    .following
                    .get_mut(&owner)
                    .and_then(|record| record.value.baseline.as_mut())
                {
                    baseline.mark_seen(
                        progress["playlistId"].as_str(),
                        progress["episodeId"].as_str().unwrap(),
                    );
                }
            }
        }
        self
    }
}

pub(crate) async fn synchronize(library: &Library, params: &Value) -> Result<Value> {
    if params["direction"] != "merge" {
        return Err(PluginError::invalid("片库同步仅支持合并"));
    }
    let password = params["backupPassword"]
        .as_str()
        .filter(|password| !password.is_empty())
        .ok_or_else(|| PluginError::new("WEBDAV_BACKUP_PASSWORD", "请输入片库同步密码"))?
        .to_owned();
    let connection: Connection = serde_json::from_value(params["connection"].clone())
        .map_err(|_| PluginError::invalid("请先保存 WebDAV 连接"))?;
    let dav = WebDav::for_file(connection, "library-v1.sync")?;
    let _active = library
        .sync_gate
        .try_lock()
        .map_err(|_| PluginError::new("INTERACTION_REQUIRED", "片库同步正在进行"))?;

    for attempt in 0..3 {
        let file = dav.read().await?;
        let (remote, etag) = match file {
            Some(file) => {
                let etag = file.etag.ok_or_else(|| {
                    PluginError::new(
                        "WEBDAV_ETAG",
                        "WebDAV 未提供片库文件的有效版本，已保留本地更改",
                    )
                })?;
                let password = password.clone();
                let remote = tokio::task::spawn_blocking(move || {
                    LibrarySyncSnapshot::decode(&file.body, &password)
                })
                .await
                .map_err(|_| PluginError::internal("无法解码片库同步文件"))??;
                (remote, Some(etag))
            }
            None => (LibrarySyncSnapshot::default(), None),
        };
        let merged = library.sync_snapshot(&remote)?.merge(&remote);
        let written = merged != remote;
        if written {
            let body = serde_json::to_vec(&merged).unwrap();
            let body = encode_backup(body, password.clone()).await?;
            match dav.write(body, etag.as_ref()).await {
                Err(error) if error.code == "WEBDAV_CONFLICT" && attempt < 2 => continue,
                result => result?,
            }
        }
        let report = library.apply_sync(&merged)?;
        return Ok(
            json!({"lastSuccessAt":report.last_success_at,"mergedRecords":report.changed,"written":written}),
        );
    }
    unreachable!("final conflicting write returns an error");
}
