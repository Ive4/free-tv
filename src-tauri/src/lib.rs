#![allow(
    clippy::result_large_err,
    reason = "hghub_hpp::PluginError is the shared plugin IPC error type"
)]

mod commands;
mod cache_window;
mod logging;
#[cfg(target_os = "macos")]
mod macos_titlebar;
mod network_policy;
mod plugins;
mod remote_platform;
mod tv_remote_http;
mod webdav_credentials;
mod background_playback;
#[cfg(desktop)]
mod window_state;
#[cfg(target_os = "windows")]
mod windows_login;
#[cfg(target_os = "windows")]
mod windows_webview_recovery;
#[cfg(target_os = "android")]
mod android_login;
#[cfg(target_os = "android")]
mod android_documents;
use hghub_remote_core::{phone_remote, tv_pairing, tv_remote, tv_remote_tls};
use tauri::Manager;
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    hghub_hpp::raise_nofile_limit();
    hghub_hpp::ensure_rustls_provider();
    let context = tauri::generate_context!();
    #[cfg(target_os = "windows")]
    let context = {
        let mut context = context;
        if let Some(main) = context
            .config_mut()
            .app
            .windows
            .iter_mut()
            .find(|window| window.label == "main")
        {
            main.visible = false;
        }
        context
    };
    let builder = tauri::Builder::default();
    #[cfg(any(target_os = "windows", target_os = "macos", target_os = "linux"))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        window_state::activate_main(app);
    }));
    #[cfg(mobile)]
    let builder = builder.plugin(remote_platform::init());
    #[cfg(target_os = "android")]
    let builder = builder.plugin(tauri::plugin::Builder::<tauri::Wry, ()>::new("web-login")
        .setup(|app, api| {
            let handle = api.register_android_plugin("com.freelove.player", "LoginWebViewPlugin")?;
            app.manage(android_login::AndroidLogin(handle));
            Ok(())
        }).build());
    #[cfg(target_os = "android")]
    let builder = builder.plugin(tauri::plugin::Builder::<tauri::Wry, ()>::new("plugin-documents")
        .setup(|app, api| {
            let handle = api.register_android_plugin("com.freelove.player", "PluginDocumentsPlugin")?;
            app.manage(android_documents::AndroidDocuments(handle));
            Ok(())
        }).build());
    match builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_fs::init())
        .plugin(
            tauri::plugin::Builder::<tauri::Wry, ()>::new("orientation")
                .setup(|app, api| {
                    #[cfg(target_os = "android")]
                    {
                        let handle = api.register_android_plugin("com.freelove.player", "OrientationPlugin")?;
                        app.manage(commands::OrientationPlugin(handle));
                    }
                    #[cfg(not(target_os = "android"))]
                    let _ = (app, api);
                    Ok(())
                })
                .build(),
        )
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            network_policy::bind_security(&dir);
            hghub_hpp::proxy::bind(&dir);
            app.manage(plugins::PluginHost::new(dir.join("hpp"), app.path().app_cache_dir()?.join("hpp")));
            app.manage(tv_remote_http::TvRemote::default());
            app.manage(phone_remote::PhoneRemote::default());
            // The WebView registers its playback capabilities before the first
            // plugin command; eager initialization would expose an incorrect env.
            #[cfg(target_os = "windows")]
            app.manage(windows_webview_recovery::WebviewRecovery::default());
            #[cfg(target_os = "macos")]
            macos_titlebar::create_main_window(app)?;
            #[cfg(desktop)]
            window_state::restore(app)?;
            #[cfg(target_os = "windows")]
            if let Some(main) = app.get_webview_window("main") {
                windows_webview_recovery::attach(app.handle(), &main);
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            #[cfg(target_os = "windows")]
            if window.label() == "main" && matches!(event, tauri::WindowEvent::Destroyed) {
                windows_webview_recovery::on_main_destroyed(window.app_handle());
            }
            #[cfg(desktop)]
            window_state::on_event(window, event);
            #[cfg(mobile)]
            let _ = (window, event);
        })
        .invoke_handler(tauri::generate_handler![
            plugins::hpp_manage,
            plugins::pick_plugin_files,
            plugins::media_open_file,
            plugins::export_downloaded_video,
            logging::export_playback_diagnostics,
            background_playback::background_playback_start,
            background_playback::background_playback_finish,
            plugins::pick_proxy_yaml,
            plugins::pick_plugin_directory,
            commands::app_boot,
            cache_window::open_cache_settings,
            cache_window::model_cache,
            commands::window_remember_set,
            commands::security_set,
            commands::set_orientation,
            commands::debug_log,
            commands::open_url,
            commands::open_external_media,
            tv_remote_http::tv_remote_start,
            tv_remote_http::tv_remote_stop,
            tv_remote_http::tv_remote_disconnect,
            tv_remote_http::tv_remote_code,
            tv_remote_http::tv_remote_poll,
            tv_remote_http::tv_remote_finish,
            tv_remote_http::tv_remote_handoff_update,
            tv_remote_http::tv_remote_decide,
            tv_remote_http::tv_remote_devices,
            tv_remote_http::tv_remote_manage,
            remote_platform::android_dock_inset,
            remote_platform::phone_remote
        ])
        .build(context)
    {
        Ok(app) => app.run(|app, event| {
            #[cfg(desktop)]
            match event {
                tauri::RunEvent::ExitRequested { api, code, .. } => {
                    #[cfg(target_os = "windows")]
                    if code.is_none() && windows_webview_recovery::is_recovering(app) {
                        api.prevent_exit();
                        return;
                    }
                    let _ = (api, code);
                    window_state::save(app);
                }
                #[cfg(target_os = "macos")]
                tauri::RunEvent::Reopen {
                    has_visible_windows: false,
                    ..
                } => window_state::activate_main(app),
                _ => {}
            }
            #[cfg(mobile)]
            let _ = (app, event);
        }),
        Err(error) => {
            eprintln!("error while building FreeTV: {error}");
            std::process::exit(1);
        }
    }
}
