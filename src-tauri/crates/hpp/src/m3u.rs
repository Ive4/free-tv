use crate::{model, PluginError, Result};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{collections::{HashMap, HashSet}, sync::LazyLock};
use url::Url;

pub(crate) const KIND: &str = "m3u";
pub(crate) const LABEL: &str = "M3U 直播列表";
const CHANNEL_LIMIT: usize = 2_000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Channel {
    id: String,
    group_id: String,
    group_name: String,
    name: String,
    url: String,
    format: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    logo: Option<String>,
}

pub(crate) struct Playlist {
    channels: Vec<Channel>,
    skipped: usize,
}

fn trim(text: &str) -> &str {
    text.trim_start_matches(|ch: char| ch == '\u{feff}' || ch.is_whitespace())
}

#[cfg(test)]
#[test]
fn duplicate_epg_ids_keep_distinct_channel_identities_when_reordered() {
    let first = "#EXTINF:-1 tvg-id=\"shared\" group-title=\"News\",One\nhttps://example.com/one.m3u8";
    let second = "#EXTINF:-1 tvg-id=\"shared\" group-title=\"Sports\",Two\nhttps://example.com/two.m3u8";
    let one = parse(&format!("#EXTM3U\n{first}\n{second}"), "").unwrap();
    let two = parse(&format!("#EXTM3U\n{second}\n{first}"), "").unwrap();
    assert_ne!(one.channels[0].id, one.channels[1].id);
    assert_eq!(one.channels[0].id, two.channels[1].id);
    assert_eq!(one.channels[1].id, two.channels[0].id);
}

pub(crate) fn is_playlist(text: &str) -> bool {
    trim(text).lines().next().is_some_and(|line| {
        line.trim() == "#EXTM3U" || line.starts_with("#EXTM3U ")
    })
}

pub(crate) fn is_hls(text: &str) -> bool {
    trim(text).lines().any(|line| line.trim_start().starts_with("#EXT-X-"))
}

fn identity(value: &str) -> String {
    let hash = format!("{:x}", Sha256::digest(value.as_bytes()));
    hash[..32].into()
}

pub(crate) fn source_id(key: &str) -> String {
    format!("m3u.{}", identity(key))
}

fn attribute<'a>(attributes: &'a str, name: &str) -> Option<&'a str> {
    static ATTR: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)(?:^|\s)([\w-]+)="([^"]*)""#).unwrap()
    });
    ATTR.captures_iter(attributes)
        .find(|entry| entry[1].eq_ignore_ascii_case(name))
        .and_then(|entry| entry.get(2))
        .map(|value| value.as_str().trim())
        .filter(|value| !value.is_empty())
}

fn address(base: Option<&Url>, raw: &str) -> Option<Url> {
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(raw).ok().or_else(|| base?.join(raw).ok())?;
    model::url(url.as_str(), true, false).ok()?;
    Some(url)
}

pub(crate) fn parse(text: &str, base: &str) -> Result<Playlist> {
    if !is_playlist(text) {
        return Err(PluginError::invalid("M3U 列表缺少 #EXTM3U"));
    }
    if is_hls(text) {
        return Err(PluginError::new("UNSUPPORTED", "这是 HLS 播放清单，请在播放器打开"));
    }
    let base = Url::parse(base).ok().filter(|url| matches!(url.scheme(), "https" | "http"));
    let mut channels = Vec::new();
    let mut epg_ids = HashMap::new();
    let mut pending = None;
    let mut skipped = 0;
    let mut records = 0;
    for line in trim(text).lines().skip(1).map(str::trim) {
        if let Some(entry) = line.strip_prefix("#EXTINF:") {
            records += 1;
            if records > CHANNEL_LIMIT {
                return Err(PluginError::invalid("M3U 列表超过 2000 个频道"));
            }
            skipped += usize::from(pending.replace(entry).is_some());
        } else if !line.starts_with('#') && !line.is_empty() {
            let Some(entry) = pending.take() else { continue };
            let mut quoted = false;
            let Some(index) = entry.char_indices().find_map(|(index, ch)| {
                if ch == '"' { quoted = !quoted; }
                (ch == ',' && !quoted).then_some(index)
            }) else {
                skipped += 1;
                continue;
            };
            let (attrs, title) = (&entry[..index], entry[index + 1..].trim());
            let Some(url) = address(base.as_ref(), line).filter(|_| !title.is_empty()) else {
                skipped += 1;
                continue;
            };
            let group = attribute(attrs, "group-title").unwrap_or("其他");
            let epg_id = attribute(attrs, "tvg-id")
                .filter(|id| id.len() <= 256 && !id.chars().any(char::is_control));
            if let Some(id) = epg_id {
                *epg_ids.entry(id).or_insert(0) += 1;
            }
            channels.push((epg_id, Channel {
                id: identity(&format!("{group}\0{title}")),
                group_id: identity(group),
                group_name: group.chars().take(200).collect(),
                name: title.chars().take(200).collect(),
                format: if url.path().to_ascii_lowercase().ends_with(".m3u8") { "hls" } else { "progressive" },
                url: url.into(),
                logo: attribute(attrs, "tvg-logo").and_then(|raw| address(base.as_ref(), raw)).map(String::from),
            }));
        }
    }
    if channels.is_empty() {
        return Err(PluginError::invalid("M3U 中没有可用的 HTTP(S) 频道"));
    }
    let mut used_ids = HashSet::new();
    let channels = channels.into_iter().map(|(epg_id, mut channel)| {
        if let Some(id) = epg_id.filter(|id| epg_ids[id] == 1) {
            channel.id = id.to_owned();
        }
        if !used_ids.insert(channel.id.clone()) {
            return Err(PluginError::invalid(format!("M3U 列表包含重复的频道：{}", channel.name)));
        }
        Ok(channel)
    }).collect::<Result<Vec<_>>>()?;
    Ok(Playlist { channels, skipped: skipped + usize::from(pending.is_some()) })
}

impl Playlist {
    pub(crate) fn description(&self) -> String {
        if self.skipped == 0 {
            format!("{} 个频道", self.channels.len())
        } else {
            format!("{} 个频道，跳过 {} 项无效地址或条目", self.channels.len(), self.skipped)
        }
    }

    pub(crate) fn code(&self, id: &str, version: &str) -> String {
        let meta = json!({
            "id":id,"name":LABEL,"description":self.description(),
            "version":version,"protocol":1,"allowInsecureHttp":true
        });
        let channels = serde_json::to_string(&self.channels).unwrap();
        format!("export const meta = {meta};\nconst channels = {channels};\n{}", include_str!("m3u_content.js"))
    }

    pub(crate) fn channel_identities(&self) -> Vec<(String, String)> {
        self.channels
            .iter()
            .map(|c| (c.id.clone(), c.url.clone()))
            .collect()
    }
}

pub(crate) fn channels_from_code(code: &str) -> Option<Vec<(String, String)>> {
    let line = code.lines().nth(1)?;
    let raw = line.strip_prefix("const channels = ")?.strip_suffix(';')?;
    let items: Vec<serde_json::Value> = serde_json::from_str(raw).ok()?;
    Some(
        items
            .into_iter()
            .filter_map(|item| {
                Some((
                    item["id"].as_str()?.to_owned(),
                    item["url"].as_str()?.to_owned(),
                ))
            })
            .collect(),
    )
}
