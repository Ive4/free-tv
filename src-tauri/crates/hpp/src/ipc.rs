//! Thin IPC adapter; protocol execution and media transport live in hghub-hpp.
use crate::{PluginError, PluginManager, Result};
use serde_json::{json, Value};
use std::sync::Arc;

fn text<'a>(p: &'a Value, key: &str) -> Result<&'a str> {
    p[key]
        .as_str()
        .ok_or_else(|| PluginError::invalid(format!("缺少 {key}")))
}
fn stream_index(p: &Value, key: &str) -> Result<usize> {
    match p.get(key) {
        None => Ok(0),
        Some(v) => v
            .as_u64()
            .filter(|n| *n < 16)
            .map(|n| n as usize)
            .ok_or_else(|| PluginError::invalid(format!("{key} 必须为 0 至 15 的整数"))),
    }
}

type DispatchFuture<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send + 'a>>;

pub async fn dispatch(
    manager: &Arc<PluginManager>,
    action: String,
    params: Value,
) -> Result<Value> {
    if action == "source.check" {
        return dispatch_source_check(manager, params).await;
    }
    if action.starts_with("proxy.") {
        return dispatch_proxy(manager, action, params).await;
    }
    dispatch_other(manager, action, params).await
}

#[inline(never)]
fn dispatch_source_check(manager: &Arc<PluginManager>, params: Value) -> DispatchFuture<'_> {
    Box::pin(async move {
        let p = &params;
        let query = p
            .get("query")
            .and_then(|v| (!v.is_null()).then_some(v))
            .map(|value| {
                value
                    .as_str()
                    .ok_or_else(|| PluginError::invalid("检测片名必须是文本"))
            })
            .transpose()?;
        let timeout = p
            .get("timeoutSec")
            .map(|value| {
                value
                    .as_u64()
                    .filter(|seconds| (1..=60).contains(seconds))
                    .ok_or_else(|| PluginError::invalid("检测超时必须为 1 至 60 秒的整数"))
            })
            .transpose()?
            .unwrap_or(12);
        Ok(json!(
            Box::pin(manager.check_source(
                text(p, "id")?,
                text(p, "requestId")?,
                query,
                std::time::Duration::from_secs(timeout),
            ))
            .await?
        ))
    })
}

#[inline(never)]
fn dispatch_proxy(
    manager: &Arc<PluginManager>,
    action: String,
    params: Value,
) -> DispatchFuture<'_> {
    Box::pin(async move {
        let p = &params;
        let value = match action.as_str() {
            "proxy.get" => crate::proxy::get(),
            "proxy.set" => Box::pin(manager.set_default_proxy(p)).await?,
            "proxy.test" => Box::pin(manager.probe_proxy(p, text(p, "target")?)).await?,
            "proxy.nodes.test" => Box::pin(manager.test_proxy_nodes(p)).await?,
            "proxy.nodes.progress" => json!(crate::proxy::node_test_progress(text(p, "requestId")?)),
            "proxy.subscription.get" => json!(crate::proxy::subscription(
                p["draftId"].as_str(),
                p["profileId"].as_str(),
            )
            .map_err(PluginError::invalid)?),
            "proxy.prepare" => {
                let input = &p["input"];
                match text(input, "kind")? {
                    "yaml" => Box::pin(crate::proxy::prepare(
                        text(input, "yaml")?.to_owned(),
                        text(input, "name")?.to_owned(),
                        None,
                    ))
                    .await
                    .map_err(PluginError::invalid)?,
                    "subscription" => {
                        Box::pin(manager.prepare_proxy_subscription(text(input, "url")?.to_owned()))
                            .await?
                    }
                    "refresh" => {
                        let url = crate::proxy::subscription(
                            input["draftId"].as_str(),
                            input["profileId"].as_str(),
                        )
                        .map_err(PluginError::invalid)?;
                        Box::pin(manager.prepare_proxy_subscription(url)).await?
                    }
                    _ => return Err(PluginError::invalid("代理配置来源无效")),
                }
            }
            "proxy.plugin.set" => {
                let mode = serde_json::from_value(p["mode"].clone())
                    .map_err(|_| PluginError::invalid("插件代理模式无效"))?;
                json!(manager.set_proxy_mode(text(p, "id")?, mode).await?)
            }
            _ => return Err(PluginError::new("UNSUPPORTED", "未知插件管理操作")),
        };
        Ok(value)
    })
}

#[inline(never)]
fn dispatch_other(
    manager: &Arc<PluginManager>,
    action: String,
    params: Value,
) -> DispatchFuture<'_> {
    Box::pin(dispatch_inner(manager, action, params))
}

async fn dispatch_inner(
    manager: &Arc<PluginManager>,
    action: String,
    params: Value,
) -> Result<Value> {
    let p = &params;
    if let Some(action) = action.strip_prefix("download.") {
        return Box::pin(crate::downloads::Downloads::operation(manager, action, p)).await;
    }
    if action == "library.sync.run" {
        return Box::pin(crate::library_sync::synchronize(&manager.library, p)).await;
    }
    if action == "library.sync.config" {
        return Ok(json!({"enabled":false,"configured":false}));
    }
    if let Some(action) = action.strip_prefix("library.") {
        return manager.library.operation(action, p);
    }
    if let Some(action) = action.strip_prefix("sync.") {
        return Box::pin(manager.sync_operation(action, p)).await;
    }
    if let Some(action) = action.strip_prefix("cache.") {
        let clear_http = action == "clear" && p["kind"] == "http";
        let cache = manager.disk_cache.clone();
        let host = manager.clone();
        let action = if clear_http { "state".into() } else { action.to_owned() };
        let mut state = tokio::task::spawn_blocking(move || {
            let mut state = cache.operation(&action, &params)?;
            state["downloads"] = json!({ "usedBytes": host.downloads.disk_usage()? });
            Ok::<_, PluginError>(state)
        })
            .await
            .map_err(|_| PluginError::internal("缓存操作未完成"))??;
        state["http"] = json!({ "usedBytes": manager.http_cache_bytes(clear_http).await });
        return Ok(state);
    }
    let value = match action.as_str() {
        "host.media.configure" => json!({"changed": manager.configure_media(
            serde_json::from_value(p.clone()).map_err(|_| PluginError::invalid("播放能力格式无效"))?
        ).await?}),
        "list" => json!(manager.list().await),
        "updates.state" => json!(manager.refresh_update_state().await?),
        "updates.policy.set" => json!(manager.update_policy_set(
            serde_json::from_value(p.clone()).map_err(|_| PluginError::invalid(
                "更新偏好必须包含 checkOnStartup 与 autoInstall 布尔值"
            ))?
        )?),
        "updates.startup" => json!(manager.startup_updates(text(p, "requestId")?).await?),
        "updates.tick" => json!(
            manager
                .apply_pending_updates(None, text(p, "requestId")?, true)
                .await?
        ),
        "updates.install" => json!(
            manager
                .apply_pending_updates_with_options(
                    Some(
                        serde_json::from_value(p["ids"].clone())
                            .map_err(|_| PluginError::invalid("缺少 ids 数组"))?
                    ),
                    text(p, "requestId")?,
                    false,
                    p["deferPlaying"].as_bool().unwrap_or(false)
                )
                .await?
        ),
        "updates.progress" => json!(manager.update_progress(text(p, "requestId")?)),
        "updates.dismiss" => json!(manager.dismiss_update(text(p, "id")?)?),
        "subscriptions.save" => {
            let token = text(p, "token")?;
            let state = if let Some(locations) = p.get("locations") {
                let locations: Vec<String> = serde_json::from_value(locations.clone())
                    .map_err(|_| PluginError::invalid("订阅地址必须是一组文本"))?;
                manager.subscriptions_save(token, &locations).await?
            } else {
                manager.subscription_save(token, text(p, "location")?).await?
            };
            json!(state)
        }
        "subscriptions.remove" => json!(manager.subscription_remove(text(p, "id")?).await?),
        "subscriptions.refresh" => json!(
            manager
                .subscription_refresh_with_options(
                    text(p, "id")?,
                    text(p, "requestId")?,
                    p["progressive"].as_bool().unwrap_or(false),
                    p["concurrency"]
                        .as_u64()
                        .map(|value| value.clamp(1, 8) as usize)
                        .unwrap_or(4),
                )
                .await?
        ),
        "resolver.preferences.get" => json!(manager.resolver_preferences.get()),
        "resolver.preferences.set" => {
            let id = match p.get("pluginId") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) => Some(id.as_str()),
                _ => return Err(PluginError::invalid("pluginId 必须为解析器 ID 或 null")),
            };
            if let Some(id) = id {
                if !manager.list().await.iter().any(|plugin| {
                    plugin.meta.id == id
                        && plugin.meta.kind == "resolver"
                        && plugin.enabled
                        && matches!(plugin.status.as_str(), "ready" | "unloaded")
                }) {
                    return Err(PluginError::invalid("只能记住当前可用的解析器"));
                }
            }
            manager.resolver_preferences.set(text(p, "host")?, id)?;
            Value::Null
        }
        "resolver.preferences.clear" => {
            manager.resolver_preferences.clear()?;
            Value::Null
        }
        "distribution.preview" => {
            use crate::manager::{ImportInput, PreviewMode};
            let mode = if p["kind"] == "auto" {
                PreviewMode::Auto
            } else {
                PreviewMode::Source(serde_json::from_value(p["kind"].clone())
                    .map_err(|_| PluginError::invalid("请选择自动识别、FreeTV 插件、TVBox 源、Kazumi 规则或 Miru 扩展"))?)
            };
            let input = match (p.get("locations"), p.get("content")) {
                (Some(locations), None) => ImportInput::Locations(serde_json::from_value(locations.clone())
                    .map_err(|_| PluginError::invalid("来源地址必须是一组文本"))?),
                (None, Some(content)) => ImportInput::Content(content.as_str()
                    .filter(|text| !text.trim().is_empty())
                    .ok_or_else(|| PluginError::invalid("请粘贴要读取的内容"))?.into()),
                _ => return Err(PluginError::invalid("请选择地址、文件或粘贴内容")),
            };
            json!(
                Box::pin(manager.preview_input_with_options(
                    mode,
                    input,
                    text(p, "requestId")?,
                    p["progressive"].as_bool().unwrap_or(false),
                    p["concurrency"]
                        .as_u64()
                        .map(|value| value.clamp(1, 8) as usize)
                        .unwrap_or(4),
                ))
                .await?
            )
        }
        "distribution.preview.progress" => json!(manager.preview_progress(
            text(p, "requestId")?,
            p.get("revision").and_then(Value::as_u64),
        )),
        "distribution.apply" => {
            let allow_downgrade_keys: std::collections::HashSet<String> = match p.get("allowDowngradeKeys") {
                None | Some(Value::Null) => std::collections::HashSet::new(),
                Some(value) => serde_json::from_value(value.clone())
                    .map_err(|_| PluginError::invalid("allowDowngradeKeys 必须为字符串数组"))?,
            };
            json!(
                Box::pin(manager.apply_import_with_options(
                    text(p, "token")?,
                    serde_json::from_value(p["selected"].clone())
                        .map_err(|_| PluginError::invalid("缺少 selected 数组"))?,
                    p["allowDowngrade"].as_bool().unwrap_or(false),
                    allow_downgrade_keys,
                    p["installOnly"].as_bool().unwrap_or(false),
                    p["preserveUnselected"].as_bool().unwrap_or(false),
                    p["keepPreview"].as_bool().unwrap_or(false),
                    p["concurrency"]
                        .as_u64()
                        .map(|value| value.clamp(1, 32) as usize)
                        .unwrap_or(8),
                    text(p, "requestId")?
                ))
                .await?
            )
        }
        "distribution.compare" => json!(
            Box::pin(manager.compare_import(
                text(p, "token")?,
                text(p, "key")?,
                text(p, "requestId")?
            ))
            .await?
        ),
        "distribution.probeCompare" => {
            let query = p.get("query").and_then(|v| (!v.is_null()).then_some(v)).map(|value| {
                value.as_str().ok_or_else(|| PluginError::invalid("检测片名必须是文本"))
            }).transpose()?;
            let timeout_sec = p.get("timeoutSec").and_then(|v| (!v.is_null()).then_some(v)).map(|value| {
                value.as_u64().filter(|seconds| (1..=60).contains(seconds))
                    .ok_or_else(|| PluginError::invalid("检测超时必须为 1 至 60 秒的整数"))
            }).transpose()?;
            json!(
                Box::pin(manager.probe_compare_import(
                    text(p, "token")?,
                    text(p, "key")?,
                    query,
                    timeout_sec,
                    p["recheckInstalled"].as_bool().unwrap_or(false),
                    text(p, "requestId")?
                ))
                .await?
            )
        }
        "distribution.progress" => json!(manager.import_progress(
            text(p, "requestId")?,
            p["installedOffset"].as_u64().unwrap_or(0) as usize,
            p["replacedOffset"].as_u64().unwrap_or(0) as usize,
        )),
        "distribution.discard" => {
            manager.discard_import(text(p, "token")?);
            Value::Null
        }
        "updates.check" => json!(
            Box::pin(manager.check_updates(
                serde_json::from_value(p["ids"].clone())
                    .map_err(|_| PluginError::invalid("缺少 ids 数组"))?,
                text(p, "requestId")?
            ))
            .await?
        ),
        "restore" => json!(manager.restore_previous(text(p, "id")?).await?),
        "import" => json!(
            Box::pin(manager.import_code_mode(
                text(p, "code")?.into(),
                p["source"].as_str().map(String::from),
                p["allowDowngrade"].as_bool().unwrap_or(false),
                p["installOnly"].as_bool().unwrap_or(false)
            ))
            .await?
        ),
        "enable" => json!(
            manager
                .set_enabled(
                    text(p, "id")?,
                    p["enabled"]
                        .as_bool()
                        .ok_or_else(|| PluginError::invalid("缺少 enabled"))?
                )
                .await?
        ),
        "groups.enable" => {
            manager
                .set_group_enabled(
                    text(p, "id")?,
                    p["enabled"]
                        .as_bool()
                        .ok_or_else(|| PluginError::invalid("缺少 enabled"))?,
                )
                .await?;
            Value::Null
        }
        "retry" => json!(manager.retry(text(p, "id")?).await?),
        "remove" => {
            manager.remove(text(p, "id")?).await?;
            Value::Null
        }
        "settings.get" => manager.settings_get(text(p, "id")?).await?,
        "settings.set" => json!(
            manager
                .settings_set(text(p, "id")?, text(p, "key")?.into(), p["value"].clone())
                .await?
        ),
        "endpoint.list" => {
            manager
                .endpoint_list(
                    text(p, "id")?,
                    p["refresh"].as_bool().unwrap_or(false),
                    text(p, "requestId")?.into(),
                )
                .await?
        }
        "endpoint.probe" => {
            manager
                .endpoint_probe(text(p, "id")?, text(p, "requestId")?.into())
                .await?
        }
        "source.setCheckQuery" => {
            let query = p.get("query").and_then(|v| (!v.is_null()).then_some(v)).map(|value| {
                value.as_str().ok_or_else(|| PluginError::invalid("检测片名必须是文本"))
            }).transpose()?;
            json!(manager.set_source_check_query(text(p, "id")?, query).await?)
        }
        "source.setAvailability" => {
            let mode = serde_json::from_value(p["mode"].clone())
                .map_err(|_| PluginError::invalid("无效的片源状态操作"))?;
            let targets = serde_json::from_value(p["targets"].clone())
                .map_err(|_| PluginError::invalid("待修改的片源无效"))?;
            manager.set_source_availability(mode, targets).await?;
            Value::Null
        }
        "endpoint.set" => json!(
            manager
                .endpoint_set(text(p, "id")?, text(p, "endpointId")?)
                .await?
        ),
        "site.set" => json!(
            manager
                .site_set(text(p, "id")?, text(p, "url")?, p["fromOrigin"].as_str())
                .await?
        ),
        "site.reset" => json!(manager.site_reset(text(p, "id")?).await?),
        "site.setAutoAdjust" => json!(
            manager
                .site_set_auto_adjust(
                    text(p, "id")?,
                    p["enabled"]
                        .as_bool()
                        .ok_or_else(|| PluginError::invalid("缺少 enabled"))?,
                )
                .await?
        ),
        "site.applyDetected" => json!(manager.site_apply_detected(text(p, "id")?).await?),
        "site.dismissDetected" => json!(manager.site_dismiss_detected(text(p, "id")?).await?),
        "site.detect" => {
            manager
                .site_detect(text(p, "id")?, text(p, "requestId")?.into())
                .await?
        }
        "logs" => json!(manager.logs(text(p, "id")?).await?),
        "form.actions" => {
            let method = match text(p, "target")? {
                "auth" => "auth.getMethods",
                "ui" => "ui.getActions",
                _ => return Err(PluginError::invalid("未知表单目标")),
            };
            manager
                .call(
                    text(p, "id")?,
                    method,
                    json!({}),
                    text(p, "requestId")?.into(),
                )
                .await?
        }
        "form.submit" => {
            let target = &p["target"];
            let (method, key) = match text(target, "kind")? {
                "auth" => ("auth.submit", "methodId"),
                "ui" => ("ui.submit", "actionId"),
                _ => return Err(PluginError::invalid("未知表单目标")),
            };
            let mut args = serde_json::Map::new();
            args.insert(key.into(), json!(text(target, "id")?));
            args.insert("values".into(), p["values"].clone());
            Box::pin(manager.call_scoped(
                text(p, "id")?,
                method,
                crate::wire::Transfer::from_json(Value::Object(args)),
                text(p, "requestId")?.into(),
                method == "auth.submit",
                false,
            ))
            .await?
            .json()
        }
        "content.snapshot" => {
            if p["withMeta"] == true {
                manager.content_snapshot_with_meta(text(p, "id")?, text(p, "method")?, &p["args"]).await
            } else {
                manager.content_snapshot(text(p, "id")?, text(p, "method")?, &p["args"]).await
            }
        }
        "call" => {
            let id = text(p, "id")?;
            let method = text(p, "method")?;
            let request_id = text(p, "requestId")?;
            let (snapshot, extra_snapshot) = match (method, &p["saveSnapshot"]) {
                ("catalog.list", scope @ Value::String(name))
                    if name == "home" && p["args"]["cursor"].is_null() =>
                {
                    (
                        manager.content_ticket(id, method, scope).await,
                        manager.content_ticket(id, method, &p["args"]).await,
                    )
                }
                (_, Value::Bool(true)) => (manager.content_ticket(id, method, &p["args"]).await, None),
                _ => (None, None),
            };
            let result = Box::pin(manager.call_scoped(id, method, crate::wire::Transfer::from_json(p["args"].clone()),
                request_id.into(), false, p["refreshHttp"] == true)).await?.json();
            if let Some(snapshot) = snapshot {
                manager.save_content_snapshot(snapshot, id, result.clone()).await;
            }
            if let Some(extra_snapshot) = extra_snapshot {
                manager.save_content_snapshot(extra_snapshot, id, result.clone()).await;
            }
            result
        }
        "cancel" => {
            manager.cancel(text(p, "requestId")?).await;
            Value::Null
        }
        "media.prepare" | "live.prepare" | "article.prepare" => json!(
            Box::pin(manager.prepare_content_selected(
                text(p, "id")?,
                match action.as_str() {
                    "live.prepare" => "live.resolve",
                    "article.prepare" => "articles.getDetail",
                    _ => "media.resolvePlayback",
                },
                p["args"].clone(),
                crate::media::PlaybackSelection {
                    stream_index: stream_index(p, "streamIndex")?,
                    resolver_id: p["resolverId"].as_str().map(String::from),
                    resolver_host: p["resolverHost"].as_str().map(String::from),
                    resolver_servers: if p.get("resolverServers").is_some() {
                        serde_json::from_value(p["resolverServers"].clone()).map_err(|_| {
                            PluginError::invalid(
                                "resolverServers 必须为插件 ID 到线路 ID 的对象",
                            )
                        })?
                    } else {
                        Default::default()
                    },
                    resolver_stream_index: stream_index(p, "resolverStreamIndex")?,
                    allow_torrent: p["allowTorrent"] == true,
                    allow_external: p["allowExternal"] == true,
                },
                text(p, "requestId")?.into()
            ))
            .await?
        ),
        "media.open_input" => {
            let request_id = text(p, "requestId")?;
            let media = Box::pin(manager.open_media_input(text(p, "url")?, request_id)).await?;
            manager.diagnostics.open_input(request_id, &media);
            json!(media)
        }
        "media.torrent.select" => {
            let request_id = text(p, "requestId")?;
            let media = Box::pin(manager.select_torrent_file(request_id, p["fileIndex"].as_u64()
                .and_then(|index| u32::try_from(index).ok())
                .ok_or_else(|| PluginError::invalid("文件序号无效"))?)).await?;
            manager.diagnostics.select_file(request_id, &media);
            json!(media)
        }
        "media.refresh" => json!(
            Box::pin(manager.refresh_media(
                text(p, "sessionId")?,
                p["version"]
                    .as_u64()
                    .ok_or_else(|| PluginError::invalid("缺少媒体版本"))?,
                text(p, "requestId")?.into()
            ))
            .await?
        ),
        "media.preload" => {
            Box::pin(manager.preload_media(
                text(p, "sessionId")?,
                p["positionSec"]
                    .as_f64()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .unwrap_or(0.0),
            ))
            .await?
        }
        "media.preload.cancel" => {
            manager.sessions.cancel_preload(text(p, "sessionId")?);
            Value::Null
        }
        "media.release" => {
            manager.sessions.release(text(p, "sessionId")?);
            Value::Null
        }
        "media.activity" => {
            let _playback = manager.playback_gate.read().await;
            manager.sessions.activity(
                text(p, "sessionId")?,
                p["playing"]
                    .as_bool()
                    .ok_or_else(|| PluginError::invalid("缺少 playing"))?,
                p["version"].as_u64(),
            )?;
            Value::Null
        }
        "media.acceleration.status" => {
            let status = manager.media_acceleration_status(
                p["sessionId"].as_str(),
                p["version"].as_u64(),
            );
            json!(status)
        }
        "media.acceleration.set" => {
            let enabled = p["enabled"]
                .as_bool()
                .ok_or_else(|| PluginError::invalid("缺少 enabled"))?;
            manager.set_stream_acceleration(enabled)?;
            let status = manager.media_acceleration_status(
                p["sessionId"].as_str(),
                p["version"].as_u64(),
            );
            json!(status)
        }
        "media.diagnosis" => json!(manager.diagnostics.get(text(p, "requestId")?)),
        "media.diagnosis.current" => json!(manager.diagnostics.for_session(
            text(p, "sessionId")?,
            p["version"].as_u64().ok_or_else(|| PluginError::invalid("缺少媒体版本"))?,
        )),
        "media.diagnosis.event" => {
            let id = text(p, "sessionId")?;
            let version = p["version"].as_u64().ok_or_else(|| PluginError::invalid("缺少媒体版本"))?;
            let event = serde_json::from_value(p["event"].clone())
                .map_err(|_| PluginError::invalid("未知播放器事件"))?;
            manager.sessions.prepared_session(id, version)?;
            json!(manager.diagnostics.player_event(id, version, event))
        }
        "assets.prepare" => {
            manager
                .prepare_asset_batch(
                    text(p, "id")?,
                    p["assets"]
                        .as_array()
                        .ok_or_else(|| PluginError::invalid("缺少 assets"))?
                        .clone(),
                    p["cacheArtwork"] == true,
                )
                .await?
        }
        "plugin.aiPrompt" => {
            manager
                .build_ai_prompt(
                    text(p, "id")?,
                    p.get("problem").and_then(Value::as_str),
                    p["includeSource"].as_bool().unwrap_or(true),
                )
                .await?
        }
        "repair.preview" => manager.preview_repair(text(p, "id")?, text(p, "input")?).await?,
        "repair.apply" => {
            manager
                .apply_repair(
                    text(p, "id")?,
                    text(p, "input")?,
                    p["allowDowngrade"].as_bool().unwrap_or(false),
                )
                .await?
        }
        "repair.rules.set" => {
            let rules: Vec<crate::repair::ImageRepairRule> =
                serde_json::from_value(p["rules"].clone())
                    .map_err(|_| PluginError::invalid("图片规则格式无效"))?;
            json!(manager.set_image_rules(text(p, "id")?, rules).await?)
        }
        "repair.rules.clear" => json!(manager.clear_image_rules(text(p, "id")?).await?),
        "repair.diagnostics.clear" => {
            let id = text(p, "id")?;
            let _ = manager.get(id).await?;
            manager.clear_image_diagnostics(id);
            Value::Null
        }
        _ => return Err(PluginError::new("UNSUPPORTED", "未知插件管理操作")),
    };
    Ok(value)
}
