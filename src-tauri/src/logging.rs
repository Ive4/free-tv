//! Shared UTC timestamps and the always-on debug journal.
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use time::{format_description::well_known::Rfc3339, OffsetDateTime, UtcOffset};

const MAX_DEBUG_LOG_BYTES: u64 = 2 * 1024 * 1024;
static DEBUG_WRITER: Mutex<()> = Mutex::new(());

fn format_utc(at: OffsetDateTime) -> Result<String, String> {
    at.to_offset(UtcOffset::UTC)
        .format(&Rfc3339)
        .map_err(|_| "日志时间格式错误".to_string())
}

pub(crate) fn utc_timestamp() -> Result<String, String> {
    format_utc(OffsetDateTime::now_utc())
}

pub(crate) fn append_debug(dir: &Path, message: &str) -> Result<(), String> {
    let _writer = DEBUG_WRITER.lock().map_err(|_| "日志锁失败")?;
    fs::create_dir_all(dir).map_err(|_| "无法创建日志目录")?;
    let at = utc_timestamp()?;
    let prefix = format!("[{at}] [pid={}] ", std::process::id());
    let mut record = String::new();
    // Stamp continuation lines too, including stack traces, HTML errors and pretty JSON.
    for line in message.lines() {
        record.push_str(&prefix);
        record.push_str(line);
        record.push('\n');
    }
    if record.is_empty() {
        record.push_str(&prefix);
        record.push('\n');
    }
    let path = dir.join("debug.log");
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() >= MAX_DEBUG_LOG_BYTES {
            let backup = dir.join("debug.log.old");
            let _ = fs::remove_file(&backup);
            let _ = fs::rename(&path, &backup);
        }
    }
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| f.write_all(record.as_bytes()))
        .map_err(|_| "无法写入调试日志".to_string())
}

fn diagnostic_attachment(report: &hghub_hpp::PlaybackDiagnosis) -> hghub_hpp::Result<Vec<u8>> {
    let request_id = uuid::Uuid::parse_str(report.request_id())
        .map_err(|_| hghub_hpp::PluginError::invalid("诊断请求标识无效"))?;
    let attachment = serde_json::json!({
        "requestId": request_id,
        "platform": std::env::consts::OS,
        "appVersion": env!("CARGO_PKG_VERSION"),
        "steps": report.attachment_steps(),
    });
    serde_json::to_vec_pretty(&attachment)
        .map_err(|_| hghub_hpp::PluginError::internal("无法编码诊断附件"))
}

fn write_diagnostic_attachment(path: &Path, bytes: &[u8]) -> hghub_hpp::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| hghub_hpp::PluginError::invalid("保存位置无效"))?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[tauri::command]
pub async fn export_playback_diagnostics(
    app: tauri::AppHandle,
    host: tauri::State<'_, crate::plugins::PluginHost>,
    request_id: String,
) -> hghub_hpp::Result<bool> {
    use hghub_hpp::PluginError;
    let request_id = uuid::Uuid::parse_str(&request_id)
        .map_err(|_| PluginError::invalid("诊断请求标识无效"))?
        .to_string();
    let report = host
        .manager(&app)
        .await?
        .playback_diagnosis(&request_id)
        .await
        .ok_or_else(|| PluginError::new("NOT_FOUND", "找不到本次诊断记录"))?;
    let bytes = diagnostic_attachment(&report)?;
    let filename = format!("FreeTV-playback-{request_id}.json");
    #[cfg(target_os = "ios")]
    {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join(filename);
        write_diagnostic_attachment(&path, &bytes)?;
        crate::remote_platform::call(
            &app,
            "exportPlaybackDiagnostics",
            serde_json::json!({"path":path}),
        )
        .await
        .map_err(|_| PluginError::internal("无法保存诊断文件"))
    }
    #[cfg(not(target_os = "ios"))]
    {
        use tauri_plugin_dialog::DialogExt;
        tauri::async_runtime::spawn_blocking(move || {
            let target = app
                .dialog()
                .file()
                .add_filter("JSON 诊断附件", &["json"])
                .set_file_name(filename)
                .blocking_save_file();
            match target {
                None => Ok(false),
                Some(tauri_plugin_fs::FilePath::Path(path)) => {
                    write_diagnostic_attachment(&path, &bytes)?;
                    Ok(true)
                }
                #[cfg(target_os = "android")]
                Some(tauri_plugin_fs::FilePath::Url(uri)) => {
                    use tauri_plugin_fs::FsExt;
                    let mut options = tauri_plugin_fs::OpenOptions::new();
                    options.write(true).truncate(true);
                    app.fs().open(uri, options)?.write_all(&bytes)?;
                    Ok(true)
                }
                #[cfg(not(target_os = "android"))]
                Some(tauri_plugin_fs::FilePath::Url(_)) => {
                    Err(PluginError::invalid("请选择本地保存位置"))
                }
            }
        })
        .await
        .map_err(|_| PluginError::internal("诊断文件保存未完成"))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn export_redacts_secrets_and_signed_urls() {
        let destination = tempfile::tempdir().unwrap();
        let path = destination.path().join("playback-diagnostics.json");
        let id = uuid::Uuid::new_v4();
        let report = serde_json::from_value::<hghub_hpp::PlaybackDiagnosis>(serde_json::json!({
            "requestId": id,
            "steps": [
                {"stage":"plugin","status":"passed","message":"Cookie: session=private-cookie"},
                {"stage":"resolve","status":"passed","message":"Authorization: Bearer private-token"},
                {"stage":"media","status":"failed","message":"https://fixture.invalid/watch?sig=private-signature"},
                {"stage":"player","status":"notRun","message":"未执行"}
            ],
            "headers": {"Authorization":"another-secret"}
        })).unwrap();
        fs::write(&path, b"old report").unwrap();
        let bytes = diagnostic_attachment(&report).unwrap();
        write_diagnostic_attachment(&path, &bytes).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let exported: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(exported["requestId"], id.to_string());
        assert_eq!(exported["platform"], std::env::consts::OS);
        assert_eq!(
            exported["steps"][2],
            serde_json::json!({"stage":"media","status":"failed"})
        );
        for secret in [
            "Cookie",
            "Authorization",
            "fixture.invalid",
            "private-",
            "another-secret",
        ] {
            assert!(!text.contains(secret), "{text}");
        }
        assert_eq!(fs::read_dir(destination.path()).unwrap().count(), 1);
    }

    fn test_dir() -> std::path::PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hghub-debug-log-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn timestamps_are_utc_even_when_input_has_another_offset() {
        let instant = OffsetDateTime::from_unix_timestamp(0)
            .unwrap()
            .replace_nanosecond(123_456_789)
            .unwrap();
        for offset in [
            UtcOffset::UTC,
            UtcOffset::from_hms(8, 0, 0).unwrap(),
            UtcOffset::from_hms(-7, 0, 0).unwrap(),
        ] {
            assert_eq!(
                format_utc(instant.to_offset(offset)).unwrap(),
                "1970-01-01T00:00:00.123456789Z"
            );
        }
    }

    #[test]
    fn debug_errors_and_continuation_lines_have_utc_and_preserve_history() {
        let dir = test_dir();
        let path = dir.join("debug.log");
        fs::write(&path, "legacy entry without timestamp\n").unwrap();
        append_debug(&dir, "[api] api_feed → HTTP 503\r\n<html>\r\nerror\n").unwrap();
        append_debug(&dir, "[reject] failure\n    at handler").unwrap();
        append_debug(&dir, "").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines[0], "legacy entry without timestamp");
        assert_eq!(lines.len(), 7);
        for line in &lines[1..] {
            let (at, rest) = line.strip_prefix('[').unwrap().split_once("] ").unwrap();
            assert!(at.ends_with('Z'));
            assert!(at.contains('T'));
            assert!(rest.starts_with(&format!("[pid={}] ", std::process::id())));
            assert!(!line.contains('\r'));
        }
        assert!(lines[1].ends_with("[api] api_feed → HTTP 503"));
        assert!(lines[5].ends_with("    at handler"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_multiline_records_remain_together() {
        let dir = test_dir();
        let writers: Vec<_> = (0..4)
            .map(|worker| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    for entry in 0..8 {
                        append_debug(
                            &dir,
                            &format!("start {worker}/{entry}\nend {worker}/{entry}"),
                        )
                        .unwrap();
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let text = fs::read_to_string(dir.join("debug.log")).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 64);
        for pair in lines.as_chunks::<2>().0 {
            assert_eq!(pair[1], pair[0].replace("start ", "end "));
            assert!(pair[0].contains("Z] [pid="));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rotates_debug_log_when_size_reaches_cap() {
        let dir = test_dir();
        let path = dir.join("debug.log");
        fs::write(&path, vec![b'x'; MAX_DEBUG_LOG_BYTES as usize]).unwrap();
        append_debug(&dir, "after rotation").unwrap();
        assert_eq!(
            fs::metadata(dir.join("debug.log.old")).unwrap().len(),
            MAX_DEBUG_LOG_BYTES
        );
        let current = fs::read_to_string(&path).unwrap();
        assert!(current.contains("after rotation"));
        assert!(current.len() < 256);
        fs::remove_dir_all(dir).unwrap();
    }
}
