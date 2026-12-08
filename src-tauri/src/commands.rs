use serde_json::{json, Value};
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;

#[cfg(target_os = "android")]
pub struct OrientationPlugin(pub tauri::plugin::PluginHandle<tauri::Wry>);

#[cfg(target_os = "android")]
#[tauri::command]
pub async fn set_orientation(landscape: bool, plugin: tauri::State<'_, OrientationPlugin>) -> Result<(), String> {
    plugin.0.run_mobile_plugin_async::<()>("setOrientation", serde_json::json!({"landscape": landscape})).await
        .map_err(|error| error.to_string())
}

#[cfg(not(target_os = "android"))]
#[tauri::command]
pub fn set_orientation(landscape: bool) -> Result<(), String> {
    let _ = landscape;
    Err("当前平台不支持原生屏幕方向切换".into())
}

#[tauri::command]
pub fn app_boot(app: tauri::AppHandle) -> Result<Value, String> {
    #[cfg(desktop)]
    let remember_window = crate::window_state::remember(&app);
    #[cfg(mobile)]
    let remember_window = { let _ = app; false };
    #[cfg(target_os = "windows")]
    app.get_webview_window("main")
        .expect("main window exists when the UI starts")
        .show()
        .map_err(|error| error.to_string())?;
    Ok(json!({"strict_security":crate::network_policy::strict_security(), "remember_window": remember_window}))
}
#[tauri::command]
pub fn window_remember_set(app: tauri::AppHandle, remember: bool) -> Result<bool, String> {
    #[cfg(desktop)]
    return crate::window_state::set_remember(&app, remember);
    #[cfg(mobile)]
    {
        let _ = (app, remember);
        Err("当前平台不支持记住桌面窗口".into())
    }
}
#[tauri::command]
pub fn security_set(strict: bool, host: tauri::State<'_, crate::plugins::PluginHost>) -> Result<bool, String> {
    let previous = crate::network_policy::strict_security();
    crate::network_policy::set_strict_security(strict)?;
    if strict != previous {
        host.release_torrents();
    }
    Ok(crate::network_policy::strict_security())
}
#[tauri::command]
pub fn debug_log(app: tauri::AppHandle, msg: String) -> Result<(), String> {
    crate::logging::append_debug(&app.path().app_data_dir().map_err(|e| e.to_string())?, &msg)
}
#[tauri::command]
pub fn open_url(app: tauri::AppHandle, url: String) -> Result<(), String> {
    let target = crate::network_policy::parse_target(&url)?;
    app.opener()
        .open_url(target.as_str(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_external_media(app: tauri::AppHandle, url: String, expires_at: Option<u64>) -> Result<(), String> {
    hghub_hpp::model::external_playback_url(&url).map_err(|e| e.message)?;
    let now = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
    if expires_at.is_some_and(|expiration| i128::from(expiration) <= now) {
        return Err("外部地址已过期，请刷新播放".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|error| error.to_string())
}
