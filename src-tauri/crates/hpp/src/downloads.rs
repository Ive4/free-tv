//! Downloads own their resources independently of the player.
use crate::{
    media::{ArchiveFile, DownloadMedia, DownloadSource, DownloadTrackSelection},
    store::atomic_write,
    PluginError, PluginManager, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::{sync::Semaphore, task::JoinHandle};
use tokio_util::sync::CancellationToken;

mod http;
mod segments;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Queued,
    Running,
    Paused,
    Failed,
    Complete,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DownloadItem {
    id: String,
    title: String,
    state: State,
    bytes: u64,
    total_bytes: Option<u64>,
    error: Option<String>,
    format: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Job {
    #[serde(flatten)]
    item: DownloadItem,
    source: DownloadSource,
    name: String,
    etag: Option<String>,
    #[serde(default)]
    checkpoint_uri: Option<String>,
    #[serde(default)]
    track_selection: Option<DownloadTrackSelection>,
    #[serde(default)]
    archive: Option<Vec<ArchiveFile>>,
    #[serde(default)]
    tracks: Value,
}

#[derive(Clone, Serialize, Deserialize)]
struct Index {
    version: u8,
    items: BTreeMap<String, Job>,
}

struct Task {
    cancel: CancellationToken,
    worker: JoinHandle<Result<()>>,
}

pub(crate) struct Downloads {
    root: PathBuf,
    index: Mutex<Index>,
    tasks: tokio::sync::Mutex<HashMap<String, Task>>,
    selected_files: Mutex<HashMap<String, DownloadMedia>>,
    torrent_tasks: Mutex<HashMap<String, CancellationToken>>,
    queue: Semaphore,
}

fn id(value: &Value) -> Result<&str> {
    value["id"]
        .as_str()
        .filter(|id| id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .ok_or_else(|| PluginError::invalid("下载任务标识无效"))
}

fn missing() -> PluginError {
    PluginError::new("NOT_FOUND", "下载任务不存在")
}

impl Downloads {
    pub(crate) fn disk_usage(&self) -> Result<u64> {
        let mut directories = vec![self.root.clone()];
        let mut used = 0;
        while let Some(path) = directories.pop() {
            let entries = match fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            for entry in entries {
                let entry = entry?;
                let metadata = match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                };
                if metadata.is_dir() {
                    directories.push(entry.path());
                } else if metadata.is_file() {
                    used += metadata.len();
                }
            }
        }
        Ok(used)
    }

    pub(crate) fn open(root: PathBuf) -> Result<Self> {
        let mut index = match fs::read(root.join("index.json")) {
            Ok(bytes) => serde_json::from_slice::<Index>(&bytes)
                .map_err(|_| PluginError::internal("下载队列损坏，原文件已保留"))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Index {
                version: 1,
                items: BTreeMap::new(),
            },
            Err(error) => return Err(error.into()),
        };
        if index.version != 1 {
            return Err(PluginError::new("UNSUPPORTED", "下载队列版本暂不支持"));
        }
        for job in index.items.values_mut() {
            if matches!(job.item.state, State::Running | State::Queued) {
                job.item.state = State::Paused;
            }
        }
        Ok(Self {
            root,
            index: Mutex::new(index),
            tasks: Default::default(),
            selected_files: Default::default(),
            torrent_tasks: Default::default(),
            queue: Semaphore::new(1),
        })
    }

    fn get(&self, id: &str) -> Result<Job> {
        self.index
            .lock()
            .unwrap()
            .items
            .get(id)
            .cloned()
            .ok_or_else(missing)
    }

    fn commit<T>(&self, mutate: impl FnOnce(&mut BTreeMap<String, Job>) -> Result<T>) -> Result<T> {
        let mut actual = self.index.lock().unwrap();
        let mut next = actual.clone();
        let result = mutate(&mut next.items)?;
        atomic_write(
            &self.root.join("index.json"),
            &serde_json::to_vec(&next).unwrap(),
        )?;
        *actual = next;
        Ok(result)
    }

    fn update(&self, id: &str, mutate: impl FnOnce(&mut Job)) -> Result<Job> {
        self.commit(|items| {
            let job = items.get_mut(id).ok_or_else(missing)?;
            mutate(job);
            Ok(job.clone())
        })
    }

    fn payload(&self, id: &str) -> PathBuf {
        self.root.join(id).join("payload")
    }

    fn archive(&self, id: &str) -> PathBuf {
        self.root.join(id).join("media")
    }

    fn torrent_metadata(&self, id: &str) -> PathBuf {
        self.root.join(id).join("torrent.meta")
    }

    pub(crate) fn cancel_torrents(&self) {
        for token in self.torrent_tasks.lock().unwrap().values() {
            token.cancel();
        }
    }

    async fn stop_task(&self, tasks: &mut HashMap<String, Task>, id: &str) -> Result<()> {
        if let Some(task) = tasks.remove(id) {
            task.cancel.cancel();
            task.worker
                .await
                .map_err(|_| PluginError::internal("下载任务已中断"))??;
        }
        Ok(())
    }

    async fn spawn(
        host: &Arc<PluginManager>,
        id: &str,
        initial: Option<DownloadMedia>,
        cancel: CancellationToken,
        tasks: &mut HashMap<String, Task>,
    ) -> Result<DownloadItem> {
        let downloads = &host.downloads;
        if let Some(task) = tasks.get(id).filter(|task| !task.worker.is_finished()) {
            if !task.cancel.is_cancelled() {
                return Ok(downloads.get(id)?.item);
            }
        }
        downloads.stop_task(tasks, id).await?;
        let job = downloads.get(id)?;
        if job.item.state == State::Complete {
            return Ok(job.item);
        }
        let job = downloads.update(id, |job| {
            job.item.state = State::Queued;
            job.item.error = None;
        })?;
        if matches!(job.source, DownloadSource::Torrent { .. }) {
            downloads
                .torrent_tasks
                .lock()
                .unwrap()
                .insert(id.into(), cancel.clone());
        }
        let worker = tokio::spawn(Self::run(
            host.clone(),
            job.clone(),
            initial,
            cancel.clone(),
        ));
        tasks.insert(id.into(), Task { cancel, worker });
        Ok(job.item)
    }

    async fn run(
        host: Arc<PluginManager>,
        job: Job,
        initial: Option<DownloadMedia>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let downloads = &host.downloads;
        let id = &job.item.id;
        let work = async {
            let _slot = tokio::select! {
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                permit = downloads.queue.acquire() => permit.map_err(|_| PluginError::cancelled())?,
            };
            downloads.update(id, |job| job.item.state = State::Running)?;
            let mut media = match initial {
                Some(media) => media,
                None => {
                    host.restore_download_media(
                        &job.source,
                        &downloads.torrent_metadata(id),
                        job.track_selection.as_ref(),
                        cancel.clone(),
                    )
                    .await?
                }
            };
            for retry in [false, true] {
                let job = downloads.get(id)?;
                if media.format != job.item.format {
                    return Err(PluginError::new(
                        "UPSTREAM_CHANGED",
                        "播放格式已变化，请重新保存所选线路",
                    ));
                }
                let result = if let Some(total) = media.file_length() {
                    http::copy_file(&host, job.clone(), &media, total).await
                } else if media.format == "progressive" {
                    http::transfer(&host, job.clone(), media.clone(), &cancel).await
                } else {
                    segments::transfer(&host, &job, &media, &cancel).await
                };
                if matches!(&result, Err(error) if error.code == "AUTH_EXPIRED")
                    && !retry
                    && matches!(job.source, DownloadSource::Plugin { .. })
                {
                    media = host
                        .restore_download_media(
                            &job.source,
                            &downloads.torrent_metadata(id),
                            job.track_selection.as_ref(),
                            cancel.clone(),
                        )
                        .await?;
                } else {
                    return result;
                }
            }
            unreachable!("a second download attempt returns its result")
        };
        let result = work.await;
        downloads.torrent_tasks.lock().unwrap().remove(id);
        if result.is_ok() {
            downloads.selected_files.lock().unwrap().remove(id);
        }
        downloads.update(id, |job| match result {
            Ok(()) => job.item.state = State::Complete,
            Err(_) if cancel.is_cancelled() => job.item.state = State::Paused,
            Err(error) => {
                job.item.state = State::Failed;
                job.item.error = Some(error.message);
            }
        })?;
        Ok(())
    }

    pub(crate) async fn operation(
        host: &Arc<PluginManager>,
        action: &str,
        p: &Value,
    ) -> Result<Value> {
        let downloads = &host.downloads;
        if action == "list" {
            return Ok(json!(downloads
                .index
                .lock()
                .unwrap()
                .items
                .values()
                .map(|job| &job.item)
                .collect::<Vec<_>>()));
        }
        if action == "add" {
            let session = p["sessionId"]
                .as_str()
                .ok_or_else(|| PluginError::invalid("缺少播放会话"))?;
            let version = p["version"]
                .as_u64()
                .ok_or_else(|| PluginError::invalid("缺少媒体版本"))?;
            let cancel = CancellationToken::new();
            let track_selection: Option<DownloadTrackSelection> = serde_json::from_value(p["trackSelection"].clone())
                .map_err(|_| PluginError::invalid("离线音轨选择无效"))?;
            let media = host.download_media(session, version, track_selection.as_ref(), cancel.clone())?;
            let source_key = match &media.source {
                DownloadSource::File { identity, .. }
                | DownloadSource::Torrent { identity, .. } => identity.clone(),
                source => serde_json::to_string(source).unwrap(),
            };
            let mut job_key = format!("{}:{source_key}", media.format);
            if let Some(selection) = &track_selection {
                job_key.push_str(&serde_json::to_string(selection).unwrap());
            }
            let id = crate::disk_cache::digest(&job_key);
            let mut tasks = downloads.tasks.lock().await;
            if matches!(&media.source, DownloadSource::File { .. })
                && !downloads
                    .get(&id)
                    .is_ok_and(|job| job.item.state == State::Complete)
            {
                downloads
                    .selected_files
                    .lock()
                    .unwrap()
                    .insert(id.clone(), media.clone());
            }
            if let Ok(job) = downloads.get(&id) {
                return Ok(json!(job.item));
            }
            if let Some(metadata) = media.torrent_metadata() {
                atomic_write(&downloads.torrent_metadata(&id), metadata)?;
            }
            let title = p["title"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .map(|title| title.chars().take(200).collect())
                .unwrap_or_else(|| media.title.clone());
            let job = Job {
                item: DownloadItem {
                    id: id.clone(),
                    title,
                    state: State::Queued,
                    bytes: 0,
                    total_bytes: None,
                    error: None,
                    format: media.format.clone(),
                },
                source: media.source.clone(),
                name: media.name.clone(),
                etag: None,
                checkpoint_uri: None,
                track_selection,
                archive: None,
                tracks: Value::Null,
            };
            downloads.commit(|items| {
                items.insert(id.clone(), job);
                Ok(())
            })?;
            return Ok(json!(
                Self::spawn(host, &id, Some(media), cancel, &mut tasks).await?
            ));
        }
        let id = id(p)?;
        let mut tasks = downloads.tasks.lock().await;
        let item = match action {
            "pause" => {
                downloads.stop_task(&mut tasks, id).await?;
                let job = downloads.update(id, |job| {
                    if job.item.state != State::Complete {
                        job.item.state = State::Paused;
                    }
                })?;
                json!(job.item)
            }
            "resume" => {
                let cancel = CancellationToken::new();
                let picked = downloads
                    .selected_files
                    .lock()
                    .unwrap()
                    .get(id)
                    .cloned()
                    .map(|media| media.with_cancel(cancel.clone()));
                json!(Self::spawn(host, id, picked, cancel, &mut tasks).await?)
            }
            "remove" => {
                downloads.get(id)?;
                downloads.stop_task(&mut tasks, id).await?;
                downloads.selected_files.lock().unwrap().remove(id);
                match fs::remove_dir_all(downloads.root.join(id)) {
                    Ok(()) => (),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error.into()),
                }
                downloads.commit(|items| {
                    items.remove(id);
                    Ok(())
                })?;
                Value::Null
            }
            "open" => {
                let job = downloads.get(id)?;
                if job.item.state != State::Complete {
                    return Err(PluginError::new(
                        "INTERACTION_REQUIRED",
                        "下载完成后才能离线观看",
                    ));
                }
                if let Some(archive) = job.archive {
                    return Ok(json!(
                        host.open_download_archive(
                            id,
                            &job.item.title,
                            &job.item.format,
                            downloads.archive(id),
                            archive,
                            job.tracks,
                        )
                        .await?
                    ));
                }
                let file = fs::File::open(downloads.payload(id))?;
                let length = file.metadata()?.len();
                if length != job.item.bytes {
                    return Err(PluginError::invalid("下载文件不完整"));
                }
                let playback_id = match &job.source {
                    DownloadSource::Torrent { identity, .. } | DownloadSource::File { identity, .. } => identity.clone(),
                    _ => format!("download:{id}"),
                };
                json!(
                    host.open_download_file(&playback_id, &job.item.title, &job.name, file, length)
                        .await?
                )
            }
            _ => return Err(PluginError::new("UNSUPPORTED", "未知下载操作")),
        };
        Ok(item)
    }
}
