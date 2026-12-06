import type { PhaseCapability, ShortcutStatus, ShortcutStatusKind } from "../types/ora";

export interface ShortcutPresentation {
  badgeText: string;
  capabilityStatus: PhaseCapability["status"];
  needsAttention: boolean;
  isWarning: boolean;
  detail: string;
}

const PRESENTATION_TABLE: Record<
  ShortcutStatusKind,
  {
    badgeText: string;
    capabilityStatus: PhaseCapability["status"];
    needsAttention: boolean;
    isWarning: boolean;
  }
> = {
  active: {
    badgeText: "Active",
    capabilityStatus: "active",
    needsAttention: false,
    isWarning: false,
  },
  "rebound-externally": {
    badgeText: "Rebound",
    capabilityStatus: "active",
    needsAttention: false,
    isWarning: false,
  },
  "waiting-for-authorization": {
    badgeText: "Authorizing",
    capabilityStatus: "planned",
    needsAttention: true,
    isWarning: false,
  },
  "registered-unbound": {
    badgeText: "Needs Key",
    capabilityStatus: "error",
    needsAttention: true,
    isWarning: true,
  },
  "denied-by-user": {
    badgeText: "Denied",
    capabilityStatus: "error",
    needsAttention: true,
    isWarning: true,
  },
  "portal-unavailable": {
    badgeText: "Unavailable",
    capabilityStatus: "error",
    needsAttention: true,
    isWarning: true,
  },
  "already-in-use": {
    badgeText: "In Use",
    capabilityStatus: "error",
    needsAttention: true,
    isWarning: true,
  },
  "registration-failed": {
    badgeText: "Failed",
    capabilityStatus: "error",
    needsAttention: true,
    isWarning: true,
  },
  "unsupported-platform": {
    badgeText: "Unsupported",
    capabilityStatus: "planned",
    needsAttention: false,
    isWarning: false,
  },
  inactive: {
    badgeText: "Inactive",
    capabilityStatus: "planned",
    needsAttention: false,
    isWarning: false,
  },
};

export function presentShortcutStatus(
  status: ShortcutStatus | null
): ShortcutPresentation {
  if (!status) {
    return {
      badgeText: "Checking",
      capabilityStatus: "planned",
      needsAttention: false,
      isWarning: false,
      detail: "Checking global Quick Capture shortcut registration...",
    };
  }

  const entry = PRESENTATION_TABLE[status.kind];
  const detailParts: string[] = [];
  if (status.activeTrigger) {
    detailParts.push(status.activeTrigger);
  }
  if (status.backend) {
    detailParts.push(status.backend);
  }
  if (status.userMessage) {
    detailParts.push(status.userMessage);
  }

  return {
    ...entry,
    detail: detailParts.join(" · "),
  };
}
