use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf, sync::Mutex};
use tauri::{LogicalSize, Manager, PhysicalPosition, WebviewWindow, Window, WindowEvent};

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Geometry {
    width: f64,
    height: f64,
    x: i32,
    y: i32,
    maximized: bool,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct SavedWindow {
    remember: bool,
    geometry: Option<Geometry>,
}

struct CurrentWindow {
    remember: bool,
    geometry: Geometry,
}

struct WindowState {
    path: PathBuf,
    current: Mutex<CurrentWindow>,
}

pub fn activate_main(app: &tauri::AppHandle) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let result = (|| -> tauri::Result<()> {
        if window.is_minimized()? {
            window.unminimize()?;
        }
        window.show()?;
        window.set_focus()
    })();
    if let Err(error) = result {
        eprintln!("无法激活主窗口：{error}");
    }
}

fn apply_geometry(
    app: &tauri::AppHandle,
    window: &WebviewWindow,
    saved: Option<Geometry>,
) -> tauri::Result<Geometry> {
    let saved_monitor = match saved {
        Some(geometry) => {
            window.monitor_from_point(f64::from(geometry.x), f64::from(geometry.y))?
        }
        None => None,
    };
    let current_monitor = window.current_monitor()?.or(window.primary_monitor()?);
    let maximized = saved.is_some_and(|geometry| geometry.maximized);
    if let Some(monitor) = saved_monitor.as_ref().or(current_monitor.as_ref()) {
        let area = monitor.work_area();
        let scale = monitor.scale_factor();
        let available = area.size.to_logical::<f64>(scale);
        let (width, height) = match saved {
            Some(geometry) => (geometry.width, geometry.height),
            None => (available.width * 2.0 / 3.0, available.height * 2.0 / 3.0),
        };
        let config = app
            .config()
            .app
            .windows
            .iter()
            .find(|config| config.label == "main")
            .ok_or(tauri::Error::WindowNotFound)?;
        let width = width.clamp(
            config.min_width.unwrap_or_default().min(available.width),
            available.width,
        );
        let height = height.clamp(
            config.min_height.unwrap_or_default().min(available.height),
            available.height,
        );
        let size = LogicalSize::new(width, height);
        let physical = size.to_physical::<i32>(scale);
        let left = area.position.x;
        let top = area.position.y;
        let right = left + (area.size.width as i32 - physical.width).max(0);
        let bottom = top + (area.size.height as i32 - physical.height).max(0);
        let position = match (saved, &saved_monitor) {
            (Some(geometry), Some(_)) => {
                PhysicalPosition::new(geometry.x.clamp(left, right), geometry.y.clamp(top, bottom))
            }
            _ => PhysicalPosition::new(left + (right - left) / 2, top + (bottom - top) / 2),
        };
        window.set_position(position)?;
        window.set_size(size.to_physical::<u32>(scale))?;
    }
    let mut geometry = snapshot(&window.as_ref().window())?;
    if maximized {
        window.maximize()?;
        geometry.maximized = true;
    }
    Ok(geometry)
}

pub fn restore(app: &tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let window = app
        .get_webview_window("main")
        .ok_or("main window exists before restoring its size")?;
    let path = app.path().app_data_dir()?.join("window.json");
    let stored = match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            eprintln!("无法读取窗口设置：{error}");
            SavedWindow::default()
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => SavedWindow::default(),
        Err(error) => {
            eprintln!("无法读取窗口设置：{error}");
            SavedWindow::default()
        }
    };
    let saved = stored.geometry.filter(|geometry| {
        stored.remember
            && geometry.width.is_finite()
            && geometry.height.is_finite()
            && geometry.width > 0.0
            && geometry.height > 0.0
    });
    let (remember, geometry) = (
        stored.remember,
        apply_geometry(app.handle(), &window, saved)?,
    );
    app.manage(WindowState {
        path,
        current: Mutex::new(CurrentWindow { remember, geometry }),
    });
    Ok(())
}

#[cfg(target_os = "windows")]
pub fn apply_current(app: &tauri::AppHandle, window: &WebviewWindow) -> tauri::Result<()> {
    let Some(state) = app.try_state::<WindowState>() else {
        return Ok(());
    };
    let saved = {
        let current = lock_current(&state);
        let geometry = current.geometry;
        (geometry.width.is_finite()
            && geometry.height.is_finite()
            && geometry.width > 0.0
            && geometry.height > 0.0)
            .then_some(geometry)
    };
    let applied = apply_geometry(app, window, saved)?;
    lock_current(&state).geometry = applied;
    Ok(())
}

fn snapshot(window: &Window) -> tauri::Result<Geometry> {
    let size = window
        .inner_size()?
        .to_logical::<f64>(window.scale_factor()?);
    let position = window.outer_position()?;
    Ok(Geometry {
        width: size.width,
        height: size.height,
        x: position.x,
        y: position.y,
        maximized: false,
    })
}

pub fn remember(app: &tauri::AppHandle) -> bool {
    let state = app.state::<WindowState>();
    let remember = lock_current(&state).remember;
    remember
}

pub fn set_remember(app: &tauri::AppHandle, remember: bool) -> Result<bool, String> {
    let state = app.state::<WindowState>();
    let mut current = lock_current(&state);
    state
        .write(remember, current.geometry)
        .map_err(|error| format!("无法保存窗口设置：{error}"))?;
    current.remember = remember;
    Ok(remember)
}

fn lock_current(state: &WindowState) -> std::sync::MutexGuard<'_, CurrentWindow> {
    state
        .current
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn on_event(window: &Window, event: &WindowEvent) {
    if window.label() != "main" {
        return;
    }
    #[cfg(target_os = "windows")]
    if crate::windows_webview_recovery::is_recovering(window.app_handle()) {
        return;
    }
    let Some(state) = window.try_state::<WindowState>() else {
        return;
    };
    if matches!(
        event,
        WindowEvent::Resized(_)
            | WindowEvent::Moved(_)
            | WindowEvent::ScaleFactorChanged { .. }
            | WindowEvent::CloseRequested { .. }
    ) {
        let result = (|| -> tauri::Result<()> {
            if window.is_fullscreen()? || window.is_minimized()? {
                return Ok(());
            }
            let mut current = lock_current(&state);
            if window.is_maximized()? {
                current.geometry.maximized = true;
            } else {
                let next = snapshot(window)?;
                if next.width > 0.0 && next.height > 0.0 {
                    current.geometry = next;
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("无法读取窗口位置和大小：{error}");
        }
    }
    if matches!(event, WindowEvent::CloseRequested { .. }) {
        save(window.app_handle());
    }
}

pub fn save(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<WindowState>() else {
        return;
    };
    let current = lock_current(&state);
    if current.remember {
        if let Err(error) = state.write(current.remember, current.geometry) {
            eprintln!("无法保存窗口位置和大小：{error}");
        }
    }
}

impl WindowState {
    fn write(&self, remember: bool, geometry: Geometry) -> io::Result<()> {
        let temp = self.path.with_extension("json.tmp");
        let data = SavedWindow {
            remember,
            geometry: remember.then_some(geometry),
        };
        fs::write(&temp, serde_json::to_vec(&data)?)?;
        fs::rename(temp, &self.path)
    }
}
