use crate::{model, network_policy, PluginError, Result};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

pub(crate) const KIND: &str = "miru";
pub(crate) const LABEL: &str = "Miru 扩展";
const HEADER: &str = "// ==MiruExtension==";
const HEADER_END: &str = "// ==/MiruExtension==";

pub(crate) fn has_header(source: &str) -> bool {
    source
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        == Some(HEADER)
}

pub(crate) fn looks_like_index(value: &Value) -> bool {
    value.as_array().is_some_and(|entries| {
        entries.iter().any(|entry| {
            entry["package"].is_string()
                && entry["version"].is_string()
                && entry["type"].is_string()
                && entry["url"].is_string()
        })
    })
}

pub(crate) fn identity(entry: &Value) -> Result<(&str, String, &str)> {
    let package = entry["package"]
        .as_str()
        .filter(|name| {
            !name.is_empty()
                && name.len() <= 256
                && name.as_bytes()[0].is_ascii_alphanumeric()
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                && !name.ends_with('.')
        })
        .ok_or_else(|| PluginError::invalid("Miru 扩展缺少有效的 package"))?;
    let version = entry["version"]
        .as_str()
        .ok_or_else(|| PluginError::invalid("Miru 扩展缺少 version"))?;
    let version = version.strip_prefix(['v', 'V']).unwrap_or(version);
    model::version(version)?;
    let name = entry["name"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
        .ok_or_else(|| PluginError::invalid("Miru 扩展缺少有效的 name"))?;
    match entry["type"].as_str() {
        Some("bangumi") => Ok((package, version.into(), name)),
        Some("manga" | "fikushon") => Err(PluginError::new(
            "UNSUPPORTED",
            "FreeTV 支持 Miru 影视扩展，漫画与小说扩展需要阅读器",
        )),
        _ => Err(PluginError::invalid("Miru 扩展的 type 无效")),
    }
}

pub(crate) fn source_id(package: &str) -> String {
    if package.len() <= 59
        && !package.starts_with("hash.")
        && !package.bytes().any(|c| c.is_ascii_uppercase())
    {
        format!("miru.{package}")
    } else {
        let hash = format!("{:x}", Sha256::digest(package));
        format!("miru.hash.{}", &hash[..54])
    }
}

pub(crate) fn script_reference(entry: &Value) -> Result<String> {
    let reference = entry["url"]
        .as_str()
        .filter(|url| !url.trim().is_empty())
        .ok_or_else(|| PluginError::invalid("Miru 索引条目缺少 url"))?;
    // The Miru repository index stores basenames for files under repo/.
    // Accept explicit relative paths and absolute HTTP(S) references too.
    if reference.contains(['/', '\\', ':']) {
        Ok(reference.into())
    } else {
        Ok(format!("repo/{reference}"))
    }
}

pub(crate) fn metadata(source: &str) -> Result<(model::Meta, Value)> {
    let mut entries = Map::new();
    let mut lines = source.trim_start_matches('\u{feff}').lines().map(str::trim);
    for line in lines.by_ref() {
        if line == HEADER {
            break;
        }
    }
    loop {
        let line = lines
            .next()
            .ok_or_else(|| PluginError::invalid("Miru 扩展的元信息缺少结束标记"))?;
        if line == HEADER_END {
            break;
        }
        let Some(field) = line
            .strip_prefix("//")
            .map(str::trim_start)
            .and_then(|s| s.strip_prefix('@'))
        else {
            continue;
        };
        let Some((key, value)) = field.split_once(char::is_whitespace) else {
            continue;
        };
        if entries
            .insert(key.into(), Value::String(value.trim().into()))
            .is_some()
        {
            return Err(PluginError::invalid(format!("Miru 扩展包含重复的 @{key}")));
        }
    }
    let entry = Value::Object(entries);
    let (package, version, name) = identity(&entry)?;
    let website = entry["webSite"].as_str().unwrap_or_default();
    network_policy::parse_target_with_mode(website, false)
        .map_err(|_| PluginError::invalid("Miru 扩展需要有效的 HTTP(S) @webSite"))?;
    let meta = model::Meta::parse(json!({
        "id": source_id(package),
        "name": name.chars().take(60).collect::<String>(),
        "version": version,
        "protocol": 1,
        "author": entry["author"].as_str().unwrap_or_default(),
        "description": entry["description"].as_str().unwrap_or_default().chars().take(500).collect::<String>(),
        "homepage": website,
        "allowInsecureHttp": true,
        "mature": entry["nsfw"] == "true"
    }))?;
    Ok((
        meta,
        json!({"name": name, "package": package, "webSite": website}),
    ))
}
