use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::Path;

use tauri::{Rect, Runtime, WebviewWindow};

/// On Wayland/Hyprland, tray_icon returns an empty Rect and compositors restrict
/// client-driven global window positioning. Let the compositor place/center the window.
pub fn prepare_panel_window<R: Runtime>(window: &WebviewWindow<R>, _tray_rect: Option<Rect>) {
    let _ = window.center();
}

/// Ensures the application data directory exists with owner-only (0700) permissions on Linux.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    if !dir.try_exists()? {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)?;
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

/// Restricts existing database or sidecar files to owner read/write only (0600) on Linux.
pub fn ensure_private_file(path: &Path) -> io::Result<()> {
    if path.try_exists()? {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}
