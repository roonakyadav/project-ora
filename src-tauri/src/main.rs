#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "linux")]
fn apply_wayland_nvidia_workaround() {
    let is_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE")
            .map(|v| v.eq_ignore_ascii_case("wayland"))
            .unwrap_or(false);
    if !is_wayland {
        return;
    }

    let has_nvidia = std::path::Path::new("/proc/driver/nvidia/version").exists()
        || std::env::var("__GLX_VENDOR_LIBRARY_NAME")
            .map(|v| v.eq_ignore_ascii_case("nvidia"))
            .unwrap_or(false);

    if has_nvidia && std::env::var_os("__NV_DISABLE_EXPLICIT_SYNC").is_none() {
        // WebKitGTK 2.54.1 on Wayland + NVIDIA Open Kernel Module (615.78.08) + Hyprland
        // triggers a fatal Wayland protocol error on first surface map:
        // `wp_linux_drm_syncobj_surface_v1: error 4 (Missing acquire timeline)` -> Error 71.
        // Setting this strictly before GTK/WebKit init keeps GPU rendering enabled while
        // preventing the explicit-sync protocol violation.
        // Safety: executed on the main thread prior to spawning threads or initializing GTK.
        unsafe {
            std::env::set_var("__NV_DISABLE_EXPLICIT_SYNC", "1");
        }
    }
}

fn main() {
    // A tray app trades peak allocation throughput for a small retained heap.
    // Bound glibc's per-thread arena count before GTK, WebKit and Rust workers start.
    // This only changes allocator policy for the Ora process, not the system.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }

    #[cfg(target_os = "linux")]
    apply_wayland_nvidia_workaround();

    ora_tray_lib::run();
}
