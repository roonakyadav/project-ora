export type PanelMode =
  | "home"
  | "quick-capture"
  | "add-promise"
  | "import"
  | "sync"
  | "conflicts";

export type PromiseOwner = "me" | "other" | "mutual";
export type SourceType = "manual" | "quick_capture" | "whatsapp" | "email";
export type DueConfidence = "exact" | "inferred" | "ambiguous" | "none";
export type PromiseStatus = "open" | "done" | "cancelled";
export type ConfidenceLevel = "high" | "medium" | "low";
export type PreviousDecision = "accepted" | "rejected";

export interface AppMeta {
  name: string;
  version: string;
  identifier: string;
  platform: string;
}

export interface StorageStatus {
  ready: boolean;
  encrypted: boolean;
  cipherVersion: string | null;
  journalMode: string | null;
  keyringBackend: string;
  dbFilename: string;
  errorCode: string | null;
  errorMessage: string | null;
}

export interface PromiseItem {
  id: string;
  actionText: string;
  counterparty: string | null;
  owner: PromiseOwner;
  rawInput: string;
  sourceType: SourceType;
  sourceRef: string | null;
  dueAtMs: number | null;
  dueHasTime: boolean;
  dueTimezone: string;
  dueConfidence: DueConfidence;
  status: PromiseStatus;
  createdAtMs: number;
  updatedAtMs: number;
  completedAtMs: number | null;
  snoozedUntilMs: number | null;
  importFingerprint?: string | null;
}

export interface UnresolvedFields {
  ownerUnresolved: boolean;
  counterpartyUnresolved: boolean;
  dueUnresolved: boolean;
  timeUnresolved: boolean;
}

export interface InterpretedDueExpression {
  originalText: string;
  resolvedDate: string | null;
  resolvedTime: string | null;
  dueAtMs: number | null;
  dueTimezone: string;
  dueConfidence: DueConfidence;
  hasExplicitTime: boolean;
  explanation: string;
}

export interface ExtractionCandidate {
  candidateId: string;
  fingerprint: string;
  actionText: string;
  counterparty: string | null;
  owner: PromiseOwner;
  dueAtMs: number | null;
  dueDate: string | null;
  dueTime: string | null;
  dueHasTime: boolean;
  dueTimezone: string;
  dueConfidence: DueConfidence;
  dueExpression: InterpretedDueExpression | null;
  confidence: ConfidenceLevel;
  explanation: string;
  unresolved: UnresolvedFields;
  sender: string | null;
  sourceType: SourceType;
  sourceRef: string;
  sourceMessageTimestampMs: number | null;
  sourceExcerpt: string;
  previouslyDecided: PreviousDecision | null;
  alreadyImported: boolean;
}

export interface ImportPreviewResult {
  sourceType: SourceType;
  sourceName: string;
  sourceHash: string;
  totalFiles: number;
  skippedFiles: number;
  totalMessages: number;
  warnings: string[];
  candidates: ExtractionCandidate[];
}

export interface ReviewedCandidateDecision {
  fingerprint: string;
  accept: boolean;
  actionText: string;
  counterparty?: string | null;
  owner?: PromiseOwner;
  rawInput?: string | null;
  sourceRef?: string | null;
  dueAtMs?: number | null;
  dueHasTime?: boolean;
  dueTimezone?: string | null;
  dueConfidence?: DueConfidence;
}

export interface CommitImportRequest {
  sourceType: SourceType;
  sourceName: string;
  sourceHash: string;
  totalMessages: number;
  candidateCount: number;
  decisions: ReviewedCandidateDecision[];
}

export interface CommitImportResult {
  batchId: string;
  createdPromises: PromiseItem[];
  acceptedCount: number;
  rejectedCount: number;
  skippedDuplicates: number;
}

export interface CreatePromisePayload {
  actionText: string;
  counterparty?: string | null;
  owner?: PromiseOwner;
  rawInput?: string | null;
  sourceType?: SourceType;
  dueAtMs?: number | null;
  dueTimezone?: string | null;
  dueConfidence?: DueConfidence;
}

export interface UpdatePromisePayload {
  id: string;
  actionText?: string;
  counterparty?: string | null;
  dueAtMs?: number | null;
  dueTimezone?: string;
  dueConfidence?: DueConfidence;
}

export type ShortcutStatusKind =
  | "inactive"
  | "waiting-for-authorization"
  | "active"
  | "registered-unbound"
  | "rebound-externally"
  | "denied-by-user"
  | "portal-unavailable"
  | "already-in-use"
  | "registration-failed"
  | "unsupported-platform";

export interface ShortcutStatus {
  kind: ShortcutStatusKind;
  registered: boolean;
  listenerActive: boolean;
  canConfigureInPortal: boolean;
  canRetry: boolean;
  platform: string;
  backend: string;
  preferredShortcut: string;
  activeTrigger: string | null;
  portalActionId: string | null;
  userMessage: string;
}

export interface NotificationCapabilityStatus {
  backend: string;
  available: boolean;
  actionsSupported: boolean;
  message: string;
  lastError: string | null;
}

export interface PhaseCapability {
  id: string;
  label: string;
  detail: string;
  status: "active" | "planned" | "error";
  badgeText?: string;
}

export interface QrMatrix {
  width: number;
  modules: number[];
}

export type PairingRole = "inviter" | "joiner";
export type PairingSessionPhase =
  | "listening"
  | "connecting"
  | "awaiting_approval"
  | "approved"
  | "rejected"
  | "expired"
  | "cancelled"
  | "failed";

export interface PairingSessionView {
  sessionId: string;
  role: PairingRole;
  phase: PairingSessionPhase;
  invitationText: string | null;
  qr: QrMatrix | null;
  expiresAtMs: number;
  sasCode: string | null;
  peerDeviceId: string | null;
  peerDeviceName: string | null;
  peerFingerprint: string | null;
  localApproved: boolean;
  peerApproved: boolean;
  errorMessage: string | null;
}

export type SyncTrustState = "trusted" | "revoked";

export interface SyncDeviceInfo {
  deviceId: string;
  deviceName: string;
  fingerprint: string;
  trustState: SyncTrustState;
  lastKnownAddrs: string[];
  pairedAtMs: number;
  lastSeenAtMs: number | null;
  lastSyncAtMs: number | null;
  lastSyncStatus: string;
  lastSyncError: string | null;
  revokedAtMs: number | null;
  isDiscoveredOnLan: boolean;
}

export interface SyncPeerRunOutcome {
  deviceId: string;
  deviceName: string;
  success: boolean;
  appliedOps: number;
  conflictsDetected: number;
  message: string;
}

export interface SyncRunSummary {
  attemptedPeers: number;
  succeededPeers: number;
  totalAppliedOps: number;
  totalConflictsDetected: number;
  peerOutcomes: SyncPeerRunOutcome[];
}

export interface SyncStatusSnapshot {
  identityReady: boolean;
  identityBackend: string;
  identityErrorCode: string | null;
  identityErrorMessage: string | null;
  localDeviceId: string | null;
  localDeviceName: string | null;
  localFingerprint: string | null;
  listenPort: number | null;
  lanEndpoints: string[];
  mdnsActive: boolean;
  syncing: boolean;
  lastSyncAtMs: number | null;
  lastSyncMessage: string | null;
  devices: SyncDeviceInfo[];
  unresolvedConflictCount: number;
  activePairing: PairingSessionView | null;
}

export type SyncConflictKind =
  | "update_vs_update"
  | "delete_vs_update"
  | "update_vs_delete";

export interface PromiseSyncPayload {
  id: string;
  actionText: string;
  counterparty: string | null;
  owner: PromiseOwner;
  rawInput: string;
  sourceType: SourceType;
  sourceRef: string | null;
  dueAtMs: number | null;
  dueHasTime: boolean;
  dueTimezone: string;
  dueConfidence: DueConfidence;
  status: PromiseStatus;
  createdAtMs: number;
  updatedAtMs: number;
  completedAtMs: number | null;
  importFingerprint?: string | null;
}

export interface ConflictSnapshot {
  deleted: boolean;
  promise: PromiseSyncPayload | null;
  versionVector: Record<string, number>;
  originDeviceId: string;
  updatedAtMs: number;
}

export interface SyncConflictRecord {
  id: string;
  entityId: string;
  conflictKind: SyncConflictKind;
  localSnapshot: ConflictSnapshot;
  remoteSnapshot: ConflictSnapshot;
  localDeviceName: string;
  remoteDeviceName: string;
  differingFields: string[];
  remoteChangeId: string;
  createdAtMs: number;
  status: string;
}

export type ConflictResolutionChoice =
  | "keep_local"
  | "use_remote"
  | "manual_merge";

export interface ManualMergeInput {
  deletePromise?: boolean;
  actionText?: string;
  counterparty?: string | null;
  owner?: PromiseOwner;
  dueAtMs?: number | null;
  dueHasTime?: boolean;
  dueTimezone?: string;
  dueConfidence?: DueConfidence;
  status?: PromiseStatus;
}

export interface ResolveConflictRequest {
  conflictId: string;
  choice: ConflictResolutionChoice;
  merged?: ManualMergeInput | null;
}
