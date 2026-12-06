import { useEffect, useRef, useState } from "react";
import type { PromiseItem, PromiseStatus } from "../types/ora";
import { IconCheck, IconClock, IconClose, IconSnooze } from "./Icons";

interface PromiseListProps {
  items: PromiseItem[];
  activeTab: PromiseStatus;
  busyId: string | null;
  nowMs: number;
  onComplete: (id: string) => void;
  onEdit: (item: PromiseItem) => void;
  onCancel: (id: string) => void;
  onDelete: (id: string) => void;
}

function formatDateTime(ms: number, nowMs: number, includeTime: boolean): string {
  const date = new Date(ms);
  const sameYear = date.getFullYear() === new Date(nowMs).getFullYear();
  return new Intl.DateTimeFormat(undefined, {
    month: "short",
    day: "numeric",
    ...(sameYear ? {} : { year: "numeric" }),
    ...(includeTime ? { hour: "numeric", minute: "2-digit" } : {}),
  }).format(date);
}

function isPromiseOverdue(item: PromiseItem, nowMs: number): boolean {
  if (item.status !== "open" || item.dueAtMs === null) return false;
  if (item.dueHasTime) {
    return item.dueAtMs < nowMs;
  }
  const dueDay = new Date(item.dueAtMs);
  dueDay.setHours(23, 59, 59, 999);
  return dueDay.getTime() < nowMs;
}

function sourceLabel(sourceType: PromiseItem["sourceType"]): string | null {
  switch (sourceType) {
    case "quick_capture":
      return "Quick";
    case "whatsapp":
      return "WhatsApp";
    case "email":
      return "Email";
    default:
      return null;
  }
}

export function PromiseList({
  items,
  activeTab,
  busyId,
  nowMs,
  onComplete,
  onEdit,
  onCancel,
  onDelete,
}: PromiseListProps) {
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const keepBtnRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (confirmDeleteId) {
      keepBtnRef.current?.focus();
    }
  }, [confirmDeleteId]);

  return (
    <div className="ora-list-frame">
      <ul className="ora-promise-list" aria-label={`${activeTab} promises`}>
        {items.map((item) => {
          const isBusy = busyId === item.id;
          const isConfirmingDelete = confirmDeleteId === item.id;
          const isOverdue = isPromiseOverdue(item, nowMs);
          const tag = sourceLabel(item.sourceType);

          return (
            <li
              key={item.id}
              className={`ora-promise-row${
                isOverdue ? " ora-promise-row-overdue" : ""
              }${item.status !== "open" ? " ora-promise-row-inactive" : ""}`}
            >
              <div className="ora-promise-top">
                {item.status === "open" ? (
                  <button
                    type="button"
                    className="ora-check-btn"
                    disabled={isBusy}
                    onClick={() => onComplete(item.id)}
                    aria-label={`Mark "${item.actionText}" done`}
                    title="Mark done"
                  >
                    <IconCheck size={12} />
                  </button>
                ) : (
                  <span
                    className={`ora-state-icon ${
                      item.status === "done"
                        ? "ora-state-done"
                        : "ora-state-cancelled"
                    }`}
                    aria-hidden="true"
                  >
                    {item.status === "done" ? (
                      <IconCheck size={12} />
                    ) : (
                      <IconClose size={11} />
                    )}
                  </span>
                )}

                <div className="ora-promise-body">
                  <p className="ora-promise-action">{item.actionText}</p>

                  <div className="ora-meta-line">
                    {item.counterparty ? (
                      <span>For {item.counterparty}</span>
                    ) : null}

                    {item.counterparty ? (
                      <span className="ora-meta-sep" aria-hidden="true">
                        &middot;
                      </span>
                    ) : null}

                    {item.status === "open" ? (
                      item.dueAtMs !== null ? (
                        <span className={isOverdue ? "ora-due-overdue" : undefined}>
                          {isOverdue ? (
                            <span className="ora-tag-overdue">
                              <IconClock size={10} />
                              <span>Overdue</span>
                            </span>
                          ) : null}{" "}
                          Due{" "}
                          {formatDateTime(item.dueAtMs, nowMs, item.dueHasTime)}
                        </span>
                      ) : (
                        <span className="ora-due-none">No due date</span>
                      )
                    ) : item.status === "done" && item.completedAtMs !== null ? (
                      <span>
                        Completed {formatDateTime(item.completedAtMs, nowMs, true)}
                      </span>
                    ) : (
                      <span>
                        Cancelled {formatDateTime(item.updatedAtMs, nowMs, true)}
                      </span>
                    )}

                    {tag ? (
                      <>
                        <span className="ora-meta-sep" aria-hidden="true">
                          &middot;
                        </span>
                        <span className="ora-tag-source">{tag}</span>
                      </>
                    ) : null}

                    {item.status === "open" && item.snoozedUntilMs !== null ? (
                      <span className="ora-tag-snooze">
                        <IconSnooze size={11} />
                        <span>
                          Snoozed until{" "}
                          {formatDateTime(item.snoozedUntilMs, nowMs, true)}
                        </span>
                      </span>
                    ) : null}
                  </div>
                </div>
              </div>

              <div className="ora-row-actions">
                {item.status === "open" && !isConfirmingDelete ? (
                  <>
                    <button
                      type="button"
                      className="ora-mini-btn"
                      disabled={isBusy}
                      onClick={() => onEdit(item)}
                      aria-label={`Edit "${item.actionText}"`}
                    >
                      Edit
                    </button>
                    <button
                      type="button"
                      className="ora-mini-btn ora-mini-btn-danger"
                      disabled={isBusy}
                      onClick={() => onCancel(item.id)}
                      aria-label={`Cancel "${item.actionText}"`}
                    >
                      Cancel
                    </button>
                  </>
                ) : null}

                {isConfirmingDelete ? (
                  <>
                    <button
                      type="button"
                      className="ora-mini-btn ora-mini-btn-confirm"
                      disabled={isBusy}
                      onClick={() => {
                        setConfirmDeleteId(null);
                        onDelete(item.id);
                      }}
                      aria-label={`Confirm delete "${item.actionText}"`}
                    >
                      Confirm Delete
                    </button>
                    <button
                      ref={keepBtnRef}
                      type="button"
                      className="ora-mini-btn"
                      disabled={isBusy}
                      onClick={() => setConfirmDeleteId(null)}
                    >
                      Keep
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    className="ora-mini-btn ora-mini-btn-danger"
                    disabled={isBusy}
                    onClick={() => setConfirmDeleteId(item.id)}
                    aria-label={`Delete "${item.actionText}"`}
                  >
                    Delete
                  </button>
                )}
              </div>
            </li>
          );
        })}
      </ul>
    </div>
  );
}
