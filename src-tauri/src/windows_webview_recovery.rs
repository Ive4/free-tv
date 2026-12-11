#![allow(
    unsafe_code,
    reason = "WebView2 COM ProcessFailed event registration with documented SAFETY invariants"
)]

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, WebviewWindow, WebviewWindowBuilder};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2ProcessFailedEventArgs, ICoreWebView2ProcessFailedEventArgs2,
    COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_BROKER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_PLUGIN_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
    COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED,
    COREWEBVIEW2_PROCESS_FAILED_REASON, COREWEBVIEW2_PROCESS_FAILED_REASON_CRASHED,
    COREWEBVIEW2_PROCESS_FAILED_REASON_LAUNCH_FAILED,
    COREWEBVIEW2_PROCESS_FAILED_REASON_OUT_OF_MEMORY,
    COREWEBVIEW2_PROCESS_FAILED_REASON_PROFILE_DELETED,
    COREWEBVIEW2_PROCESS_FAILED_REASON_TERMINATED,
    COREWEBVIEW2_PROCESS_FAILED_REASON_UNEXPECTED,
    COREWEBVIEW2_PROCESS_FAILED_REASON_UNRESPONSIVE,
};
use webview2_com::{take_pwstr, ProcessFailedEventHandler};
use windows::core::{Interface, PWSTR};

const MAIN_WINDOW: &str = "main";
const CACHE_WINDOW: &str = "cache-settings";
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const RECOVERY_DELAYS_MS: [u64; 3] = [400, 1200, 2500];
const MAX_RELOADS_PER_WINDOW: usize = 5;
const RELOAD_DELAY: Duration = Duration::from_millis(250);
const DESTROY_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SHOW_FALLBACK_DELAY: Duration = Duration::from_secs(3);

/// Coordinates WebView2 `ProcessFailed` diagnostics and automatic window recovery.
#[derive(Debug, Default)]
pub struct WebviewRecovery {
    state: Mutex<RecoveryState>,
    destroyed: Condvar,
}

#[derive(Debug, Default)]
struct RecoveryState {
    recovering: bool,
    main_destroyed: bool,
    recent_recoveries: Vec<Instant>,
    recent_reloads: Vec<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecoveryDecision {
    Start(Duration),
    AlreadyRecovering,
    RateLimited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecoveryAction {
    RecreateMainWindow,
    ReloadWebview,
    LogOnly,
}

impl RecoveryState {
    fn begin_main_recovery(&mut self, now: Instant) -> RecoveryDecision {
        if self.recovering {
            return RecoveryDecision::AlreadyRecovering;
        }
        self.recent_recoveries
            .retain(|at| now.saturating_duration_since(*at) < RATE_LIMIT_WINDOW);
        let attempt = self.recent_recoveries.len();
        let Some(&delay_ms) = RECOVERY_DELAYS_MS.get(attempt) else {
            return RecoveryDecision::RateLimited;
        };
        self.recent_recoveries.push(now);
        self.recovering = true;
        self.main_destroyed = false;
        RecoveryDecision::Start(Duration::from_millis(delay_ms))
    }

    fn begin_reload(&mut self, now: Instant) -> bool {
        self.recent_reloads
            .retain(|at| now.saturating_duration_since(*at) < RATE_LIMIT_WINDOW);
        if self.recent_reloads.len() >= MAX_RELOADS_PER_WINDOW {
            return false;
        }
        self.recent_reloads.push(now);
        true
    }
}

fn lock_state(recovery: &WebviewRecovery) -> std::sync::MutexGuard<'_, RecoveryState> {
    recovery
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const fn classify_process_failed(kind: COREWEBVIEW2_PROCESS_FAILED_KIND) -> RecoveryAction {
    if kind.0 == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED.0 {
        RecoveryAction::RecreateMainWindow
    } else if kind.0 == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED.0
        || kind.0 == COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED.0
    {
        RecoveryAction::ReloadWebview
    } else {
        RecoveryAction::LogOnly
    }
}

const fn kind_name(kind: COREWEBVIEW2_PROCESS_FAILED_KIND) -> &'static str {
    match kind {
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => "browser_process_exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => "render_process_exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE => {
            "render_process_unresponsive"
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED => {
            "frame_render_process_exited"
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED => "utility_process_exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED => {
            "sandbox_helper_process_exited"
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED => "gpu_process_exited",
        COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_PLUGIN_PROCESS_EXITED => {
            "ppapi_plugin_process_exited"
        }
        COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_BROKER_PROCESS_EXITED => {
            "ppapi_broker_process_exited"
        }
        _ => "unknown",
    }
}

const fn reason_name(reason: COREWEBVIEW2_PROCESS_FAILED_REASON) -> &'static str {
    match reason {
        COREWEBVIEW2_PROCESS_FAILED_REASON_UNEXPECTED => "unexpected",
        COREWEBVIEW2_PROCESS_FAILED_REASON_UNRESPONSIVE => "unresponsive",
        COREWEBVIEW2_PROCESS_FAILED_REASON_TERMINATED => "terminated",
        COREWEBVIEW2_PROCESS_FAILED_REASON_CRASHED => "crashed",
        COREWEBVIEW2_PROCESS_FAILED_REASON_LAUNCH_FAILED => "launch_failed",
        COREWEBVIEW2_PROCESS_FAILED_REASON_OUT_OF_MEMORY => "out_of_memory",
        COREWEBVIEW2_PROCESS_FAILED_REASON_PROFILE_DELETED => "profile_deleted",
        _ => "unknown",
    }
}

fn log_event(app: &AppHandle, message: &str) {
    match app.path().app_data_dir() {
        Ok(dir) => {
            if crate::logging::append_debug(&dir, message).is_err() {
                eprintln!("{message}");
            }
        }
        Err(_) => eprintln!("{message}"),
    }
}

/// Returns whether the main window is currently being torn down and recreated.
pub fn is_recovering(app: &AppHandle) -> bool {
    app.try_state::<WebviewRecovery>()
        .is_some_and(|recovery| lock_state(&recovery).recovering)
}

/// Signals waiting recovery workers that the old `"main"` window has been destroyed.
pub fn on_main_destroyed(app: &AppHandle) {
    if let Some(recovery) = app.try_state::<WebviewRecovery>() {
        let mut state = lock_state(&recovery);
        state.main_destroyed = true;
        recovery.destroyed.notify_all();
    }
}

/// Attaches a `ProcessFailed` listener to the given WebView2 window.
pub fn attach(app: &AppHandle, window: &WebviewWindow) {
    let label = window.label().to_owned();
    let app_attach = app.clone();
    let label_attach = label.clone();
    if let Err(error) = window.with_webview(move |platform| {
        let controller = platform.controller();
        let app_cb = app_attach.clone();
        let label_cb = label_attach.clone();
        // SAFETY: `with_webview` runs on the WebView2 STA thread with a live `ICoreWebView2Controller`.
        let registered = unsafe {
            controller.CoreWebView2().and_then(|core| {
                let mut token = 0_i64;
                let handler = ProcessFailedEventHandler::create(Box::new(move |_sender, args| {
                    handle_process_failed(&app_cb, &label_cb, args);
                    Ok(())
                }));
                core.add_ProcessFailed(&handler, &mut token)
            })
        };
        if let Err(error) = registered {
            log_event(
                &app_attach,
                &format!("[webview2] failed to register ProcessFailed on {label_attach}: {error}"),
            );
        }
    }) {
        log_event(
            app,
            &format!("[webview2] failed to attach ProcessFailed listener on {label}: {error}"),
        );
    }
}

fn read_failure_details(
    args: Option<ICoreWebView2ProcessFailedEventArgs>,
) -> (
    COREWEBVIEW2_PROCESS_FAILED_KIND,
    Option<COREWEBVIEW2_PROCESS_FAILED_REASON>,
    Option<i32>,
    String,
) {
    let Some(args) = args else {
        return (
            COREWEBVIEW2_PROCESS_FAILED_KIND(-1),
            None,
            None,
            String::new(),
        );
    };
    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND(-1);
    // SAFETY: `args` is a live COM pointer supplied by WebView2 during `ProcessFailed`.
    unsafe {
        let _ = args.ProcessFailedKind(&mut kind);
    }
    let Ok(args2) = args.cast::<ICoreWebView2ProcessFailedEventArgs2>() else {
        return (kind, None, None, String::new());
    };
    let mut reason_raw = COREWEBVIEW2_PROCESS_FAILED_REASON(-1);
    let mut exit_code_raw = 0_i32;
    let mut desc_raw = PWSTR::null();
    // SAFETY: `args2` was obtained via `cast` on the WebView2 STA thread; outputs live on this stack frame.
    let (reason, exit_code, description) = unsafe {
        let reason = args2.Reason(&mut reason_raw).is_ok().then_some(reason_raw);
        let exit_code = args2
            .ExitCode(&mut exit_code_raw)
            .is_ok()
            .then_some(exit_code_raw);
        let description = if args2.ProcessDescription(&mut desc_raw).is_ok() {
            take_pwstr(desc_raw)
        } else {
            String::new()
        };
        (reason, exit_code, description)
    };
    (kind, reason, exit_code, description)
}

fn handle_process_failed(
    app: &AppHandle,
    label: &str,
    args: Option<ICoreWebView2ProcessFailedEventArgs>,
) {
    let (kind, reason, exit_code, description) = read_failure_details(args);
    let reason_text = reason.map_or_else(
        || "unavailable".to_owned(),
        |value| format!("{}({})", reason_name(value), value.0),
    );
    let exit_text = exit_code.map_or_else(
        || "unavailable".to_owned(),
        |code| format!("0x{code:08x}"),
    );
    log_event(
        app,
        &format!(
            "[webview2] process failed: window={label} kind={}({}) reason={reason_text} exit_code={exit_text} desc={description}",
            kind_name(kind),
            kind.0
        ),
    );

    match classify_process_failed(kind) {
        RecoveryAction::LogOnly => {}
        RecoveryAction::ReloadWebview => schedule_reload(app, label),
        RecoveryAction::RecreateMainWindow => schedule_main_recovery(app),
    }
}

fn schedule_reload(app: &AppHandle, label: &str) {
    let Some(recovery) = app.try_state::<WebviewRecovery>() else {
        return;
    };
    if !lock_state(&recovery).begin_reload(Instant::now()) {
        log_event(
            app,
            &format!("[webview2] reload rate limit reached on {label}; skipping auto-reload"),
        );
        return;
    }
    let app_worker = app.clone();
    let label_worker = label.to_owned();
    if let Err(error) = std::thread::Builder::new()
        .name("webview2-reload".into())
        .spawn(move || {
            std::thread::sleep(RELOAD_DELAY);
            if let Some(window) = app_worker.get_webview_window(&label_worker) {
                match window.reload() {
                    Ok(()) => log_event(
                        &app_worker,
                        &format!("[webview2] reloaded {label_worker} after renderer failure"),
                    ),
                    Err(error) => log_event(
                        &app_worker,
                        &format!("[webview2] failed to reload {label_worker}: {error}"),
                    ),
                }
            }
        })
    {
        log_event(
            app,
            &format!("[webview2] failed to spawn reload thread for {label}: {error}"),
        );
    }
}

fn schedule_main_recovery(app: &AppHandle) {
    let Some(recovery) = app.try_state::<WebviewRecovery>() else {
        return;
    };
    let decision = lock_state(&recovery).begin_main_recovery(Instant::now());
    match decision {
        RecoveryDecision::AlreadyRecovering => {}
        RecoveryDecision::RateLimited => {
            log_event(
                app,
                "[webview2] recovery rate limit reached; keeping current state",
            );
        }
        RecoveryDecision::Start(delay) => {
            let app_worker = app.clone();
            if let Err(error) = std::thread::Builder::new()
                .name("webview2-recovery".into())
                .spawn(move || recover_main_window(app_worker, delay))
            {
                lock_state(&recovery).recovering = false;
                log_event(
                    app,
                    &format!("[webview2] failed to spawn recovery thread: {error}"),
                );
            }
        }
    }
}

struct RecoveryGuard<'a>(&'a AppHandle);

impl Drop for RecoveryGuard<'_> {
    fn drop(&mut self) {
        if let Some(recovery) = self.0.try_state::<WebviewRecovery>() {
            lock_state(&recovery).recovering = false;
        }
    }
}

fn recreate_main_window(app: &AppHandle, delay: Duration) -> tauri::Result<WebviewWindow> {
    if let Some(cache) = app.get_webview_window(CACHE_WINDOW) {
        let _ = cache.destroy();
    }
    if let Some(main) = app.get_webview_window(MAIN_WINDOW) {
        if let Err(error) = main.destroy() {
            log_event(
                app,
                &format!("[webview2] failed to destroy main window before recovery: {error}"),
            );
            on_main_destroyed(app);
        }
    } else {
        on_main_destroyed(app);
    }

    if let Some(recovery) = app.try_state::<WebviewRecovery>() {
        let state = lock_state(&recovery);
        let (state, result) = recovery
            .destroyed
            .wait_timeout_while(state, DESTROY_WAIT_TIMEOUT, |state| !state.main_destroyed)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let timed_out = result.timed_out() && !state.main_destroyed;
        drop(state);
        if timed_out {
            log_event(
                app,
                "[webview2] timed out waiting for main window destruction before recreation",
            );
        }
    }

    std::thread::sleep(delay);

    let mut config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == MAIN_WINDOW)
        .cloned()
        .ok_or_else(|| tauri::Error::InvalidWindowHandle)?;
    config.visible = false;

    let window = WebviewWindowBuilder::from_config(app, &config)?.build()?;
    if let Err(error) = crate::window_state::apply_current(app, &window) {
        log_event(
            app,
            &format!("[webview2] failed to restore window geometry on recovery: {error}"),
        );
    }
    attach(app, &window);
    Ok(window)
}

fn recover_main_window(app: AppHandle, delay: Duration) {
    let guard = RecoveryGuard(&app);
    match recreate_main_window(&app, delay) {
        Ok(_window) => {
            log_event(&app, "[webview2] recovered main window");
            // Clear recovering before the fallback sleep so a normal user close still exits.
            drop(guard);
            std::thread::sleep(SHOW_FALLBACK_DELAY);
            if let Some(main) = app.get_webview_window(MAIN_WINDOW) {
                if matches!(main.is_visible(), Ok(false)) {
                    let _ = main.show();
                    log_event(
                        &app,
                        "[webview2] showed recovered main window via fallback timer",
                    );
                }
            }
        }
        Err(error) => {
            log_event(
                &app,
                &format!("[webview2] failed to recover main window: {error}"),
            );
            drop(guard);
            if app.webview_windows().is_empty() {
                app.exit(1);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED;

    #[test]
    fn classifies_process_failed_kinds() {
        assert_eq!(
            classify_process_failed(COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED),
            RecoveryAction::RecreateMainWindow
        );
        assert_eq!(
            classify_process_failed(COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED),
            RecoveryAction::ReloadWebview
        );
        assert_eq!(
            classify_process_failed(COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED),
            RecoveryAction::ReloadWebview
        );
        for kind in [
            COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
            COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_PLUGIN_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_PPAPI_BROKER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED,
        ] {
            assert_eq!(classify_process_failed(kind), RecoveryAction::LogOnly);
        }
    }

    #[test]
    fn recovery_deduplicates_and_rate_limits() {
        let mut state = RecoveryState::default();
        let t0 = Instant::now();

        assert_eq!(
            state.begin_main_recovery(t0),
            RecoveryDecision::Start(Duration::from_millis(400))
        );
        assert_eq!(
            state.begin_main_recovery(t0 + Duration::from_millis(10)),
            RecoveryDecision::AlreadyRecovering
        );
        state.recovering = false;

        assert_eq!(
            state.begin_main_recovery(t0 + Duration::from_secs(5)),
            RecoveryDecision::Start(Duration::from_millis(1200))
        );
        state.recovering = false;

        assert_eq!(
            state.begin_main_recovery(t0 + Duration::from_secs(10)),
            RecoveryDecision::Start(Duration::from_millis(2500))
        );
        state.recovering = false;

        assert_eq!(
            state.begin_main_recovery(t0 + Duration::from_secs(20)),
            RecoveryDecision::RateLimited
        );

        assert_eq!(
            state.begin_main_recovery(t0 + Duration::from_secs(71)),
            RecoveryDecision::Start(Duration::from_millis(400))
        );
    }

    #[test]
    fn reload_rate_limits_within_window() {
        let mut state = RecoveryState::default();
        let t0 = Instant::now();

        for i in 0..MAX_RELOADS_PER_WINDOW {
            assert!(
                state.begin_reload(t0 + Duration::from_secs(i as u64)),
                "reload {i} should be allowed"
            );
        }
        assert!(!state.begin_reload(t0 + Duration::from_secs(10)));
        assert!(state.begin_reload(t0 + Duration::from_secs(61)));
    }
}
