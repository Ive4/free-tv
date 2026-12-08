use super::*;
use crate::media::{offline_mpd, parse_hls, rewrite_hls, ArchiveFile};
use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, Response},
};
use futures_util::StreamExt;
use tokio::{fs::File, io::AsyncWriteExt};

const LIMIT: usize = 20_000;
const MANIFEST_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone)]
struct Resource {
    address: Option<String>,
    format: &'static str,
}

struct Plan {
    resources: Vec<Resource>,
    slots: HashMap<String, usize>,
}

impl Plan {
    fn add(&mut self, address: &str, format: &'static str) -> Result<String> {
        if let Some(slot) = self.slots.get(address) {
            return Ok(slot.to_string());
        }
        let slot = self.resources.len();
        if slot >= LIMIT {
            return Err(PluginError::invalid("离线媒体的资源数量超限"));
        }
        self.resources.push(Resource {
            address: Some(address.into()),
            format,
        });
        self.slots.insert(address.into(), slot);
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

fn hls_variant(text: &str) -> Result<String> {
    let lines = text.lines().collect::<Vec<_>>();
    let selection = lines
        .iter()
        .position(|line| line.starts_with("#EXT-X-STREAM-INF:"));
    let Some(selection) = selection else {
        if !lines.iter().any(|line| line.trim() == "#EXT-X-ENDLIST") {
            return Err(PluginError::new(
                "UNSUPPORTED",
                "只有有结尾的 HLS 点播可离线保存",
            ));
        }
        return Ok(text.to_owned());
    };
    let variant = lines[selection];
    let uri = lines
        .get(selection + 1)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .ok_or_else(|| PluginError::invalid("HLS 主清单缺少变体地址"))?;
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

async fn copy_resource(
    mut file: File,
    response: Response<Body>,
    cancel: &CancellationToken,
) -> Result<ArchiveFile> {
    let mime = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();
    let expected = response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
    let mut stream = response.into_body().into_data_stream();
    let mut length = 0;
    loop {
        let chunk = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(PluginError::cancelled()),
            result = stream.next() => result.transpose().map_err(|_| PluginError::new("NETWORK", "离线分段读取中断"))?,
        };
        let Some(chunk) = chunk else { break };
        file.write_all(&chunk).await?;
        length += chunk.len() as u64;
    }
    if length == 0 || expected.is_some_and(|expected| expected != length) {
        return Err(PluginError::new("NETWORK", "离线分段长度不一致"));
    }
    file.sync_data().await?;
    Ok(ArchiveFile { length, mime })
}

pub(super) async fn transfer(
    host: &Arc<PluginManager>,
    job: &Job,
    media: &DownloadMedia,
    cancel: &CancellationToken,
) -> Result<()> {
    let format = match job.item.format.as_str() {
        "hls" => "hls",
        "dash" => "dash",
        _ => return Err(PluginError::invalid("离线清单格式无效")),
    };
    let path = host.downloads.archive(&job.item.id);
    match tokio::fs::remove_dir_all(&path).await {
        Ok(()) => (),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    tokio::fs::create_dir_all(&path).await?;
    host.downloads.update(&job.item.id, |job| {
        job.archive = None;
        job.item.bytes = 0;
        job.item.total_bytes = None;
    })?;
    let mut plan = Plan {
        resources: vec![Resource {
            address: None,
            format,
        }],
        slots: HashMap::new(),
    };
    let mut entries = vec![];
    let mut total = 0;
    let mut tracks = media.tracks.clone();
    while let Some(resource) = plan.resources.get(entries.len()).cloned() {
        let response = media
            .request_resource(host, resource.address.as_deref(), HeaderMap::new())
            .await?;
        if !response.status().is_success() {
            return Err(http::status_error(response.status()));
        }
        let mut file = File::create(path.join(entries.len().to_string())).await?;
        let entry = if matches!(resource.format, "hls" | "dash") {
            let bytes = tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(PluginError::cancelled()),
                bytes = to_bytes(response.into_body(), MANIFEST_BYTES) =>
                    bytes.map_err(|_| PluginError::new("NETWORK", "离线清单读取失败"))?,
            };
            let (rewritten, mime) = if resource.format == "hls" {
                let text = hls_variant(parse_hls(&bytes)?)?;
                let rewritten = rewrite_hls(&text, |address, kind| {
                    plan.add(address, if kind == "playlist" { "hls" } else { "bytes" })
                })?;
                (rewritten.into_bytes(), "application/vnd.apple.mpegurl")
            } else {
                (
                    offline_mpd(&bytes, |address| {
                        Ok(format!("./{}", plan.add(address, "bytes")?))
                    })?,
                    "application/dash+xml",
                )
            };
            file.write_all(&rewritten).await?;
            file.sync_data().await?;
            ArchiveFile {
                length: rewritten.len() as u64,
                mime: mime.into(),
            }
        } else {
            copy_resource(file, response, cancel).await?
        };
        if entries.is_empty() {
            for field in ["subtitles", "audioTracks"] {
                if let Some(items) = tracks.get_mut(field).and_then(Value::as_array_mut) {
                    for track in items {
                        let format = if track["format"] == "hls" {
                            "hls"
                        } else {
                            "bytes"
                        };
                        let slot = plan.add(track["url"].as_str().unwrap(), format)?;
                        track["url"] = json!(slot);
                    }
                }
            }
        }
        total += entry.length;
        entries.push(entry);
        host.downloads
            .update(&job.item.id, |job| job.item.bytes = total)?;
    }
    if entries.len() < 2 {
        return Err(PluginError::invalid("离线清单没有引用媒体数据"));
    }
    host.downloads.update(&job.item.id, |job| {
        job.item.total_bytes = Some(total);
        job.archive = Some(entries);
        job.tracks = tracks;
    })?;
    Ok(())
}
