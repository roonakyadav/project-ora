# Ora Tray — reviewer guide

## Try the application

[Download the preview installers](https://github.com/roonakyadav/project-ora/releases/tag/v0.1.0-rc.2) or follow the source build instructions in [README](README.md). Windows uses an unsigned NSIS x64 installer; Arch/Omarchy uses a source build. The release binaries are pinned to dcb63e1. [Watch the 40-second live capture/import recording](https://github.com/roonakyadav/project-ora/releases/download/v0.1.0-rc.2/Ora-Tray-demo.mp4).

1. Launch Ora. It should start in the tray without a main window. Open the panel.
2. Use the registered global hotkey from another application or the tray Quick Capture menu. Enter `Send the deck to Yash by Friday 5pm`. Verify the person and local deadline. Edit the result if needed.
3. Import the [synthetic WhatsApp export](src-tauri/tests/fixtures/whatsapp_corpus.txt) and [EML folder](src-tauri/tests/fixtures/eml_corpus). Review and reject a candidate, save the remaining candidates, and reimport to demonstrate deduplication.
4. Create two synthetic near-due promises. Use Snooze 1 hour from the first native notification and Done from the second. Verify the original deadline is preserved and completion persists after restart.
5. In Settings, check the encryption, shortcut and notification status. Switch appearance and reopen the tray.

Use synthetic data only. Do not record a personal desktop or expose real promise text, pairing tokens, keys, or credentials.

## Encrypted sync and conflict resolution

On two independent devices on the same private LAN, create an invitation on A, join on B, compare the six-digit verification codes, then approve on both. Add a promise on A and verify it appears on B. Disconnect both devices, edit the same promise differently, reconnect, inspect the conflict, select a resolution, and verify convergence. Revoke a peer and confirm that future sessions fail.

If a second machine is unavailable, demonstrate the isolated multi-vault integration tests instead, clearly describing them as automated tests rather than physical-device validation:

```sh
cargo test --manifest-path src-tauri/Cargo.toml --locked --test sync_e2e -- --nocapture --test-threads=1
cargo test --manifest-path src-tauri/Cargo.toml --locked --test sync_security -- --test-threads=1
```

See [SYNC_DESIGN.md](SYNC_DESIGN.md) for protocol, trust assumptions and limitations.

## Native Windows acceptance checklist

CI compilation and automated tests are not equivalent to interactive Windows desktop validation. Record OS/WebView2 versions and whether each check passed, failed or was not run.

| Check | Expected behavior |
| --- | --- |
| Install/start/restart/uninstall | Correct shortcuts, tray entry and COM registration |
| Tray and Escape | Panel opens and dismisses; background remains alive |
| Global hotkey | Quick Capture focuses from another application |
| Date parsing | Friday 5pm resolves locally; editing and clearing work |
| Keychain | Data survives restart; master key stored in Credential Manager |
| Import picker | Both synthetic fixture sources can be selected |
| Notification actions | Done and Snooze operate on the intended promise |
| Sync | Pair, disconnect, conflict, resolve, revoke |
| Resource measurement | Full process-tree idle memory and CPU, cold and post-dismiss |
| Visual layout | Readable in light and dark WebView2 |

## Recording outline (under 5 minutes)

| Time | Show |
| --- | --- |
| 0:00–0:25 | Tray-only launch and panel |
| 0:25–1:05 | Global hotkey, captured person/deadline |
| 1:05–1:50 | Import review and deduplication |
| 1:50–2:25 | Native notification actions |
| 2:25–3:30 | Pairing and conflict resolution (or isolated tests) |
| 3:30–4:15 | IPC, SQLCipher/keychain, reminder and sync architecture |
| 4:15–4:40 | Verified measurements, tests and honest remaining gaps |

A 40-second captioned actual-app recording is published with the release. It covers tray-menu capture and synthetic WhatsApp import, not the full list above. A longer narrated walkthrough with native notifications and two-device sync would provide stronger evidence. Explain decisions in your own words and be ready to change the code live.

## Code walkthrough preparation

- `commands/mod.rs` and `services/promise_service.rs`: IPC, validation and atomic mutation.
- `extraction/` and `domain/import.rs`: reference timestamps, date parsing and replaceable extractor.
- `storage/connection.rs` and `storage/key_provider.rs`: SQLCipher, OS keychain and fail-closed behavior.
- `reminders/engine.rs`: scheduling, retries, idempotence and local snooze.
- `sync/pairing.rs`, `sync/crypto.rs`, `storage/sync_repository.rs`: trust bootstrap, authenticated sessions, signed changes and version vectors.
- `window_manager.rs`: lazy WebView lifecycle and retained native engine memory.

Practice adding a date-parser regression test or changing the snooze duration, then run focused tests.
