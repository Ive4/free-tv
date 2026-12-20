//! Export completed offline downloads into a single playable media file.
use super::{Downloads, State};
use crate::{media::dash, native, PluginError, Result};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

const COPY_BUF: usize = 256 * 1024;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSpec {
    pub file_name: String,
    pub extension: String,
    pub format: String,
}

#[derive(Clone)]
enum HlsKey {
    Aes128 { key: Vec<u8>, explicit_iv: Option<[u8; 16]> },
}

fn sanitize_filename(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|ch| {
            if matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || ch.is_control() {
                '_'
            } else {
                ch
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "video".into()
    } else {
        trimmed.chars().take(120).collect()
    }
}

fn hls_attr<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    static FIELD: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r#"(?:^|,)\s*([A-Z0-9-]+)=(?:"([^"]*)"|([^,]*))"#).unwrap()
    });
    let (_, fields) = line.split_once(':')?;
    FIELD.captures_iter(fields).find_map(|field| {
        (field.get(1)?.as_str() == name)
            .then(|| field.get(2).or_else(|| field.get(3)).unwrap().as_str())
    })
}

fn parse_hex_iv(raw: &str) -> Result<[u8; 16]> {
    let hex = raw
        .strip_prefix("0x")
        .or_else(|| raw.strip_prefix("0X"))
        .ok_or_else(|| PluginError::invalid("HLS AES-128 IV 格式无效"))?;
    if hex.len() > 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(PluginError::invalid("HLS AES-128 IV 长度或字符无效"));
    }
    let padded = format!("{hex:0>32}");
    let mut iv = [0u8; 16];
    for (idx, chunk) in padded.as_bytes().chunks_exact(2).enumerate() {
        let s = std::str::from_utf8(chunk).unwrap();
        iv[idx] = u8::from_str_radix(s, 16)
            .map_err(|_| PluginError::invalid("HLS AES-128 IV 解析失败"))?;
    }
    Ok(iv)
}

fn parse_byterange(raw: &str) -> Result<(u64, Option<u64>)> {
    let (len_str, offset_str) = match raw.split_once('@') {
        Some((l, o)) => (l, Some(o)),
        None => (raw, None),
    };
    let len = len_str
        .parse::<u64>()
        .map_err(|_| PluginError::invalid("HLS BYTERANGE 长度无效"))?;
    let offset = offset_str
        .map(|o| {
            o.parse::<u64>()
                .map_err(|_| PluginError::invalid("HLS BYTERANGE 偏移无效"))
        })
        .transpose()?;
    Ok((len, offset))
}

fn resolve_hls_media_playlist(archive_dir: &Path, slot: &str, depth: u8) -> Result<String> {
    if depth > 4 {
        return Err(PluginError::invalid("HLS 清单嵌套层级过深"));
    }
    let text = fs::read_to_string(archive_dir.join(slot))
        .map_err(|_| PluginError::invalid("无法读取离线 HLS 清单"))?;
    let lines = text.lines().collect::<Vec<_>>();
    for (idx, line) in lines.iter().enumerate() {
        if line.starts_with("#EXT-X-STREAM-INF:") {
            if let Some(next) = lines
                .get(idx + 1)
                .map(|l| l.trim())
                .filter(|l| !l.is_empty() && !l.starts_with('#'))
            {
                return resolve_hls_media_playlist(archive_dir, next, depth + 1);
            }
        }
    }
    Ok(text)
}

fn inspect_hls_export(archive_dir: &Path) -> Result<&'static str> {
    let text = resolve_hls_media_playlist(archive_dir, "0", 0)?;
    let mut is_fmp4 = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("#EXT-X-MAP:") {
            is_fmp4 = true;
        } else if trimmed.starts_with("#EXT-X-KEY:") {
            let method = hls_attr(trimmed, "METHOD").unwrap_or("NONE");
            if !matches!(method, "NONE" | "AES-128") {
                return Err(PluginError::new(
                    "UNSUPPORTED",
                    format!("暂不支持导出 {method} 加密的 HLS 视频"),
                ));
            }
        }
    }
    Ok(if is_fmp4 { "mp4" } else { "ts" })
}

fn read_slot_slice(
    path: &Path,
    range: Option<(u64, Option<u64>)>,
    last_offsets: &mut HashMap<String, u64>,
    slot: &str,
) -> Result<Vec<u8>> {
    let mut file = File::open(path)?;
    if let Some((len, explicit_offset)) = range {
        let start = explicit_offset.unwrap_or_else(|| *last_offsets.get(slot).unwrap_or(&0));
        file.seek(SeekFrom::Start(start))?;
        let mut buf = vec![0u8; len as usize];
        file.read_exact(&mut buf)?;
        last_offsets.insert(slot.to_owned(), start.saturating_add(len));
        Ok(buf)
    } else {
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)?;
        Ok(buf)
    }
}

fn export_hls(archive_dir: &Path, writer: &mut dyn Write) -> Result<u64> {
    let text = resolve_hls_media_playlist(archive_dir, "0", 0)?;
    let mut seq = 0u64;
    let mut key: Option<HlsKey> = None;
    let mut pending_range: Option<(u64, Option<u64>)> = None;
    let mut last_offsets: HashMap<String, u64> = HashMap::new();
    let mut total_written = 0u64;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            seq = rest.trim().parse::<u64>().unwrap_or(0);
        } else if trimmed.starts_with("#EXT-X-KEY:") {
            let method = hls_attr(trimmed, "METHOD").unwrap_or("NONE");
            match method {
                "NONE" => key = None,
                "AES-128" => {
                    let uri = hls_attr(trimmed, "URI")
                        .ok_or_else(|| PluginError::invalid("HLS AES-128 密钥缺少 URI"))?;
                    let key_bytes = fs::read(archive_dir.join(uri))?;
                    let explicit_iv = hls_attr(trimmed, "IV").map(parse_hex_iv).transpose()?;
                    key = Some(HlsKey::Aes128 {
                        key: key_bytes,
                        explicit_iv,
                    });
                }
                other => {
                    return Err(PluginError::new(
                        "UNSUPPORTED",
                        format!("暂不支持导出 {other} 加密的 HLS 视频"),
                    ));
                }
            }
        } else if trimmed.starts_with("#EXT-X-MAP:") {
            let uri = hls_attr(trimmed, "URI")
                .ok_or_else(|| PluginError::invalid("HLS MAP 缺少 URI"))?;
            let range = hls_attr(trimmed, "BYTERANGE").map(parse_byterange).transpose()?;
            let bytes = read_slot_slice(&archive_dir.join(uri), range, &mut last_offsets, uri)?;
            writer.write_all(&bytes)?;
            total_written = total_written.saturating_add(bytes.len() as u64);
        } else if let Some(rest) = trimmed.strip_prefix("#EXT-X-BYTERANGE:") {
            pending_range = Some(parse_byterange(rest.trim())?);
        } else if trimmed.starts_with('#') {
            continue;
        } else {
            let range = pending_range.take();
            let mut bytes =
                read_slot_slice(&archive_dir.join(trimmed), range, &mut last_offsets, trimmed)?;
            if let Some(HlsKey::Aes128 {
                key: ref key_bytes,
                explicit_iv,
            }) = key
            {
                let iv = explicit_iv.unwrap_or_else(|| {
                    let mut buf = [0u8; 16];
                    buf[8..16].copy_from_slice(&seq.to_be_bytes());
                    buf
                });
                bytes = native::aes_transform(
                    &json!({"mode": "cbc", "padding": "pkcs7"}),
                    key_bytes.clone(),
                    iv.to_vec(),
                    bytes,
                    vec![],
                    false,
                )?;
            }
            writer.write_all(&bytes)?;
            total_written = total_written.saturating_add(bytes.len() as u64);
            seq = seq.wrapping_add(1);
        }
    }
    writer.flush()?;
    Ok(total_written)
}

fn export_dash(archive_dir: &Path, writer: &mut dyn Write) -> Result<u64> {
    let bytes = fs::read(archive_dir.join("0"))?;
    let slots = dash::extract_single_track_segments(&bytes)?;
    let mut total_written = 0u64;
    let mut buf = vec![0u8; COPY_BUF];
    for slot in slots {
        let mut file = File::open(archive_dir.join(slot.to_string()))?;
        loop {
            let read = file.read(&mut buf)?;
            if read == 0 {
                break;
            }
            writer.write_all(&buf[..read])?;
            total_written = total_written.saturating_add(read as u64);
        }
    }
    writer.flush()?;
    Ok(total_written)
}

fn copy_payload(path: PathBuf, writer: &mut dyn Write) -> Result<u64> {
    let mut file = File::open(path)?;
    let mut buf = vec![0u8; COPY_BUF];
    let mut total = 0u64;
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        writer.write_all(&buf[..read])?;
        total = total.saturating_add(read as u64);
    }
    writer.flush()?;
    Ok(total)
}

impl Downloads {
    pub(crate) fn can_export_job(&self, job: &super::Job) -> bool {
        if job.item.state != State::Complete {
            return false;
        }
        match job.item.format.as_str() {
            "hls" => inspect_hls_export(&self.archive(&job.item.id)).is_ok(),
            "dash" => fs::read(self.archive(&job.item.id).join("0"))
                .ok()
                .is_some_and(|bytes| dash::extract_single_track_segments(&bytes).is_ok()),
            "" => false,
            _ => true,
        }
    }

    pub(crate) fn export_spec(&self, id: &str) -> Result<ExportSpec> {
        let job = self.get(id)?;
        if job.item.state != State::Complete {
            return Err(PluginError::new("INTERACTION_REQUIRED", "下载完成后才能导出"));
        }
        let extension = match job.item.format.as_str() {
            "hls" => inspect_hls_export(&self.archive(id))?.to_owned(),
            "dash" => {
                let bytes = fs::read(self.archive(id).join("0"))?;
                dash::extract_single_track_segments(&bytes)?;
                "mp4".to_owned()
            }
            _ => Path::new(&job.name)
                .extension()
                .and_then(|ext| ext.to_str())
                .filter(|ext| !ext.is_empty())
                .map(|ext| ext.to_ascii_lowercase())
                .unwrap_or_else(|| "mp4".to_owned()),
        };
        let base = if let Some(label) = job.item.episode_label.as_deref().filter(|s| !s.trim().is_empty()) {
            format!("{}_{}", job.item.title, label)
        } else {
            job.item.title.clone()
        };
        Ok(ExportSpec {
            file_name: format!("{}.{}", sanitize_filename(&base), extension),
            extension,
            format: job.item.format,
        })
    }

    pub(crate) fn export_to_writer(&self, id: &str, writer: &mut dyn Write) -> Result<u64> {
        let job = self.get(id)?;
        if job.item.state != State::Complete {
            return Err(PluginError::new("INTERACTION_REQUIRED", "下载完成后才能导出"));
        }
        match job.item.format.as_str() {
            "hls" => export_hls(&self.archive(id), writer),
            "dash" => export_dash(&self.archive(id), writer),
            _ => copy_payload(self.payload(id), writer),
        }
    }
}

impl crate::PluginManager {
    pub fn download_export_spec(&self, id: &str) -> Result<ExportSpec> {
        self.downloads.export_spec(id)
    }

    pub fn export_download_to_writer(&self, id: &str, writer: &mut dyn Write) -> Result<u64> {
        self.downloads.export_to_writer(id, writer)
    }
}
