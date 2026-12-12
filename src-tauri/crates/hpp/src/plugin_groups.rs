use super::{IndexEntry, PluginManager};
use crate::{PluginError, Result};
use url::Url;

fn normalize_group_location(location: &str) -> String {
    match Url::parse(location) {
        Ok(mut url) if matches!(url.scheme(), "http" | "https") => {
            url.set_fragment(None);
            url.into()
        }
        _ => location.to_owned(),
    }
}

impl IndexEntry {
    pub(super) fn effective_enabled(&self) -> bool {
        self.enabled && !self.group_disabled
    }

    pub(super) fn group_key(&self) -> Option<(String, String)> {
        let origin = self.origin.as_ref()?;
        if let Some(collection) = origin.collection.as_ref() {
            return Some(("collection".into(), normalize_group_location(collection)));
        }
        let manifest = origin.manifest.as_ref()?;
        let kind = match origin.kind.as_str() {
            crate::kazumi::KIND => "kazumi",
            crate::miru::KIND => "miru",
            kind if crate::tvbox::Origin::from_kind(kind).is_some() => "tvbox",
            _ => "hpp",
        };
        Some((kind.into(), normalize_group_location(manifest)))
    }
}

impl PluginManager {
    pub(super) async fn group_disabled(&self, group: &(String, String)) -> bool {
        for plugin in self.plugins.read().await.values() {
            let plugin = plugin.lock().await;
            if plugin.entry.group_disabled && plugin.entry.group_key().as_ref() == Some(group) {
                return true;
            }
        }
        false
    }

    pub async fn set_group_enabled(&self, id: &str, enabled: bool) -> Result<()> {
        let _playback = self.playback_gate.write().await;
        let _mutation = self.mutation.lock().await;
        let group = self
            .get(id)
            .await?
            .lock()
            .await
            .entry
            .group_key()
            .ok_or_else(|| PluginError::invalid("插件不属于列表分组"))?;
        let disabled = !enabled;
        let mut entries = self.index_entries().await;
        entries.retain(|_, entry| {
            if entry.group_disabled == disabled || entry.group_key().as_ref() != Some(&group) {
                return false;
            }
            entry.group_disabled = disabled;
            true
        });
        self.commit_entries(entries).await
    }
}
