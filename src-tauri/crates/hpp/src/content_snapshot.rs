use super::*;
use crate::disk_cache::{Entry, Kind, Metadata, Ticket};
use tokio_util::sync::CancellationToken;

pub(crate) struct ContentTicket {
    ticket: Ticket,
    method: String,
    revision: String,
    private_requests: u64,
    proxy_generation: u64,
    proxy_fingerprint: String,
}

fn snapshot_ttl_ms(method: &str) -> u64 {
    match method {
        "catalog.getCategories" | "catalog.getFilters" => 30 * 60_000,
        "search.trending" | "search.getFilters" => 15 * 60_000,
        "media.getDetail" | "media.listEpisodes" => 10 * 60_000,
        "search.search" | "catalog.list" | "home.getSections" | "home.listSection" | "feed.list" => 5 * 60_000,
        _ => 0,
    }
}

impl PluginManager {
    fn public_catalog(&self, plugin: &Installed) -> bool {
        plugin.entry.effective_enabled()
            && !plugin.retired
            && plugin.source_error.is_none()
            && plugin.network.public_catalog()
            && self.methods(plugin).is_some_and(|methods| {
                !methods.iter().any(|method| method.starts_with("auth."))
            })
    }

    pub(crate) async fn content_ticket(
        &self,
        id: &str,
        method: &str,
        args: &Value,
    ) -> Option<ContentTicket> {
        if !matches!(
            method,
            "media.getDetail"
                | "media.listEpisodes"
                | "catalog.getCategories"
                | "catalog.getFilters"
                | "catalog.list"
                | "home.getSections"
                | "home.listSection"
                | "feed.list"
                | "search.search"
                | "search.trending"
                | "search.getFilters"
        ) {
            return None;
        }
        if method == "search.search" && !args.get("cursor").is_none_or(Value::is_null) {
            return None;
        }
        let proxy_generation = crate::proxy::generation();
        let plugin = self.get(id).await.ok()?;
        let (scope, revision, private_requests, proxy_fingerprint) = {
            let plugin = plugin.lock().await;
            if !self.public_catalog(&plugin) {
                return None;
            }
            let proxy_fingerprint = plugin.network.proxy_fingerprint();
            (
                json!([
                    plugin.code_digest,
                    plugin.entry.endpoint,
                    plugin.entry.site_override,
                    plugin.entry.settings,
                    plugin.entry.image_rules,
                    plugin.network.strict(),
                    plugin.network.snapshot_proxy_key()
                ]),
                plugin.revision.clone(),
                plugin.network.private_requests(),
                proxy_fingerprint,
            )
        };
        let key = json!([scope, method, args]);
        let ticket = self
            .disk_cache
            .start(Kind::Content, id, key, &CancellationToken::new())
            .await
            .ok()??;
        Some(ContentTicket {
            ticket,
            method: method.into(),
            revision,
            private_requests,
            proxy_generation,
            proxy_fingerprint,
        })
    }

    async fn read_snapshot(&self, id: &str, method: &str, args: &Value) -> Option<(Value, bool)> {
        let snapshot = self.content_ticket(id, method, args).await?;
        if !self.content_current(id, &snapshot, false).await {
            return None;
        }
        let entry = snapshot.ticket.entry.as_ref()?;
        let value = serde_json::from_slice::<Value>(&entry.body).ok()?;
        Some((value, entry.meta.fresh()))
    }

    pub(crate) async fn content_snapshot(&self, id: &str, method: &str, args: &Value) -> Value {
        self.read_snapshot(id, method, args)
            .await
            .map_or(Value::Null, |(value, _)| value)
    }

    pub(crate) async fn content_snapshot_with_meta(&self, id: &str, method: &str, args: &Value) -> Value {
        self.read_snapshot(id, method, args)
            .await
            .map_or(Value::Null, |(value, fresh)| json!({ "value": value, "fresh": fresh }))
    }

    pub(crate) async fn save_content_snapshot(
        &self,
        snapshot: ContentTicket,
        id: &str,
        mut result: Value,
    ) {
        if !self
            .content_current(id, &snapshot, true)
            .await
            || contains_private_reference(&result)
        {
            return;
        }
        sanitize(&mut result);
        if let Ok(body) = serde_json::to_vec(&result) {
            if body.len() <= 512 * 1024 {
                snapshot.ticket
                    .finish(Some(Entry {
                        meta: Metadata::snapshot_with_ttl(snapshot_ttl_ms(&snapshot.method)),
                        body,
                    }))
                    .await;
            }
        }
    }

    async fn content_current(
        &self,
        id: &str,
        snapshot: &ContentTicket,
        writing: bool,
    ) -> bool {
        let Ok(plugin) = self.get(id).await else {
            return false;
        };
        let plugin = plugin.lock().await;
        plugin.revision == snapshot.revision
            && crate::proxy::generation() == snapshot.proxy_generation
            && (!writing || plugin.network.proxy_fingerprint() == snapshot.proxy_fingerprint)
            && self.public_catalog(&plugin)
            && (!writing || snapshot.private_requests == plugin.network.private_requests())
    }
}

fn contains_private_reference(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(contains_private_reference),
        Value::Object(fields) => fields.iter().any(|(name, value)| {
            (name == "id"
                && value
                    .as_str()
                    .and_then(|id| url::Url::parse(id).ok())
                    .is_some_and(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && (url.query().is_some() || !url.username().is_empty())
                    }))
                || contains_private_reference(value)
        }),
        _ => false,
    }
}

fn sanitize(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(sanitize),
        Value::Object(fields) => {
            fields.retain(|name, value| match name.as_str() {
                "interaction" | "trailers" | "headers" | "transform" | "entryEpisodeId" => false,
                "next" => value.as_str().is_none_or(|cursor| !cursor.contains("://")),
                "cover" | "backdrop" | "thumbnail" | "avatar" => value
                    .as_str()
                    .and_then(|raw| url::Url::parse(raw).ok())
                    .is_some_and(|url| {
                        matches!(url.scheme(), "https" | "http")
                            && url.username().is_empty()
                            && url.password().is_none()
                            && crate::network::public_artwork_query(&url)
                    }),
                _ => true,
            });
            fields.values_mut().for_each(sanitize);
        }
        _ => {}
    }
}
