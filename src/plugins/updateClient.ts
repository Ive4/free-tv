import { pluginCommand } from "./client";
export interface UpdatePolicy { checkOnStartup: boolean; autoInstall: boolean }
export type ImportKind = "hpp" | "tvbox" | "kazumi" | "miru" | "m3u";
export type SubscriptionKind = ImportKind | "collection";
export interface Subscription { id: string; location: string; name: string; description: string; kind?: SubscriptionKind }
export interface UpdateNotice { id: string; name: string; version: string; installedVersion: string; status: "available" | "deferred" | "installed" | "current" | "failed"; error?: { message: string } }
export interface UpdateStatus { id: string; status: "current" | "available" | "failed" | "noSource" | "skipped"; error?: { message: string } }
export interface UpdateProgress { phase: string; total: number; completed: number; available: number; installed: number; deferred: number; failed: number; currentName: string }
export interface UpdateState {
  policy: UpdatePolicy; subscriptions: Subscription[]; items: UpdateNotice[]; checking: boolean; changed: boolean;
  checks: UpdateStatus[];
}
export const emptyUpdateState: UpdateState = { policy: { checkOnStartup: false, autoInstall: false }, subscriptions: [], items: [], checks: [], checking: false, changed: false };
export const pendingUpdates = (state: UpdateState) => state.items.filter(item => ["available", "deferred"].includes(item.status));
export async function tickPluginUpdates() { return pluginCommand<UpdateState>("updates.tick", { requestId: crypto.randomUUID() }); }
