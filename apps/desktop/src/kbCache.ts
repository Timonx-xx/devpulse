import type { DocsState, KbEntry, KbFreshnessUpdate, KbHealth } from "./api";

export interface CachedKbSnapshot {
  docs: DocsState;
  entries: KbEntry[];
  freshness_ready: boolean;
  processed: number;
  total: number;
  updatedAt: number;
}

const snapshots = new Map<string, CachedKbSnapshot>();
const healthCache = new Map<string, KbHealth>();

export function kbCacheKey(
  projectId: string,
  extraProjectIds?: string[] | null,
  envKey?: string | null,
): string {
  const extras = [...new Set((extraProjectIds ?? []).map((x) => x.trim()).filter((x) => x && x !== projectId))].sort();
  const env = (envKey ?? "").trim().toLowerCase();
  const base = extras.length ? `${projectId}::${extras.join(",")}` : projectId;
  return env ? `${base}@${env}` : base;
}

export function getCachedKbSnapshot(
  projectId: string,
  extraProjectIds?: string[] | null,
  envKey?: string | null,
): CachedKbSnapshot | null {
  if (!projectId) return null;
  return snapshots.get(kbCacheKey(projectId, extraProjectIds, envKey)) ?? null;
}

export function setCachedKbSnapshot(
  projectId: string,
  extraProjectIds: string[] | null | undefined,
  snap: Omit<CachedKbSnapshot, "updatedAt">,
  envKey?: string | null,
): CachedKbSnapshot {
  const entry: CachedKbSnapshot = { ...snap, updatedAt: Date.now() };
  snapshots.set(kbCacheKey(projectId, extraProjectIds, envKey), entry);
  return entry;
}

export function applyFreshnessUpdates(entries: KbEntry[], updates?: KbFreshnessUpdate[]): KbEntry[] {
  if (!updates || updates.length === 0) return entries;
  const map = new Map(updates.map((u) => [u.path, u.freshness]));
  let changed = false;
  const next = entries.map((e) => {
    const f = map.get(e.path);
    if (!f) return e;
    changed = true;
    return { ...e, freshness: f };
  });
  return changed ? next : entries;
}

export function patchCachedKbFreshness(
  projectId: string,
  extraProjectIds: string[] | null | undefined,
  updates: KbFreshnessUpdate[] | undefined,
  processed: number,
  total: number,
  freshnessReady: boolean,
  envKey?: string | null,
): CachedKbSnapshot | null {
  const key = kbCacheKey(projectId, extraProjectIds, envKey);
  const cur = snapshots.get(key);
  if (!cur) return null;
  const next: CachedKbSnapshot = {
    ...cur,
    entries: applyFreshnessUpdates(cur.entries, updates),
    processed,
    total,
    freshness_ready: freshnessReady,
    updatedAt: Date.now(),
  };
  snapshots.set(key, next);
  return next;
}

export function getCachedKbHealth(projectId: string): KbHealth | null {
  if (!projectId) return null;
  return healthCache.get(projectId) ?? null;
}

export function setCachedKbHealth(projectId: string, health: KbHealth): void {
  if (!projectId) return;
  healthCache.set(projectId, health);
}

export function clearKbCache(projectId?: string): void {
  if (!projectId) {
    snapshots.clear();
    healthCache.clear();
    return;
  }
  for (const key of [...snapshots.keys()]) {
    if (key === projectId || key.startsWith(`${projectId}::`) || key.includes(projectId)) {
      snapshots.delete(key);
    }
  }
  healthCache.delete(projectId);
}
