import { useMemo, useState } from "react";
import {
  commitImportReview,
  importEmlFolderPreview,
  importWhatsappPreview,
  pickEmlFolder,
  pickWhatsappFile,
} from "../api/desktop";
import type {
  CommitImportResult,
  DueConfidence,
  ExtractionCandidate,
  ImportPreviewResult,
  ReviewedCandidateDecision,
} from "../types/ora";
import { IconImport } from "./Icons";
import { SheetHeader } from "./SheetHeader";

interface ImportReviewSheetProps {
  vaultReady: boolean;
  onBack: () => void;
  onCommitted: (result: CommitImportResult) => void;
}

interface EditableCandidateState {
  candidate: ExtractionCandidate;
  accept: boolean;
  actionText: string;
  counterparty: string;
  dueDate: string;
  dueTime: string;
  dueDirty: boolean;
}

type ImportChannel = "whatsapp" | "email";

function formatSourceTimestamp(ms: number | null): string {
  if (ms === null) return "Unknown timestamp";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "Unknown timestamp";
  return new Intl.DateTimeFormat(undefined, {
    month: "short",
    day: "numeric",
    year: "numeric",
    hour: "numeric",
    minute: "2-digit",
  }).format(d);
}

export function ImportReviewSheet({
  vaultReady,
  onBack,
  onCommitted,
}: ImportReviewSheetProps) {
  const [channel, setChannel] = useState<ImportChannel>("whatsapp");
  const [selfInput, setSelfInput] = useState("");
  const [manualPath, setManualPath] = useState("");
  const [scanning, setScanning] = useState(false);
  const [committing, setCommitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [preview, setPreview] = useState<ImportPreviewResult | null>(null);
  const [rows, setRows] = useState<EditableCandidateState[]>([]);

  const parsedSelfIds = useMemo(
    () =>
      selfInput
        .split(",")
        .map((s) => s.trim())
        .filter((s) => s.length > 0),
    [selfInput]
  );

  const loadPreviewForPath = async (selectedChannel: ImportChannel, path: string) => {
    const trimmed = path.trim();
    if (!trimmed) {
      setError(
        selectedChannel === "whatsapp"
          ? "Select or enter a WhatsApp .txt file path first."
          : "Select or enter a folder path containing .eml files first."
      );
      return;
    }
    if (!vaultReady) {
      setError(
        "Encrypted local storage is locked. Return home to unlock before importing."
      );
      return;
    }

    setScanning(true);
    setError(null);
    try {
      const result =
        selectedChannel === "whatsapp"
          ? await importWhatsappPreview(trimmed, parsedSelfIds)
          : await importEmlFolderPreview(trimmed, parsedSelfIds);

      setPreview(result);
      setRows(
        result.candidates.map((cand) => ({
          candidate: cand,
          accept: !cand.alreadyImported && cand.previouslyDecided !== "rejected",
          actionText: cand.actionText,
          counterparty: cand.counterparty ?? "",
          dueDate: cand.dueDate ?? "",
          dueTime: cand.dueHasTime && cand.dueTime ? cand.dueTime : "",
          dueDirty: false,
        }))
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setScanning(false);
    }
  };

  const handleNativePick = async () => {
    if (!vaultReady || scanning) return;
    setError(null);
    try {
      const picked =
        channel === "whatsapp" ? await pickWhatsappFile() : await pickEmlFolder();
      if (!picked) return;
      setManualPath(picked);
      await loadPreviewForPath(channel, picked);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  const updateRow = (index: number, patch: Partial<EditableCandidateState>) => {
    setRows((prev) =>
      prev.map((row, idx) => (idx === index ? { ...row, ...patch } : row))
    );
  };

  const pendingAcceptedCount = rows.filter(
    (r) => r.accept && !r.candidate.alreadyImported
  ).length;

  const handleBulkSelect = (acceptVal: boolean) => {
    setRows((prev) =>
      prev.map((row) =>
        row.candidate.alreadyImported ? row : { ...row, accept: acceptVal }
      )
    );
  };

  const handleCommit = async () => {
    if (!preview || committing) return;
    if (!vaultReady) {
      setError("Encrypted local storage is locked. Return home to unlock first.");
      return;
    }

    setError(null);
    const localTz = Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
    const decisions: ReviewedCandidateDecision[] = [];

    for (const row of rows) {
      if (row.candidate.alreadyImported) {
        continue;
      }

      const trimmedAction = row.actionText.trim();
      if (row.accept && !trimmedAction) {
        setError("Every accepted candidate must have a non-empty description.");
        return;
      }

      const trimmedDate = row.dueDate.trim();
      const trimmedTime = row.dueTime.trim();
      if (row.accept && !trimmedDate && trimmedTime) {
        setError(
          `Set a due date for "${trimmedAction}" or clear its time before saving.`
        );
        return;
      }

      let dueAtMs: number | null = row.candidate.dueAtMs;
      let dueHasTime = row.candidate.dueHasTime;
      let dueConfidence: DueConfidence = row.candidate.dueConfidence;

      if (row.dueDirty) {
        if (!trimmedDate) {
          dueAtMs = null;
          dueHasTime = false;
          dueConfidence = "none";
        } else {
          const effectiveTime = trimmedTime || "18:00";
          const parsedMs = new Date(`${trimmedDate}T${effectiveTime}`).getTime();
          if (Number.isNaN(parsedMs) || parsedMs < 0) {
            setError(`Invalid due date/time on "${trimmedAction}".`);
            return;
          }
          dueAtMs = parsedMs;
          dueHasTime = Boolean(trimmedTime);
          dueConfidence = dueHasTime ? "exact" : "inferred";
        }
      }

      decisions.push({
        fingerprint: row.candidate.fingerprint,
        accept: row.accept,
        actionText: trimmedAction || row.candidate.actionText,
        counterparty: row.counterparty.trim() ? row.counterparty.trim() : null,
        owner: row.candidate.owner,
        rawInput: row.candidate.sourceExcerpt || trimmedAction,
        sourceRef: row.candidate.sourceRef,
        dueAtMs,
        dueHasTime,
        dueTimezone: row.candidate.dueTimezone || localTz,
        dueConfidence: dueAtMs === null ? "none" : dueConfidence,
      });
    }

    if (decisions.length === 0) {
      onBack();
      return;
    }

    setCommitting(true);
    try {
      const committed = await commitImportReview({
        sourceType: preview.sourceType,
        sourceName: preview.sourceName,
        sourceHash: preview.sourceHash,
        totalMessages: preview.totalMessages,
        candidateCount: preview.candidates.length,
        decisions,
      });
      onCommitted(committed);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setCommitting(false);
    }
  };

  return (
    <section className="ora-sheet" aria-labelledby="import-review-heading">
      <SheetHeader
        headingId="import-review-heading"
        title={preview ? "Review Extracted Promises" : "Import Conversations"}
        subtitle={
          preview
            ? `${preview.sourceType === "whatsapp" ? "WhatsApp" : "Email"} · ${preview.sourceName} · ${preview.totalMessages} msgs`
            : "Parsed strictly offline from WhatsApp .txt exports or .eml folders"
        }
        backLabel={preview ? "Change Source" : "Back"}
        backDisabled={scanning || committing}
        onBack={
          preview
            ? () => {
                setPreview(null);
                setRows([]);
                setError(null);
              }
            : onBack
        }
      />

      {!preview ? (
        <div className="ora-form">
          <div>
            <div
              className="ora-segmented"
              role="tablist"
              aria-label="Import source type"
            >
              <button
                type="button"
                role="tab"
                aria-selected={channel === "whatsapp"}
                className="ora-segmented-btn"
                onClick={() => {
                  setChannel("whatsapp");
                  setError(null);
                }}
              >
                WhatsApp (.txt)
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={channel === "email"}
                className="ora-segmented-btn"
                onClick={() => {
                  setChannel("email");
                  setError(null);
                }}
              >
                Email Folder (.eml)
              </button>
            </div>
          </div>

          <div className="ora-field">
            <label htmlFor="import-self-ids" className="ora-label">
              Your name or email (optional)
            </label>
            <input
              id="import-self-ids"
              type="text"
              className="ora-input"
              value={selfInput}
              onChange={(e) => setSelfInput(e.target.value)}
              placeholder="e.g. Aarav, aarav@example.com"
              disabled={!vaultReady || scanning}
            />
          </div>

          <div className="ora-field">
            <label htmlFor="import-manual-path" className="ora-label">
              {channel === "whatsapp"
                ? "WhatsApp .txt file"
                : "Folder containing .eml files"}
            </label>
            <div className="ora-path-row">
              <input
                id="import-manual-path"
                type="text"
                className="ora-input"
                value={manualPath}
                onChange={(e) => setManualPath(e.target.value)}
                placeholder={
                  channel === "whatsapp"
                    ? "/path/to/whatsapp-chat.txt"
                    : "/path/to/eml-folder"
                }
                disabled={!vaultReady || scanning}
                spellCheck={false}
              />
              <button
                type="button"
                className="ora-btn ora-btn-secondary"
                disabled={!vaultReady || scanning}
                onClick={() => void handleNativePick()}
              >
                Browse
              </button>
            </div>
          </div>

          {error ? (
            <div className="ora-inline-error" role="alert" aria-live="polite">
              <span>{error}</span>
            </div>
          ) : null}

          <div className="ora-sheet-footer">
            <button
              type="button"
              className="ora-btn ora-btn-secondary"
              onClick={onBack}
              disabled={scanning}
            >
              Cancel
            </button>
            <button
              type="button"
              className="ora-btn ora-btn-primary"
              disabled={!vaultReady || scanning}
              onClick={() => void loadPreviewForPath(channel, manualPath)}
            >
              <IconImport size={13} />
              <span>
                {scanning
                  ? "Scanning…"
                  : channel === "whatsapp"
                    ? "Scan WhatsApp Export"
                    : "Scan .eml Folder"}
              </span>
            </button>
          </div>
        </div>
      ) : (
        <div className="ora-import-review-wrap">
          {preview.warnings.length > 0 ? (
            <div className="ora-import-warning" role="status">
              {preview.warnings[0]}
              {preview.warnings.length > 1
                ? ` (+${preview.warnings.length - 1} more note(s))`
                : ""}
            </div>
          ) : null}

          {rows.length === 0 ? (
            <div className="ora-empty">
              <p className="ora-empty-title">No commitments detected</p>
              <p className="ora-empty-copy">
                Scanned {preview.totalMessages} messages locally and found no clear
                commitments to review.
              </p>
            </div>
          ) : (
            <>
              <div className="ora-review-toolbar">
                <span className="ora-num">
                  {rows.length} candidate{rows.length === 1 ? "" : "s"} &middot;{" "}
                  {pendingAcceptedCount} selected
                </span>
                <div className="ora-review-toolbar-actions">
                  <button
                    type="button"
                    className="ora-link-btn"
                    onClick={() => handleBulkSelect(true)}
                  >
                    Accept All
                  </button>
                  <button
                    type="button"
                    className="ora-link-btn"
                    onClick={() => handleBulkSelect(false)}
                  >
                    Reject All
                  </button>
                </div>
              </div>

              <ul
                className="ora-review-list"
                aria-label="Extracted promise candidates"
              >
                {rows.map((row, idx) => {
                  const cand = row.candidate;
                  const disabled = cand.alreadyImported || committing;
                  return (
                    <li
                      key={cand.fingerprint}
                      className={`ora-cand-item${
                        cand.alreadyImported
                          ? " ora-cand-dup"
                          : !row.accept
                            ? " ora-cand-rejected"
                            : ""
                      }`}
                    >
                      <div className="ora-cand-head">
                        <label className="ora-check-row">
                          <input
                            type="checkbox"
                            checked={row.accept}
                            disabled={disabled}
                            onChange={(e) =>
                              updateRow(idx, { accept: e.target.checked })
                            }
                          />
                          <span>
                            {cand.alreadyImported
                              ? "Already imported"
                              : row.accept
                                ? "Accept"
                                : "Skip"}
                          </span>
                        </label>

                        <div className="ora-cand-badges">
                          {cand.previouslyDecided === "rejected" ? (
                            <span className="ora-badge ora-badge-neutral">
                              Previously skipped
                            </span>
                          ) : null}
                          <span
                            className={`ora-badge ${
                              cand.confidence === "high"
                                ? "ora-badge-ok"
                                : "ora-badge-neutral"
                            }`}
                          >
                            {cand.confidence}
                          </span>
                        </div>
                      </div>

                      <div className="ora-meta-pair">
                        {cand.sender ? <span>From {cand.sender}</span> : <span />}
                        <span className="ora-num">
                          {formatSourceTimestamp(cand.sourceMessageTimestampMs)}
                        </span>
                      </div>

                      <input
                        type="text"
                        className="ora-input ora-input-sm"
                        aria-label={`Promise description ${idx + 1}`}
                        value={row.actionText}
                        disabled={disabled}
                        onChange={(e) =>
                          updateRow(idx, { actionText: e.target.value })
                        }
                      />

                      <div className="ora-cand-grid">
                        <input
                          type="text"
                          className="ora-input ora-input-sm"
                          aria-label={`Counterparty ${idx + 1}`}
                          value={row.counterparty}
                          disabled={disabled}
                          placeholder={
                            cand.unresolved.counterpartyUnresolved
                              ? "Person (unresolved)"
                              : "Person"
                          }
                          onChange={(e) =>
                            updateRow(idx, { counterparty: e.target.value })
                          }
                        />
                        <input
                          type="date"
                          className="ora-input ora-input-sm"
                          aria-label={`Due date ${idx + 1}`}
                          value={row.dueDate}
                          disabled={disabled}
                          onChange={(e) =>
                            updateRow(idx, {
                              dueDate: e.target.value,
                              dueDirty: true,
                            })
                          }
                        />
                        <input
                          type="time"
                          className="ora-input ora-input-sm"
                          aria-label={`Due time ${idx + 1}`}
                          value={row.dueTime}
                          disabled={disabled}
                          onChange={(e) =>
                            updateRow(idx, {
                              dueTime: e.target.value,
                              dueDirty: true,
                            })
                          }
                        />
                      </div>

                      <p className="ora-cand-reason">
                        {cand.explanation}
                        {cand.unresolved.ownerUnresolved
                          ? " · Owner unconfirmed"
                          : ""}
                        {cand.unresolved.timeUnresolved &&
                        row.dueDate &&
                        !row.dueTime
                          ? " · Date only"
                          : ""}
                      </p>
                      <blockquote className="ora-cand-excerpt" title={cand.sourceRef}>
                        &ldquo;{cand.sourceExcerpt}&rdquo;
                      </blockquote>
                    </li>
                  );
                })}
              </ul>
            </>
          )}

          {error ? (
            <div className="ora-inline-error" role="alert" aria-live="polite">
              <span>{error}</span>
            </div>
          ) : null}

          <div className="ora-sheet-footer">
            <button
              type="button"
              className="ora-btn ora-btn-secondary"
              onClick={onBack}
              disabled={committing}
            >
              Cancel
            </button>
            {rows.length > 0 ? (
              <button
                type="button"
                className="ora-btn ora-btn-primary"
                disabled={!vaultReady || committing}
                onClick={() => void handleCommit()}
              >
                {committing
                  ? "Saving…"
                  : `Confirm Review (${pendingAcceptedCount} Save)`}
              </button>
            ) : null}
          </div>
        </div>
      )}
    </section>
  );
}
