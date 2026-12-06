import { useEffect, useRef, useState } from "react";
import {
  approvePairing,
  cancelPairing,
  joinPairing,
  rejectPairing,
  renameLocalDevice,
  renamePairedDevice,
  revokePairedDevice,
  startPairing,
  syncNow,
} from "../api/desktop";
import type { QrMatrix, SyncStatusSnapshot } from "../types/ora";
import {
  IconAlert,
  IconCheck,
  IconConflict,
  IconCopy,
  IconEye,
  IconEyeOff,
  IconQr,
  IconShield,
  IconSync,
} from "./Icons";
import { SheetHeader } from "./SheetHeader";

interface SyncSheetProps {
  syncStatus: SyncStatusSnapshot | null;
  onRefreshSync: () => Promise<void>;
  onOpenConflicts: () => void;
  onBack: () => void;
}

function QrSvg({ qr }: { qr: QrMatrix }) {
  const quiet = 2;
  const total = qr.width + quiet * 2;
  const rects: Array<{ x: number; y: number }> = [];
  for (let r = 0; r < qr.width; r++) {
    for (let c = 0; c < qr.width; c++) {
      if (qr.modules[r * qr.width + c] === 1) {
        rects.push({ x: c + quiet, y: r + quiet });
      }
    }
  }
  return (
    <div className="ora-qr-frame">
      <svg
        className="ora-qr-svg"
        viewBox={`0 0 ${total} ${total}`}
        width={124}
        height={124}
        shapeRendering="crispEdges"
        role="img"
        aria-label="Encrypted one-time pairing QR code"
      >
        <rect width={total} height={total} fill="#ffffff" />
        {rects.map((pt) => (
          <rect
            key={`${pt.x}-${pt.y}`}
            x={pt.x}
            y={pt.y}
            width={1}
            height={1}
            fill="#111317"
          />
        ))}
      </svg>
    </div>
  );
}

function formatTs(ms: number | null): string {
  if (ms === null) return "Never";
  return new Intl.DateTimeFormat(undefined, {
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
  }).format(new Date(ms));
}

export function SyncSheet({
  syncStatus,
  onRefreshSync,
  onOpenConflicts,
  onBack,
}: SyncSheetProps) {
  const [busy, setBusy] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [infoMsg, setInfoMsg] = useState<string | null>(null);
  const [editingLocalName, setEditingLocalName] = useState(false);
  const [localNameDraft, setLocalNameDraft] = useState("");
  const [joinToken, setJoinToken] = useState("");
  const [revealToken, setRevealToken] = useState(false);
  const [copiedToken, setCopiedToken] = useState(false);
  const [renamingPeerId, setRenamingPeerId] = useState<string | null>(null);
  const [peerNameDraft, setPeerNameDraft] = useState("");
  const [confirmRevokeId, setConfirmRevokeId] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const backBtnRef = useRef<HTMLButtonElement>(null);

  const activePairing = syncStatus?.activePairing ?? null;

  useEffect(() => {
    backBtnRef.current?.focus();
  }, []);

  useEffect(() => {
    if (!activePairing) {
      setRevealToken(false);
      setCopiedToken(false);
      return;
    }
    const timer = window.setInterval(() => setNowMs(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [activePairing]);

  const handleRenameLocal = async () => {
    if (!localNameDraft.trim()) return;
    setBusy(true);
    setErrorMsg(null);
    try {
      await renameLocalDevice(localNameDraft.trim());
      setEditingLocalName(false);
      await onRefreshSync();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleStartPairing = async () => {
    setBusy(true);
    setErrorMsg(null);
    setInfoMsg(null);
    try {
      await startPairing();
      setRevealToken(false);
      setCopiedToken(false);
      await onRefreshSync();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleJoinPairing = async () => {
    if (!joinToken.trim()) {
      setErrorMsg("Paste a pairing token (ora-pair:v1:...) from your other device.");
      return;
    }
    setBusy(true);
    setErrorMsg(null);
    setInfoMsg(null);
    try {
      await joinPairing(joinToken.trim());
      setJoinToken("");
      await onRefreshSync();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleCopyToken = async (token: string) => {
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(token);
        setCopiedToken(true);
        setInfoMsg("One-time pairing invitation copied to clipboard.");
        return;
      }
    } catch {
      /* Fallback below on WebKitGTK custom scheme */
    }
    try {
      const el = document.createElement("textarea");
      el.value = token;
      el.setAttribute("readonly", "");
      el.style.position = "fixed";
      el.style.opacity = "0";
      document.body.appendChild(el);
      el.select();
      const copied = document.execCommand("copy");
      document.body.removeChild(el);
      if (copied) {
        setCopiedToken(true);
        setInfoMsg("One-time pairing invitation copied to clipboard.");
        return;
      }
    } catch {
      /* Handled below */
    }
    setErrorMsg("Clipboard write unavailable; reveal token to copy manually.");
  };

  const handleSyncNow = async (deviceId?: string) => {
    setBusy(true);
    setErrorMsg(null);
    setInfoMsg(null);
    try {
      const summary = await syncNow(deviceId ?? null);
      if (summary.attemptedPeers === 0) {
        setInfoMsg("No trusted paired devices to sync yet.");
      } else {
        setInfoMsg(
          `Synced ${summary.succeededPeers}/${summary.attemptedPeers} device(s) · ${summary.totalAppliedOps} change(s) applied · ${summary.totalConflictsDetected} conflict(s).`
        );
      }
      await onRefreshSync();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  };

  const expiresInSec = activePairing
    ? Math.max(0, Math.floor((activePairing.expiresAtMs - nowMs) / 1000))
    : 0;

  return (
    <section className="ora-sheet" aria-labelledby="sync-sheet-title">
      <SheetHeader
        headingId="sync-sheet-title"
        title="Device Sync & Pairing"
        subtitle="Encrypted peer-to-peer LAN sync (Noise + Ed25519 · no cloud)"
        backRef={backBtnRef}
        onBack={onBack}
      />

      {errorMsg ? (
        <div className="ora-inline-error" role="alert">
          <span>{errorMsg}</span>
        </div>
      ) : null}

      {infoMsg ? (
        <div className="ora-sync-info-banner" role="status">
          {infoMsg}
        </div>
      ) : null}

      {!syncStatus?.identityReady ? (
        <div className="ora-recovery" role="alert">
          <div className="ora-empty-mark" aria-hidden="true">
            <IconAlert size={24} />
          </div>
          <h3 className="ora-empty-title">Device sync identity unavailable</h3>
          <p className="ora-empty-copy">
            {syncStatus?.identityErrorMessage ??
              "Unlock encrypted vault and OS keyring to enable device pairing and sync."}
          </p>
        </div>
      ) : (
        <div className="ora-sync-stack">
          <div className="ora-panel-group">
            <div className="ora-row-between">
              <div>
                <div className="ora-group-kicker">This Device</div>
                {editingLocalName ? (
                  <div className="ora-inline-row">
                    <input
                      type="text"
                      className="ora-input ora-input-sm"
                      value={localNameDraft}
                      maxLength={80}
                      onChange={(e) => setLocalNameDraft(e.target.value)}
                      aria-label="Local device name"
                    />
                    <button
                      type="button"
                      className="ora-mini-btn"
                      disabled={busy}
                      onClick={() => void handleRenameLocal()}
                    >
                      Save
                    </button>
                    <button
                      type="button"
                      className="ora-mini-btn"
                      disabled={busy}
                      onClick={() => setEditingLocalName(false)}
                    >
                      Cancel
                    </button>
                  </div>
                ) : (
                  <div className="ora-inline-row">
                    <strong className="ora-group-heading">
                      {syncStatus.localDeviceName ?? "This Device"}
                    </strong>
                    <button
                      type="button"
                      className="ora-mini-btn"
                      onClick={() => {
                        setLocalNameDraft(syncStatus.localDeviceName ?? "");
                        setEditingLocalName(true);
                      }}
                    >
                      Rename
                    </button>
                  </div>
                )}
              </div>

              <div className="ora-inline-row">
                {syncStatus.unresolvedConflictCount > 0 ? (
                  <button
                    type="button"
                    className="ora-btn ora-btn-secondary ora-btn-sm"
                    onClick={onOpenConflicts}
                  >
                    <IconConflict size={13} />
                    <span>
                      Conflicts ({syncStatus.unresolvedConflictCount})
                    </span>
                  </button>
                ) : null}
                <button
                  type="button"
                  className="ora-btn ora-btn-primary ora-btn-sm"
                  disabled={busy || syncStatus.syncing}
                  onClick={() => void handleSyncNow()}
                >
                  <IconSync size={13} />
                  <span>{syncStatus.syncing ? "Syncing…" : "Sync Now"}</span>
                </button>
              </div>
            </div>

            <div className="ora-meta-pair">
              <span>
                Fingerprint{" "}
                <code>{syncStatus.localFingerprint?.slice(0, 19) ?? "—"}</code>
              </span>
              <span>
                Port <code>{syncStatus.listenPort ?? "Off"}</code> &middot; mDNS{" "}
                {syncStatus.mdnsActive ? "Active" : "Manual"}
              </span>
            </div>
            {syncStatus.lanEndpoints.length > 0 ? (
              <div className="ora-meta-pair">
                <span className="ora-mono">
                  {syncStatus.lanEndpoints.join(", ")}
                </span>
              </div>
            ) : null}
          </div>

          <div className="ora-panel-group">
            <div className="ora-row-between">
              <strong className="ora-group-heading">Pair a Device</strong>
              {activePairing ? (
                <button
                  type="button"
                  className="ora-mini-btn"
                  disabled={busy}
                  onClick={async () => {
                    await cancelPairing();
                    await onRefreshSync();
                  }}
                >
                  Close Session
                </button>
              ) : null}
            </div>

            {activePairing ? (
              <>
                <div className="ora-meta-pair">
                  <span>
                    {activePairing.role === "inviter" ? "Inviter" : "Joiner"}{" "}
                    &middot; <code>{activePairing.phase}</code>
                  </span>
                  {expiresInSec > 0 &&
                  (activePairing.phase === "listening" ||
                    activePairing.phase === "awaiting_approval") ? (
                    <span className="ora-num">Expires in {expiresInSec}s</span>
                  ) : null}
                </div>

                {activePairing.phase === "listening" && activePairing.qr ? (
                  <div className="ora-qr-wrap">
                    <QrSvg qr={activePairing.qr} />
                    <div className="ora-qr-meta">
                      <p className="ora-cand-reason">
                        Scan or copy this one-time invitation onto your second
                        device on the same network.
                      </p>
                      <div className="ora-inline-row">
                        <button
                          type="button"
                          className="ora-btn ora-btn-secondary ora-btn-sm"
                          onClick={() =>
                            activePairing.invitationText &&
                            void handleCopyToken(activePairing.invitationText)
                          }
                        >
                          {copiedToken ? (
                            <IconCheck size={12} />
                          ) : (
                            <IconCopy size={12} />
                          )}
                          <span>
                            {copiedToken ? "Copied" : "Copy Invitation"}
                          </span>
                        </button>
                        <button
                          type="button"
                          className="ora-btn ora-btn-ghost ora-btn-sm"
                          onClick={() => setRevealToken((v) => !v)}
                        >
                          {revealToken ? (
                            <IconEyeOff size={12} />
                          ) : (
                            <IconEye size={12} />
                          )}
                          <span>
                            {revealToken ? "Hide Token" : "Reveal Token"}
                          </span>
                        </button>
                      </div>
                      {revealToken && activePairing.invitationText ? (
                        <textarea
                          readOnly
                          rows={3}
                          className="ora-textarea ora-token-box"
                          value={activePairing.invitationText}
                          aria-label="One-time pairing token"
                        />
                      ) : null}
                    </div>
                  </div>
                ) : null}

                {activePairing.phase === "awaiting_approval" ? (
                  <div className="ora-sas-panel">
                    <div className="ora-sas-peer">
                      <IconShield
                        size={12}
                        style={{ verticalAlign: "-2px", marginRight: "5px" }}
                      />
                      Peer:{" "}
                      <strong>
                        {activePairing.peerDeviceName ?? "Unknown device"}
                      </strong>{" "}
                      <code>
                        {activePairing.peerFingerprint?.slice(0, 19) ?? ""}
                      </code>
                    </div>
                    <div
                      className="ora-sas-digits"
                      aria-label="Security verification code"
                    >
                      {activePairing.sasCode}
                    </div>
                    <p className="ora-cand-reason">
                      Confirm this 6-digit security code matches on both screens
                      before approving trust.
                    </p>
                    <div className="ora-inline-row">
                      <button
                        type="button"
                        className="ora-btn ora-btn-primary ora-btn-sm"
                        disabled={busy || activePairing.localApproved}
                        onClick={async () => {
                          setBusy(true);
                          setErrorMsg(null);
                          try {
                            await approvePairing(activePairing.sessionId);
                            await onRefreshSync();
                          } catch (err) {
                            setErrorMsg(
                              err instanceof Error ? err.message : String(err)
                            );
                          } finally {
                            setBusy(false);
                          }
                        }}
                      >
                        <IconCheck size={12} />
                        <span>
                          {activePairing.localApproved
                            ? "Waiting for Peer Approval…"
                            : "Approve Pairing"}
                        </span>
                      </button>
                      <button
                        type="button"
                        className="ora-btn ora-btn-ghost ora-btn-sm"
                        disabled={busy}
                        onClick={async () => {
                          setBusy(true);
                          try {
                            await rejectPairing(activePairing.sessionId);
                            await onRefreshSync();
                          } finally {
                            setBusy(false);
                          }
                        }}
                      >
                        Reject
                      </button>
                    </div>
                  </div>
                ) : null}

                {activePairing.phase === "approved" ? (
                  <div className="ora-sync-info-banner">
                    Paired with {activePairing.peerDeviceName ?? "device"}. Initial
                    sync is running.
                  </div>
                ) : null}

                {activePairing.errorMessage ? (
                  <div className="ora-inline-error" role="alert">
                    <span>{activePairing.errorMessage}</span>
                  </div>
                ) : null}
              </>
            ) : (
              <>
                <div className="ora-inline-row">
                  <button
                    type="button"
                    className="ora-btn ora-btn-secondary ora-btn-sm"
                    disabled={busy}
                    onClick={() => void handleStartPairing()}
                  >
                    <IconQr size={13} />
                    <span>Start Pairing (Create QR &amp; Token)</span>
                  </button>
                </div>
                <div className="ora-join-row">
                  <input
                    type="text"
                    className="ora-input ora-input-sm"
                    placeholder="Paste ora-pair:v1:... invitation from other device"
                    value={joinToken}
                    onChange={(e) => setJoinToken(e.target.value)}
                    aria-label="Paste pairing invitation token"
                    spellCheck={false}
                  />
                  <button
                    type="button"
                    className="ora-btn ora-btn-primary ora-btn-sm"
                    disabled={busy || !joinToken.trim()}
                    onClick={() => void handleJoinPairing()}
                  >
                    Join
                  </button>
                </div>
              </>
            )}
          </div>

          <div className="ora-panel-group">
            <div className="ora-row-between">
              <strong className="ora-group-heading">
                Paired Devices ({syncStatus.devices.length})
              </strong>
            </div>

            {syncStatus.devices.length === 0 ? (
              <p className="ora-cand-reason">
                No paired devices yet. Pair another device on your local network
                to sync encrypted promises without a cloud backend.
              </p>
            ) : (
              <ul className="ora-device-list">
                {syncStatus.devices.map((dev) => {
                  const isRevoked = dev.trustState === "revoked";
                  const isRenaming = renamingPeerId === dev.deviceId;
                  const isConfirmingRevoke = confirmRevokeId === dev.deviceId;
                  return (
                    <li
                      key={dev.deviceId}
                      className={`ora-device-item${
                        isRevoked ? " ora-device-revoked" : ""
                      }`}
                    >
                      <div className="ora-row-between">
                        <div>
                          {isRenaming ? (
                            <div className="ora-inline-row">
                              <input
                                type="text"
                                className="ora-input ora-input-sm"
                                value={peerNameDraft}
                                maxLength={80}
                                onChange={(e) =>
                                  setPeerNameDraft(e.target.value)
                                }
                              />
                              <button
                                type="button"
                                className="ora-mini-btn"
                                disabled={busy}
                                onClick={async () => {
                                  if (!peerNameDraft.trim()) return;
                                  setBusy(true);
                                  try {
                                    await renamePairedDevice(
                                      dev.deviceId,
                                      peerNameDraft.trim()
                                    );
                                    setRenamingPeerId(null);
                                    await onRefreshSync();
                                  } catch (err) {
                                    setErrorMsg(
                                      err instanceof Error
                                        ? err.message
                                        : String(err)
                                    );
                                  } finally {
                                    setBusy(false);
                                  }
                                }}
                              >
                                Save
                              </button>
                              <button
                                type="button"
                                className="ora-mini-btn"
                                onClick={() => setRenamingPeerId(null)}
                              >
                                Cancel
                              </button>
                            </div>
                          ) : (
                            <div className="ora-inline-row">
                              <strong className="ora-group-heading">
                                {dev.deviceName}
                              </strong>
                              <span
                                className={`ora-badge ${
                                  isRevoked
                                    ? "ora-badge-danger"
                                    : "ora-badge-ok"
                                }`}
                              >
                                {dev.trustState}
                              </span>
                              {!isRevoked && dev.isDiscoveredOnLan ? (
                                <span className="ora-badge ora-badge-ok">
                                  LAN online
                                </span>
                              ) : null}
                            </div>
                          )}

                          <div className="ora-meta-pair">
                            <span>
                              FP <code>{dev.fingerprint.slice(0, 19)}</code>
                            </span>
                            <span className="ora-num">
                              Last sync: {formatTs(dev.lastSyncAtMs)} (
                              {dev.lastSyncStatus})
                            </span>
                          </div>
                          {dev.lastSyncError ? (
                            <p className="ora-cand-reason">
                              {dev.lastSyncError}
                            </p>
                          ) : null}
                        </div>

                        {!isRevoked ? (
                          <div className="ora-row-actions">
                            <button
                              type="button"
                              className="ora-mini-btn"
                              disabled={busy}
                              onClick={() => void handleSyncNow(dev.deviceId)}
                            >
                              Sync
                            </button>
                            <button
                              type="button"
                              className="ora-mini-btn"
                              disabled={busy}
                              onClick={() => {
                                setRenamingPeerId(dev.deviceId);
                                setPeerNameDraft(dev.deviceName);
                              }}
                            >
                              Rename
                            </button>
                            {isConfirmingRevoke ? (
                              <>
                                <button
                                  type="button"
                                  className="ora-mini-btn ora-mini-btn-confirm"
                                  disabled={busy}
                                  onClick={async () => {
                                    setBusy(true);
                                    try {
                                      await revokePairedDevice(dev.deviceId);
                                      setConfirmRevokeId(null);
                                      await onRefreshSync();
                                    } finally {
                                      setBusy(false);
                                    }
                                  }}
                                >
                                  Confirm Revoke
                                </button>
                                <button
                                  type="button"
                                  className="ora-mini-btn"
                                  onClick={() => setConfirmRevokeId(null)}
                                >
                                  Keep
                                </button>
                              </>
                            ) : (
                              <button
                                type="button"
                                className="ora-mini-btn ora-mini-btn-danger"
                                disabled={busy}
                                onClick={() => setConfirmRevokeId(dev.deviceId)}
                              >
                                Revoke
                              </button>
                            )}
                          </div>
                        ) : null}
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}
          </div>
        </div>
      )}
    </section>
  );
}
