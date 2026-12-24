import { invoke } from "@tauri-apps/api/core";
import { probeMediaCapabilities } from "./mediaCapabilities";
import type { PlaybackInfo, PlaybackServer, PluginFailure, PluginMeta, Codec, MediaFormat } from "./protocol";

export interface SourceCheck {
  state: "available" | "review" | "unavailable";
  checkedAt: number;
  durationMs?: number;
  networkError?: boolean;
  reason?: string;
  evidence?: { label: string; message: string; ok: boolean }[];
  needsQuery?: boolean;
  diagnosis?: PlaybackDiagnosis;
}

export interface PlaybackDiagnosis {
  requestId: string;
  steps: {
    stage: "plugin" | "resolve" | "media" | "player";
    status: "passed" | "failed" | "notRun";
    message: string;
  }[];
}

export type ProxySource = "system" | "custom" | "builtin";
export type ProxyPolicy = "direct" | "proxy" | "auto";
export type PluginProxyMode = "default" | ProxyPolicy;
export type ProxyProfile = {
  id: string;
  name: string;
  subscription: boolean;
  updatedAt: number | null;
  groups: { name: string; nodes: string[] }[];
  nodes: Record<string, string>;
};
export type ProxyDraft = { draftId: string; profile: ProxyProfile };
export type MediaAccelerationMode =
  | "progressive"
  | "hls"
  | "hlsByterange"
  | "dash"
  | "attachedDownload"
  | "torrent"
  | "local"
  | "none";
export interface MultiNodeStatus {
  state: "unavailable" | "off" | "fallback" | "active";
  ready: boolean;
  enabled: boolean;
  nodeCount: number;
}
export interface MediaAccelerationStatus {
  enabled: boolean;
  active: boolean;
  mode: MediaAccelerationMode;
  activeWorkers: number;
  multiNode: MultiNodeStatus;
  reason?: string;
}
export type ProxyConfig = {
  source: ProxySource; policy: ProxyPolicy; url: string;
  builtinAvailable: boolean; profile: ProxyProfile | null;
  activeProfileId: string | null; profiles: ProxyProfile[];
  multiNodeMedia?: boolean;
};
export interface ProxyNodeTestResult {
  name: string;
  ok: boolean;
  ms?: number;
  error?: string;
}
export interface ProxyNodeTestReport {
  total: number;
  tested: number;
  available: number;
  cancelled: boolean;
  results: ProxyNodeTestResult[];
}

export interface SiteOverride {
  fromOrigin?: string;
  url: string;
  auto?: boolean;
  updatedAt: number;
}
export interface DetectedSiteChange {
  fromOrigin: string;
  toOrigin: string;
  status: number;
  finalStatus?: number;
  detectedAt: number;
}
export type ImageIssueKind =
  | "encryptedOrNonImage"
  | "htmlResponse"
  | "decryptFailed"
  | "forbidden"
  | "notFound"
  | "upstreamError"
  | "network";
export interface ImageFailureSample {
  kind: ImageIssueKind;
  host: string;
  url: string;
  status?: number;
  contentType?: string;
  headHex?: string;
  at: number;
}
export interface ImageDiagnosticsSummary {
  okCount: number;
  failCount: number;
  recentFailure: boolean;
  dominantKind?: ImageIssueKind;
  summary?: string;
  affectedHosts?: string[];
  samples?: ImageFailureSample[];
  updatedAt: number;
}
export interface ImageAesOverride {
  key: string;
  iv: string;
  padding?: "pkcs7" | "none";
}
export interface ImageRepairRule {
  id: string;
  enabled: boolean;
  hostPattern: string;
  rewriteHost?: string;
  aesCbc?: ImageAesOverride;
  headers?: Record<string, string>;
  stripReferer?: boolean;
  fallbackOriginal?: boolean;
}
export interface AiPromptResult {
  prompt: string;
  sourceKind: string;
  sourceBytes: number;
  truncated: boolean;
  hasIssues: boolean;
}
export interface RepairPreviewResult {
  mode: "repair-rules" | "code-patch" | "full-source" | "kazumi-rule";
  newVersion?: string;
  needsDowngradeConfirm?: boolean;
  changes: string[];
  warnings?: string[];
}
export interface RepairApplyResult {
  mode: "repair-rules" | "code-patch" | "full-source" | "kazumi-rule";
  summary: string;
  plugin: InstalledPlugin;
}
export type VersionRelation = "new" | "upgrade" | "same" | "downgrade";
export interface InstalledSummary {
  version: string;
  status: InstalledPlugin["status"];
  enabled: boolean;
  sourceInvalid: boolean;
  sourceCheck?: SourceCheck;
  originLocation?: string;
  sameOrigin: boolean;
  hasSiteOverride: boolean;
  hasDetectedSiteChange: boolean;
  imageRuleCount: number;
  hasImageFailure: boolean;
  canRestore: boolean;
  sameCode?: boolean;
}
export interface ImportComparison {
  id: string;
  name: string;
  candidateVersion: string;
  installedVersion: string;
  versionRelation: VersionRelation;
  sameCode: boolean;
  codeSizeInstalled: number;
  codeSizeCandidate: number;
  installed: InstalledSummary;
  candidateOrigin: string;
  recommendation: "keep" | "consider" | "neutral";
  reasons: string[];
  metaChanges: { field: string; label: string; installed: string; candidate: string }[];
  hostChanges: { added: string[]; removed: string[]; commonCount: number };
  diff: {
    minified: boolean;
    addedLines: number;
    removedLines: number;
    truncated: boolean;
    lines: { kind: "context" | "add" | "remove"; text: string }[];
  };
}
export interface ProbeSideCheck {
  version: string;
  status: InstalledPlugin["status"];
  check?: SourceCheck;
  error?: PluginFailure;
  methods?: string[];
  matches?: string[];
  durationMs: number;
}
export interface ProbeCompareResult {
  id: string;
  name: string;
  kind: "source" | "resolver";
  installed: ProbeSideCheck;
  candidate: ProbeSideCheck;
  verdict: "prefer_candidate" | "prefer_installed" | "tie" | "inconclusive";
  verdictMessage: string;
  sandboxNote: string;
}
export interface InstalledPlugin {
  meta: PluginMeta; enabled: boolean; source?: string; status: "ready" | "unloaded" | "failed" | "incompatible" | "disabled";
  configuredEnabled?: boolean; groupEnabled?: boolean;
  methods: string[]; error?: PluginFailure; endpoint: { id: string; label?: string; url: string } | null;
  siteBaseUrl?: string; siteOverride?: SiteOverride; siteAutoAdjust?: boolean; detectedSiteChange?: DetectedSiteChange;
  revision: string;
  origin?: { kind: string; location: string; manifest?: string; manifestName?: string; collection?: string; collectionName?: string }; canRestore?: boolean;
  sourceCheck?: SourceCheck;
  sourceCheckQuery?: string;
  sourceInvalid?: boolean;
  imageRules?: ImageRepairRule[];
  imageDiagnostics?: ImageDiagnosticsSummary;
  proxyMode: PluginProxyMode;
  defaultProxyEnabled: boolean;
  defaultProxyPolicy: ProxyPolicy;
}
export interface PreparedMedia {
  version: number;
  requestedAt?: number;
  sessionId: string; url: string; format: "hls" | "progressive" | "dash"; providerId: string;
  playback: Omit<PlaybackInfo, "streams" | "subtitles"> & {
    subtitles?: (NonNullable<PlaybackInfo["subtitles"]>[number] & { id: string })[];
    local?: { id: string; title: string; downloadId?: string; streaming?: boolean };
    downloadable?: boolean;
  };
  choices: { source: PlaybackChoices; resolver?: PlaybackChoices; resolverRoute?: ResolverRoute; external?: ExternalMedia; torrentFiles?: TorrentFileSelection };
}
export interface DownloadItem {
  id: string;
  title: string;
  state: "queued" | "running" | "paused" | "failed" | "complete";
  bytes: number;
  totalBytes: number | null;
  error: string | null;
  format: string;
  createdAt?: number;
  completedSegments?: number | null;
  totalSegments?: number | null;
  speedBytesPerSec?: number;
  streaming?: boolean;
  canStream?: boolean;
  canExport?: boolean;
  mediaKey?: string | null;
  episodeLabel?: string | null;
}
export function formatDownloadBytes(bytes: number) {
  if (bytes >= 1024 * 1024 * 1024) return (bytes / (1024 * 1024 * 1024)).toFixed(2) + " GB";
  if (bytes >= 1024 * 1024) return (bytes / (1024 * 1024)).toFixed(1) + " MB";
  return Math.round(bytes / 1024) + " KB";
}
export function formatDownloadSpeed(bytesPerSec?: number) {
  if (!bytesPerSec || bytesPerSec <= 0) return "";
  if (bytesPerSec >= 1024 * 1024) return (bytesPerSec / (1024 * 1024)).toFixed(1) + " MB/s";
  return Math.round(bytesPerSec / 1024) + " KB/s";
}
export function downloadPercent(item: Pick<DownloadItem, "state" | "bytes" | "totalBytes" | "completedSegments" | "totalSegments">) {
  if (item.state === "complete") return 100;
  if (item.totalSegments && item.totalSegments > 0) {
    return Math.min(99, Math.round(((item.completedSegments ?? 0) / item.totalSegments) * 100));
  }
  if (item.totalBytes && item.totalBytes > 0) {
    return Math.min(99, Math.round((item.bytes / item.totalBytes) * 100));
  }
  return null;
}
export interface TorrentFileChoice { index: number; name: string; length: number }
export interface TorrentFileSelection { requestId: string; files: TorrentFileChoice[] }
export interface ExternalMedia { url: string; app?: string | null; mime?: string | null; expiresAt?: number | null }
export interface ResolverRoute {
  host: string; forced: boolean; selectedId?: string; resolvers: { id: string; name: string }[];
}
export interface PlaybackChoices {
  pluginId: string; name?: string; servers: PlaybackServer[]; serverId?: string | null; streamIndex: number;
  streams: { index: number; label?: string; height?: number; bitrate?: number; codec?: Codec; kind?: string; format?: MediaFormat; serverId?: string }[];
}
export type AuthFailure = { id: string; code: "AUTH_REQUIRED" | "AUTH_EXPIRED"; message: string; silent?: boolean };
const authListeners = new Set<(failure: AuthFailure) => void>();
const authSuccessListeners = new Set<(id: string) => void>();
let mediaReady: Promise<unknown> | undefined;
function ensureMediaCapabilities() {
  // All first-use requests share registration; retry a failed IPC on the next action.
  return mediaReady ??= invoke("hpp_manage", { action: "host.media.configure", params: probeMediaCapabilities() }).catch(error => {
    mediaReady = undefined;
    throw error;
  });
}
export function onPluginAuthFailure(listener: (failure: AuthFailure) => void) {
  authListeners.add(listener);
  return () => { authListeners.delete(listener); };
}
export function onPluginAuthSuccess(listener: (id: string) => void) {
  authSuccessListeners.add(listener);
  return () => { authSuccessListeners.delete(listener); };
}
export async function pluginCommand<T>(action: string, params: Record<string, unknown> = {}, options: { notifyAuth?: boolean } = {}): Promise<T> {
  const startedAt = performance.now();
  const context = [
    `action=${action}`,
    typeof params.id === "string" ? `plugin=${params.id}` : "",
    typeof params.method === "string" ? `method=${params.method}` : "",
  ].filter(Boolean).join(" ");
  let warnedSlow = false;
  const slowTimer = window.setTimeout(() => {
    warnedSlow = true;
    void invoke("debug_log", { msg: `[ui:ipc-slow] ${context} elapsed_ms=8000 (still pending)` }).catch(() => {});
  }, 8000);
  try {
    if (action !== "cancel" && !action.startsWith("proxy.")) {
      await ensureMediaCapabilities();
    }
    const result = await invoke<T>("hpp_manage", { action, params });
    if (warnedSlow) {
      void invoke("debug_log", { msg: `[ui:ipc-done] ${context} elapsed_ms=${Math.round(performance.now() - startedAt)} ok` }).catch(() => {});
    }
    if (action === "proxy.set" || action === "proxy.plugin.set") window.dispatchEvent(new Event("hpp.proxy.changed"));
    if (action === "media.acceleration.set") window.dispatchEvent(new Event("hpp.acceleration.changed"));
    if (["updates.startup", "updates.tick", "updates.install"].includes(action) && (result as { changed?: boolean })?.changed) window.dispatchEvent(new Event("hpp.changed"));
    if (["updates.check", "updates.policy.set", "updates.install", "updates.dismiss", "subscriptions.save", "subscriptions.remove", "sync.apply"].includes(action)) window.dispatchEvent(new Event("hpp.updates.changed"));
    if (["import", "enable", "groups.enable", "retry", "remove", "restore", "distribution.apply", "settings.set", "endpoint.set", "endpoint.list", "site.set", "site.reset", "site.setAutoAdjust", "site.applyDetected", "site.dismissDetected", "site.detect", "sync.apply", "repair.apply", "repair.rules.set", "repair.rules.clear", "repair.diagnostics.clear"].includes(action)) window.dispatchEvent(new Event("hpp.changed"));
    const isAuth = action === "form.submit" && (params.target as { kind?: string })?.kind === "auth" || action === "call" && params.method === "auth.submit";
    if (action === 'call' && params.method === 'auth.logout') window.dispatchEvent(new Event('hpp.changed'));
    if (isAuth && typeof params.id === "string" && (result as { status?: string })?.status === "ok") {
      for (const listener of authSuccessListeners) listener(params.id);
    }
    return result;
  }
  catch (error) {
    if (warnedSlow) {
      const code = (error as { code?: unknown } | null)?.code;
      void invoke("debug_log", { msg: `[ui:ipc-done] ${context} elapsed_ms=${Math.round(performance.now() - startedAt)} err=${typeof code === "string" ? code : "unknown"}` }).catch(() => {});
    }
    const failure = error as (Partial<PluginFailure> & { pluginId?: string }) | null;
    if (typeof params.id === "string" && (failure?.code === "AUTH_REQUIRED" || failure?.code === "AUTH_EXPIRED")) {
      for (const listener of authListeners) listener({ id: failure.pluginId || params.id, code: failure.code, message: pluginError(error), silent: options.notifyAuth === false });
    }
    throw error;
  } finally {
    window.clearTimeout(slowTimer);
  }
}
export function openPluginLink(url: string) { return invoke<void>("open_url", { url }); }
export function pluginError(error: unknown): string {
  if (error && typeof error === "object" && "message" in error) return String(error.message);
  return typeof error === "string" ? error : "插件操作失败";
}
export function cancelTorrentSelection(requestId: string) {
  void pluginCommand("cancel", { requestId }).catch(() => {});
}
export function releaseMedia(sessionId: string) { void pluginCommand("media.release", { sessionId }).then(() => window.dispatchEvent(new Event("hpp.playback.idle"))).catch(() => {}); }
