import { useCallback, useEffect, useRef, useState } from "react";
import { listSyncConflicts, resolveSyncConflict } from "../api/desktop";
import type {
  ConflictSnapshot,
  DueConfidence,
  PromiseOwner,
  PromiseStatus,
  SyncConflictRecord,
} from "../types/ora";
import { IconCheck, IconConflict } from "./Icons";
import { SheetHeader } from "./SheetHeader";

interface ConflictReviewSheetProps {
  onResolved: () => Promise<void>;
  onBack: () => void;
}

interface MergeDraft {
  deletePromise: boolean;
  actionText: string;
  counterparty: string;
  owner: PromiseOwner;
  dueLocalDate: string;
  status: PromiseStatus;
}

function formatSnapTime(ms: number): string {
  return new Intl.DateTimeFormat(undefined, {
    month: "short",
    day: "numeric",
    hour: "numeric",
    minute: "2-digit",
  }).format(new Date(ms));
}

function formatDateInput(ms: number | null): string {
  if (ms === null) return "";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function formatConflictKind(kind: string): string {
  switch (kind) {
    case "update_vs_update":
      return "Update vs Update";
    case "delete_vs_update":
      return "Delete vs Update";
    case "update_vs_delete":
      return "Update vs Delete";
    default:
      return kind.replace(/_/g, " ");
  }
}

function SnapshotSummary({
  label,
  deviceName,
  snap,
  diffFields,
}: {
  label: string;
  deviceName: string;
  snap: ConflictSnapshot;
  diffFields: Set<string>;
}) {
  const hasDueDiff = diffFields.has("dueAtMs") || diffFields.has("dueHasTime");

  return (
    <div className="ora-conflict-pane">
      <div className="ora-conflict-pane-header">
        <strong>{label}</strong>
        <span className="ora-num ora-conflict-time">
          {formatSnapTime(snap.updatedAtMs)}
        </span>
      </div>
      <span className="ora-conflict-device">{deviceName}</span>

      {snap.deleted || !snap.promise ? (
        <p className="ora-conflict-deleted">Promise was deleted</p>
      ) : (
        <>
          <p
            className={`ora-promise-action${
              diffFields.has("actionText") ? " ora-conflict-value-diff" : ""
            }`}
          >
            {snap.promise.actionText}
          </p>
          <div className="ora-meta-pair">
            <span
              className={
                diffFields.has("status") ? "ora-conflict-value-diff" : undefined
              }
            >
              Status: {snap.promise.status}
            </span>
            <span
              className={
                diffFields.has("owner") ? "ora-conflict-value-diff" : undefined
              }
            >
              Owner: {snap.promise.owner}
            </span>
          </div>
          {snap.promise.counterparty || diffFields.has("counterparty") ? (
            <div className="ora-meta-pair">
              <span
                className={
                  diffFields.has("counterparty")
                    ? "ora-conflict-value-diff"
                    : undefined
                }
              >
                For: {snap.promise.counterparty ?? "Unassigned"}
              </span>
            </div>
          ) : null}
          <div className="ora-meta-pair">
            <span className={hasDueDiff ? "ora-conflict-value-diff" : undefined}>
              Due:{" "}
              {snap.promise.dueAtMs !== null
                ? formatSnapTime(snap.promise.dueAtMs)
                : "No due date"}
            </span>
          </div>
        </>
      )}
    </div>
  );
}

export function ConflictReviewSheet({
  onResolved,
  onBack,
}: ConflictReviewSheetProps) {
  const [conflicts, setConflicts] = useState<SyncConflictRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [mergingId, setMergingId] = useState<string | null>(null);
  const [draft, setDraft] = useState<MergeDraft | null>(null);
  const backBtnRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    backBtnRef.current?.focus();
  }, []);

  const loadConflicts = useCallback(async () => {
    setLoading(true);
    try {
      const items = await listSyncConflicts();
      setConflicts(items);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void loadConflicts();
  }, [loadConflicts]);

  const handleQuickResolve = async (
    conflictId: string,
    choice: "keep_local" | "use_remote"
  ) => {
    setBusyId(conflictId);
    setErrorMsg(null);
    try {
      await resolveSyncConflict({ conflictId, choice });
      setMergingId(null);
      await loadConflicts();
      await onResolved();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  const openManualMerge = (c: SyncConflictRecord) => {
    const base = c.localSnapshot.promise ?? c.remoteSnapshot.promise;
    setMergingId(c.id);
    setDraft({
      deletePromise: false,
      actionText: base?.actionText ?? "",
      counterparty: base?.counterparty ?? "",
      owner: base?.owner ?? "me",
      dueLocalDate: formatDateInput(base?.dueAtMs ?? null),
      status: base?.status ?? "open",
    });
  };

  const submitManualMerge = async (c: SyncConflictRecord) => {
    if (!draft) return;
    setBusyId(c.id);
    setErrorMsg(null);
    try {
      let dueAtMs: number | null = null;
      let dueHasTime = false;
      let dueConfidence: DueConfidence = "none";
      if (draft.dueLocalDate.trim()) {
        const parsed = new Date(draft.dueLocalDate);
        if (Number.isNaN(parsed.getTime())) {
          setErrorMsg("Enter a valid date/time or clear the due field.");
          setBusyId(null);
          return;
        }
        dueAtMs = parsed.getTime();
        dueHasTime = true;
        dueConfidence = "exact";
      }
      await resolveSyncConflict({
        conflictId: c.id,
        choice: "manual_merge",
        merged: draft.deletePromise
          ? { deletePromise: true }
          : {
              deletePromise: false,
              actionText: draft.actionText.trim(),
              counterparty: draft.counterparty.trim()
                ? draft.counterparty.trim()
                : null,
              owner: draft.owner,
              dueAtMs,
              dueHasTime,
              dueTimezone:
                Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC",
              dueConfidence,
              status: draft.status,
            },
      });
      setMergingId(null);
      setDraft(null);
      await loadConflicts();
      await onResolved();
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setBusyId(null);
    }
  };

  return (
    <section className="ora-sheet" aria-labelledby="conflict-sheet-title">
      <SheetHeader
        headingId="conflict-sheet-title"
        title={`Sync Conflicts (${conflicts.length})`}
        subtitle="Concurrent offline changes require review before merging"
        backRef={backBtnRef}
        onBack={onBack}
      />

      {errorMsg ? (
        <div className="ora-inline-error" role="alert">
          <span>{errorMsg}</span>
        </div>
      ) : null}

      {loading ? (
        <div className="ora-loading-card">Loading unresolved conflicts…</div>
      ) : conflicts.length === 0 ? (
        <div className="ora-empty">
          <div className="ora-empty-mark" aria-hidden="true">
            <IconCheck size={24} />
          </div>
          <h3 className="ora-empty-title">No unresolved conflicts</h3>
          <p className="ora-empty-copy">
            All paired devices are causally consistent.
          </p>
        </div>
      ) : (
        <ul className="ora-device-list" aria-label="Unresolved sync conflicts">
          {conflicts.map((c) => {
            const isBusy = busyId === c.id;
            const isMerging = mergingId === c.id && draft !== null;
            const diffFields = new Set(c.differingFields);

            return (
              <li key={c.id} className="ora-conflict-card">
                <div className="ora-row-between">
                  <span className="ora-badge ora-badge-warn">
                    <IconConflict size={11} />
                    <span>{formatConflictKind(c.conflictKind)}</span>
                  </span>
                  <span className="ora-meta-pair">
                    Changed: {c.differingFields.join(", ")}
                  </span>
                </div>

                <div className="ora-conflict-grid">
                  <SnapshotSummary
                    label="Local"
                    deviceName={c.localDeviceName}
                    snap={c.localSnapshot}
                    diffFields={diffFields}
                  />
                  <SnapshotSummary
                    label="Remote"
                    deviceName={c.remoteDeviceName}
                    snap={c.remoteSnapshot}
                    diffFields={diffFields}
                  />
                </div>

                {isMerging && draft ? (
                  <div className="ora-merge-drawer">
                    <label className="ora-check-row">
                      <input
                        type="checkbox"
                        checked={draft.deletePromise}
                        onChange={(e) =>
                          setDraft({
                            ...draft,
                            deletePromise: e.target.checked,
                          })
                        }
                      />
                      <span>Resolve as deleted across all devices</span>
                    </label>

                    {!draft.deletePromise ? (
                      <>
                        <input
                          type="text"
                          className="ora-input ora-input-sm"
                          value={draft.actionText}
                          onChange={(e) =>
                            setDraft({ ...draft, actionText: e.target.value })
                          }
                          placeholder="Promise action text"
                          aria-label="Merged action text"
                        />
                        <div className="ora-cand-grid">
                          <input
                            type="text"
                            className="ora-input ora-input-sm"
                            value={draft.counterparty}
                            onChange={(e) =>
                              setDraft({
                                ...draft,
                                counterparty: e.target.value,
                              })
                            }
                            placeholder="Counterparty (optional)"
                            aria-label="Merged counterparty"
                          />
                          <select
                            className="ora-select ora-select-sm"
                            value={draft.status}
                            onChange={(e) =>
                              setDraft({
                                ...draft,
                                status: e.target.value as PromiseStatus,
                              })
                            }
                            aria-label="Merged status"
                          >
                            <option value="open">Open</option>
                            <option value="done">Done</option>
                            <option value="cancelled">Cancelled</option>
                          </select>
                          <select
                            className="ora-select ora-select-sm"
                            value={draft.owner}
                            onChange={(e) =>
                              setDraft({
                                ...draft,
                                owner: e.target.value as PromiseOwner,
                              })
                            }
                            aria-label="Merged owner"
                          >
                            <option value="me">Me</option>
                            <option value="other">Other</option>
                            <option value="mutual">Mutual</option>
                          </select>
                        </div>
                        <input
                          type="datetime-local"
                          className="ora-input ora-input-sm"
                          value={draft.dueLocalDate}
                          onChange={(e) =>
                            setDraft({ ...draft, dueLocalDate: e.target.value })
                          }
                          aria-label="Merged due date and time"
                        />
                      </>
                    ) : null}

                    <div className="ora-inline-row">
                      <button
                        type="button"
                        className="ora-btn ora-btn-primary ora-btn-sm"
                        disabled={isBusy}
                        onClick={() => void submitManualMerge(c)}
                      >
                        Save Merged Resolution
                      </button>
                      <button
                        type="button"
                        className="ora-btn ora-btn-ghost ora-btn-sm"
                        disabled={isBusy}
                        onClick={() => {
                          setMergingId(null);
                          setDraft(null);
                        }}
                      >
                        Cancel
                      </button>
                    </div>
                  </div>
                ) : (
                  <div className="ora-inline-row">
                    <button
                      type="button"
                      className="ora-btn ora-btn-secondary ora-btn-sm"
                      disabled={isBusy}
                      onClick={() => void handleQuickResolve(c.id, "keep_local")}
                    >
                      Keep Local
                    </button>
                    <button
                      type="button"
                      className="ora-btn ora-btn-secondary ora-btn-sm"
                      disabled={isBusy}
                      onClick={() => void handleQuickResolve(c.id, "use_remote")}
                    >
                      Use Remote
                    </button>
                    <button
                      type="button"
                      className="ora-btn ora-btn-ghost ora-btn-sm"
                      disabled={isBusy}
                      onClick={() => openManualMerge(c)}
                    >
                      Manual Merge
                    </button>
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}
