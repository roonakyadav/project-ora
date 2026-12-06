# Ora

Ora is a lightweight, privacy-first desktop tray application that captures promises, extracts commitments from conversations, stores them locally encrypted, and reminds you when they are due.

> **Submission preview:** [Hardened release v0.1.0-rc.2](https://github.com/roonakyadav/project-ora/releases/tag/v0.1.0-rc.2) is pinned to `dcb63e1`. 106 Linux tests and 104 Windows tests passed, both installers were built, and a 40-second actual-app demo is available. Interactive Windows desktop checks and post-dismiss RSS remain open.

## Try Ora

[Download the hardened installers](https://github.com/roonakyadav/project-ora/releases/tag/v0.1.0-rc.2) · [40-second app recording](https://github.com/roonakyadav/project-ora/releases/download/v0.1.0-rc.2/Ora-Tray-demo.mp4) · [Passing Windows CI](https://github.com/roonakyadav/project-ora/actions/runs/47644670844) · [Reviewer walkthrough and smoke checklist](REVIEWER_GUIDE.md) · [Sync threat model](SYNC_DESIGN.md)

**Windows 10/11:** download and run `Ora_0.1.0_x64-setup.exe` (unsigned assignment preview). Start Ora from the Start menu; look for its tray icon. The installer was produced by Windows MSVC CI. The previous preview passed automated install, vault startup and uninstall on Windows Server 2025; interactive Windows 10/11 verification is still open. The Windows build instructions are below.

**Linux:** on Debian/Ubuntu-compatible amd64 hosts, use the DEB with `sudo apt install ./Ora_0.1.0_amd64.deb`; on Arch/Omarchy, use the source build instructions below. A DEB was generated on Omarchy, not installed/tested on Debian. Click the tray icon, then try Quick Capture with `Send the deck to Yash by Friday 5pm`. Import the synthetic [WhatsApp export](src-tauri/tests/fixtures/whatsapp_corpus.txt) or [email folder](src-tauri/tests/fixtures/eml_corpus) using Import.

### Evidence at hardened source commit dcb63e1 (2026-12-06)

| Check | Result |
|---|---|
| Linux TypeScript, production frontend build, rustfmt, strict Clippy | Pass |
| Linux Rust test suite | 106 passed, 0 failed |
| Windows MSVC CI: rustfmt, Clippy, build, tests, NSIS packaging | 104 tests passed, 0 failed; installer produced |
| Linux production build | DEB generated |
| Windows Server 2025 installer smoke (earlier v0.1.0) | Passed install, startup, vault header and uninstall; cold working set 29.79 MB, CPU 0% |
| Interactive Windows 10/11 desktop | Not yet performed |
| Screen recording | 40-second capture/import demo; no live sync or notification-action footage |
| Post-dismiss idle memory | Latest peak PSS 175.84 MB; aggregate RSS 319.58 MB; historical PSS exceeded 200 MB |

Installer SHA-256 (Windows): `f0186b6a848a0e131b404b2ce2b5c99be39c7b7510ebabf3bfdad2f6cac1cad5`

Linux DEB SHA-256: `31eca376824b15eb8f784e5574aad444b3fa1f4d569e834a7d01be6cb15dbb80`

The hardened release is pinned to the tested source commit. [Windows CI](https://github.com/roonakyadav/project-ora/actions/runs/47644670844) passed; the prior preview passed [installer smoke](https://github.com/roonakyadav/project-ora/actions/runs/47644671022). The [new-release smoke run](https://github.com/roonakyadav/project-ora/actions/runs/47645421454) provides separate installer evidence. The [Windows installer smoke workflow](.github/workflows/windows-preview-smoke.yml) is intended for clean, disposable Windows runners; it checks registration, startup, vault creation and uninstall, not interactive actions. Automated tests do not establish that a human can use every native desktop interaction successfully. No cloud service or external AI is needed for the app.

## Current Development Stack

- **Desktop Runtime:** Tauri 2 (`2.13.0`) with `tray-icon`, `linux-ksni`, and `rfd 0.18.0` (`gtk3` native file/folder picker on Linux, native COM dialog on Windows)
- **Backend:** Rust (`edition = "2024"`, MSRV `1.92`)
  - `rusqlite 0.43.0` (`bundled-sqlcipher-vendored-openssl` -> SQLCipher `4.20.0 community` / SQLite `3.54.1` / vendored OpenSSL `3.6.3`)
  - `keyring-core 1.1.0` (`zbus-secret-service-keyring-store 1.0.1` on Linux, `windows-native-keyring-store 1.1.0` on Windows)
  - Encrypted device pairing & LAN sync: `snow 0.10.3` (`Apache-2.0 OR MIT`), `ed25519-dalek 3.0.0` (`BSD-3-Clause`), `subtle 2.6.1` (`BSD-3-Clause`), `qrcode 0.15.0` (`MIT OR Apache-2.0`), `mdns-sd 0.22.1` (`Apache-2.0 OR MIT`), `if-addrs 0.15.0` (`MIT OR BSD-3-Clause`), `base64 0.23.1` (`MIT OR Apache-2.0`)
  - Offline parsing & time handling: `mail-parser 0.11.9` (`full_encoding`), `jiff 1.1.0` (`tzdb-bundle-always`) + `jiff-tzdb 1.0.0`, `regex 1`, `sha2 0.11.3`
  - System-wide shortcuts: `ashpd 0.13` (`GlobalShortcuts` portal on Linux Wayland), `x11rb 0.13` + `xkeysym 0.2` + `libc::poll(2)` (`GrabKey` on Linux X11), `global-hotkey 0.11` (Win32 `RegisterHotKey` on Windows)
  - Native notifications & reminder scheduler: `zbus 5` (`org.freedesktop.Notifications` + D-Bus signal listener on Linux), `windows 0.62` (WinRT `ToastNotifier` + `INotificationActivationCallback` COM `LocalServer32` + NSIS installer hooks on Windows)
  - `uuid 1.29.3` (`v4`, `v7`), `getrandom 0.4.3`, `zeroize 1.9.2`, `thiserror 2.0.21`, `iana-time-zone 0.1.65`
- **Frontend:** React 19, TypeScript, Vite (`light-dark()` Light/Dark token system, custom vector `Icons` & `BrandMark`, CSP-safe theme persistence)
- **Target Platforms:**
  - **Linux (Omarchy / Hyprland / Wayland + Quickshell SNI & Notifications)** — primary development, end-to-end interactive, dual-instance loopback sync, & resource-benchmarked environment (X11 shortcut routing implemented; X11 runtime requires an X11 host)
  - **Windows 10 / 11** — compulsory submission platform (Win32/WinRT backends — `windows-native-keyring-store`, `shortcuts/windows.rs` `RegisterHotKey`, native `rfd` picker, `notifications/windows.rs` WinRT Toast + COM `LocalServer32` + `-Embedding` headless action handler, `sync` cross-platform Rust crates, and `nsis/hooks.nsh` NSIS installer hooks — implementation and static audit are complete; **Windows CI compilation, automated tests and NSIS installer production passed; actual Windows 10/11 interactive desktop verification remains outstanding**)

## Architecture (Phases 1–6)

```text
+-----------------------------------------------------------------------+
|                    Frontend (React + TypeScript + Vite)               |
|  TrayPanelPage · PromiseList · PromiseEmptyState · HeaderBar          |
|  AddPromiseSheet · QuickCaptureSheet · ImportReviewSheet · SyncSheet  |
|  ConflictReviewSheet · SettingsDialog · SheetHeader · BrandMark/Icons |
|  Mounted lazily when `"main"` opens; destroyed upon dismissal         |
+----------------------------------+------------------------------------+
                                   | Typed Tauri IPC (async invoke + events)
+----------------------------------v------------------------------------+
|                         Rust Backend (Tauri 2)                        |
|  commands/mod.rs (CRUD, capture, import, reminder status, pairing/sync|
|  sync/{crypto,protocol,pairing,discovery,engine} (XXpsk3/IK/mDNS/TCP) |
|  reminders/{mod,schedule,engine} (Condvar timer, DST, batch, retry)   |
|  notifications/{mod,linux,windows} (zbus D-Bus + WinRT/COM Toast)     |
|  extraction/{whatsapp,eml,date_parser,rule_extractor} (offline trait) |
|  shortcuts/{mod,linux,wayland,x11,windows} (coordinator + backends)   |
|  services::PromiseService (atomic promise+sync mutation orchestration)|
|  storage::{connection, key_provider, migrations(v1-v4), repository}   |
|  window_manager.rs (async state machine: Idle/Creating/Open/Quit)     |
|  platform::{tray, linux, windows} (SNI/tray + OS dir/file hardening)   |
+-----------------------------------------------------------------------+
```

## Environment Prerequisites

### Arch / Omarchy Linux
- `nodejs` + `npm`
- `rust` + `cargo`
- `base-devel`, `pkg-config`, `clang`, `perl`, `openssl`, `gtk3`, `libsoup3`, `libayatana-appindicator`, `librsvg`
- **`webkit2gtk-4.1`** (required by Tauri 2 on Linux)
- A running D-Bus `org.freedesktop.secrets` Secret Service provider (e.g. `gnome-keyring-daemon` or KDE KWallet)
- For Wayland global shortcuts: an XDG Desktop Portal exposing `org.freedesktop.portal.GlobalShortcuts` (e.g. `xdg-desktop-portal` + `xdg-desktop-portal-hyprland`, `xdg-desktop-portal-gnome`, or `xdg-desktop-portal-kde`)

### Windows 10 / 11 (Compulsory Target — CI Passed; Interactive Host Verification Pending)
- Microsoft Visual Studio C++ Build Tools (Desktop development with C++)
- Microsoft Edge WebView2 Runtime (built into Windows 10 1803+ / Windows 11)
- Rust (`x86_64-pc-windows-msvc`), Node.js LTS
- **Strawberry Perl + NASM** (required on Windows to build `openssl-src` cleanly for `rusqlite/bundled-sqlcipher-vendored-openssl`)

## Linux Setup

1. Install the required system dependency (Arch / Omarchy):
   ```bash
   sudo pacman -S --needed webkit2gtk-4.1
   ```
2. Install local frontend and Tauri CLI dependencies:
   ```bash
   npm install
   ```

> **Note for Omarchy / Quickshell users:** Quickshell places new `StatusNotifierItem` tray icons inside its collapsible tray drawer by default unless pinned via the tray chevron menu.
>
> **Note for NVIDIA + Wayland + WebKitGTK:** On Wayland compositors (such as Hyprland `0.56.2`) running WebKitGTK `2.54.1` with NVIDIA Open Kernel Module (`615.78.08`), mapping a WebKitGTK surface without a workaround fails with `wp_linux_drm_syncobj_surface_v1: Missing acquire timeline` (`Gdk Error 71`). `src-tauri/src/main.rs` detects Linux + Wayland + NVIDIA at startup before GTK initialization and sets `__NV_DISABLE_EXPLICIT_SYNC=1` in-process (only when unset) without altering global environment configuration.

## Development Commands

```bash
# Type-check and build frontend assets
npm run typecheck && npm run build

# Verify Rust formatting cleanly
cargo fmt --manifest-path src-tauri/Cargo.toml --check

# Run Rust linter strictly
cargo clippy --manifest-path src-tauri/Cargo.toml --all-targets --all-features -- -D warnings

# Run Rust unit tests + storage/shortcut/extraction/reminder integration tests & corpus metrics
cargo test --manifest-path src-tauri/Cargo.toml

# Launch Ora in development mode (starts in tray without a WebView)
npm run tauri dev

# Build production binary/bundle
npm run tauri build

# Measure recursive process-tree RSS/PSS/Private memory and interval CPU% over 60s on Linux
./scripts/measure_linux_idle.sh --duration 60 --label idle
```

## Project Structure

```text
project-ora/
├── index.html                           # App shell HTML (dark color-scheme)
├── package.json                         # React, Vite, TypeScript, local @tauri-apps/cli
├── SYNC_DESIGN.md                       # Phase 5B pairing, Noise cryptography, log & conflict design spec
├── vite.config.ts                       # Vite dev server configured for Tauri
├── scripts/
│   └── measure_linux_idle.sh            # Recursive /proc smaps_rollup + interval CPU% sampler
├── src/
│   ├── api/desktop.ts                   # Typed Tauri IPC helpers
│   ├── components/                      # PromiseList, AddPromiseSheet, QuickCaptureSheet, ImportReviewSheet, SyncSheet, ConflictReviewSheet, SettingsDialog
│   ├── hooks/useTrayEvents.ts           # Tray, panel intent, shortcut-status & promise-sync event listener hook
│   ├── pages/TrayPanelPage.tsx          # Primary compact Ora panel + vault recovery card
│   ├── styles/tokens.css                # Dark-first CSS tokens & accessibility rules
│   ├── types/ora.ts                     # Shared frontend types (PromiseItem, SyncStateSnapshot, ConflictRecord, etc.)
│   └── utils/shortcutStatus.ts          # Compact shortcut status badge and summary formatting helpers
└── src-tauri/
    ├── Cargo.toml                       # Tauri 2.13, rusqlite 0.43, keyring-core 1.1, snow 0.10, ed25519-dalek 3.0, mdns-sd 0.22, zbus 5, windows 0.62
    ├── tauri.conf.json                  # Empty startup windows list (`windows: []`), ai.projectora.oratray ID, NSIS hooks
    ├── nsis/
    │   └── hooks.nsh                    # Windows NSIS per-user COM ToastActivatorCLSID & Start Menu shortcut hooks
    ├── capabilities/                    # Least-privilege Tauri capability permissions (`main`, `core:default`)
    ├── icons/                           # Cross-platform app & system tray icons
    ├── tests/
    │   ├── fixtures/                    # Synthetic WhatsApp (.txt) + 20-file .eml corpus (EN + Hinglish)
    │   ├── import_and_extraction.rs     # Offline extraction precision/recall, review/dedup, Quick Capture & lock tests
    │   ├── reminders_and_notifications.rs # Deterministic fake-clock scheduler, Done/Snooze 1h, privacy & adapter tests
    │   ├── shortcut_lifecycle.rs        # Shortcut coordinator, state recovery, debounce & WindowManager tests
    │   ├── storage_security.rs          # End-to-end encryption, fail-closed, v1-v4 migrations, CRUD & Secret Service tests
    │   ├── sync_security.rs             # Noise XXpsk3/IK, MITM, replay, forged Ed25519 sigs, frame caps, revocation & leak tests
    │   └── sync_e2e.rs                  # Full multi-vault pairing, offline convergence, tombstones, conflicts & A<->B<->C relay tests
    └── src/
        ├── main.rs                      # Application entrypoint + Wayland/NVIDIA explicit sync guard
        ├── lib.rs                       # AppState, startup unlock, shortcut, reminder & sync engine wiring, -Embedding COM mode
        ├── window_manager.rs            # Async lazy WebView lifecycle state machine & unit tests
        ├── commands/mod.rs              # Async IPC commands (CRUD, Quick Capture, import, reminder status, sync & conflicts)
        ├── domain/                      # Normalized Promise, Import, Reminder & Sync models, PromiseExtractor trait
        ├── extraction/                  # Offline WhatsApp/EML parsers, English+Hinglish date parser, RuleBasedPromiseExtractor
        ├── notifications/               # Platform NotificationBackend trait, privacy-safe payload codec, Linux D-Bus & Windows WinRT/COM
        ├── reminders/                   # Event-driven Condvar scheduler, DST/09:00 policy, retry/batching & action handler
        ├── shortcuts/                   # Cross-platform global shortcut coordinator & platform backends
        ├── sync/                        # Noise XXpsk3 pairing + SAS, Noise IK TCP engine, mDNS discovery & QR encoder
        ├── services/                    # PromiseService offloading blocking SQLCipher, extraction, reminder & sync state transitions
        ├── storage/                     # SQLCipher connection, KeyProvider, migrations (v1-v4), repository, sync_repository, errors
        └── platform/                    # Tray + Linux (0700/0600) / Windows isolated platform helpers
```

---

## Encrypted Local Storage Architecture (Phase 2)

### SQLCipher Encryption & Connection Hardening

- **Bundled SQLCipher (`rusqlite 0.43.0` + `bundled-sqlcipher-vendored-openssl`):** Compiles SQLCipher `4.20.0 community` with vendored OpenSSL (`openssl-src 300.6.1+3.6.3`) directly into the binary — zero reliance on external system SQLCipher packages and zero plaintext SQLite fallback.
- **Database Location & Permissions:**
  - Resolved via Tauri's `app.path().app_local_data_dir()` as `ora.db`:
    - **Linux:** `~/.local/share/ai.projectora.oratray/ora.db` (directory hardened to `0700`; `ora.db`, `ora.db-wal`, and `ora.db-shm` hardened to `0600` in [`platform/linux.rs`](src-tauri/src/platform/linux.rs)).
    - **Windows:** `%LOCALAPPDATA%\ai.projectora.oratray\ora.db` under the user profile directory protected by user NTFS ACLs (with safe migration from legacy `%APPDATA%`, handled in [`platform/windows.rs`](src-tauri/src/platform/windows.rs) and [`storage/connection.rs`](src-tauri/src/storage/connection.rs); untested on Windows host).
- **Raw Key Setup & Verification Order (`storage/connection.rs`):**
  1. Passes the 256-bit key as zeroized SQLCipher raw blob format `x'<64 hex digits>'` directly via `Connection::key` (`sqlite3_key_v2`), avoiding SQL string interpolation and bypassing unnecessary passphrase KDF re-derivation.
  2. Immediately verifies `PRAGMA cipher_version` returns a non-empty SQLCipher version string.
  3. Immediately verifies `SELECT count(*) FROM sqlite_master` succeeds before any schema writes or migrations run.
  4. Enables `PRAGMA foreign_keys = ON`, `PRAGMA busy_timeout = 5000`, `PRAGMA secure_delete = ON`, and `PRAGMA journal_mode = WAL` (encrypting both `ora.db` and `ora.db-wal` page frames).
- **Single Connection + Zero Polling:** `StorageService` unlocks once via blocking initialization and retains one mutex-guarded connection in Rust memory across lazy WebView open/destroy cycles, eliminating repeated OS keyring lookups during reads/writes and avoiding any background polling timers. All commands offload DB operations onto `tauri::async_runtime::spawn_blocking`.

### OS Keyring Management (`KeyProvider`)

- **Credential Identity:**
  - **Service:** `ai.projectora.oratray`
  - **Account:** `sqlcipher-master-key-v1`
  - **Secret:** 32 cryptographically random bytes (`256`-bit key generated via OS CSPRNG `getrandom::fill`).
- **Key Handling & Zeroization:**
  - `MasterKey` derives `Zeroize` + `ZeroizeOnDrop`, implements redacted `Debug` (`MasterKey([REDACTED])`), and converts into a `Zeroizing<Vec<u8>>` raw key spec strictly when calling `sqlite3_key_v2`.
  - Keys are stored via `keyring::Entry::set_secret(&[u8])` / `get_secret()` rather than password UTF-16 helpers to preserve binary fidelity across OS backends.
  - Keys are **never** logged, returned over Tauri IPC, written to environment variables/CLI flags, or stored in keyfiles.
- **Platform Backends (`keyring 4.2.0`, `v1`):**
  - **Linux (`zbus-secret-service-keyring-store 1.0.1`):** Communicates over session D-Bus with `org.freedesktop.secrets` (verified live on Omarchy with `gnome-keyring-daemon`).
  - **Windows (`windows-native-keyring-store 1.1.0`):** Targets Windows Credential Manager generic credentials (`CredWriteW` / `CredReadW` / `CredFree`).

### Initialization & Fail-Closed Recovery Matrix (Cases A–F)

| Case | State on Startup | Behavior Implemented |
|---|---|---|
| **A** | `ora.db` missing + keyring entry missing | Generates 256-bit key (`getrandom`), persists key to OS keyring **first** (aborting before creating any DB file if keyring write fails), then creates/verifies/migrates `ora.db` with `0700`/`0600` permissions. |
| **B** | `ora.db` exists + keyring entry exists | Opens existing file without `SQLITE_OPEN_CREATE`, applies key, verifies `PRAGMA cipher_version` + `SELECT count(*) FROM sqlite_master`, configures pragmas, runs pending migrations. |
| **C** | `ora.db` exists + keyring entry missing | **FAILS CLOSED** (`MissingKeyForExistingDatabase`). Never overwrites `ora.db`, never generates a replacement key; keeps tray running and surfaces a recovery error card. |
| **D** | Keyring locked / unavailable | **FAILS CLOSED** (`KeyringUnavailable`). Never falls back to plaintext SQLite and never writes a keyfile; keeps tray running with `Retry Unlock` recovery UI. |
| **E** | `ora.db` exists + decryption fails or file is invalid | **FAILS CLOSED** (`CorruptOrWrongKey`). Preserves existing `ora.db` byte-for-byte without truncating or reinitializing over it; reports explicit integrity/mismatch error. |
| **F** | `ora.db` missing + keyring entry exists | Reuses the existing keyring key without overwriting it to initialize a fresh encrypted `ora.db`. |

### Database Schema & Migrations

Applied transactionally (`TransactionBehavior::Immediate`) in [`src-tauri/src/storage/migrations.rs`](src-tauri/src/storage/migrations.rs):

1. `schema_migrations (version INTEGER PRIMARY KEY NOT NULL, name TEXT NOT NULL, applied_at_ms INTEGER NOT NULL) STRICT`
   - Rejects mismatched migration names and refuses to open databases created by newer unknown schema versions (`applied > latest_supported`).
2. `promises` (`STRICT` table):
   - `id TEXT PRIMARY KEY NOT NULL` (UUIDv7)
   - `action_text TEXT NOT NULL CHECK (length(trim(action_text)) > 0)`
   - `counterparty TEXT`
   - `owner TEXT NOT NULL DEFAULT 'me' CHECK (owner IN ('me', 'other', 'mutual'))`
   - `raw_input TEXT NOT NULL CHECK (length(trim(raw_input)) > 0)`
   - `source_type TEXT NOT NULL CHECK (source_type IN ('manual', 'quick_capture', 'whatsapp', 'email'))`
   - `source_ref TEXT`
   - `due_at_ms INTEGER CHECK (due_at_ms IS NULL OR due_at_ms >= 0)`
   - `due_has_time INTEGER NOT NULL DEFAULT 1 CHECK (due_has_time IN (0, 1))` (`0` = date-only deadline; UI never invents a fake clock time)
   - `due_timezone TEXT NOT NULL CHECK (length(trim(due_timezone)) > 0)`
   - `due_confidence TEXT NOT NULL DEFAULT 'none' CHECK (due_confidence IN ('exact', 'inferred', 'ambiguous', 'none'))`
   - `import_fingerprint TEXT` (nullable SHA-256 candidate key indexed via unique partial index `idx_promises_import_fingerprint` for idempotent re-imports)
   - `status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'done', 'cancelled'))`
   - `created_at_ms INTEGER NOT NULL`
   - `updated_at_ms INTEGER NOT NULL`
   - `completed_at_ms INTEGER`
   - `snoozed_until_ms INTEGER` (Domain rule: snoozing preserves `status = 'open'` and never sets completion)
3. **Import Tracking & Deduplication Tables (`Migration v2: import_tracking_and_due_time`):**
   - `import_batches` (`STRICT`): records committed source batch metadata (`id`, `source_type`, `source_name`, `source_hash`, `total_messages`, `candidate_count`, `accepted_count`, `rejected_count`, `created_at_ms`).
   - `import_fingerprints` (`STRICT`): stores per-candidate SHA-256 `fingerprint` (`PRIMARY KEY`), `source_type`, `decision` (`'accepted'` | `'rejected'`), nullable `promise_id` (`REFERENCES promises(id) ON DELETE SET NULL`), `source_ref`, and timestamps — rejected candidates never create rows in `promises`, yet remain remembered as `"Previously skipped"` on future re-imports across restarts.
4. **Reminder Delivery Tracking Table (`Migration v3: reminder_state_tracking`):**
   - `promise_reminders` (`STRICT`, `promise_id TEXT PRIMARY KEY REFERENCES promises(id) ON DELETE CASCADE`): stores `reminder_presented` (`0|1`), `presented_due_ms`, `last_notified_at_ms`, `delivery_attempts`, `next_retry_at_ms`, `last_delivery_error`, `active_delivery_token`, `os_notification_id`, and `updated_at_ms`. Persists presented/retry state across app restarts and ensures atomic token-checked `Done` / `Snooze 1 hour` idempotency.
5. **Sync, Causal Versioning & Conflict Tables (`Migration v4: sync_and_conflict_tracking`):**
   - Extends `promises` with `sync_version`, `last_origin_device_id`, and `last_origin_seq` while transactionally backfilling pre-existing rows when sync identity initializes.
   - Adds `STRICT` tables `sync_metadata`, `sync_devices`, `sync_known_origins`, `sync_changes` (append-only Ed25519-signed `upsert` / `tombstone` log), `sync_seen_changes`, `sync_peer_heads`, `sync_tombstones`, `sync_conflicts` (partial unique index on unresolved `entity_id`), and `sync_used_nonces`. See [`SYNC_DESIGN.md`](SYNC_DESIGN.md).
6. **Indexes:**
   - `idx_promises_open_due_sort` on `(status, CASE WHEN due_at_ms IS NULL THEN 1 ELSE 0 END, due_at_ms ASC, created_at_ms DESC, id ASC)` — keeps dated open promises sorted earliest-first with undated promises grouped cleanly afterward.
   - `idx_promises_updated_at` on `(updated_at_ms DESC)`.
   - Partial index `idx_promises_status_completed` on `(status, completed_at_ms DESC) WHERE status != 'open'`.
   - Unique partial index `idx_promises_import_fingerprint` on `promises(import_fingerprint) WHERE import_fingerprint IS NOT NULL`.
   - Partial index `idx_promise_reminders_retry` on `promise_reminders(next_retry_at_ms) WHERE next_retry_at_ms IS NOT NULL`.

---

## System-Wide Quick Capture Architecture (Phase 3A)

Ora registers a real system-wide Quick Capture action (`quick-capture`, preferred trigger `Ctrl+Shift+Space`) that wakes the panel directly in Quick Capture mode and focuses `#quick-capture-input` even when another application is focused and no Ora WebView exists.

### Cross-Platform & Session Backends

- **Linux — Wayland (`src-tauri/src/shortcuts/wayland.rs`):**
  - Uses XDG Desktop Portal `org.freedesktop.portal.GlobalShortcuts` via `ashpd 0.13` (`CTRL+SHIFT+space`, `parent_window = ""` so startup stays headless with zero WebKit processes).
  - Performs best-effort `org.freedesktop.host.portal.Registry.Register("ai.projectora.oratray")` when a matching desktop file exists, listens continuously to `Activated`, `ShortcutsChanged`, and `Session::Closed` signals over D-Bus without polling timers, and exposes `ConfigureShortcuts` when supported by portal v2+.
  - **Hyprland / `xdg-desktop-portal-hyprland` (`1.4.1-2`) behavior:** `BindShortcuts` registers the action cleanly but returns `trigger_description = ""` (`Needs Key` / `RegisteredUnbound` in Ora) when no compositor `global` bind exists yet, because XDPH ignores `preferred_trigger` hints and requires the user to bind the registered action explicitly with Hyprland's `global` dispatcher. Ora preserves `Needs Key` / `RegisteredUnbound` until a real compositor key binding exists.
  - **Discovering & binding on Omarchy / Hyprland (`0.56.2`):**
    1. Launch Ora from its installed desktop-entry path (with `ai.projectora.oratray.desktop` installed, `Registry.Register("ai.projectora.oratray")` maps it directly to `ai.projectora.oratray:quick-capture`; packaged `.desktop` files under another filename/unit derive `<app_id>` from that desktop-entry systemd unit).
    2. Inspect the exact registered shortcut ID while Ora is running:
       ```bash
       hyprctl globalshortcuts | grep -F "Open Ora Quick Capture"
       ```
    3. Add a copyable binding in `~/.config/hypr/bindings.lua` using the exact `<app_id>:quick-capture` reported above (for an `ai.projectora.oratray.desktop` install, `ai.projectora.oratray:quick-capture`):
       ```lua
       o.bind("CTRL + SHIFT + SPACE", "Ora Quick Capture", hl.dsp.global("ai.projectora.oratray:quick-capture"))
       ```
       (Or in classic `hyprland.conf`: `bind = CTRL SHIFT, space, global, ai.projectora.oratray:quick-capture`), then apply and verify with `hyprctl reload && hyprctl configerrors`. Ora never modifies `~/.config/hypr/*` files automatically.
- **Linux — X11 (`src-tauri/src/shortcuts/x11.rs`):**
  - Selected strictly when session inspection (`detect_linux_session_from_env`) detects X11 (never launched under Wayland/XWayland).
  - Pure event-driven `x11rb` `GrabKey` (handling Lock/Mod2/NumLock combinations cleanly) paired with a wakeup pipe and kernel `libc::poll(2)` loop (zero timer polling); cleanly detects `BadAccess` hotkey conflicts (`AlreadyInUse`) and ungrabs on shutdown.
- **Windows 10/11 (`src-tauri/src/shortcuts/windows.rs`, pending Windows host verification):**
  - Uses native Win32 `RegisterHotKey` via `global-hotkey 0.11`, marshaled onto Tauri's Win32 UI thread through `AppHandle::run_on_main_thread` and enforced at runtime with a `ThreadId` guard so hotkey registration/teardown runs on the same Windows message-pump thread.
- **Unsupported Sessions (`UnsupportedPlatform` / `PortalUnavailable`):**
  - Headless TTYs, missing `GlobalShortcuts` portals, or unsupported displays degrade explicitly with actionable status details while Quick Capture remains reachable via the tray icon and tray menu.

### Shortcut Coordinator, Debounce & Lifecycle Safety (`src-tauri/src/shortcuts/mod.rs`)

- **Default Shortcut & UI Feedback:** Preferred default shortcut is `Ctrl+Shift+Space`. Both the tray panel banner (`Global shortcut: ...`) and **Settings & Status** expose `WaitingForAuthorization`, `Active`, `RegisteredUnbound` (`Needs Key`), `ReboundExternally`, `DeniedByUser`, `PortalUnavailable`, `AlreadyInUse`, `RegistrationFailed`, and `UnsupportedPlatform` states along with **Retry Global Shortcut** and interactive **Configure in System Settings** (portal v2+) actions.
- **Tray Menu Label Truth:** The tray menu reflects compositor truth dynamically (`Quick Capture (Ctrl+Shift+Space)` / `<active trigger>` only when actively bound; plain `Quick Capture` when unbound or unavailable).
- **Safe Rapid Triggers & Teardown:** A generational state machine (`ShortcutCoordinator`) ignores stale async signals, drops repeated triggers inside a `250 ms` cooldown, routes activations safely across `Idle`, `Creating`, `Open`, `Destroying`, and `QuitRequested` states in [`WindowManager`](src-tauri/src/window_manager.rs) without opening duplicate windows, checks fail-closed vault status in `take_panel_intent` before focusing Quick Capture, and tears down handles idempotently before exit.

---

## Conversation Import & Offline Extraction Architecture (Phase 3B)

Ora imports conversations and extracts commitments strictly locally and deterministically — zero network requests, zero telemetry, and zero uploads of message bodies.

### Supported Input Formats & How to Export

1. **WhatsApp Text Exports (`.txt`):**
   - *Export steps:* In WhatsApp (Android/iOS/Desktop) open a chat -> **More -> Export chat -> Without media** and save the `.txt` file.
   - *Parser (`src-tauri/src/extraction/whatsapp.rs`):* Streaming UTF-8 reader (`BufReader`, strict valid-UTF-8 check with clear error on binary/non-UTF-8 inputs) supporting Indian/Android/desktop `DD/MM/YY(YY)` + 12h AM/PM (including Unicode U+202F narrow no-break space and U+200E markers), 24-hour `HH:MM(:SS)`, bracketed `[DD/MM/YYYY, HH:MM:SS]`, multiline continuation messages, system notice filtering (encryption banners, group creation/member changes), and graceful handling of URLs/colons/emojis and malformed dates (flagged with warnings instead of panicking).
2. **Email Folder (`.eml` files):**
   - *Export steps:* Place `.eml` message files exported from Thunderbird, Apple Mail, Outlook, or Gmail (**Download message**) into a local folder. Non-`.eml` files are skipped gracefully.
   - *Parser (`src-tauri/src/extraction/eml.rs`):* Offline MIME parsing via `mail-parser 0.11` (`full_encoding`), decoding RFC 2047 subjects/sender names and non-UTF-8 charsets (e.g. ISO-8859-1 / Windows-1252), preferring `text/plain` parts, safely stripping HTML `<script>`/`<style>` tags when HTML-only, removing quoted reply/forward histories (`>`, `On ... wrote:`, `-----Original Message-----`, `-- ` signatures), deduplicating identical `Message-ID` files inside the folder, and surfacing missing/invalid `Date` headers as explicit warnings.
3. **Quick Capture NLP Extraction (`capture_quick_promise`):**
   - Uses [`extract_quick_capture_interpretation`](src-tauri/src/extraction/rule_extractor.rs#L140) anchored to the exact capture timestamp in the user's OS timezone (`iana-time-zone`) to pre-populate counterparty and due date/time locally inside the encrypted SQLCipher database.

### Clean Pluggable Architecture (`domain/import.rs` & `extraction/`)

- **Stage 1 — Source Importers (`whatsapp.rs`, `eml.rs`):** Parse raw files into normalized [`NormalizedMessage`](src-tauri/src/domain/import.rs#L49) records with [`MessageSourceMetadata`](src-tauri/src/domain/import.rs#L35) and SHA-256 dedup fingerprints (`import_batches` / `import_fingerprints`).
- **Stage 2 — Pluggable Extractor Trait ([`PromiseExtractor`](src-tauri/src/domain/import.rs#L138-L149)):** Exposes `extractor_id(&self)` and `extract_from_message(&self, message: &NormalizedMessage, ctx: &ExtractionContext) -> Vec<ExtractionCandidate>`. A future local or opt-in AI extractor can implement `PromiseExtractor` without altering the WhatsApp/EML parsers, review UI, or encrypted SQLCipher storage layer.
- **Stage 3 — Deterministic Rule Extractor ([`RuleBasedPromiseExtractor`](src-tauri/src/extraction/rule_extractor.rs#L96)):** Conservative pattern pipeline rejecting questions (`can you`, `kya tum`, `bhejoge`), requests/imperatives (`please send`, `bhej do`, `kar dena`), hypotheticals/conditionals (`maybe`, `might`, `if I can`, `shayad`, `agar`, `koshish`), negations/cancellations (`won't`, `nahi bhej paunga`, `cancel`), past-tense completions (`already sent`, `bhej diya`), and third-party statements (`Rohan will send`, `bhejega`), while accepting first-person English and Hinglish commitments (`I'll`, `I will`, `will send ...`, `bhej dunga`, `kar dungi`, comma-split past-then-future Hinglish clauses).
- **Stage 4 — Human-in-the-Loop Review & Atomic Persistence (`ImportReviewSheet.tsx` & `storage/repository.rs`):** Scan results never auto-save into `promises`. Users review every candidate's explanation/source excerpt, edit description, counterparty, or date/time, accept/reject items individually or in bulk, and commit transactionally (`TransactionBehavior::Immediate`). If the vault is locked, `preview` and `commit` fail closed cleanly before parsing or writing.

### Deterministic English & Hinglish Date/Time Parser (`src-tauri/src/extraction/date_parser.rs`)

Built on `jiff 1.1` (`tzdb-bundle-always`):

- **Supported English:** `today`, `tonight`, `tomorrow` / `tmrw`, `day after tomorrow`, explicit weekdays (`by Friday`, `on Monday`, `next Monday`), `EOD` / `end of day`, 12-hour/24-hour clock times (`by 6 PM`, `at 17:00`, `Friday 5pm`), part-of-day hints (`tomorrow morning` -> `09:00`, `afternoon` -> `15:00`, `evening` -> `18:00`, `tonight` -> `20:00`), `DD Month YYYY`, `YYYY-MM-DD`, `DD/MM(/YY(YY))`.
- **Supported Hinglish:** `aaj`, `aaj shaam`, `aaj raat`, `kal`, `kal tak`, `kal subah`, `kal shaam`, `parso` / `parson`, `<weekday> tak`, `<weekday> ko <N> baje`, `kal 5 baje tak`, `subah/shaam/dopahar/raat <N> baje`.
- **Semantics & Limitations:**
  - Relative dates always anchor against the originating message timestamp (or capture timestamp for Quick Capture) in the local timezone (`Asia/Kolkata` / host `iana-time-zone`), cleanly crossing month/year boundaries, leap years (`29 Feb`), and DST transitions.
  - **No fabricated clock times:** Date-only expressions (`by Friday`, `kal tak`, `parso`) set `due_has_time = false` (stored internally at 18:00 for open-list sorting only) so the UI displays a pure calendar date (`Due Dec 11`) without inventing a clock time.
  - Ambiguous numeric `DD/MM` vs `MM/DD` (where both `<= 12`) is flagged `Ambiguous` in preview; vague expressions (`next week`, `agle hafte`, `soon`), past references (`yesterday`, `beeta kal`, `last Friday`), idioms (`aaj kal`), and invalid dates (`29 Feb 2025`, `25:00`) refuse automatic due assignment and surface warnings. Missing years infer the upcoming occurrence relative to the message year without inventing dates across missing `Date` headers.
  - *Known rule/parser limitations:* Does not yet normalize full Devanagari/Hindi script (romanized Hinglish + English only), regional Indian holidays, recurring schedules (`every Monday`), or multi-clause coreference across separate messages.

---

## Native Reminder Engine & Actionable Notifications (Phase 4)

Ora runs a persistent, event-driven Rust reminder scheduler ([`ReminderEngine`](src-tauri/src/reminders/engine.rs)) wired directly into platform-native notifications ([`NotificationBackend`](src-tauri/src/notifications/mod.rs)). Both scheduling and **Done** / **Snooze 1 hour** action handling run completely inside Rust during `tauri::Builder::setup` and remain active even after the lazy WebView has been destroyed.

### Scheduler Semantics & Policies (`src-tauri/src/reminders/`)

- **Zero-Polling Event-Driven Waiting:** One `ora-reminder-engine` thread blocks cleanly on a `Condvar` until the exact next computed wakeup instant, bounded by a `60 s` wakeup ceiling (`DEFAULT_MAX_SLEEP_GRANULARITY`) to detect system sleep/resume, wall-clock shifts, and live host timezone switches (`iana-time-zone`) — **issuing zero SQLite queries when idle** unless a wakeup condition or promise mutation signal fires (`0.00%` idle CPU measured on Linux).
- **Timed vs. Date-Only Policy:**
  - Promises with `due_has_time = true` trigger at their exact UTC `due_at_ms`.
  - Date-only promises (`due_has_time = false`) schedule at **`09:00` local time** (`DEFAULT_DATE_ONLY_REMINDER_HOUR = 9`) in the user's current timezone via `jiff` (handling midnight boundaries and DST spring-forward/fall-back cleanly) **without ever mutating stored `promises.due_at_ms` or `due_has_time`**.
  - Open promises without `due_at_ms` (`None`), completed promises (`done`), and cancelled promises (`cancelled`) are ignored cleanly.
- **Persistent State, Atomic Claim & Retry Backoff:**
  - [`repository.rs`](src-tauri/src/storage/repository.rs) uses two-phase optimistic claim (`claim_due_reminder_dispatch` -> OS `send()` -> `record_reminder_delivery_result`) keyed by a per-dispatch UUIDv7 `delivery_token` inside encrypted `promise_reminders`.
  - If storage is locked (`!is_ready_cached()`), the scheduler skips cleanly without touching promises and wakes immediately when `retry_storage_unlock` succeeds.
  - Editing a deadline resets `promise_reminders` cleanly so updated due dates notify once at the new deadline.
  - Large startup/wake overdue backlogs throttle to at most **`3` notifications per burst** separated by a **`30 s` stagger**, and failed deliveries (e.g. notification daemon restarting) use bounded backoff steps (`15 s -> 30 s -> 60 s -> 300 s -> 900 s`).
- **Notification Actions (`Done` & `Snooze 1 hour`):**
  - **Done:** Atomically transitions `Open -> Done`, sets `completed_at_ms`, clears `snoozed_until_ms`, deletes the `promise_reminders` row, and dismisses the OS notification ID.
  - **Snooze 1 hour:** Advances `snoozed_until_ms = action_time_ms + 3_600_000`, preserves original `due_at_ms` and `due_has_time` intact, resets presented flags so the reminder re-fires at the snooze horizon, and persists across app restarts.
  - **Idempotent Token Guard:** Every action callback checks the consumed `active_delivery_token`, ignoring duplicate OS signals or mismatched tokens so **Snooze 1 hour** never double-extends (`+2h`) and malformed/forged payloads never affect unrelated promises.
  - **UI Sync & Restrained Content:** Content uses `"Ora — Promise due"` and a single-line sanitized `<= 200` character summary (`action_text` + optional counterparty), never exposing imported raw excerpts, file paths, or keyring metadata. When `Done` or `Snooze 1 hour` changes data, `"ora://promises-updated"` is emitted **only** if `"main"` already exists (never waking the WebView).

### Native Platform Notification Backends (`src-tauri/src/notifications/`)

| Platform | Backend Implementation | Capabilities & Action Delivery |
|---|---|---|
| **Linux (Wayland / X11)** | Direct [`zbus 5`](src-tauri/src/notifications/linux.rs) client over session D-Bus `org.freedesktop.Notifications` | Queries `GetCapabilities` (`actions` required; surfaces honest `ActionsUnsupported` / `ServerUnavailable` diagnostics in **Settings & Status** without spoofing), calls `Notify` synchronously with `["done", "Done", "snooze_1h", "Snooze 1 hour"]`, receives `ActionInvoked` / `NotificationClosed` on a single shared `MessageIterator` signal thread, and supports `CloseNotification`. Avoided `tauri-plugin-notification 2.8.1` because its desktop `show()` fires & forgets errors inside async tasks and lacks Linux capability verification + Windows Action Center persistence. |
| **Windows 10 / 11** *(audited in Phase 5A; CI passed; live Windows host verification pending)* | [`windows 0.62`](src-tauri/src/notifications/windows.rs) WinRT `ToastNotifier` (`Scenario="reminder"`, `activationType="background"`) + COM [`INotificationActivationCallback`](src-tauri/src/notifications/windows.rs) + [`nsis/hooks.nsh`](src-tauri/nsis/hooks.nsh) + [`WindowsSingleInstanceGuard`](src-tauri/src/platform/windows.rs) | Enforces single tray instance via `Local\ai.projectora.oratray.instance` + `HWND_MESSAGE` wakeup window while allowing headless `-Embedding` COM launches; stamps `ai.projectora.oratray` AUMID, registers `HKCU\Software\Classes\CLSID\{B5F8D34A-...}\LocalServer32` + `AppUserModelId\ai.projectora.oratray` (`CustomActivator`), stamps `PKEY_AppUserModel_ToastActivatorCLSID` on matching Start Menu/Desktop `.lnk` shortcuts, validates COM AUMID & opaque `ora:v1:` arguments, runs zero-poll `GetMessageW` `-Embedding` loops, and cleans COM/AUMID registry entries on uninstall. |

---

## Device Pairing, End-to-End Encrypted Sync & Conflict Resolution (Phase 5B)

Ora synchronizes commitments across paired desktop devices over the local network **without a cloud server, hosted database, or master-key sharing** (see [`SYNC_DESIGN.md`](SYNC_DESIGN.md) for the full threat model and wire specification):

- **Independent Per-Device Keyrings & Vaults:** Each device retains its own randomly generated SQLCipher `ora.db` key (`sqlcipher-master-key-v1`) and a separate 86-byte binary OS keyring sync identity (`device-identity-v1` containing UUIDv4 `device_id`, X25519 Noise static secret, and Ed25519 signing secret). Missing/mismatched `device-identity-v1` fails sync closed rather than regenerating keys silently.
- **One-Time `Noise_XXpsk3` QR/Token Pairing + Mutual SAS Approval:**
  - Inviter generates a `300 s` single-use `ora-pair:v1:` token (`256`-bit CSPRNG `psk`, `128`-bit `nonce`, static X25519/Ed25519 keys, private LAN endpoints, zero promise data), rendered as a local SVG QR code ([`qrcode`](src-tauri/src/sync/pairing.rs)) with hidden plaintext and copy-to-clipboard action.
  - Joiner pins inviter static X25519 (`ConstantTimeEq`) and Ed25519 proof *before* Msg 3; Inviter enforces 3-attempt throttling, sends encrypted `PairReadyMsg` readiness confirmation before Joiner enters `AwaitingApproval` or nonces are recorded in `sync_used_nonces`, and **both displays show an identical 6-digit SAS verification code** that both users must mutually approve before pinning `sync_devices`.
- **Authenticated LAN Transport (`Noise_IK` + Optional mDNS):**
  - Reconnects mutually pin `sync_devices.noise_pubkey` inside `Noise_IK_25519_ChaChaPoly_SHA256`, enforce `<= 65,535` byte framing (`<= 32` ops / `<= 48 KB` batches), bind private LAN interfaces (`if-addrs`, rejecting public IP dials; `ORA_SYNC_LOOPBACK=1` + optional `ORA_SYNC_PORT` for isolated dual-instance testing), advertise zero-PII `_ora-sync._tcp.local.` hints (`mdns-sd`), and resolve simultaneous bidirectional (`AB-BA`) dials deterministically (`local_device_id < peer_device_id`) without deadlock.
- **Causal Replication, Multi-Hop Relay & Local-Only State:**
  - Mutations (`Upsert` & `Tombstone`) write atomically to `promises` / `sync_tombstones` and signed append-only `sync_changes` (`Ed25519 verify_strict`) inside `TransactionBehavior::Immediate`, propagating across 3-node multi-hop graphs (`A <-> B <-> C`) with `import_fingerprint` deduplication, per-peer ACK heads, and peer trust revocation (`sync_devices.trust_state = 'revoked'`).
  - `snoozed_until_ms` and `promise_reminders` stay strictly local and never emit sync traffic.
- **Explicit Conflict Review (`ConflictReviewSheet.tsx`):**
  - Concurrent offline writes (`update_vs_update`, `delete_vs_update`, `update_vs_delete`) are detected via per-origin `VersionVector` (`BTreeMap<String, u64>`), persisted in `sync_conflicts` without overwriting local state, surfaced as a **Conflicts (N)** badge, and resolved via **Keep Local**, **Use Remote**, or **Manual Merge** with deterministic convergence across all paired devices.

---

## Testing & Corpus Evaluation (Phases 2, 3A, 3B, 4, 5A & 5B)

Implemented across [`src-tauri/tests/storage_security.rs`](src-tauri/tests/storage_security.rs), [`src-tauri/tests/shortcut_lifecycle.rs`](src-tauri/tests/shortcut_lifecycle.rs), [`src-tauri/tests/import_and_extraction.rs`](src-tauri/tests/import_and_extraction.rs), [`src-tauri/tests/reminders_and_notifications.rs`](src-tauri/tests/reminders_and_notifications.rs), [`src-tauri/tests/sync_security.rs`](src-tauri/tests/sync_security.rs), [`src-tauri/tests/sync_e2e.rs`](src-tauri/tests/sync_e2e.rs), and crate unit tests (106 automated Rust tests passed on Linux: 66 unit + 40 integration; 104 passed on Windows CI: 64 unit + 40 integration):

- **Device Pairing, Sync Cryptography & Security (`tests/sync_security.rs` & unit tests):** Verifies Noise `XXpsk3` MITM rejection *before* Msg 3 on pinned static key mismatch, immediate wrong-PSK/expired/replayed-nonce/`second-use` rejection via `PairReadyMsg` + `sync_used_nonces`, `Noise_IK` rejection of unknown/revoked/key-substituted peers, strict Ed25519 signature & payload tampering checks (`sync_changes`), unknown schema/master-key/secret-key payload filtering, `> 65,535` byte frame rejection and truncated/dropout resilience, locked vault & missing `device-identity-v1` fail-closed guards, and `VersionVector` lattice invariants.
- **Multi-Vault Sync E2E, Offline Convergence & Conflicts (`tests/sync_e2e.rs` & live Omarchy dual-instance E2E):** Tests independent SQLCipher vaults & keyrings completing QR/token pairing + 6-digit SAS approval, pre-pairing backfill convergence, Quick Capture / edit / complete / cancel / WhatsApp & `.eml` import replication (without leaking filesystem paths), notification `Done` replication, strictly local `snoozed_until_ms` isolation, `> 32` op multi-batch chunking + crash/resume without duplicates, `v1 -> v3 -> v4` incremental migration preserving legacy promises, `Keep Local` / `Use Remote` / `Manual Merge` / `delete_vs_update` conflict resolution, logical `Tombstone` deletion, and 3-node multi-hop relay (`A <-> B <-> C`) with non-repudiable origin signatures.
- **Native Reminders & Actionable Notifications (`tests/reminders_and_notifications.rs` & unit tests):** Uses deterministic [`ManualReminderClock`](src-tauri/src/reminders/schedule.rs#L44) and a thread-safe mock [`NotificationBackend`](src-tauri/src/notifications/mod.rs#L69) against isolated encrypted SQLCipher vaults to verify timed vs. date-only `09:00` local triggers, live timezone swaps & DST spring-forward/fall-back transitions, overdue `max 3` batch throttling + `30 s` stagger, transient failure retry backoff & recovery, sleep/resume + backward clock drift + restart without duplicate fires, vault unlock / deadline edit / import commit rescheduling, idempotent `Done` & `Snooze 1 hour` (including double-click protection, `+1h` persistence across restart, original deadline preservation, forged/invalid token rejection), headless execution with no WebView, privacy-safe notification truncation, Linux D-Bus capability/key parsing, and Windows WinRT XML escaping / COM AUMID & payload filtering (`notifications::windows::tests`).
- **Synthetic Import & Extraction Evaluation (`tests/fixtures/` & `tests/import_and_extraction.rs`):**
  - **Corpus Size:** `56` total raw entries (`36` WhatsApp lines in [`whatsapp_corpus.txt`](src-tauri/tests/fixtures/whatsapp_corpus.txt) — `18` gold commitments + `18` negative traps/system lines/questions/hypotheticals/negations/past-tense/third-party; `20` files in [`eml_corpus/`](src-tauri/tests/fixtures/eml_corpus) + `1` ignored `.txt` yielding `19` unique EML messages after intra-folder `Message-ID` dedup — `11` gold positives + `8` unique negatives) spanning English and Hinglish.
  - **Measured Corpus Metrics (`cargo test --test import_and_extraction`):** `TP = 29`, `FP = 0`, `FN = 0`, **Precision = `1.0000`**, **Recall = `1.0000`** on this synthetic evaluation set.
  - **Pipeline & Failure Tests:** Verifies review/edit/reject/commit persistence across vault reopen, SHA-256 dedup markers (`Already imported` & `Previously skipped`), atomic DB rollback on forced duplicate fingerprint error, fail-closed `preview`/`commit`/`capture_quick_promise` blocking when locked, custom [`PromiseExtractor`](src-tauri/src/domain/import.rs#L138) trait swap, binary non-UTF-8 rejection, and missing/malformed timestamp/header warnings.
- **Encrypted Storage & Fail-Closed Security (`tests/storage_security.rs`):** Keyring-first key generation, ciphertext/WAL verification, wrong/missing key rejection without mutation, Cases C–F fail-closed recovery, CRUD, sorting, snooze invariants, incremental `v1 -> v2 -> v3` migrations preserving existing data, concurrency, `0700`/`0600` permissions, and isolated Linux Secret Service / Windows Credential Manager roundtrip cleanup.
- **Global Shortcut Lifecycle (`tests/shortcut_lifecycle.rs`, `shortcuts::tests` & `shortcuts::windows::tests`):** Concurrency guard, portal unavailability/denial/conflict recovery, `RegisteredUnbound` + external rebind (`ShortcutsChanged`), X11 & Windows `RegisterHotKey` parsing, debounce coalescing, idempotent teardown, and `WindowManager` exit-guard routing.

---

## Lazy WebView Lifecycle & Linux Memory Benchmarks

### Platform Differences (Linux vs. Windows)

- **Linux (`webkit2gtk-4.1` on Wayland + SNI):** Destroying `"main"` via `WebviewWindow::destroy()` terminates `WebKitWebProcess`, leaving only `ora-tray` plus WebKitGTK's process-wide shared `WebKitNetworkProcess` reused across subsequent reopens.
- **Windows (`WebView2`, CI passed; interactive Windows host verification pending):** `WindowManager` creates WebViews off the UI thread (`tauri::async_runtime::spawn` + `spawn_blocking`) to prevent synchronous `WebviewWindowBuilder::build()` WebView2 deadlocks. Windows WebView2 runtime memory/teardown, `RegisterHotKey` behavior, WinRT Toast + COM `LocalServer32` `-Embedding` activation, NSIS installer COM/AUMID/shortcut setup & uninstall cleanup, and Credential Manager behavior require execution on a Windows 10/11 runner/host.

### Measured Linux Resource Usage (Omarchy 4.5.0 / Hyprland 0.56.2 / WebKitGTK 2.54.1)

Measured using [`scripts/measure_linux_idle.sh`](scripts/measure_linux_idle.sh) (recursive `/proc/[0-9]*/stat` process-tree discovery, `/proc/<pid>/smaps_rollup`, and `/proc/<pid>/stat` `utime + stime` interval CPU%):

| Phase / State | Processes Present | Aggregate RSS | Aggregate PSS | Private Memory | Interval CPU % | `< 200 MB` PSS Target |
|---|---|---:|---:|---:|---:|---|
| **Phase 1 Baseline (Hidden WebView alive)** | `ora-tray`, `WebKitNetworkProcess`, `WebKitWebProcess` | 562 MB | **304 MB** | — | — | Above target |
| **Phase 1.1 Startup Cold Idle** (`60.019 s`) | `ora-tray` only (`0` WebKit processes) | 98.07 MB (`93.53 MiB`) | **44.66 MB** (`42.59 MiB`) | 39.14 MB (`37.32 MiB`) | **0.00%** (`0` ticks) | **PASS** (RSS & PSS < 200 MB) |
| **Phase 1.1 Panel Visible** (`60.027 s`) | `ora-tray`, `WebKitNetworkProcess`, `WebKitWebProcess` | 567.10 MB (`540.83 MiB`) | 298.88 MB (`285.03 MiB`) | 241.03 MB (`229.86 MiB`) | 0.05% (`3` ticks) | Active panel |
| **Phase 1.1 Post-Dismiss Idle** (`60.022 s`) | `ora-tray`, shared `WebKitNetworkProcess` | 310.90 MB (`296.50 MiB`) | **159.44 MB** (`152.05 MiB`) | 124.98 MB (`119.19 MiB`) | **0.02%** (`1` tick) | **PASS** (PSS only; RSS > 200 MB) |
| **Phase 2 Startup Cold Idle** (`60.019 s`, SQLCipher + Secret Service active) | `ora-tray` only (`0` WebKit processes) | 105.91 MB (`101.01 MiB`) | **52.50 MB** (`50.07 MiB`) | 46.95 MB (`44.77 MiB`) | **0.00%** (`0` ticks) | **PASS** (RSS & PSS < 200 MB) |
| **Phase 2 Post-Dismiss Idle** (`60.021 s`, SQLCipher open, WebView destroyed) | `ora-tray` (`109.13 MiB` PSS), shared `WebKitNetworkProcess` (`49.01 MiB` PSS) | 316.58 MB (`301.92 MiB`) | **165.82 MB** (`158.14 MiB`) | 131.81 MB (`125.71 MiB`) | **0.02%** (`1` tick) | **PASS** (PSS only; RSS > 200 MB) |
| **Phase 3A Startup Cold Idle** (`15.019 s`, SQLCipher + Secret Service + `GlobalShortcuts` active) | `ora-tray` only (`0` WebKit processes) | 108.68 MB (`103.64 MiB`) | **59.32 MB** (`56.57 MiB`) | 54.27 MB (`51.75 MiB`) | **0.00%** (`0` ticks) | **PASS** (RSS & PSS < 200 MB) |
| **Phase 3A Post-Dismiss Idle** (`15.025 s`, after Quick Capture + Esc dismiss) | `ora-tray` (`113.83 MiB` PSS), shared `WebKitNetworkProcess` (`50.57 MiB` PSS) | 318.71 MB (`303.95 MiB`) | **172.39 MB** (`164.40 MiB`) | 135.04 MB (`128.78 MiB`) | **0.00%** (`0` ticks) | **PASS** (PSS only; RSS > 200 MB) |
| **Phase 4 Startup Cold Idle** (`8.019 s`, SQLCipher + Portal + `ReminderEngine` + `zbus` Notifications) | `ora-tray` only (`0` WebKit processes) | **110.42 MB** (`105.30 MiB`) | **67.88 MB** (`64.73 MiB`) | 62.98 MB (`60.06 MiB`) | **0.00%** (`0` ticks) | **PASS** (RSS & PSS < 200 MB) |
| **Phase 4 Post-Dismiss Idle** (`16.024 s`, WebView destroyed, `ReminderEngine` active) | `ora-tray` (`125.64 MiB` PSS), shared `WebKitNetworkProcess` (`52.43 MiB` PSS) | **322.78 MB** (`307.83 MiB`) | **186.72 MB** (`178.07 MiB`) | 147.07 MB (`140.25 MiB`) | **0.00%** (`0` ticks) | **PASS** (PSS only; RSS > 200 MB) |
| **Phase 5B Startup Cold Idle** (`30.018 s`, SQLCipher + `ReminderEngine` + `SyncEngine` TCP/`mdns-sd` + Tray) | `ora-tray` only (`0` WebKit processes) | **110.54 MB** (`105.42 MiB`) | **59.60 MB** (`56.84 MiB`) | 52.27 MB (`49.85 MiB`) | **0.33%** (`10` ticks) | **PASS** (RSS & PSS < 200 MB) |
| **Phase 5B Post-Dismiss Idle** (`30.026 s`, WebView destroyed, `SyncEngine` + `ReminderEngine` active) | `ora-tray` (`173.87 MiB` PSS), shared `WebKitNetworkProcess` (`49.89 MiB` PSS) | **383.85 MB** (`366.07 MiB`) | **234.63 MB** (`223.76 MiB`) | 193.04 MB (`184.10 MiB`) | **0.47%** (`14` ticks) | **ABOVE TARGET** (Private < 200 MB; RSS & PSS > 200 MB) |

#### Memory Accounting Transparency (Aggregate RSS vs. Aggregate PSS)

- **Historical Cold Startup (Phase 5B, tray-only, `0` WebKit processes):** RSS **`110.54 MB`**, PSS **`59.60 MB`**, CPU **`0.33%`** — below `200 MB` under both RSS and PSS accounting.
- **Historical Post-Dismiss Idle (Phase 5B, WebView destroyed, `ora-tray` + shared `WebKitNetworkProcess`):** Aggregate RSS **`383.85 MB`**, Aggregate PSS **`234.63 MB`**, Private **`193.04 MB`**, CPU **`0.47%`** (measured over `30.026 s` on an isolated Omarchy 4.5.0 / Hyprland session).
- **Why Aggregate RSS and PSS differ:** Aggregate RSS sums every resident page mapped into each process independently, double-counting shared libraries (WebKitGTK, GTK, GLib, Mesa/GPU driver mappings, OpenSSL) resident in both `ora-tray` and `WebKitNetworkProcess`. Proportional Set Size (PSS from `/proc/<pid>/smaps_rollup`) attributes each shared page fractionally (`1 / share_count`). Once WebKitGTK spawns its shared `WebKitNetworkProcess` on first panel open alongside the Phase 5B Noise/`mdns-sd` background threads, **Phase 5B post-dismiss Aggregate RSS (`383.85 MB`) and Aggregate PSS (`234.63 MB`) both exceed `200 MB`** — so Ora does **not** claim to stay below `200 MB` post-dismiss in Phase 5B (while cold tray startup remains well under `200 MB` in both RSS and PSS).

---

### Fresh source measurements (December 6, 2026)

The optimized build bounds glibc allocator arenas and trims free heap pages after WebView destruction. The sync retry scheduler also prunes revoked peers and defers retries when the vault is unavailable. These changes do not kill WebKit helper processes.

30-second process-tree samples on Omarchy, with the window count verified at 1 on open and 0 after dismissal. Measurements are peaks in decimal MB; CPU is interval usage as a percentage of one core.

| Source/state | Peak RSS | Peak PSS | Peak private | CPU |
|---|---:|---:|---:|---:|
| ee7603c cold tray | 111.75 MB | 61.88 MB | 57.60 MB | 0.63% |
| ee7603c after dismissal | 327.69 MB | 181.25 MB | 148.53 MB | 0.80% |
| Optimized source cold tray | 111.52 MB | 62.63 MB | 58.52 MB | 0.70% |
| Optimized source after dismissal | 319.58 MB | 175.84 MB | 142.67 MB | 0.73% |

These are separate samples, not a controlled statistical performance study. Current PSS is under 200 MB in both sampled idle states, but aggregate RSS is still above the limit after dismissal. Historical measurements also exceeded 200 MB PSS, so this is not a universal guarantee. Raw measurement logs and test evidence are in [verification/](verification/). A Windows process-tree sampler is provided at [scripts/measure_windows_idle.ps1](scripts/measure_windows_idle.ps1), pending native execution.

## Known Limitations & Features Not Implemented Yet

- **Linux post-dismiss memory is not universally below 200 MB:** latest peak PSS is 175.84 MB, but aggregate RSS is 319.58 MB after dismissal. The retained WebKit network process and shared libraries contribute; historical PSS also exceeded 200 MB. Cold tray idle passes both measures. See the fresh benchmark table above.
- **Windows CI passed; native Windows desktop runtime untested:** [`.github/workflows/windows-ci.yml`](.github/workflows/windows-ci.yml) is configured for `windows-latest` (`x86_64-pc-windows-msvc` >= `1.92.0`, `npm ci`, `typecheck`, `build`, `cargo fmt --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --verbose`, `npx tauri build --bundles nsis --verbose`, NSIS output check & artifact upload), and all steps passed in [run 47634450846](https://github.com/roonakyadav/project-ora/actions/runs/47634450846). Windows Credential Manager runtime interaction, NTFS permissions verification, live Win32 `RegisterHotKey`, Windows COM `rfd` dialogs, live WinRT `Scenario="reminder"` toasts, Action Center COM `-Embedding` invocation after quit, Windows Defender Firewall local sync prompts, NSIS install/uninstall UX, and WebView2 idle benchmarks have not been executed on a physical Windows 10/11 host yet.
- **Same-LAN / Direct Reachability Requirement for Sync:** Phase 5B sync requires both devices to reach each other over private LAN interfaces (`10/8`, `172.16/12`, `192.168/16`, ULA `fc00::/7`) or direct local subnet/VPN routing (`ORA_SYNC_LOOPBACK=1` for local multi-instance testing). There is no cloud relay, NAT traversal, or port forwarding; AP/client-isolated public Wi-Fi or host firewalls blocking local TCP/mDNS UDP traffic will require private network firewall allow rules or direct `ip:port` reachability.
- **Revocation Scope:** Revoking a peer immediately blocks future Noise handshakes and relayed ops from that device on revoking peers, while offline revoked devices cannot be remotely wiped or notified until they attempt to reconnect and get rejected.
- **Linux desktops without D-Bus `actions` or with Do Not Disturb:** If `org.freedesktop.Notifications` omits `actions` from `GetCapabilities`, Ora refuses unactionable fallback notifications (`ActionsUnsupported`) and reports details in **Settings & Status**; when desktop Do Not Disturb / silencing is enabled, Quickshell records reminders into history silently without popup action banners until DND is lifted.
- **Linux X11 runtime & non-portal DEs not tested live:** The `x11rb` `GrabKey` backend compiles cleanly and passes key-parsing unit tests, while live X11 runtime behavior has not been executed on a Wayland-only host. Linux desktops or sessions without X11 or `org.freedesktop.portal.GlobalShortcuts` report `PortalUnavailable` / `UnsupportedPlatform` and rely on tray activation.
- **Native GTK/portal Browse modal not clicked automatically in headless Wayland E2E:** In Omarchy E2E tests, file/folder paths were typed directly into `#import-manual-path`; `rfd 0.18.0` (`gtk3` backend) compiles cleanly into `ora-tray` while interactive GTK file/folder chooser UX remains for manual desktop click verification.
- **Physical `Ctrl+Shift+Space` keypress NOT tested on Omarchy/Hyprland:** `xdg-desktop-portal-hyprland` registers `quick-capture` (`Needs Key` / `RegisteredUnbound`) without assigning a trigger key unless the user configures a `global` bind in `~/.config/hypr/bindings.lua` (`~/.config/hypr/*` was left untouched).
- **Windows `service_no_divider` target naming:** `windows-native-keyring-store 1.1.0` uses `service_no_divider = false` (target `sqlcipher-master-key-v1.ai.projectora.oratray`); verify target naming and blob persistence on Windows before final release packaging.
- **Rule-based extraction boundaries:** The Phase 3B extractor prioritizes low false-positive precision on explicit first-person English and romanized Hinglish commitments rather than Devanagari script, regional holidays, or implicit conversational obligations; precision/recall (`1.0000` / `1.0000`) is measured on the 56-message synthetic corpus, not wild external datasets.
- **No silent key recovery if user clears keyring:** By design (fail-closed), deleting the Secret Service / Credential Manager entry while retaining `ora.db` makes `ora.db` unrecoverable unless the original key is restored; deleting `device-identity-v1` disables sync until explicitly reset/re-paired with a new device identity.
- **Phase 6 visual redesign verified on Linux/WebKitGTK; Windows WebView2 visual check pending:** All redesigned Phase 6 Light/Dark views, vector iconography, native `<dialog>` behavior, and dual-instance LAN pairing/conflict flows are verified on Omarchy Linux / WebKitGTK; visual rendering inside Windows WebView2 remains pending interactive Windows host verification.
