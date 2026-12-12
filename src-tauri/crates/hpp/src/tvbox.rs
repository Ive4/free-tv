use crate::{network_policy, PluginError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use url::Url;

#[derive(Clone, Copy)]
pub(crate) enum Origin {
    Feed,
    Spider,
}

impl Origin {
    pub(crate) fn from_kind(kind: &str) -> Option<Self> {
        match kind {
            "tvbox" => Some(Self::Feed),
            "tvbox-js" => Some(Self::Spider),
            _ => None,
        }
    }

    pub(crate) fn kind(self) -> &'static str {
        match self {
            Self::Feed => "tvbox",
            Self::Spider => "tvbox-js",
        }
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Site {
    pub api: String,
    xml: bool,
    searchable: bool,
    #[serde(rename = "needsResolver")]
    needs_resolver: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    spider: Option<Spider>,
}

#[derive(Deserialize, Serialize)]
struct Spider {
    key: String,
    ext: Value,
    flags: Vec<String>,
}

fn resolve_url(reference: &str, base: &str) -> Option<Url> {
    if reference.len() > 8192 || reference.chars().any(char::is_control) {
        return None;
    }
    let url = Url::parse(reference).ok().or_else(|| {
        Url::parse(base)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))?
            .join(reference)
            .ok()
    })?;
    network_policy::parse_target_with_mode(url.as_str(), false).ok()
}

impl Site {
    pub(crate) fn from_code(code: &str) -> Result<Self> {
        code.lines()
            .nth(1)
            .and_then(|line| line.strip_prefix("const site = "))
            .and_then(|line| line.strip_suffix(';'))
            .and_then(|site| serde_json::from_str(site).ok())
            .ok_or_else(|| PluginError::invalid("本地 TVBox 来源配置损坏，请重新导入"))
    }

    pub(crate) fn parse(entry: &Value, base: &str, flags: &Value) -> Result<Self> {
        let kind = &entry["type"];
        let kind = kind
            .as_i64()
            .or_else(|| kind.as_str()?.parse().ok())
            .ok_or_else(|| PluginError::invalid("TVBox 来源缺少有效的 type"))?;
        if !matches!(kind, 0 | 1 | 3) {
            return Err(PluginError::new(
                "UNSUPPORTED",
                format!("TVBox type {kind} 暂不支持"),
            ));
        }
        let reference = entry["api"]
            .as_str()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| PluginError::invalid("TVBox 来源缺少有效的 api 地址"))?;
        let url = resolve_url(reference, base);
        let spider = if kind == 3 {
            if reference.starts_with("csp_")
                || !url.as_ref().is_some_and(|url| {
                    let path = url.path().to_ascii_lowercase();
                    path.ends_with(".js") || path.ends_with(".mjs")
                })
            {
                return Err(PluginError::new(
                    "UNSUPPORTED",
                    "TVBox Spider 需要 HTTP(S) 的 .js 或 .mjs 脚本",
                ));
            }
            let mut ext = entry["ext"].clone();
            if let Some(path) = ext.as_str() {
                let extension = path.split(['?', '#']).next().unwrap_or_default();
                let is_url = ["http://", "https://", "./", "../", "/"]
                    .iter()
                    .any(|prefix| path.starts_with(prefix));
                if is_url
                    || (!path.contains(char::is_whitespace)
                        && [".js", ".mjs", ".json"]
                            .iter()
                            .any(|suffix| extension.ends_with(suffix)))
                {
                    ext = json!(resolve_url(path, base)
                        .ok_or_else(|| PluginError::invalid(
                            "TVBox Spider ext 需要有效的 HTTP(S) 地址"
                        ))?
                        .as_str());
                }
            }
            Some(Spider {
                key: entry["key"].as_str().unwrap().into(),
                ext,
                flags: flags
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect(),
            })
        } else {
            None
        };
        let api = url
            .ok_or_else(|| PluginError::invalid("TVBox 来源需要有效的 HTTP(S) 接口地址"))?
            .to_string();
        let searchable = &entry["searchable"];
        Ok(Self {
            api,
            xml: kind == 0,
            searchable: !matches!(searchable, Value::Bool(false))
                && searchable.as_i64() != Some(0)
                && searchable.as_str() != Some("0"),
            needs_resolver: entry["playUrl"]
                .as_str()
                .is_some_and(|value| !value.trim().is_empty()),
            spider,
        })
    }

    pub(crate) fn origin(&self) -> Origin {
        if self.spider.is_some() {
            Origin::Spider
        } else {
            Origin::Feed
        }
    }

    pub(crate) fn description(&self) -> &'static str {
        if self.spider.is_some() {
            "TVBox JS Spider"
        } else if self.xml {
            "TVBox XML 点播源"
        } else {
            "TVBox JSON 点播源"
        }
    }

    pub(crate) fn code(&self, id: &str, name: &str, version: &str) -> String {
        let meta = json!({
            "id": id, "name": name, "version": version, "protocol": 1,
            "description": self.description(), "allowInsecureHttp": true,
        });
        let site = json!(self);
        let spider = self.spider.as_ref().map_or("", |_| {
            concat!(
                include_str!("tvbox/spider.js"),
                "\n",
                include_str!("tvbox/host.js")
            )
        });
        format!(
            "export const meta = {meta};\nconst site = {site};\n{}\n{spider}",
            include_str!("tvbox.js")
        )
    }

    pub(crate) fn duplicate_match_tier(&self, other: &Self, new_name: &str, old_name: &str) -> u8 {
        match (&self.spider, &other.spider) {
            (Some(s), Some(os)) => {
                if s.key == os.key && s.ext == os.ext {
                    2
                } else if s.key == os.key && (self.api == other.api || old_name == new_name) {
                    1
                } else {
                    0
                }
            }
            (None, None) => {
                if self.xml == other.xml && self.api == other.api {
                    2
                } else {
                    0
                }
            }
            _ => 0,
        }
    }
}

pub(crate) fn source_id(location: &str, key: &str) -> String {
    let hash = Sha256::digest(format!("{location}\0{key}"));
    format!("tvbox.{:x}", hash)[..64].to_owned()
}

#[derive(Deserialize)]
struct Rss {
    #[serde(rename = "class")]
    categories: Option<Categories>,
    list: Option<VideoList>,
}

#[derive(Deserialize)]
struct Categories {
    #[serde(default, rename = "ty")]
    entries: Vec<Category>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Category {
    #[serde(rename(deserialize = "@id", serialize = "type_id"))]
    id: String,
    #[serde(rename(deserialize = "$text", serialize = "type_name"))]
    label: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct VideoList {
    #[serde(rename = "@pagecount")]
    page_count: String,
    #[serde(rename = "@recordcount")]
    total: String,
    #[serde(rename = "video")]
    videos: Vec<Video>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Video {
    #[serde(rename(deserialize = "id", serialize = "vod_id"))]
    id: String,
    #[serde(rename(deserialize = "name", serialize = "vod_name"))]
    name: String,
    #[serde(rename(deserialize = "pic", serialize = "vod_pic"))]
    pic: String,
    #[serde(rename(deserialize = "des", serialize = "vod_content"))]
    description: String,
    #[serde(rename(deserialize = "note", serialize = "vod_remarks"))]
    remarks: String,
    #[serde(rename(deserialize = "year", serialize = "vod_year"))]
    year: String,
    #[serde(rename(deserialize = "type", serialize = "type_name"))]
    type_name: String,
    #[serde(rename(deserialize = "dl", serialize = "lines"))]
    downloads: DownloadList,
}

#[derive(Default, Deserialize, Serialize)]
struct DownloadList {
    #[serde(default, rename(deserialize = "dd", serialize = "entries"))]
    entries: Vec<Download>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Download {
    #[serde(rename(deserialize = "@flag", serialize = "flag"))]
    flag: String,
    #[serde(rename(deserialize = "$text", serialize = "episodes"))]
    episodes: String,
}

pub(crate) fn decode_xml(xml: &str) -> std::result::Result<String, String> {
    let feed: Rss = quick_xml::de::from_str(xml).map_err(|error| error.to_string())?;
    if feed.categories.is_none() && feed.list.is_none() {
        return Err("TVBox XML 缺少 class 和 list".into());
    }
    let list = feed.list.unwrap_or_default();
    Ok(json!({
        "class": feed.categories.map(|c| c.entries).unwrap_or_default(),
        "list": list.videos,
        "pagecount": list.page_count,
        "total": list.total,
    })
    .to_string())
}
