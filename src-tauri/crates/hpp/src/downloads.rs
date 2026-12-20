//! Downloads own their resources independently of the player and support single-fetch stream-and-download.
use crate::{
    media::{ArchiveFile, DownloadMedia, DownloadSource, DownloadTrackSelection, PlaybackSelection},
    store::{atomic_write, now},
    PluginError, PluginManager, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tokio::{sync::Semaphore, task::JoinHandle};
use tokio_util::sync::CancellationToken;

mod export_file;
mod http;
mod ranges;
mod segments;
mod stream;

pub use export_file::ExportSpec;
pub(crate) use stream::{AttachedDownload, ProgressiveHandle, SegmentArchiveHandle};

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
    #[serde(default)]
    created_at: u64,
    #[serde(default)]
    completed_segments: Option<u32>,
    #[serde(default)]
    total_segments: Option<u32>,
    #[serde(default)]
    media_key: Option<String>,
    #[serde(default)]
    episode_label: Option<String>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct DownloadItemView {
    #[serde(flatten)]
    item: DownloadItem,
    speed_bytes_per_sec: u64,
    streaming: bool,
    can_stream: bool,
    can_export: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Job {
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
    #[serde(default)]
    ranges: ranges::RangeSet,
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
    active_torrents: Mutex<HashMap<String, DownloadMedia>>,
    progressive_handles: Mutex<HashMap<String, Arc<ProgressiveHandle>>>,
    segment_handles: Mutex<HashMap<String, Arc<SegmentArchiveHandle>>>,
    foreground_jobs: Mutex<HashSet<String>>,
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

fn episode_media_key(
    plugin_id: &str,
    media_id: &str,
    playlist_id: Option<&str>,
    episode_id: &str,
) -> String {
    let list = playlist_id.unwrap_or("");
    format!("{plugin_id}:{media_id}:{list}:{episode_id}")
}

fn plugin_media_key(source: &DownloadSource) -> Option<String> {
    let DownloadSource::Plugin { input } = source else {
        return None;
    };
    if input.method != "media.resolvePlayback" {
        return None;
    }
    let media_id = input.params["mediaId"].as_str()?;
    let episode_id = input.params["episodeId"].as_str()?;
    let playlist_id = input.params["playlistId"].as_str();
    Some(episode_media_key(
        &input.plugin_id,
        media_id,
        playlist_id,
        episode_id,
    ))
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
            if job.item.format == "progressive" && job.ranges.is_empty() && job.item.bytes > 0 {
                job.ranges = ranges::RangeSet::single_prefix(job.item.bytes);
            }
        }
        Ok(Self {
            root,
            index: Mutex::new(index),
            tasks: Default::default(),
            selected_files: Default::default(),
            active_torrents: Default::default(),
            progressive_handles: Default::default(),
            segment_handles: Default::default(),
            foreground_jobs: Default::default(),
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

    fn plan_path(&self, id: &str) -> PathBuf {
        self.root.join(id).join("plan.json")
    }

    fn torrent_metadata(&self, id: &str) -> PathBuf {
        self.root.join(id).join("torrent.meta")
    }

    fn progressive_handle(&self, job: &Job) -> Arc<ProgressiveHandle> {
        let mut map = self.progressive_handles.lock().unwrap();
        map.entry(job.item.id.clone())
            .or_insert_with(|| Arc::new(ProgressiveHandle::from_job(job, self.payload(&job.item.id))))
            .clone()
    }

    fn segment_handle(&self, job: &Job) -> Arc<SegmentArchiveHandle> {
        let mut map = self.segment_handles.lock().unwrap();
        map.entry(job.item.id.clone())
            .or_insert_with(|| {
                Arc::new(SegmentArchiveHandle::new(
                    job.item.id.clone(),
                    job.item.format.clone(),
                    self.archive(&job.item.id),
                    self.plan_path(&job.item.id),
                ))
            })
            .clone()
    }

    fn view(&self, job: &Job) -> DownloadItemView {
        let mut item = job.item.clone();
        let (speed_bytes_per_sec, streaming) = match item.format.as_str() {
            "progressive" => {
                if let Some(handle) = self.progressive_handles.lock().unwrap().get(&item.id).cloned() {
                    (handle.speed_bytes_per_sec(), handle.is_streaming())
                } else {
                    (0, false)
                }
            }
            "hls" | "dash" => {
                if let Some(handle) = self.segment_handles.lock().unwrap().get(&item.id).cloned() {
                    let (done, total, bytes) = handle.progress();
                    if done.is_some() {
                        item.completed_segments = done;
                        item.total_segments = total;
                    }
                    if bytes > item.bytes && item.state != State::Complete {
                        item.bytes = bytes;
                    }
                    (handle.speed_bytes_per_sec(), handle.is_streaming())
                } else {
                    (0, false)
                }
            }
            _ => (0, false),
        };
        let can_stream = !matches!(item.state, State::Failed)
            && matches!(item.format.as_str(), "progressive" | "hls" | "dash")
            && !matches!(job.source, DownloadSource::File { .. });
        let can_export = self.can_export_job(job);
        DownloadItemView {
            item,
            speed_bytes_per_sec,
            streaming,
            can_stream,
            can_export,
        }
    }

    pub(crate) fn attached_for_source(&self, source: &DownloadSource, format: &str) -> Option<AttachedDownload> {
        if !matches!(format, "progressive" | "hls" | "dash") {
            return None;
        }
        let target_key = plugin_media_key(source);
        let candidate = {
            let index = self.index.lock().unwrap();
            index.items.values().find(|job| {
                job.item.format == format
                    && !matches!(job.item.state, State::Failed)
                    && (target_key.is_some() && job.item.media_key == target_key)
            }).cloned()
        }?;
        if matches!(format, "progressive") {
            Some(AttachedDownload::Progressive(self.progressive_handle(&candidate)))
        } else {
            Some(AttachedDownload::Segments(self.segment_handle(&candidate)))
        }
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
        if let Some(handle) = self.progressive_handles.lock().unwrap().get(id).cloned() {
            handle.mark_stopped(false, None);
        }
        if let Some(handle) = self.segment_handles.lock().unwrap().get(id).cloned() {
            handle.mark_stopped(None);
        }
        Ok(())
    }

    async fn spawn(
        host: &Arc<PluginManager>,
        id: &str,
        initial: Option<DownloadMedia>,
        cancel: CancellationToken,
        tasks: &mut HashMap<String, Task>,
    ) -> Result<DownloadItemView> {
        let downloads = &host.downloads;
        if let Some(task) = tasks.get(id).filter(|task| !task.worker.is_finished()) {
            if !task.cancel.is_cancelled() {
                let job = downloads.get(id)?;
                return Ok(downloads.view(&job));
            }
        }
        downloads.stop_task(tasks, id).await?;
        let job = downloads.get(id)?;
        if job.item.state == State::Complete {
            return Ok(downloads.view(&job));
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
        Ok(downloads.view(&job))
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
            let bypass_queue = downloads.foreground_jobs.lock().unwrap().contains(id);
            let _slot = if bypass_queue {
                None
            } else {
                Some(tokio::select! {
                    _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                    permit = downloads.queue.acquire() => permit.map_err(|_| PluginError::cancelled())?,
                })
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
            if matches!(job.source, DownloadSource::Torrent { .. }) {
                downloads
                    .active_torrents
                    .lock()
                    .unwrap()
                    .insert(id.clone(), media.clone());
            }
            for retry in [false, true] {
                let mut current = downloads.get(id)?;
                if current.item.format.is_empty() {
                    current = downloads.update(id, |item| {
                        item.item.format = media.format.clone();
                        item.name = media.name.clone();
                    })?;
                } else if media.format != current.item.format {
                    return Err(PluginError::new(
                        "UPSTREAM_CHANGED",
                        "播放格式已变化，请重新保存所选线路",
                    ));
                }
                let result = if let Some(total) = media.file_length() {
                    http::copy_file(&host, current.clone(), &media, total).await
                } else if media.format == "progressive" {
                    let handle = downloads.progressive_handle(&current);
                    http::transfer(&host, current.clone(), media.clone(), handle, &cancel).await
                } else {
                    let handle = downloads.segment_handle(&current);
                    segments::transfer(&host, &current, &media, handle, &cancel).await
                };
                if matches!(&result, Err(error) if error.code == "AUTH_EXPIRED")
                    && !retry
                    && matches!(current.source, DownloadSource::Plugin { .. })
                {
                    media = host
                        .restore_download_media(
                            &current.source,
                            &downloads.torrent_metadata(id),
                            current.track_selection.as_ref(),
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
        downloads.foreground_jobs.lock().unwrap().remove(id);
        if result.is_ok() {
            downloads.selected_files.lock().unwrap().remove(id);
            downloads.active_torrents.lock().unwrap().remove(id);
        }
        let completed = result.is_ok();
        let error_text = match &result {
            Ok(()) => None,
            Err(_) if cancel.is_cancelled() => None,
            Err(error) => Some(error.message.clone()),
        };
        if let Some(handle) = downloads.progressive_handles.lock().unwrap().get(id).cloned() {
            handle.mark_stopped(completed, error_text.clone());
        }
        if let Some(handle) = downloads.segment_handles.lock().unwrap().get(id).cloned() {
            handle.mark_stopped(error_text.clone());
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
            let mut items: Vec<Job> = downloads
                .index
                .lock()
                .unwrap()
                .items
                .values()
                .cloned()
                .collect();
            items.sort_by(|a, b| {
                b.item
                    .created_at
                    .cmp(&a.item.created_at)
                    .then_with(|| a.item.id.cmp(&b.item.id))
            });
            let views: Vec<DownloadItemView> = items.iter().map(|job| downloads.view(job)).collect();
            return Ok(json!(views));
        }
        if action == "status" {
            let session = p["sessionId"]
                .as_str()
                .ok_or_else(|| PluginError::invalid("缺少播放会话"))?;
            let version = p["version"]
                .as_u64()
                .ok_or_else(|| PluginError::invalid("缺少媒体版本"))?;
            let attached = host.sessions.attached_download_id(session, version);
            if let Some(job_id) = attached {
                if let Ok(job) = downloads.get(&job_id) {
                    return Ok(json!(downloads.view(&job)));
                }
            }
            return Ok(Value::Null);
        }
        if action == "pause_all" {
            let ids: Vec<String> = downloads
                .index
                .lock()
                .unwrap()
                .items
                .values()
                .filter(|job| matches!(job.item.state, State::Running | State::Queued))
                .map(|job| job.item.id.clone())
                .collect();
            let mut tasks = downloads.tasks.lock().await;
            for job_id in ids {
                downloads.stop_task(&mut tasks, &job_id).await?;
                let _ = downloads.update(&job_id, |job| {
                    if job.item.state != State::Complete {
                        job.item.state = State::Paused;
                    }
                });
            }
            return Ok(Value::Null);
        }
        if action == "resume_all" {
            let ids: Vec<String> = downloads
                .index
                .lock()
                .unwrap()
                .items
                .values()
                .filter(|job| matches!(job.item.state, State::Paused))
                .map(|job| job.item.id.clone())
                .collect();
            let mut tasks = downloads.tasks.lock().await;
            for job_id in ids {
                let cancel = CancellationToken::new();
                let picked = downloads
                    .selected_files
                    .lock()
                    .unwrap()
                    .get(&job_id)
                    .cloned()
                    .map(|media| media.with_cancel(cancel.clone()));
                let _ = Self::spawn(host, &job_id, picked, cancel, &mut tasks).await;
            }
            return Ok(Value::Null);
        }
        if action == "add_episode" {
            let plugin_id = p["pluginId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| PluginError::invalid("缺少插件标识"))?;
            let media_id = p["mediaId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| PluginError::invalid("缺少作品标识"))?;
            let episode_id = p["episodeId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| PluginError::invalid("缺少分集标识"))?;
            let playlist_id = p["playlistId"].as_str().filter(|s| !s.is_empty());
            let plugin = host
                .list()
                .await
                .into_iter()
                .find(|info| info.meta.id == plugin_id)
                .ok_or_else(|| PluginError::new("NOT_FOUND", "插件不存在"))?;
            if !plugin.enabled || !plugin.methods.iter().any(|m| m == "media.resolvePlayback") {
                return Err(PluginError::new("UNSUPPORTED", "该插件未启用或不支持点播"));
            }
            let key = episode_media_key(plugin_id, media_id, playlist_id, episode_id);
            let mut tasks = downloads.tasks.lock().await;
            if let Some(existing) = downloads
                .index
                .lock()
                .unwrap()
                .items
                .values()
                .find(|job| job.item.media_key.as_deref() == Some(key.as_str()))
                .cloned()
            {
                return Ok(json!(downloads.view(&existing)));
            }
            let id = crate::disk_cache::digest(&format!("episode:{key}"));
            let mut params = json!({
                "mediaId": media_id,
                "episodeId": episode_id,
                "reason": "refresh",
                "codecs": p["codecs"].clone().as_array().cloned().unwrap_or_default(),
            });
            if let Some(list) = playlist_id {
                params["playlistId"] = json!(list);
            }
            let source = DownloadSource::Plugin {
                input: crate::media::RefreshInput {
                    plugin_id: plugin_id.to_owned(),
                    method: "media.resolvePlayback".into(),
                    params,
                    selection: PlaybackSelection::default(),
                },
            };
            let title: String = p["title"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.chars().take(200).collect())
                .unwrap_or_else(|| "下载视频".into());
            let episode_label = p["episodeLabel"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.chars().take(64).collect());
            let job = Job {
                item: DownloadItem {
                    id: id.clone(),
                    title,
                    state: State::Queued,
                    bytes: 0,
                    total_bytes: None,
                    error: None,
                    format: String::new(),
                    created_at: now(),
                    completed_segments: None,
                    total_segments: None,
                    media_key: Some(key),
                    episode_label,
                },
                source,
                name: "media.mp4".into(),
                etag: None,
                checkpoint_uri: None,
                track_selection: None,
                archive: None,
                tracks: Value::Null,
                ranges: ranges::RangeSet::default(),
            };
            downloads.commit(|items| {
                items.insert(id.clone(), job);
                Ok(())
            })?;
            let cancel = CancellationToken::new();
            return Ok(json!(
                Self::spawn(host, &id, None, cancel, &mut tasks).await?
            ));
        }
        if action == "add" {
            let session_id = p["sessionId"]
                .as_str()
                .ok_or_else(|| PluginError::invalid("缺少播放会话"))?;
            let version = p["version"]
                .as_u64()
                .ok_or_else(|| PluginError::invalid("缺少媒体版本"))?;
            let cancel = CancellationToken::new();
            let track_selection: Option<DownloadTrackSelection> =
                serde_json::from_value(p["trackSelection"].clone())
                    .map_err(|_| PluginError::invalid("离线音轨选择无效"))?;
            let media =
                host.download_media(session_id, version, track_selection.as_ref(), cancel.clone())?;
            let media_key = p["mediaKey"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| plugin_media_key(&media.source));
            let source_key = match &media.source {
                DownloadSource::File { identity, .. }
                | DownloadSource::Torrent { identity, .. } => identity.clone(),
                source => serde_json::to_string(source).unwrap(),
            };
            let mut job_key = format!("{}:{source_key}", media.format);
            if let Some(selection) = &track_selection {
                job_key.push_str(&serde_json::to_string(selection).unwrap());
            }
            let computed_id = crate::disk_cache::digest(&job_key);
            let mut tasks = downloads.tasks.lock().await;
            let matched_existing = downloads.get(&computed_id).ok().or_else(|| {
                let key = media_key.as_deref()?;
                downloads
                    .index
                    .lock()
                    .unwrap()
                    .items
                    .values()
                    .find(|job| {
                        job.item.media_key.as_deref() == Some(key)
                            && (job.item.format.is_empty() || job.item.format == media.format)
                    })
                    .cloned()
            });
            let id = matched_existing
                .as_ref()
                .map_or_else(|| computed_id.clone(), |job| job.item.id.clone());

            if matches!(&media.source, DownloadSource::File { .. })
                && !matched_existing
                    .as_ref()
                    .is_some_and(|job| job.item.state == State::Complete)
            {
                downloads
                    .selected_files
                    .lock()
                    .unwrap()
                    .insert(id.clone(), media.clone());
            }
            if let Some(existing) = matched_existing {
                // Attach active playback session to existing download for stream-and-download sharing.
                if existing.item.format == "progressive" {
                    let handle = downloads.progressive_handle(&existing);
                    host.sessions.attach_download(
                        session_id,
                        version,
                        AttachedDownload::Progressive(handle),
                    );
                } else if matches!(existing.item.format.as_str(), "hls" | "dash") {
                    let handle = downloads.segment_handle(&existing);
                    host.sessions.attach_download(
                        session_id,
                        version,
                        AttachedDownload::Segments(handle),
                    );
                }
                return Ok(json!(downloads.view(&existing)));
            }
            if let Some(metadata) = media.torrent_metadata() {
                atomic_write(&downloads.torrent_metadata(&id), metadata)?;
            }
            let title = p["title"]
                .as_str()
                .filter(|name| !name.trim().is_empty())
                .map(|title| title.chars().take(200).collect())
                .unwrap_or_else(|| media.title.clone());
            let episode_label = p["episodeLabel"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.chars().take(64).collect());
            let job = Job {
                item: DownloadItem {
                    id: id.clone(),
                    title,
                    state: State::Queued,
                    bytes: 0,
                    total_bytes: None,
                    error: None,
                    format: media.format.clone(),
                    created_at: now(),
                    completed_segments: None,
                    total_segments: None,
                    media_key,
                    episode_label,
                },
                source: media.source.clone(),
                name: media.name.clone(),
                etag: None,
                checkpoint_uri: None,
                track_selection,
                archive: None,
                tracks: Value::Null,
                ranges: ranges::RangeSet::default(),
            };
            downloads.commit(|items| {
                items.insert(id.clone(), job.clone());
                Ok(())
            })?;

            // Option A: seed already-buffered bytes/segments from active playback session.cache
            // so playback -> download never re-downloads data the player already fetched.
            if job.item.format == "progressive" && media.file_length().is_none() {
                let handle = downloads.progressive_handle(&job);
                let seeds = host.sessions.progressive_seeds(session_id, version);
                for seed in seeds {
                    let outcome = handle
                        .write_range(
                            handle.generation(),
                            seed.start,
                            &seed.data,
                            Some(seed.total),
                            Some(seed.etag),
                            Some(crate::disk_cache::digest(&seed.final_url)),
                            seed.content_type,
                            Some(true),
                            true,
                        )
                        .await?;
                    if matches!(outcome, stream::WriteOutcome::Written { .. }) {
                        handle.persist_checkpoint(host, &outcome).await?;
                    }
                }
                host.sessions.attach_download(
                    session_id,
                    version,
                    AttachedDownload::Progressive(handle.clone()),
                );
                let current = downloads.get(&id)?;
                if current.item.state == State::Complete {
                    handle.mark_stopped(true, None);
                    return Ok(json!(downloads.view(&current)));
                }
            } else if matches!(job.item.format.as_str(), "hls" | "dash") {
                let handle = downloads.segment_handle(&job);
                let (seeds, preferred_variants) = host.sessions.segment_seeds(session_id, version);
                handle.set_seeds(seeds, preferred_variants);
                host.sessions.attach_download(
                    session_id,
                    version,
                    AttachedDownload::Segments(handle),
                );
            }

            return Ok(json!(
                Self::spawn(host, &id, Some(media), cancel, &mut tasks).await?
            ));
        }
        let id = id(p)?;
        let mut tasks = downloads.tasks.lock().await;
        let item = match action {
            "pause" => {
                downloads.stop_task(&mut tasks, id).await?;
                downloads.foreground_jobs.lock().unwrap().remove(id);
                let job = downloads.update(id, |job| {
                    if job.item.state != State::Complete {
                        job.item.state = State::Paused;
                    }
                })?;
                json!(downloads.view(&job))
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
                downloads.foreground_jobs.lock().unwrap().remove(id);
                downloads.stop_task(&mut tasks, id).await?;
                host.sessions.release_download(id);
                downloads.selected_files.lock().unwrap().remove(id);
                downloads.active_torrents.lock().unwrap().remove(id);
                downloads.progressive_handles.lock().unwrap().remove(id);
                downloads.segment_handles.lock().unwrap().remove(id);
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
                let want_stream = p["stream"] == true;
                if job.item.state == State::Complete {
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
                        DownloadSource::Torrent { identity, .. }
                        | DownloadSource::File { identity, .. } => identity.clone(),
                        _ => format!("download:{id}"),
                    };
                    return Ok(json!(
                        host.open_download_file(
                            id,
                            &playback_id,
                            &job.item.title,
                            &job.name,
                            file,
                            length,
                        )
                        .await?
                    ));
                }
                if !want_stream {
                    return Err(PluginError::new(
                        "INTERACTION_REQUIRED",
                        "下载完成后才能离线观看",
                    ));
                }
                if matches!(job.source, DownloadSource::File { .. }) {
                    let media = downloads
                        .selected_files
                        .lock()
                        .unwrap()
                        .get(id)
                        .cloned()
                        .ok_or_else(|| {
                            PluginError::new("INTERACTION_REQUIRED", "请重新选择原文件后播放")
                        })?;
                    return Ok(json!(host.open_download_media_preview(id, &media).await?));
                }
                downloads.foreground_jobs.lock().unwrap().insert(id.to_owned());
                if job.item.state == State::Queued {
                    downloads.stop_task(&mut tasks, id).await?;
                }
                if !matches!(job.item.state, State::Running) {
                    let cancel = CancellationToken::new();
                    let _ = Self::spawn(host, id, None, cancel, &mut tasks).await?;
                }
                drop(tasks);
                let job = downloads.get(id)?;
                let effective_format = if job.item.format.is_empty() {
                    let wait_cancel = CancellationToken::new();
                    tokio::time::timeout(std::time::Duration::from_secs(25), async {
                        loop {
                            let current = downloads.get(id)?;
                            if !current.item.format.is_empty() {
                                return Ok::<_, PluginError>(current.item.format);
                            }
                            if current.item.state == State::Failed {
                                return Err(PluginError::new(
                                    "NETWORK",
                                    current.item.error.unwrap_or_else(|| "下载解析失败".into()),
                                ));
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                        }
                    })
                    .await
                    .map_err(|_| PluginError::timeout())??
                    .tap_drop(wait_cancel)
                } else {
                    job.item.format.clone()
                };
                match effective_format.as_str() {
                    "progressive" => {
                        if matches!(job.source, DownloadSource::Torrent { .. }) {
                            let torrent_media = tokio::time::timeout(std::time::Duration::from_secs(30), async {
                                loop {
                                    if let Some(media) = downloads.active_torrents.lock().unwrap().get(id).cloned() {
                                        return Ok::<_, PluginError>(media);
                                    }
                                    let current = downloads.get(id)?;
                                    if current.item.state == State::Failed {
                                        return Err(PluginError::new(
                                            "NETWORK",
                                            current.item.error.unwrap_or_else(|| "BT 下载任务启动失败".into()),
                                        ));
                                    }
                                    if current.item.state == State::Paused {
                                        return Err(PluginError::cancelled());
                                    }
                                    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
                                }
                            })
                            .await
                            .map_err(|_| PluginError::timeout())??;
                            json!(host.open_download_media_preview(id, &torrent_media).await?)
                        } else {
                            let handle = downloads.progressive_handle(&downloads.get(id)?);
                            json!(
                                host.open_streaming_progressive(id, &job.item.title, handle)
                                    .await?
                            )
                        }
                    }
                    "hls" | "dash" => {
                        let handle = downloads.segment_handle(&downloads.get(id)?);
                        let cancel = CancellationToken::new();
                        let (tracks, _) = handle.wait_ready(&cancel).await?;
                        json!(
                            host.open_streaming_archive(id, &job.item.title, handle, tracks)
                                .await?
                        )
                    }
                    _ => {
                        return Err(PluginError::new("UNSUPPORTED", "该下载格式暂不支持边下边播"));
                    }
                }
            }
            _ => return Err(PluginError::new("UNSUPPORTED", "未知下载操作")),
        };
        Ok(item)
    }
}

trait TapDrop: Sized {
    fn tap_drop<T>(self, _: T) -> Self {
        self
    }
}
impl<S> TapDrop for S {}
