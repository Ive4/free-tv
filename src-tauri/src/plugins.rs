//! Tauri adapter; the development harness shares the exact same dispatcher.
use hghub_hpp::{manager::ImportKind, PluginManager, Result};
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::Manager;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_fs::FsExt;

/// Document-provider access stays in the host adapter, never in a plugin API.
pub struct PickedDocuments(pub tauri::AppHandle);
impl hghub_hpp::manager::DocumentReader for PickedDocuments {
    #[cfg(target_os = "android")]
    fn resolve_relative(&self, base: &str, reference: &str) -> Result<String> {
        use tauri::Manager;
        self.0
            .state::<crate::android_documents::AndroidDocuments>()
            .resolve(base, reference)
    }
    fn read(&self, location: &str, limit: usize) -> Result<Vec<u8>> {
        use std::io::Read;
        let file: tauri_plugin_fs::FilePath = location
            .parse()
            .map_err(|_| hghub_hpp::PluginError::invalid("文件选择器返回了无效地址"))?;
        let mut bytes = Vec::new();
        let mut options = tauri_plugin_fs::OpenOptions::new();
        options.read(true);
        self.0
            .fs()
            .open(file, options)?
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

#[tauri::command]
pub async fn export_downloaded_video(
    app: tauri::AppHandle,
    host: tauri::State<'_, PluginHost>,
    id: String,
) -> Result<bool> {
    use hghub_hpp::PluginError;
    if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(PluginError::invalid("下载任务标识无效"));
    }
    #[cfg(target_os = "ios")]
    {
        let _ = (app, host);
        Err(PluginError::new("UNSUPPORTED", "当前平台暂不支持直接导出到文件"))
    }
    #[cfg(not(target_os = "ios"))]
    {
        let manager = host.manager(&app).await?.clone();
        let spec = manager.download_export_spec(&id)?;
        let default_dir = app.path().download_dir().ok();
        let ext = spec.extension.clone();
        let file_name = spec.file_name.clone();
        let label = format!("{} 视频文件", ext.to_ascii_uppercase());
        tauri::async_runtime::spawn_blocking(move || {
            let mut dialog = app
                .dialog()
                .file()
                .add_filter(label, &[ext.as_str()])
                .set_file_name(file_name);
            if let Some(dir) = default_dir {
                dialog = dialog.set_directory(dir);
            }
            match dialog.blocking_save_file() {
                None => Ok(false),
                Some(tauri_plugin_fs::FilePath::Path(path)) => {
                    let parent = path
                        .parent()
                        .ok_or_else(|| PluginError::invalid("保存路径无效"))?;
                    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
                    manager.export_download_to_writer(&id, tmp.as_file_mut())?;
                    tmp.as_file().sync_all()?;
                    tmp.persist(&path).map_err(|err| err.error)?;
                    Ok(true)
                }
                #[cfg(target_os = "android")]
                Some(tauri_plugin_fs::FilePath::Url(uri)) => {
                    let mut options = tauri_plugin_fs::OpenOptions::new();
                    options.write(true).truncate(true);
                    let mut file = app.fs().open(uri, options)?;
                    manager.export_download_to_writer(&id, &mut file)?;
                    Ok(true)
                }
                #[cfg(not(target_os = "android"))]
                Some(tauri_plugin_fs::FilePath::Url(_)) => {
                    Err(PluginError::invalid("请选择本地保存位置"))
                }
            }
        })
        .await
        .map_err(|_| PluginError::internal("视频导出未完成"))?
    }
}

#[tauri::command]
pub async fn pick_plugin_directory(app: tauri::AppHandle) -> Result<Value> {
    #[cfg(target_os = "android")]
    {
        use tauri::Manager;
        Ok(serde_json::json!(
            app.state::<crate::android_documents::AndroidDocuments>()
                .pick()
                .await?
        ))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Err(hghub_hpp::PluginError::new(
            "UNSUPPORTED",
            "此平台请直接选择本地列表文件",
        ))
    }
}

#[tauri::command]
pub async fn pick_plugin_files(app: tauri::AppHandle, kind: Option<ImportKind>) -> Result<Vec<String>> {
    tauri::async_runtime::spawn_blocking(move || {
        let (label, extensions): (&str, &[&str]) = match kind {
            None => ("插件或配置文件", &["js", "mjs", "json", "m3u", "m3u8"]),
            Some(ImportKind::Hpp) => ("FreeTV 插件或列表", &["js", "mjs", "json"]),
            Some(ImportKind::TvBox) => ("TVBox 配置", &["json"]),
            Some(ImportKind::Kazumi) => ("Kazumi 规则或列表", &["json"]),
            Some(ImportKind::Miru) => ("Miru 扩展或索引", &["js", "mjs", "json"]),
            Some(ImportKind::M3u) => ("M3U 直播列表", &["m3u", "m3u8"]),
        };
        app.dialog()
            .file()
            .add_filter(label, extensions)
            .blocking_pick_files()
            .unwrap_or_default()
            .into_iter()
            .map(|file| Ok(file.to_string()))
            .collect()
    })
    .await
    .map_err(|_| hghub_hpp::PluginError::internal("无法打开文件选择器"))?
}

#[tauri::command]
pub async fn pick_proxy_yaml(app: tauri::AppHandle) -> Result<Option<Value>> {
    use hghub_hpp::{manager::DocumentReader, proxy, PluginError};
    let selected = tauri::async_runtime::spawn_blocking(move || {
        let Some(file) = app.dialog().file().add_filter("代理配置或节点列表", &["yml", "yaml", "txt"]).blocking_pick_file() else {
            return Ok::<_, PluginError>(None);
        };
        let name = match &file {
            tauri_plugin_fs::FilePath::Path(path) => path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::trim)
                .filter(|stem| !stem.is_empty() && !stem.chars().any(char::is_control))
                .map(str::to_owned)
                .unwrap_or_else(|| "本地代理文件".into()),
            _ => "本地代理文件".into(),
        };
        let bytes = PickedDocuments(app).read(&file.to_string(), proxy::MAX_PROFILE_BYTES)?;
        if bytes.len() > proxy::MAX_PROFILE_BYTES {
            return Err(PluginError::invalid("代理配置超过 8 MiB"));
        }
        String::from_utf8(bytes)
            .map(|contents| Some((contents, name)))
            .map_err(|_| PluginError::invalid("代理文件不是 UTF-8 文本"))
    }).await.map_err(|_| PluginError::internal("无法打开文件选择器"))??;
    match selected {
        Some((contents, name)) => proxy::prepare(contents, name, None).await.map(Some).map_err(PluginError::invalid),
        None => Ok(None),
    }
}

pub struct PluginHost {
    dir: std::path::PathBuf,
    cache_dir: std::path::PathBuf,
    ready: tokio::sync::OnceCell<Arc<PluginManager>>,
}
impl PluginHost {
    pub(crate) fn release_torrents(&self) {
        if let Some(manager) = self.ready.get() {
            manager.release_torrents();
        }
    }

    pub fn new(dir: std::path::PathBuf, cache_dir: std::path::PathBuf) -> Self {
        Self {
            dir,
            cache_dir,
            ready: Default::default(),
        }
    }

    pub async fn manager(&self, app: &tauri::AppHandle) -> Result<&Arc<PluginManager>> {
        self.ready
            .get_or_try_init(|| async {
                let manager = PluginManager::with_cache_dir(
                    self.dir.clone(), self.cache_dir.clone(), None,
                )?.with_document_reader(Arc::new(PickedDocuments(app.clone())));
                let manager = match app.path().app_data_dir() {
                    Ok(log_dir) => manager.with_debug_logger(Arc::new(move |message| {
                        let _ = crate::logging::append_debug(&log_dir, message);
                    })),
                    Err(_) => manager,
                };
                #[cfg(target_os = "windows")]
                let manager = match crate::windows_login::WindowsLogin::detect() {
                    Some(provider) => manager.with_web_login(Arc::new(provider)),
                    None => manager,
                };
                #[cfg(target_os = "android")]
                let manager = {
                    use tauri::Manager;
                    let provider = app.state::<crate::android_login::AndroidLogin>();
                    if provider.supported().await? {
                        manager.with_web_login(Arc::new(provider.inner().clone()))
                    } else {
                        manager
                    }
                };
                Ok(Arc::new(manager))
            })
            .await
    }
}

const SLOW_IPC_LOG_DELAY: Duration = Duration::from_secs(8);

fn ipc_context(action: &str, params: &Value) -> String {
    let mut parts = vec![format!("action={action}")];
    if let Some(id) = params.get("id").and_then(Value::as_str) {
        parts.push(format!("plugin={id}"));
    }
    if let Some(method) = params.get("method").and_then(Value::as_str) {
        parts.push(format!("method={method}"));
    }
    parts.join(" ")
}

fn log_ipc(app: &tauri::AppHandle, message: &str) {
    if let Ok(dir) = app.path().app_data_dir() {
        let _ = crate::logging::append_debug(&dir, message);
    }
}

#[tauri::command]
pub async fn hpp_manage(
    app: tauri::AppHandle,
    host: tauri::State<'_, PluginHost>,
    action: String,
    params: Value,
) -> Result<Value> {
    let started = Instant::now();
    let context = ipc_context(&action, &params);
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let watchdog_app = app.clone();
    let watchdog_context = context.clone();
    tauri::async_runtime::spawn(async move {
        tokio::select! {
            _ = done_rx => {}
            _ = tokio::time::sleep(SLOW_IPC_LOG_DELAY) => {
                log_ipc(
                    &watchdog_app,
                    &format!("[ipc:slow] {watchdog_context} elapsed_ms={} (still pending)", SLOW_IPC_LOG_DELAY.as_millis()),
                );
            }
        }
    });

    let result = hpp_manage_inner(&app, &host, &action, params).await;
    let _ = done_tx.send(());
    let elapsed_ms = started.elapsed().as_millis();
    if elapsed_ms >= SLOW_IPC_LOG_DELAY.as_millis() {
        let outcome = match &result {
            Ok(_) => "ok".to_owned(),
            Err(error) => format!("err={}", error.code),
        };
        log_ipc(&app, &format!("[ipc:done] {context} elapsed_ms={elapsed_ms} {outcome}"));
    } else if let Err(error) = &result {
        if matches!(error.code.as_str(), "TIMEOUT" | "INTERNAL") {
            log_ipc(&app, &format!("[ipc:error] {context} elapsed_ms={elapsed_ms} code={}", error.code));
        }
    }
    result
}

async fn hpp_manage_inner(
    app: &tauri::AppHandle,
    host: &tauri::State<'_, PluginHost>,
    action: &str,
    params: Value,
) -> Result<Value> {
    if action == "sync.connection" {
        return tauri::async_runtime::spawn_blocking(crate::webdav_credentials::load)
            .await
            .map_err(|_| hghub_hpp::PluginError::internal("无法读取已保存的 WebDAV 连接"))?;
    }
    if action == "library.sync.config" || action == "library.sync.enable" {
        let action = action.to_owned();
        return tauri::async_runtime::spawn_blocking(move || {
            if action == "library.sync.config" {
                crate::webdav_credentials::library_config()
            } else {
                crate::webdav_credentials::configure_library(&params)
            }
        }).await.map_err(|_| hghub_hpp::PluginError::internal("无法读取片库同步设置"))?;
    }
    let manager = host.manager(app).await?;
    if action == "library.sync.run" {
        let automatic = params["automatic"] == true;
        let configured = tauri::async_runtime::spawn_blocking(move || {
            crate::webdav_credentials::library_sync_params(automatic)
        }).await.map_err(|_| hghub_hpp::PluginError::internal("无法读取片库同步凭据"))??;
        return match configured {
            Some(params) => Box::pin(hghub_hpp::ipc::dispatch(manager, action.to_owned(), params)).await,
            None => Ok(Value::Null),
        };
    }
    if action == "sync.test" {
        Box::pin(hghub_hpp::ipc::dispatch(manager, action.to_owned(), params.clone())).await?;
        let saved = tauri::async_runtime::spawn_blocking(move || {
            crate::webdav_credentials::save(params).is_ok()
        })
        .await
        .unwrap_or(false);
        return Ok(serde_json::json!({ "saved": saved }));
    }
    Box::pin(hghub_hpp::ipc::dispatch(manager, action.to_owned(), params)).await
}

#[tauri::command]
pub async fn media_open_file(
    app: tauri::AppHandle,
    host: tauri::State<'_, PluginHost>,
    request_id: String,
) -> Result<Option<hghub_hpp::media::PreparedMedia>> {
    use hghub_hpp::PluginError;
    let manager = host.manager(&app).await?.clone();
    let chosen = tauri::async_runtime::spawn_blocking(move || {
        let selected = app.dialog().file().add_filter(
            "视频或 BT 种子",
            &["mp4", "m4v", "webm", "mkv", "mov", "ts", "avi", "mpg", "mpeg", "torrent"],
        ).blocking_pick_file();
        let Some(path) = selected else { return Ok::<_, PluginError>(None); };
        let name = match &path {
            tauri_plugin_fs::FilePath::Path(path) => path.file_name().map(|name| name.to_string_lossy().into_owned()),
            tauri_plugin_fs::FilePath::Url(url) => url.path_segments().and_then(Iterator::last)
                .map(|name| name.rsplit(['/', ':']).next().unwrap_or(name).to_owned()),
        }.unwrap_or_else(|| "本地视频".into());
        let mut options = tauri_plugin_fs::OpenOptions::new();
        options.read(true);
        let source_path = match &path {
            tauri_plugin_fs::FilePath::Path(path) => path.to_str().map(str::to_owned),
            tauri_plugin_fs::FilePath::Url(_) => None,
        };
        let file = app.fs().open(path, options)?;
        Ok(Some((file, name, source_path)))
    }).await.map_err(|_| PluginError::internal("无法打开媒体文件选择器"))??;
    let Some((file, name, source_path)) = chosen else { return Ok(None); };
    manager.open_picked_media_with_path(file, name, source_path, &request_id).await.map(Some)
}
