use std::io;
use std::path::Path;

use tauri::{AppHandle, Manager, PhysicalPosition, Rect, Runtime, WebviewWindow};

use crate::window_manager::PanelIntent;

pub mod tray;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "windows")]
pub use windows::WindowsSingleInstanceGuard;

/// Shows and focuses the main Ora panel using platform-appropriate window placement.
pub fn show_or_focus_main_panel<R: Runtime>(app: &AppHandle<R>, tray_rect: Option<Rect>) {
    app.state::<crate::AppState>()
        .window_manager()
        .open_panel(app, PanelIntent::Home, tray_rect);
}

/// Opens (or focuses) the main Ora panel directly into Quick Capture mode.
/// `take_panel_intent` and the UI enforce fail-closed recovery fallback if encrypted storage is locked.
pub fn show_quick_capture_panel<R: Runtime>(app: &AppHandle<R>, tray_rect: Option<Rect>) {
    app.state::<crate::AppState>().window_manager().open_panel(
        app,
        PanelIntent::QuickCapture,
        tray_rect,
    );
}

/// Toggles the main Ora panel when left-clicking the tray icon.
pub fn toggle_main_panel<R: Runtime>(app: &AppHandle<R>, tray_rect: Option<Rect>) {
    app.state::<crate::AppState>()
        .window_manager()
        .toggle_panel(app, tray_rect);
}

pub fn present_panel_window<R: Runtime>(window: &WebviewWindow<R>, tray_rect: Option<Rect>) {
    #[cfg(target_os = "linux")]
    linux::prepare_panel_window(window, tray_rect);

    #[cfg(target_os = "windows")]
    windows::prepare_panel_window(window, tray_rect);

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    let _ = tray_rect;

    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
}

/// Ensures the directory storing encrypted local databases exists with user-only permissions.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    return linux::ensure_private_dir(dir);

    #[cfg(target_os = "windows")]
    return windows::ensure_private_dir(dir);

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        if !dir.try_exists()? {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}

/// Applies user-only file permissions to encrypted local database and WAL/SHM files.
pub fn ensure_private_file(path: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    return linux::ensure_private_file(path);

    #[cfg(target_os = "windows")]
    return windows::ensure_private_file(path);

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = path;
        Ok(())
    }
}

#[cfg(target_os = "windows")]
pub fn has_strict_user_only_dacl(path: &Path) -> io::Result<bool> {
    windows::has_strict_user_only_dacl(path)
}

/// Axis-aligned rectangle in physical screen coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Computes a work-area-clamped window origin near a tray icon rect in physical pixels.
/// Used natively on Windows and unit-tested cross-platform.
pub fn compute_clamped_panel_origin(
    tray: ScreenRect,
    work_area: ScreenRect,
    panel_width: i32,
    panel_height: i32,
    margin: i32,
) -> PhysicalPosition<i32> {
    let centered_x = tray.x + (tray.width / 2) - (panel_width / 2);
    let max_x = (work_area.x + work_area.width - panel_width - margin).max(work_area.x + margin);
    let x = centered_x.clamp(work_area.x + margin, max_x);

    let above_tray_y = tray.y - panel_height - margin;
    let below_tray_y = tray.y + tray.height + margin;
    let min_y = work_area.y + margin;
    let max_y = (work_area.y + work_area.height - panel_height - margin).max(min_y);

    let y = if above_tray_y >= min_y {
        above_tray_y.min(max_y)
    } else {
        below_tray_y.clamp(min_y, max_y)
    };

    PhysicalPosition::new(x, y)
}

#[cfg(test)]
mod tests {
    use super::{ScreenRect, compute_clamped_panel_origin};

    #[test]
    fn clamped_origin_places_panel_above_bottom_taskbar_and_inside_edges() {
        let pos = compute_clamped_panel_origin(
            ScreenRect {
                x: 1860,
                y: 1044,
                width: 32,
                height: 32,
            },
            ScreenRect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1032,
            },
            400,
            540,
            12,
        );
        assert_eq!(pos.x, 1920 - 400 - 12);
        assert_eq!(pos.y, 1032 - 540 - 12);
    }

    #[test]
    fn clamped_origin_places_panel_below_top_bar_when_space_above_is_insufficient() {
        let pos = compute_clamped_panel_origin(
            ScreenRect {
                x: 1500,
                y: 4,
                width: 24,
                height: 24,
            },
            ScreenRect {
                x: 0,
                y: 32,
                width: 1920,
                height: 1048,
            },
            400,
            540,
            12,
        );
        assert_eq!(pos.x, 1500 + 12 - 200);
        assert_eq!(pos.y, 32 + 12);
    }
}
