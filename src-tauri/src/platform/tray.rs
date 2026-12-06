use tauri::{
    AppHandle, Manager, Runtime,
    image::Image,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

use crate::AppState;

use super::{show_or_focus_main_panel, show_quick_capture_panel, toggle_main_panel};

const TRAY_ICON_PNG: &[u8] = include_bytes!("../../icons/tray.png");

const MENU_ID_OPEN: &str = "open";
const MENU_ID_QUICK_CAPTURE: &str = "quick_capture";
const MENU_ID_QUIT: &str = "quit";

struct TrayMenuHandles<R: Runtime> {
    quick_capture_item: MenuItem<R>,
}

/// Initializes the cross-platform Ora system tray icon, tooltip, context menu, and click handlers.
pub fn init<R: Runtime>(app: &AppHandle<R>) -> tauri::Result<()> {
    let icon = Image::from_bytes(TRAY_ICON_PNG)?;

    let open_item = MenuItem::with_id(app, MENU_ID_OPEN, "Open Ora", true, None::<&str>)?;
    let quick_capture_item = MenuItem::with_id(
        app,
        MENU_ID_QUICK_CAPTURE,
        "Quick Capture",
        true,
        None::<&str>,
    )?;
    let separator = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, MENU_ID_QUIT, "Quit Ora", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[&open_item, &quick_capture_item, &separator, &quit_item],
    )?;

    app.manage(TrayMenuHandles {
        quick_capture_item: quick_capture_item.clone(),
    });

    TrayIconBuilder::with_id("ora-main-tray")
        .icon(icon)
        .tooltip("Ora — Promise Tray")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app_handle, event| match event.id().as_ref() {
            MENU_ID_OPEN => {
                show_or_focus_main_panel(app_handle, None);
            }
            MENU_ID_QUICK_CAPTURE => {
                show_quick_capture_panel(app_handle, None);
            }
            MENU_ID_QUIT => {
                app_handle
                    .state::<AppState>()
                    .window_manager()
                    .quit(app_handle);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                rect,
                ..
            } = event
            {
                toggle_main_panel(tray.app_handle(), Some(rect));
            }
        })
        .build(app)?;

    Ok(())
}

/// Updates the tray Quick Capture label to display an active shortcut trigger only when registration
/// genuinely confirmed one.
pub fn update_quick_capture_shortcut_label<R: Runtime>(
    app: &AppHandle<R>,
    active_trigger: Option<&str>,
    registered: bool,
) {
    let Some(handles) = app.try_state::<TrayMenuHandles<R>>() else {
        return;
    };
    let text = match (registered, active_trigger) {
        (true, Some(trigger)) if !trigger.trim().is_empty() => format!("Quick Capture ({trigger})"),
        _ => "Quick Capture".to_owned(),
    };
    let _ = handles.quick_capture_item.set_text(text);
}
