use super::{
    http,
    stream::{RuntimeSlot, SegmentArchiveHandle},
    Job,
};
use crate::{
    media::{offline_mpd, parse_hls, rewrite_hls, ArchiveFile, DownloadMedia},
    PluginError, PluginManager, Result,
};
use axum::{body::to_bytes, http::HeaderMap};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use tokio::{fs::File, io::AsyncWriteExt};
use tokio_util::sync::CancellationToken;

const LIMIT: usize = 20_000;
const MANIFEST_BYTES: usize = 8 * 1024 * 1024;
const SEGMENT_CONCURRENCY: usize = 6;

#[derive(Clone)]
struct PlannedResource {
    origin_url: String,
    session_url: Option<String>,
    kind: &'static str,
    allow_stripe: bool,
}

struct Plan {
    resources: Vec<PlannedResource>,
    slots: HashMap<String, usize>,
}

impl Plan {
    fn add(
        &mut self,
        media: &DownloadMedia,
        session_url: &str,
        kind: &'static str,
        allow_stripe: bool,
    ) -> Result<String> {
        let origin_url = media
            .source_resource_url(Some(session_url))
            .unwrap_or_else(|| session_url.to_owned());
        if let Some(&slot) = self.slots.get(&origin_url) {
            self.resources[slot].allow_stripe &= allow_stripe;
            return Ok(slot.to_string());
        }
        let slot = self.resources.len();
        if slot >= LIMIT {
            return Err(PluginError::invalid("离线媒体的资源数量超限"));
        }
        self.resources.push(PlannedResource {
            origin_url: origin_url.clone(),
            session_url: Some(session_url.into()),
            kind,
            allow_stripe,
        });
        self.slots.insert(origin_url, slot);
        Ok(slot.to_string())
    }
}

fn hls_attribute<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    static FIELD: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?:^|,)\s*([A-Z0-9-]+)=(?:"([^"]*)"|([^,]*))"#).unwrap()
    });
    let (_, fields) = line.split_once(':')?;
    FIELD.captures_iter(fields).find_map(|field| {
        (field.get(1)?.as_str() == name)
            .then(|| field.get(2).or_else(|| field.get(3)).unwrap().as_str())
    })
}

fn hls_variant(
    text: &str,
    media: &DownloadMedia,
    preferred_variants: &HashSet<String>,
) -> Result<String> {
    let lines = text.lines().collect::<Vec<_>>();
    let variants = lines
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| {
            if !line.starts_with("#EXT-X-STREAM-INF:") {
                return None;
            }
            let uri = lines
                .get(idx + 1)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))?;
            Some((idx, *line, *uri))
        })
        .collect::<Vec<_>>();
    if variants.is_empty() {
        if lines.iter().any(|line| line.starts_with("#EXT-X-STREAM-INF:")) {
            return Err(PluginError::invalid("HLS 主清单缺少变体地址"));
        }
        if !lines.iter().any(|line| line.trim() == "#EXT-X-ENDLIST") {
            return Err(PluginError::new(
                "UNSUPPORTED",
                "只有有结尾的 HLS 点播可离线保存",
            ));
        }
        return Ok(text.to_owned());
    }
    let (_, variant, uri) = variants
        .iter()
        .find(|&&(_, _, candidate)| {
            let origin = media
                .source_resource_url(Some(candidate))
                .unwrap_or_else(|| candidate.to_owned());
            preferred_variants.contains(&origin) || preferred_variants.contains(candidate)
        })
        .copied()
        .unwrap_or(variants[0]);
    let mut chosen = String::from("#EXTM3U\n");
    for line in &lines {
        if line.starts_with("#EXT-X-VERSION:")
            || line.starts_with("#EXT-X-INDEPENDENT-SEGMENTS")
            || line.starts_with("#EXT-X-SESSION-KEY:")
        {
            chosen.push_str(line);
            chosen.push('\n');
        }
    }
    for kind in ["AUDIO", "SUBTITLES", "VIDEO", "CLOSED-CAPTIONS"] {
        let Some(group) = hls_attribute(variant, kind) else {
            continue;
        };
        let available = lines.iter().filter(|line| {
            line.starts_with("#EXT-X-MEDIA:")
                && hls_attribute(line, "TYPE") == Some(kind)
                && hls_attribute(line, "GROUP-ID") == Some(group)
        });
        if let Some(line) = available
            .clone()
            .find(|line| hls_attribute(line, "DEFAULT") == Some("YES"))
            .or_else(|| available.into_iter().next())
        {
            chosen.push_str(line);
            chosen.push('\n');
        }
    }
    chosen.push_str(variant);
    chosen.push('\n');
    chosen.push_str(uri);
    chosen.push('\n');
    Ok(chosen)
}

pub(super) async fn transfer(
    host: &Arc<PluginManager>,
    job: &Job,
    media: &DownloadMedia,
    handle: Arc<SegmentArchiveHandle>,
    cancel: &CancellationToken,
) -> Result<()> {
    let format = match job.item.format.as_str() {
        "hls" => "hls",
        "dash" => "dash",
        _ => return Err(PluginError::invalid("离线清单格式无效")),
    };
    handle.set_media(Some(media.clone()));
    handle.mark_running();
    let path = host.downloads.archive(&job.item.id);
    tokio::fs::create_dir_all(&path).await?;

    let saved_plan = handle.load_saved_plan();
    let preferred_variants: HashSet<String> = handle
        .preferred_variants
        .lock()
        .unwrap()
        .iter()
        .cloned()
        .collect();
    let root_origin = media
        .source_resource_url(None)
        .unwrap_or_default();
    let mut plan = Plan {
        resources: vec![PlannedResource {
            origin_url: root_origin,
            session_url: None,
            kind: format,
            allow_stripe: false,
        }],
        slots: HashMap::new(),
    };
    let mut manifest_files: HashMap<usize, ArchiveFile> = HashMap::new();
    let mut tracks = media.tracks.clone();
    let mut cursor = 0usize;

    while cursor < plan.resources.len() {
        let resource = plan.resources[cursor].clone();
        if !matches!(resource.kind, "hls" | "dash") {
            cursor += 1;
            continue;
        }
        let response = media
            .request_resource(host, resource.session_url.as_deref(), HeaderMap::new())
            .await?;
        if !response.status().is_success() {
            return Err(http::status_error(response.status()));
        }
        let bytes = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            bytes = to_bytes(response.into_body(), MANIFEST_BYTES) =>
                bytes.map_err(|_| PluginError::new("NETWORK", "离线清单读取失败"))?,
        };
        let (rewritten, mime) = if resource.kind == "hls" {
            let text = hls_variant(parse_hls(&bytes)?, media, &preferred_variants)?;
            let map_uris: HashSet<&str> = text
                .lines()
                .map(str::trim)
                .filter(|line| line.starts_with("#EXT-X-MAP:"))
                .filter_map(|line| hls_attribute(line, "URI"))
                .collect();
            let rewritten = rewrite_hls(&text, |address, kind| {
                plan.add(
                    media,
                    address,
                    if kind == "playlist" { "hls" } else { "bytes" },
                    kind == "segment" && !map_uris.contains(address),
                )
            })?;
            (rewritten.into_bytes(), "application/vnd.apple.mpegurl")
        } else {
            (
                offline_mpd(&bytes, |address| {
                    Ok(format!("./{}", plan.add(media, address, "bytes", false)?))
                })?,
                "application/dash+xml",
            )
        };
        if cursor == 0 {
            for field in ["subtitles", "audioTracks"] {
                if let Some(items) = tracks.get_mut(field).and_then(Value::as_array_mut) {
                    for track in items {
                        let kind = if track["format"] == "hls" {
                            "hls"
                        } else {
                            "bytes"
                        };
                        let raw_url = track["url"].as_str().unwrap();
                        let slot = plan.add(media, raw_url, kind, false)?;
                        track["url"] = json!(slot);
                    }
                }
            }
        }
        let tmp = path.join(format!("{cursor}.part"));
        let dest = path.join(cursor.to_string());
        let mut file = File::create(&tmp).await?;
        file.write_all(&rewritten).await?;
        file.sync_data().await?;
        drop(file);
        tokio::fs::rename(&tmp, &dest).await?;
        manifest_files.insert(
            cursor,
            ArchiveFile {
                length: rewritten.len() as u64,
                mime: mime.into(),
            },
        );
        cursor += 1;
    }

    if plan.resources.len() < 2 {
        return Err(PluginError::invalid("离线清单没有引用媒体数据"));
    }

    let can_reuse_saved = saved_plan.as_ref().is_some_and(|saved| {
        saved.slots.len() == plan.resources.len()
            && saved
                .slots
                .iter()
                .zip(plan.resources.iter())
                .all(|(old, new)| old.kind == new.kind && old.origin_url == new.origin_url)
    });

    if saved_plan.is_some() && !can_reuse_saved {
        // Stale partial files do not match the refreshed manifest structure; clear non-manifest slots.
        for idx in 0..plan.resources.len() {
            if !manifest_files.contains_key(&idx) {
                let _ = tokio::fs::remove_file(path.join(idx.to_string())).await;
            }
        }
    }

    let mut runtime_slots = Vec::with_capacity(plan.resources.len());
    let mut url_to_slot = HashMap::new();
    for (idx, resource) in plan.resources.iter().enumerate() {
        let existing = manifest_files.get(&idx).cloned().or_else(|| {
            can_reuse_saved
                .then(|| saved_plan.as_ref()?.slots.get(idx)?.file.clone())
                .flatten()
        });
        if idx > 0 && !resource.origin_url.is_empty() {
            url_to_slot.insert(resource.origin_url.clone(), idx);
        }
        runtime_slots.push(RuntimeSlot {
            origin_url: resource.origin_url.clone(),
            session_url: resource.session_url.clone(),
            kind: resource.kind.to_owned(),
            allow_stripe: resource.allow_stripe,
            file: existing,
        });
    }

    let (done, total_segments, total_bytes) = {
        let mut state = handle.state.lock().unwrap();
        state.slots = runtime_slots;
        state.url_to_slot = url_to_slot;
        state.tracks = tracks.clone();
        state.ready = true;
        state.priority_slot = 1;
        state.recount();
        (
            state.completed_media_slots,
            state.total_media_slots,
            state.total_bytes,
        )
    };
    handle.save_plan().await?;
    host.downloads.update(&job.item.id, |job| {
        job.item.bytes = total_bytes;
        job.item.total_bytes = None;
        job.item.completed_segments = Some(done);
        job.item.total_segments = Some(total_segments);
        job.tracks = tracks.clone();
        job.archive = None;
    })?;
    handle.ready_notify.notify_waiters();

    // Download pending slots with bounded concurrency, prioritizing slots after the playback cursor.
    let worker_cancel = cancel.child_token();
    let concurrency = if host.stream_acceleration_enabled() {
        SEGMENT_CONCURRENCY
    } else {
        1
    };
    let mut workers = Vec::with_capacity(concurrency);
    for _ in 0..concurrency {
        let handle = handle.clone();
        let host = host.clone();
        let cancel = worker_cancel.clone();
        workers.push(tokio::spawn(async move {
            loop {
                if cancel.is_cancelled() {
                    return Err(PluginError::cancelled());
                }
                let Some(slot) = handle.next_pending_slot() else {
                    return Ok(());
                };
                if let Err(err) = handle.ensure_slot(&host, slot, &cancel).await {
                    if err.code != "CANCELLED" {
                        cancel.cancel();
                    }
                    return Err(err);
                }
            }
        }));
    }

    let mut first_error = None;
    for worker in workers {
        match worker.await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if err.code != "CANCELLED" {
                    if first_error
                        .as_ref()
                        .is_none_or(|prev: &PluginError| prev.code == "CANCELLED")
                    {
                        first_error = Some(err);
                    }
                } else if first_error.is_none() {
                    first_error = Some(err);
                }
            }
            Err(_) => {
                if first_error.is_none() {
                    first_error = Some(PluginError::internal("离线分段下载任务中断"));
                }
            }
        }
    }
    let _ = handle.save_plan().await;
    if let Some(err) = first_error {
        return Err(err);
    }

    let (entries, final_total, done, total_segments) = {
        let state = handle.state.lock().unwrap();
        let mut entries = Vec::with_capacity(state.slots.len());
        for slot in &state.slots {
            let Some(file) = slot.file.clone() else {
                return Err(PluginError::new("NETWORK", "离线分段尚未全部下载完成"));
            };
            entries.push(file);
        }
        (
            entries,
            state.total_bytes,
            state.completed_media_slots,
            state.total_media_slots,
        )
    };
    host.downloads.update(&job.item.id, |job| {
        job.item.bytes = final_total;
        job.item.total_bytes = Some(final_total);
        job.item.completed_segments = Some(done);
        job.item.total_segments = Some(total_segments);
        job.archive = Some(entries);
        job.tracks = tracks;
    })?;
    Ok(())
}
