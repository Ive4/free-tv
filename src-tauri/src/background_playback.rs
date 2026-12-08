use crate::{plugins::PluginHost, remote_platform};
use hghub_hpp::{PluginError, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundRequest {
    session_id: String,
    version: u64,
    source_id: String,
    position_sec: f64,
    rate: f64,
    paused: bool,
    volume: f64,
    activate: bool,
    stamp: u64,
    title: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackgroundSnapshot {
    session_id: String,
    version: u64,
    position_sec: f64,
    rate: f64,
    paused: bool,
    stopped: bool,
    error: Option<String>,
}

#[tauri::command]
pub async fn background_playback_start(
    app: tauri::AppHandle,
    host: tauri::State<'_, PluginHost>,
    input: BackgroundRequest,
) -> Result<()> {
    if !cfg!(mobile) {
        return Err(PluginError::new("UNSUPPORTED", "此平台没有原生后台播放"));
    }
    if !input.position_sec.is_finite()
        || input.position_sec < 0.0
        || !(0.25..=4.0).contains(&input.rate)
        || !(0.0..=1.0).contains(&input.volume)
        || input.stamp > (u64::MAX >> 1)
    {
        return Err(PluginError::invalid("后台播放的时间、速度或音量无效"));
    }
    let manager = host.manager(&app).await?;
    let media = manager
        .sessions
        .background_source(&input.session_id, input.version)?;
    if !matches!(media.format.as_str(), "progressive" | "hls" | "dash")
        || (cfg!(target_os = "ios") && media.format == "dash")
        || media.provider_id != input.source_id
    {
        return Err(PluginError::new(
            "UNSUPPORTED",
            "当前播放流无法交由原生后台播放器",
        ));
    }
    let title = input
        .title
        .as_deref()
        .filter(|title| !title.is_empty())
        .or_else(|| media.playback["local"]["title"].as_str())
        .unwrap_or("FreeTV")
        .chars()
        .take(200)
        .collect::<String>();
    let result = remote_platform::call::<serde_json::Value>(
        &app,
        "stageBackgroundPlayback",
        json!({
            "sessionId":input.session_id,"version":input.version,"positionSec":input.position_sec,
            "rate":input.rate,"paused":input.paused,"volume":input.volume,"activate":input.activate,
            "url":media.url,"format":media.format,"title":title,"stamp":input.stamp,
        }),
    )
    .await;
    manager.sessions.background_activity(
        &input.session_id,
        input.version,
        input.stamp,
        result.is_ok() && !input.paused,
    );
    result
        .map(|_| ())
        .map_err(|_| PluginError::new("UNSUPPORTED", "设备无法启动后台播放"))
}

#[tauri::command]
pub async fn background_playback_finish(
    app: tauri::AppHandle,
    host: tauri::State<'_, PluginHost>,
    session_id: String,
    version: u64,
    stamp: u64,
) -> Result<Option<BackgroundSnapshot>> {
    if stamp > (u64::MAX >> 1) {
        return Err(PluginError::invalid("后台播放的操作时间无效"));
    }
    let manager = host.manager(&app).await?;
    let result = remote_platform::call(
        &app,
        "finishBackgroundPlayback",
        json!({
            "sessionId":session_id,"version":version,"stamp":stamp,
        }),
    )
    .await;
    manager
        .sessions
        .background_activity(&session_id, version, stamp, false);
    result.map_err(|_| PluginError::internal("设备无法读取后台播放位置"))
}
