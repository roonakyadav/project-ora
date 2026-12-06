use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xkb;
use x11rb::protocol::xproto::{ConnectionExt, GrabMode, KeyButMask, Keycode, ModMask, Window};
use x11rb::protocol::{ErrorKind, Event};
use x11rb::rust_connection::RustConnection;
use xkeysym::RawKeysym;

use super::{
    BackendBindingHandle, BackendSignal, BackendStartupFailure, ShortcutBackend,
    ShortcutStatusKind, normalize_trigger_description,
};

/// Linux X11 global shortcut backend using zero-polling `x11rb` + kernel `poll(2)`.
pub struct X11ShortcutBackend;

impl ShortcutBackend for X11ShortcutBackend {
    fn platform_label(&self) -> &'static str {
        "linux"
    }

    fn backend_name(&self) -> &'static str {
        "X11 GrabKey (event-driven)"
    }

    fn start_registration(
        &self,
        preferred_shortcut: &str,
        on_signal: Arc<dyn Fn(BackendSignal) + Send + Sync>,
    ) -> Result<Box<dyn BackendBindingHandle>, BackendStartupFailure> {
        let parsed = parse_x11_shortcut(preferred_shortcut).ok_or_else(|| {
            BackendStartupFailure::with_message(
                ShortcutStatusKind::RegistrationFailed,
                "x11_invalid_shortcut",
                "Configured Quick Capture shortcut could not be mapped on X11.",
            )
        })?;

        let (conn, screen_num) = RustConnection::connect(None).map_err(|_| {
            BackendStartupFailure::with_message(
                ShortcutStatusKind::RegistrationFailed,
                "x11_connect_failed",
                "Could not connect to the X11 display server to register the Quick Capture shortcut.",
            )
        })?;

        // Enable detectable key auto-repeat when XKB is available so held keys do not re-fire
        // spurious Release/Press cycles.
        if let Ok(ext_cookie) = xkb::ConnectionExt::xkb_use_extension(&conn, 1, 0)
            && ext_cookie.reply().is_ok()
        {
            let _ = xkb::ConnectionExt::xkb_per_client_flags(
                &conn,
                xkb::ID::USE_CORE_KBD.into(),
                xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
                xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
                Default::default(),
                Default::default(),
                Default::default(),
            )
            .ok()
            .and_then(|c| c.reply().ok());
        }

        let root = conn.setup().roots[screen_num].root;
        let keycode = resolve_keycode(&conn, parsed.keysym)?.ok_or_else(|| {
            BackendStartupFailure::with_message(
                ShortcutStatusKind::RegistrationFailed,
                "x11_missing_keycode",
                "Current X11 keyboard layout does not expose a keycode for the Quick Capture shortcut.",
            )
        })?;

        grab_shortcut_variants(&conn, root, keycode, parsed.mod_mask)?;
        let _ = conn.flush();

        let (wake_tx, wake_rx) = UnixStream::pair().map_err(|_| {
            ungrab_shortcut_variants(&conn, root, keycode, parsed.mod_mask);
            BackendStartupFailure::new(
                ShortcutStatusKind::RegistrationFailed,
                "x11_wake_pipe_failed",
            )
        })?;
        let _ = wake_rx.set_nonblocking(true);
        let _ = wake_tx.set_nonblocking(true);

        let display_trigger = normalize_trigger_description(preferred_shortcut)
            .unwrap_or_else(|| preferred_shortcut.to_owned());

        on_signal(BackendSignal::StatusUpdate {
            kind: ShortcutStatusKind::Active,
            active_trigger: Some(display_trigger),
            portal_action_id: None,
            can_configure_in_portal: false,
            user_message: None,
        });

        let join = std::thread::Builder::new()
            .name("ora-x11-shortcut".to_owned())
            .spawn(move || {
                run_x11_event_loop(conn, root, keycode, parsed, wake_rx, on_signal);
            })
            .map_err(|_| {
                BackendStartupFailure::new(
                    ShortcutStatusKind::RegistrationFailed,
                    "x11_thread_spawn_failed",
                )
            })?;

        Ok(Box::new(X11Handle {
            wake_tx: Mutex::new(Some(wake_tx)),
            join: Mutex::new(Some(join)),
        }))
    }
}

struct X11Handle {
    wake_tx: Mutex<Option<UnixStream>>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl BackendBindingHandle for X11Handle {
    fn shutdown(&self) {
        if let Some(mut tx) = self.wake_tx.lock().expect("x11 wake lock poisoned").take() {
            let _ = tx.write_all(&[1u8]);
            let _ = tx.flush();
        }
        if let Some(join) = self.join.lock().expect("x11 join lock poisoned").take() {
            let _ = join.join();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedX11Shortcut {
    mod_mask: ModMask,
    keysym: RawKeysym,
}

fn ignored_lock_masks() -> [ModMask; 4] {
    [
        ModMask::default(),
        ModMask::M2,
        ModMask::LOCK,
        ModMask::M2 | ModMask::LOCK,
    ]
}

fn relevant_mod_mask() -> KeyButMask {
    KeyButMask::CONTROL | KeyButMask::SHIFT | KeyButMask::MOD1 | KeyButMask::MOD4
}

fn mod_mask_to_but_mask(mods: ModMask) -> KeyButMask {
    KeyButMask::from(mods.bits())
}

fn resolve_keycode(
    conn: &RustConnection,
    keysym: RawKeysym,
) -> Result<Option<Keycode>, BackendStartupFailure> {
    let setup = conn.setup();
    let min_kc = setup.min_keycode;
    let count = setup.max_keycode.saturating_sub(min_kc).saturating_add(1);
    let mapping = conn
        .get_keyboard_mapping(min_kc, count)
        .map_err(|_| {
            BackendStartupFailure::new(
                ShortcutStatusKind::RegistrationFailed,
                "x11_keymap_request_failed",
            )
        })?
        .reply()
        .map_err(|_| {
            BackendStartupFailure::new(
                ShortcutStatusKind::RegistrationFailed,
                "x11_keymap_reply_failed",
            )
        })?;

    let per = mapping.keysyms_per_keycode as usize;
    if per == 0 {
        return Ok(None);
    }

    for (idx, chunk) in mapping.keysyms.chunks(per).enumerate() {
        if chunk.contains(&keysym) {
            return Ok(Some(min_kc.saturating_add(idx as u8)));
        }
    }

    Ok(None)
}

fn grab_shortcut_variants(
    conn: &RustConnection,
    root: Window,
    keycode: Keycode,
    mods: ModMask,
) -> Result<(), BackendStartupFailure> {
    let mut grabbed = Vec::with_capacity(4);
    for extra in ignored_lock_masks() {
        let mask = mods | extra;
        let cookie = conn
            .grab_key(false, root, mask, keycode, GrabMode::ASYNC, GrabMode::ASYNC)
            .map_err(|_| {
                for undo in &grabbed {
                    if let Ok(c) = conn.ungrab_key(keycode, root, *undo) {
                        c.ignore_error();
                    }
                }
                BackendStartupFailure::new(
                    ShortcutStatusKind::RegistrationFailed,
                    "x11_grab_request_failed",
                )
            })?;

        if let Err(err) = cookie.check() {
            for undo in &grabbed {
                if let Ok(c) = conn.ungrab_key(keycode, root, *undo) {
                    c.ignore_error();
                }
            }
            return match err {
                ReplyError::X11Error(xerr) if xerr.error_kind == ErrorKind::Access => {
                    Err(BackendStartupFailure::new(
                        ShortcutStatusKind::AlreadyInUse,
                        "x11_already_registered",
                    ))
                }
                _ => Err(BackendStartupFailure::new(
                    ShortcutStatusKind::RegistrationFailed,
                    "x11_grab_failed",
                )),
            };
        }
        grabbed.push(mask);
    }
    Ok(())
}

fn ungrab_shortcut_variants(conn: &RustConnection, root: Window, keycode: Keycode, mods: ModMask) {
    for extra in ignored_lock_masks() {
        if let Ok(cookie) = conn.ungrab_key(keycode, root, mods | extra) {
            cookie.ignore_error();
        }
    }
    let _ = conn.flush();
}

fn run_x11_event_loop(
    conn: RustConnection,
    root: Window,
    mut grabbed_keycode: Keycode,
    parsed: ParsedX11Shortcut,
    wake_rx: UnixStream,
    on_signal: Arc<dyn Fn(BackendSignal) + Send + Sync>,
) {
    let expected_but = mod_mask_to_but_mask(parsed.mod_mask);
    let filter_mask = relevant_mod_mask();
    let mut is_pressed = false;

    let x11_fd = conn.stream().as_raw_fd();
    let wake_fd = wake_rx.as_raw_fd();

    loop {
        loop {
            match conn.poll_for_event() {
                Ok(Some(event)) => match event {
                    Event::KeyPress(kp) => {
                        let mods = kp.state & filter_mask;
                        if kp.detail == grabbed_keycode && mods == expected_but && !is_pressed {
                            is_pressed = true;
                            on_signal(BackendSignal::Activated);
                        }
                    }
                    Event::KeyRelease(kr) => {
                        if kr.detail == grabbed_keycode {
                            is_pressed = false;
                        }
                    }
                    Event::MappingNotify(_) => {
                        if let Ok(Some(next_kc)) = resolve_keycode(&conn, parsed.keysym)
                            && next_kc != grabbed_keycode
                        {
                            ungrab_shortcut_variants(&conn, root, grabbed_keycode, parsed.mod_mask);
                            if grab_shortcut_variants(&conn, root, next_kc, parsed.mod_mask).is_ok()
                            {
                                grabbed_keycode = next_kc;
                            }
                        }
                    }
                    _ => {}
                },
                Ok(None) => break,
                Err(_) => {
                    on_signal(BackendSignal::StatusUpdate {
                        kind: ShortcutStatusKind::RegistrationFailed,
                        active_trigger: None,
                        portal_action_id: None,
                        can_configure_in_portal: false,
                        user_message: Some(
                            "X11 display connection closed unexpectedly.".to_owned(),
                        ),
                    });
                    return;
                }
            }
        }

        let mut poll_fds = [
            libc::pollfd {
                fd: x11_fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_fd,
                events: libc::POLLIN,
                revents: 0,
            },
        ];

        let ready = unsafe { libc::poll(poll_fds.as_mut_ptr(), 2, -1) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }

        if (poll_fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            break;
        }
        if (poll_fds[0].revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
            break;
        }
    }

    ungrab_shortcut_variants(&conn, root, grabbed_keycode, parsed.mod_mask);
}

fn parse_x11_shortcut(shortcut: &str) -> Option<ParsedX11Shortcut> {
    let tokens: Vec<&str> = shortcut
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if tokens.is_empty() {
        return None;
    }

    let mut mods = ModMask::default();
    let mut keysym: Option<RawKeysym> = None;

    for (idx, token) in tokens.iter().enumerate() {
        let is_last = idx + 1 == tokens.len();
        if !is_last {
            match token.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => mods |= ModMask::CONTROL,
                "shift" => mods |= ModMask::SHIFT,
                "alt" | "mod1" => mods |= ModMask::M1,
                "super" | "meta" | "logo" | "win" | "mod4" => mods |= ModMask::M4,
                _ => return None,
            }
        } else {
            keysym = map_token_to_keysym(token);
        }
    }

    keysym.map(|sym| ParsedX11Shortcut {
        mod_mask: mods,
        keysym: sym,
    })
}

fn map_token_to_keysym(token: &str) -> Option<RawKeysym> {
    match token.to_ascii_lowercase().as_str() {
        "space" => Some(xkeysym::key::space),
        "enter" | "return" => Some(xkeysym::key::Return),
        "escape" | "esc" => Some(xkeysym::key::Escape),
        "tab" => Some(xkeysym::key::Tab),
        "backspace" => Some(xkeysym::key::BackSpace),
        "a" | "keya" => Some(xkeysym::key::A),
        "b" | "keyb" => Some(xkeysym::key::B),
        "c" | "keyc" => Some(xkeysym::key::C),
        "d" | "keyd" => Some(xkeysym::key::D),
        "e" | "keye" => Some(xkeysym::key::E),
        "f" | "keyf" => Some(xkeysym::key::F),
        "g" | "keyg" => Some(xkeysym::key::G),
        "h" | "keyh" => Some(xkeysym::key::H),
        "i" | "keyi" => Some(xkeysym::key::I),
        "j" | "keyj" => Some(xkeysym::key::J),
        "k" | "keyk" => Some(xkeysym::key::K),
        "l" | "keyl" => Some(xkeysym::key::L),
        "m" | "keym" => Some(xkeysym::key::M),
        "n" | "keyn" => Some(xkeysym::key::N),
        "o" | "keyo" => Some(xkeysym::key::O),
        "p" | "keyp" => Some(xkeysym::key::P),
        "q" | "keyq" => Some(xkeysym::key::Q),
        "r" | "keyr" => Some(xkeysym::key::R),
        "s" | "keys" => Some(xkeysym::key::S),
        "t" | "keyt" => Some(xkeysym::key::T),
        "u" | "keyu" => Some(xkeysym::key::U),
        "v" | "keyv" => Some(xkeysym::key::V),
        "w" | "keyw" => Some(xkeysym::key::W),
        "x" | "keyx" => Some(xkeysym::key::X),
        "y" | "keyy" => Some(xkeysym::key::Y),
        "z" | "keyz" => Some(xkeysym::key::Z),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ctrl_shift_space_for_x11_grab() {
        let parsed = parse_x11_shortcut("Ctrl+Shift+Space").expect("valid X11 shortcut");
        assert_eq!(parsed.mod_mask, ModMask::CONTROL | ModMask::SHIFT);
        assert_eq!(parsed.keysym, xkeysym::key::space);
    }

    #[test]
    fn rejects_invalid_x11_shortcut_tokens() {
        assert_eq!(parse_x11_shortcut(""), None);
        assert_eq!(parse_x11_shortcut("Ctrl+Shift"), None);
        assert_eq!(parse_x11_shortcut("UnknownMod+Space"), None);
    }
}
