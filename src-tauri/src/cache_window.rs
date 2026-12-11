#[tauri::command]
pub async fn open_cache_settings(app: tauri::AppHandle, light: bool) -> Result<bool, String> {
    #[cfg(desktop)]
    {
        use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
        if let Some(window) = app.get_webview_window("cache-settings") {
            window.unminimize().map_err(|e| e.to_string())?;
            return window.set_focus().map(|_| true).map_err(|e| e.to_string());
        }
        let owner = app.get_webview_window("main").ok_or("主窗口不可用")?;
        let theme = if light { "light" } else { "dark" };
        let url = format!("index.html?view=cache-settings&theme={theme}");
        let window = WebviewWindowBuilder::new(&app, "cache-settings", WebviewUrl::App(url.into()))
            .parent(&owner)
            .map_err(|e| e.to_string())?
            .title("缓存设置")
            .inner_size(540.0, 530.0)
            .min_inner_size(400.0, 300.0)
            .center()
            .build()
            .map_err(|e| e.to_string())?;
        #[cfg(target_os = "windows")]
        crate::windows_webview_recovery::attach(&app, &window);
        Ok(true)
    }
    #[cfg(mobile)]
    {
        let _ = (app, light);
        Ok(false)
    }
}

#[tauri::command]
pub async fn model_cache(
    app: tauri::AppHandle,
    clear: bool,
) -> Result<hghub_remote_core::speech_model::CacheState, String> {
    let storage = crate::remote_platform::storage(&app).await?;
    tauri::async_runtime::spawn_blocking(move || {
        hghub_remote_core::speech_model::cache(&storage, clear)
    })
    .await
    .map_err(|error| error.to_string())?
}
