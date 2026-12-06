use std::sync::Arc;

use super::{
    LinuxSessionKind, ShortcutBackend, UnsupportedBackend, detect_linux_session_from_env, wayland,
    x11,
};

pub fn create_linux_backend() -> Arc<dyn ShortcutBackend> {
    let xdg_session = std::env::var("XDG_SESSION_TYPE").ok();
    let wayland_display = std::env::var("WAYLAND_DISPLAY").ok();
    let display = std::env::var("DISPLAY").ok();

    match detect_linux_session_from_env(
        xdg_session.as_deref(),
        wayland_display.as_deref(),
        display.as_deref(),
    ) {
        LinuxSessionKind::Wayland => Arc::new(wayland::WaylandShortcutBackend),
        LinuxSessionKind::X11 => Arc::new(x11::X11ShortcutBackend),
        LinuxSessionKind::Unsupported(reason) => Arc::new(UnsupportedBackend {
            platform: "linux",
            backend: "Unsupported Linux Session".to_owned(),
            user_message: format!(
                "System-wide Quick Capture shortcuts require a Wayland portal or X11 session ({reason})."
            ),
        }),
    }
}
