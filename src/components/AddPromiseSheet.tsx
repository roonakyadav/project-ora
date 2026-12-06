import { useEffect, useRef, useState } from "react";
import type { FormEvent } from "react";
import { createPromise, updatePromise } from "../api/desktop";
import type { PromiseItem } from "../types/ora";
import { SheetHeader } from "./SheetHeader";

interface AddPromiseSheetProps {
  vaultReady: boolean;
  editingPromise?: PromiseItem | null;
  onBack: () => void;
  onSaved: (saved: PromiseItem) => void;
}

function msToLocalDate(ms: number | null): string {
  if (ms === null) return "";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`;
}

function msToLocalTime(ms: number | null, hasTime: boolean): string {
  if (ms === null || !hasTime) return "";
  const d = new Date(ms);
  if (Number.isNaN(d.getTime())) return "";
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function AddPromiseSheet({
  vaultReady,
  editingPromise,
  onBack,
  onSaved,
}: AddPromiseSheetProps) {
  const [actionText, setActionText] = useState(editingPromise?.actionText ?? "");
  const [person, setPerson] = useState(editingPromise?.counterparty ?? "");
  const [dueDate, setDueDate] = useState(() =>
    msToLocalDate(editingPromise?.dueAtMs ?? null)
  );
  const [dueTime, setDueTime] = useState(() =>
    msToLocalTime(
      editingPromise?.dueAtMs ?? null,
      editingPromise?.dueHasTime ?? true
    )
  );
  const [fieldError, setFieldError] = useState<string | null>(null);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [dateBadInput, setDateBadInput] = useState(false);
  const [timeBadInput, setTimeBadInput] = useState(false);
  const [saving, setSaving] = useState(false);

  const firstInputRef = useRef<HTMLInputElement>(null);
  const dateInputRef = useRef<HTMLInputElement>(null);
  const timeInputRef = useRef<HTMLInputElement>(null);
  const didInitialFocusRef = useRef(false);

  const isEditing = Boolean(editingPromise);
  const showClearDue = Boolean(dueDate || dueTime || dateBadInput || timeBadInput);

  useEffect(() => {
    if (!vaultReady || didInitialFocusRef.current) return;
    didInitialFocusRef.current = true;
    firstInputRef.current?.focus();
    const frameId = requestAnimationFrame(() => {
      firstInputRef.current?.focus();
    });
    return () => cancelAnimationFrame(frameId);
  }, [vaultReady]);

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (saving) return;
    if (!vaultReady) {
      setSubmitError("Encrypted local storage is locked. Return home to unlock first.");
      return;
    }

    const trimmedAction = actionText.trim();
    if (!trimmedAction) {
      setFieldError("Enter what you promised before saving.");
      firstInputRef.current?.focus();
      return;
    }

    const dateHasBadInput = Boolean(dateInputRef.current?.validity.badInput);
    const timeHasBadInput = Boolean(timeInputRef.current?.validity.badInput);
    if (dateHasBadInput || timeHasBadInput) {
      setDateBadInput(dateHasBadInput);
      setTimeBadInput(timeHasBadInput);
      setSubmitError("Finish entering a valid due date and time, or clear them.");
      if (dateHasBadInput) {
        dateInputRef.current?.focus();
      } else {
        timeInputRef.current?.focus();
      }
      return;
    }

    const trimmedDate = dueDate.trim();
    const trimmedTime = dueTime.trim();

    if (!trimmedDate && trimmedTime) {
      setSubmitError("Choose a due date when specifying a due time.");
      dateInputRef.current?.focus();
      return;
    }

    let dueAtMs: number | null = null;
    const hasExplicitTime = Boolean(trimmedDate && trimmedTime);
    if (trimmedDate) {
      const effectiveTime = trimmedTime || "18:00";
      const parsed = new Date(`${trimmedDate}T${effectiveTime}`).getTime();
      if (Number.isNaN(parsed) || parsed < 0) {
        setSubmitError("Enter a valid due date and time.");
        return;
      }
      dueAtMs = parsed;
    }

    const trimmedPerson = person.trim() ? person.trim() : null;
    const dueTimezone =
      Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";

    setSaving(true);
    setFieldError(null);
    setSubmitError(null);

    try {
      const saved = editingPromise
        ? await updatePromise(
            {
              id: editingPromise.id,
              actionText: trimmedAction,
              counterparty: trimmedPerson,
              dueAtMs,
              dueTimezone,
              dueConfidence:
                dueAtMs === null ? "none" : hasExplicitTime ? "exact" : "inferred",
            },
            hasExplicitTime
          )
        : await createPromise(
            {
              actionText: trimmedAction,
              counterparty: trimmedPerson,
              rawInput: trimmedAction,
              sourceType: "manual",
              dueAtMs,
              dueTimezone,
              dueConfidence:
                dueAtMs === null ? "none" : hasExplicitTime ? "exact" : "inferred",
            },
            hasExplicitTime
          );
      onSaved(saved);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setSubmitError(message);
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="ora-sheet" aria-labelledby="add-promise-heading">
      <SheetHeader
        headingId="add-promise-heading"
        title={isEditing ? "Edit Promise" : "Add Promise"}
        subtitle="Stored encrypted locally via SQLCipher"
        backDisabled={saving}
        onBack={onBack}
      />

      <form
        className="ora-form"
        aria-labelledby="add-promise-heading"
        onSubmit={(e) => void handleSubmit(e)}
        noValidate
      >
        <div className="ora-field">
          <label htmlFor="promise-action" className="ora-label">
            What did you promise? <span aria-hidden="true">*</span>
          </label>
          <input
            ref={firstInputRef}
            id="promise-action"
            name="actionText"
            type="text"
            className="ora-input"
            value={actionText}
            required
            aria-invalid={fieldError ? "true" : "false"}
            aria-describedby={fieldError ? "promise-action-error" : undefined}
            onChange={(e) => {
              setActionText(e.target.value);
              if (fieldError) setFieldError(null);
              if (submitError) setSubmitError(null);
            }}
            placeholder="Share updated design review notes"
            autoComplete="off"
          />
          {fieldError ? (
            <span id="promise-action-error" className="ora-field-error">
              {fieldError}
            </span>
          ) : null}
        </div>

        <div className="ora-field">
          <label htmlFor="promise-person" className="ora-label">
            Person / Counterparty
          </label>
          <input
            id="promise-person"
            name="counterparty"
            type="text"
            className="ora-input"
            value={person}
            onChange={(e) => {
              setPerson(e.target.value);
              if (submitError) setSubmitError(null);
            }}
            placeholder="Yash"
            autoComplete="off"
          />
        </div>

        <div className="ora-field-row">
          <div className="ora-field">
            <div className="ora-label-row">
              <label htmlFor="promise-due-date" className="ora-label">
                Due date
              </label>
              {showClearDue ? (
                <button
                  type="button"
                  className="ora-link-btn"
                  onClick={() => {
                    setDueDate("");
                    setDueTime("");
                    setDateBadInput(false);
                    setTimeBadInput(false);
                    if (dateInputRef.current) dateInputRef.current.value = "";
                    if (timeInputRef.current) timeInputRef.current.value = "";
                    if (submitError) setSubmitError(null);
                  }}
                >
                  Clear
                </button>
              ) : null}
            </div>
            <input
              ref={dateInputRef}
              id="promise-due-date"
              name="dueDate"
              type="date"
              className="ora-input"
              value={dueDate}
              onInput={(e) => {
                setDateBadInput(e.currentTarget.validity.badInput);
                if (submitError) setSubmitError(null);
              }}
              onChange={(e) => {
                setDueDate(e.target.value);
                setDateBadInput(e.target.validity.badInput);
                if (submitError) setSubmitError(null);
              }}
              onBlur={(e) => {
                setDateBadInput(e.currentTarget.validity.badInput);
              }}
            />
          </div>

          <div className="ora-field">
            <div className="ora-label-row">
              <label htmlFor="promise-due-time" className="ora-label">
                Time (optional)
              </label>
            </div>
            <input
              ref={timeInputRef}
              id="promise-due-time"
              name="dueTime"
              type="time"
              className="ora-input"
              value={dueTime}
              onInput={(e) => {
                setTimeBadInput(e.currentTarget.validity.badInput);
                if (submitError) setSubmitError(null);
              }}
              onChange={(e) => {
                setDueTime(e.target.value);
                setTimeBadInput(e.target.validity.badInput);
                if (submitError) setSubmitError(null);
              }}
              onBlur={(e) => {
                setTimeBadInput(e.currentTarget.validity.badInput);
              }}
            />
          </div>
        </div>

        {submitError ? (
          <div className="ora-inline-error" role="alert" aria-live="polite">
            <span>{submitError}</span>
          </div>
        ) : null}

        <div className="ora-sheet-footer">
          <button
            type="button"
            className="ora-btn ora-btn-secondary"
            onClick={onBack}
            disabled={saving}
          >
            Cancel
          </button>
          <button
            type="submit"
            className="ora-btn ora-btn-primary"
            disabled={!vaultReady || saving}
          >
            {saving
              ? "Saving…"
              : isEditing
                ? "Save Changes"
                : "Save Promise"}
          </button>
        </div>
      </form>
    </section>
  );
}
