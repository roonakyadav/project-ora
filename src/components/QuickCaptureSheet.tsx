import { useEffect, useRef, useState } from "react";
import type { FormEvent } from "react";
import { captureQuickPromise } from "../api/desktop";
import type { PromiseItem } from "../types/ora";
import { IconBolt } from "./Icons";
import { SheetHeader } from "./SheetHeader";

interface QuickCaptureSheetProps {
  vaultReady: boolean;
  focusSignal?: number;
  shortcutLabel?: string | null;
  onBack: () => void;
  onSaved: (saved: PromiseItem) => void;
}

export function QuickCaptureSheet({
  vaultReady,
  focusSignal = 0,
  shortcutLabel = null,
  onBack,
  onSaved,
}: QuickCaptureSheetProps) {
  const [text, setText] = useState("");
  const [fieldError, setFieldError] = useState<string | null>(null);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!vaultReady) return;
    inputRef.current?.focus();
    const frameId = requestAnimationFrame(() => {
      inputRef.current?.focus();
    });
    return () => cancelAnimationFrame(frameId);
  }, [vaultReady, focusSignal]);

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (saving) return;
    if (!vaultReady) {
      setSubmitError("Encrypted local storage is locked. Return home to unlock first.");
      return;
    }

    const trimmed = text.trim();
    if (!trimmed) {
      setFieldError("Enter a commitment to save in Quick Capture.");
      inputRef.current?.focus();
      return;
    }

    const dueTimezone =
      Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";

    setSaving(true);
    setFieldError(null);
    setSubmitError(null);

    try {
      const saved = await captureQuickPromise(trimmed, dueTimezone);
      onSaved(saved);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      setSubmitError(message);
    } finally {
      setSaving(false);
    }
  };

  return (
    <section className="ora-sheet" aria-labelledby="quick-capture-heading">
      <SheetHeader
        headingId="quick-capture-heading"
        title="Quick Capture"
        subtitle={
          vaultReady
            ? shortcutLabel
              ? `Shortcut ${shortcutLabel} · Dates and people parsed locally`
              : "Dates and people parsed locally against capture time"
            : "Encrypted vault is locked. Return to storage recovery to unlock."
        }
        backDisabled={saving}
        onBack={onBack}
      />

      <form
        className="ora-form"
        aria-labelledby="quick-capture-heading"
        onSubmit={(e) => void handleSubmit(e)}
        noValidate
      >
        <div className="ora-field">
          <label htmlFor="quick-capture-input" className="ora-label">
            Commitment <span aria-hidden="true">*</span>
          </label>
          <p id="quick-capture-hint" className="ora-field-hint">
            Example: Send the deck to Yash by Friday 5pm
          </p>
          <input
            ref={inputRef}
            id="quick-capture-input"
            name="quickCaptureText"
            type="text"
            className="ora-input"
            value={text}
            required
            disabled={!vaultReady || saving}
            aria-invalid={fieldError ? "true" : "false"}
            aria-describedby={
              fieldError
                ? "quick-capture-hint quick-capture-error"
                : "quick-capture-hint"
            }
            onChange={(e) => {
              setText(e.target.value);
              if (fieldError) setFieldError(null);
              if (submitError) setSubmitError(null);
            }}
            placeholder="Send the deck to Yash by Friday 5pm"
            autoComplete="off"
            enterKeyHint="done"
          />
          {fieldError ? (
            <span id="quick-capture-error" className="ora-field-error">
              {fieldError}
            </span>
          ) : null}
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
            <IconBolt size={13} />
            <span>{saving ? "Saving…" : "Save Capture"}</span>
          </button>
        </div>
      </form>
    </section>
  );
}
