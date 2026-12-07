use super::*;
use url::{Host, ParseError, Url};

pub(super) const FORMAT: &str = "freetv-collection";

#[derive(Deserialize)]
pub(super) struct CollectionManifest {
    pub(super) name: String,
    pub(super) sources: Vec<CollectionSource>,
}

#[derive(Deserialize)]
pub(super) struct CollectionSource {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) url: String,
    #[serde(default, deserialize_with = "deserialize_include")]
    pub(super) include: CollectionInclude,
}

#[derive(Default)]
pub(super) enum CollectionInclude {
    #[default]
    All,
    Ids(Vec<String>),
    Invalid,
}

fn deserialize_include<'de, D>(deserializer: D) -> std::result::Result<CollectionInclude, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    Ok(match serde_json::from_value::<Vec<String>>(value) {
        Ok(ids) if !ids.is_empty() => CollectionInclude::Ids(ids),
        _ => CollectionInclude::Invalid,
    })
}

pub(super) fn parse_collection(value: Value, byte_len: usize) -> Result<CollectionManifest> {
    if byte_len > 1024 * 1024 {
        return Err(PluginError::invalid("聚合清单超过 1 MiB"));
    }
    if value["version"].as_u64() != Some(1) {
        return Err(PluginError::invalid("聚合清单需要整数版本 1"));
    }
    let manifest: CollectionManifest = serde_json::from_value(value)
        .map_err(|error| PluginError::invalid(format!("聚合清单格式无效：{error}")))?;
    if manifest.sources.len() > 500 {
        return Err(PluginError::invalid("聚合清单超过 500 个来源"));
    }
    Ok(manifest)
}

pub(super) fn github_collection_url(location: &str) -> Option<String> {
    let url = Url::parse(location).ok()?;
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let mut segments = url
        .path()
        .strip_suffix('/')
        .unwrap_or(url.path())
        .strip_prefix('/')?
        .split('/');
    let (owner, repository) = (segments.next()?, segments.next()?);
    if segments.next().is_some()
        || repository.ends_with(".git")
        || [owner, repository].iter().any(|name| {
            name.is_empty()
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
        })
    {
        return None;
    }
    Some(format!(
        "https://raw.githubusercontent.com/{owner}/{repository}/HEAD/collection.json"
    ))
}

pub(super) fn collection_source_url(
    base: &str,
    reference: &str,
    allow_loopback_http: bool,
) -> Result<String> {
    let invalid = || PluginError::invalid("聚合来源需要有效的 HTTPS 地址");
    if reference.is_empty()
        || reference.trim() != reference
        || reference.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    let absolute = match Url::parse(reference) {
        Ok(url) => Some(url),
        Err(ParseError::RelativeUrlWithoutBase) => None,
        Err(_) => return Err(invalid()),
    };
    let url = match &absolute {
        Some(url) => url.clone(),
        None => Url::parse(base)
            .and_then(|url| url.join(reference))
            .map_err(|_| invalid())?,
    };
    let loopback = allow_loopback_http
        && match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
    let resolved = if absolute.is_some() {
        reference.into()
    } else {
        String::from(url)
    };
    model::url(&resolved, loopback, false).map_err(|_| invalid())?;
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_maps_github_home_without_mapping_file_links() {
        assert_eq!(
            github_collection_url("https://github.com/Ive4/free-tv-plugins/").as_deref(),
            Some("https://raw.githubusercontent.com/Ive4/free-tv-plugins/HEAD/collection.json")
        );
        assert!(github_collection_url(
            "https://github.com/Ive4/free-tv-plugins/blob/main/collection.json"
        )
        .is_none());
    }

    #[test]
    fn collection_resolves_https_sources() {
        let base = "https://lists.example/root/config";
        let external = "https://Other.example/feed?key=one";
        assert_eq!(
            collection_source_url(base, external, false).unwrap(),
            external
        );
        assert_eq!(
            collection_source_url(base, "sources/info", false).unwrap(),
            "https://lists.example/root/sources/info"
        );
        assert!(collection_source_url(base, "http://other.example/feed", false).is_err());
        assert!(collection_source_url(base, "http://other.example/feed", true).is_err());
        assert!(collection_source_url(base, "file:///tmp/feed", false).is_err());
        let loopback = "http://127.0.0.1/feed";
        assert!(collection_source_url(base, loopback, false).is_err());
        assert_eq!(
            collection_source_url(base, loopback, true).unwrap(),
            loopback
        );
    }
}
