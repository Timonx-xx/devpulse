//! 知识库内存异步缓存与分批保鲜进度管理。
//!
//! - 首屏优先命中内存缓存，或在冷启动时单次快速扫描（不阻塞于 git diff 保鲜检查）；
//! - 本地关联代码的保鲜度校验以分批任务异步推进，按批次通过 `dp-kb-progress` 推送进度；
//! - 健康度统计直接复用已缓存的条目列表，避免大项目（700+ 篇）重复读盘与重复执行 git diff。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use devpulse_core::ids::now_ms;
use devpulse_runner::{kb_health as kb_health_stats, knowledge, project};
use serde::Serialize;
use tauri::Emitter;

pub const FRESHNESS_BATCH_SIZE: usize = 64;
pub const SNAPSHOT_TTL_MS: i64 = 30_000;

pub type CacheKey = (String, Vec<String>, Option<String>);

pub fn normalize_env_key(env_key: Option<&str>) -> Option<String> {
    env_key
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
}

pub fn normalize_key(project_id: &str, extra_project_ids: &[String], env_key: Option<&str>) -> CacheKey {
    let mut extras: Vec<String> = extra_project_ids
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && s != project_id)
        .collect();
    extras.sort();
    extras.dedup();
    (project_id.to_string(), extras, normalize_env_key(env_key))
}

#[derive(Clone)]
pub struct CachedSnapshot {
    pub rev: u64,
    pub docs: project::DocsState,
    pub entries: Vec<knowledge::Entry>,
    pub freshness_ready: bool,
    pub processed: usize,
    pub total: usize,
    pub updated_at: i64,
}

#[derive(Clone)]
struct CachedHealth {
    rev: u64,
    health: kb_health_stats::KbHealth,
}

#[derive(Clone, Serialize)]
pub struct KbSnapshotResponse {
    pub docs: project::DocsState,
    pub entries: Vec<knowledge::Entry>,
    pub cached: bool,
    pub refreshing: bool,
    pub freshness_ready: bool,
    pub processed: usize,
    pub total: usize,
}

#[derive(Clone, Serialize)]
pub struct KbFreshnessUpdate {
    pub path: String,
    pub freshness: knowledge::Freshness,
}

#[derive(Clone, Serialize)]
pub struct KbProgressEvent {
    pub project_id: String,
    pub extra_project_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env_key: Option<String>,
    /// `"indexed"` | `"freshness"` | `"done"` | `"error"`
    pub stage: String,
    pub processed: usize,
    pub total: usize,
    pub freshness_ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs: Option<project::DocsState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<knowledge::Entry>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updates: Option<Vec<KbFreshnessUpdate>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Default)]
struct Inner {
    snapshots: HashMap<CacheKey, CachedSnapshot>,
    health: HashMap<String, CachedHealth>,
    /// 每个 key 当前进行中的后台任务代次；任务完成后移除。
    in_flight: HashMap<CacheKey, u64>,
    /// 每个 key 最新允许生效的代次（含已完成/已取消）。
    latest_gen: HashMap<CacheKey, u64>,
}

pub struct KbCache {
    inner: Mutex<Inner>,
    seq: AtomicU64,
}

impl KbCache {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner::default()),
            seq: AtomicU64::new(1),
        })
    }

    fn next_seq(&self) -> u64 {
        self.seq.fetch_add(1, Ordering::SeqCst)
    }

    pub fn get_snapshot(&self, key: &CacheKey) -> Option<CachedSnapshot> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshots
            .get(key)
            .cloned()
    }

    pub fn is_refreshing(&self, key: &CacheKey) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .in_flight
            .contains_key(key)
    }

    pub fn put_snapshot(
        &self,
        key: &CacheKey,
        docs: project::DocsState,
        entries: Vec<knowledge::Entry>,
        freshness_ready: bool,
        processed: usize,
        total: usize,
    ) -> CachedSnapshot {
        let rev = self.next_seq();
        let snap = CachedSnapshot {
            rev,
            docs,
            entries,
            freshness_ready,
            processed,
            total,
            updated_at: now_ms(),
        };
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.snapshots.insert(key.clone(), snap.clone());
        if key.1.is_empty() && key.2.is_none() {
            g.health.remove(&key.0);
        }
        snap
    }

    /// 若 `force` 为 false 且同 key 已有后台任务在跑，则返回 `None` 避免重复并发。
    pub fn begin_job(&self, key: &CacheKey, force: bool) -> Option<u64> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !force && g.in_flight.contains_key(key) {
            return None;
        }
        let job_gen = self.next_seq();
        g.latest_gen.insert(key.clone(), job_gen);
        g.in_flight.insert(key.clone(), job_gen);
        Some(job_gen)
    }

    pub fn is_current_job(&self, key: &CacheKey, job_gen: u64) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .latest_gen
            .get(key)
            .copied()
            == Some(job_gen)
    }

    pub fn finish_job(&self, key: &CacheKey, job_gen: u64) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.in_flight.get(key).copied() == Some(job_gen) {
            g.in_flight.remove(key);
        }
    }

    /// 合并一批保鲜结果；若任务已被更新代次取代则返回 false。
    pub fn apply_freshness_batch(
        &self,
        key: &CacheKey,
        job_gen: u64,
        updates: &[(String, knowledge::Freshness)],
        processed: usize,
        total: usize,
        done: bool,
    ) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.latest_gen.get(key).copied() != Some(job_gen) {
            return false;
        }
        if let Some(snap) = g.snapshots.get_mut(key) {
            if !updates.is_empty() {
                let map: HashMap<&str, &knowledge::Freshness> =
                    updates.iter().map(|(p, f)| (p.as_str(), f)).collect();
                for e in &mut snap.entries {
                    if let Some(f) = map.get(e.path.as_str()) {
                        e.freshness = (*f).clone();
                    }
                }
            }
            snap.processed = processed;
            snap.total = total;
            snap.freshness_ready = done;
            snap.rev = self.next_seq();
            snap.updated_at = now_ms();
            if key.1.is_empty() && key.2.is_none() {
                g.health.remove(&key.0);
            }
        }
        true
    }

    pub fn get_health(&self, project_id: &str, expected_rev: u64) -> Option<kb_health_stats::KbHealth> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.health
            .get(project_id)
            .filter(|h| h.rev == expected_rev)
            .map(|h| h.health.clone())
    }

    pub fn put_health(&self, project_id: &str, rev: u64, health: kb_health_stats::KbHealth) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.health.insert(project_id.to_string(), CachedHealth { rev, health });
    }

    pub fn invalidate_project(&self, project_id: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cancel_gen = self.next_seq();
        let keys: Vec<CacheKey> = g
            .snapshots
            .keys()
            .chain(g.in_flight.keys())
            .filter(|(pid, extras, _)| pid == project_id || extras.iter().any(|x| x == project_id))
            .cloned()
            .collect();
        for k in keys {
            g.snapshots.remove(&k);
            g.in_flight.remove(&k);
            g.latest_gen.insert(k, cancel_gen);
        }
        g.health.remove(project_id);
    }

    pub fn invalidate_all(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cancel_gen = self.next_seq();
        let keys: Vec<CacheKey> = g.in_flight.keys().cloned().collect();
        for k in keys {
            g.latest_gen.insert(k, cancel_gen);
        }
        g.snapshots.clear();
        g.health.clear();
        g.in_flight.clear();
    }
}

pub fn local_freshness_total(local_root: Option<&PathBuf>, entries: &[knowledge::Entry]) -> usize {
    if local_root.is_none() {
        return 0;
    }
    entries
        .iter()
        .filter(|e| matches!(e.source_kind.as_str(), "docs" | "ai"))
        .count()
}

/// 异步后台任务：先可选重扫文件并推送 `"indexed"`，再对本地文档分批计算保鲜并推送 `"freshness"` / `"done"`。
pub fn spawn_background_refresh(
    app: tauri::AppHandle,
    cache: Arc<KbCache>,
    key: CacheKey,
    local_root: Option<PathBuf>,
    overlays: Vec<knowledge::KbOverlay>,
    rescan_files: bool,
    force: bool,
) -> bool {
    let Some(job_gen) = cache.begin_job(&key, force) else {
        return false;
    };
    tauri::async_runtime::spawn(async move {
        let cache_bg = cache.clone();
        let key_bg = key.clone();
        let app_bg = app.clone();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            let mut entries = if rescan_files {
                let (docs, entries) =
                    knowledge::snapshot_fast_with_overlays(local_root.as_deref(), &overlays);
                if !cache_bg.is_current_job(&key_bg, job_gen) {
                    return;
                }
                let total = local_freshness_total(local_root.as_ref(), &entries);
                let ready = total == 0;
                cache_bg.put_snapshot(&key_bg, docs.clone(), entries.clone(), ready, if ready { total } else { 0 }, total);
                let _ = app_bg.emit(
                    "dp-kb-progress",
                    KbProgressEvent {
                        project_id: key_bg.0.clone(),
                        extra_project_ids: key_bg.1.clone(),
                        env_key: key_bg.2.clone(),
                        stage: "indexed".into(),
                        processed: if ready { total } else { 0 },
                        total,
                        freshness_ready: ready,
                        docs: Some(docs),
                        entries: Some(entries.clone()),
                        updates: None,
                        message: None,
                    },
                );
                entries
            } else {
                match cache_bg.get_snapshot(&key_bg) {
                    Some(s) => s.entries,
                    None => return,
                }
            };

            let total = local_freshness_total(local_root.as_ref(), &entries);
            if let Some(root) = local_root.as_deref()
                && total > 0
            {
                knowledge::refresh_freshness_batched(root, &mut entries, FRESHNESS_BATCH_SIZE, |processed, total, updates| {
                    if !cache_bg.is_current_job(&key_bg, job_gen) {
                        return;
                    }
                    let done = processed >= total;
                    if !cache_bg.apply_freshness_batch(&key_bg, job_gen, updates, processed, total, done) {
                        return;
                    }
                    let payload_updates: Vec<KbFreshnessUpdate> = updates
                        .iter()
                        .map(|(path, freshness)| KbFreshnessUpdate {
                            path: path.clone(),
                            freshness: freshness.clone(),
                        })
                        .collect();
                    let _ = app_bg.emit(
                        "dp-kb-progress",
                        KbProgressEvent {
                            project_id: key_bg.0.clone(),
                            extra_project_ids: key_bg.1.clone(),
                            env_key: key_bg.2.clone(),
                            stage: "freshness".into(),
                            processed,
                            total,
                            freshness_ready: done,
                            docs: None,
                            entries: None,
                            updates: Some(payload_updates),
                            message: None,
                        },
                    );
                });
            }

            if cache_bg.is_current_job(&key_bg, job_gen) {
                cache_bg.apply_freshness_batch(&key_bg, job_gen, &[], total, total, true);
                let _ = app_bg.emit(
                    "dp-kb-progress",
                    KbProgressEvent {
                        project_id: key_bg.0.clone(),
                        extra_project_ids: key_bg.1.clone(),
                        env_key: key_bg.2.clone(),
                        stage: "done".into(),
                        processed: total,
                        total,
                        freshness_ready: true,
                        docs: None,
                        entries: None,
                        updates: None,
                        message: None,
                    },
                );
            }
        })
        .await;
        cache.finish_job(&key, job_gen);
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_snapshot() -> (std::path::PathBuf, project::DocsState, Vec<knowledge::Entry>) {
        let dir = std::env::temp_dir().join(format!("dp-kb-cache-test-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/a.rs"), "fn main() {}\n").unwrap();
        std::fs::write(dir.join("docs/a.md"), "---\ncovers: [\"src/a.rs\"]\n---\n# A\nbody\n").unwrap();
        let (docs, entries) = knowledge::snapshot_fast_with_overlays(Some(&dir), &[]);
        (dir, docs, entries)
    }

    #[test]
    fn cache_applies_batched_freshness_and_invalidates_health() {
        let cache = KbCache::new();
        let key = normalize_key("p1", &["p2".into(), "p1".into(), "p2".into()], Some("Prod"));
        assert_eq!(key, ("p1".into(), vec!["p2".into()], Some("prod".into())));

        let (dir, docs, entries) = sample_snapshot();
        let base_key = normalize_key("p1", &[], None);
        let snap = cache.put_snapshot(&base_key, docs, entries, false, 0, 1);
        let h = kb_health_stats::compute_from_entries(None, &snap.entries, None, None, &HashMap::new(), 2500);
        cache.put_health("p1", snap.rev, h);
        assert!(cache.get_health("p1", snap.rev).is_some());

        let job_gen = cache.begin_job(&base_key, false).unwrap();
        assert!(cache.begin_job(&base_key, false).is_none());
        let ok = cache.apply_freshness_batch(
            &base_key,
            job_gen,
            &[(
                "docs/a.md".into(),
                knowledge::Freshness { state: "stale".into(), changed: vec!["src/a.rs".into()] },
            )],
            1,
            1,
            true,
        );
        assert!(ok);
        let updated = cache.get_snapshot(&base_key).unwrap();
        assert!(updated.freshness_ready);
        assert_eq!(updated.entries[0].freshness.state, "stale");
        // 更新保鲜度后健康度旧缓存应自动失效
        assert!(cache.get_health("p1", snap.rev).is_none());

        // 强制启动新代次后，旧代次提交被忽略
        let job_gen2 = cache.begin_job(&base_key, true).unwrap();
        assert!(!cache.apply_freshness_batch(&base_key, job_gen, &[], 1, 1, true));
        assert!(cache.is_current_job(&base_key, job_gen2));
        cache.finish_job(&base_key, job_gen2);
        assert!(!cache.is_refreshing(&base_key));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalidate_project_clears_primary_and_extra_snapshots() {
        let cache = KbCache::new();
        let (dir, docs, _) = sample_snapshot();
        let k1 = normalize_key("p1", &[], Some("prod"));
        let k2 = normalize_key("p2", &["p1".into()], None);
        cache.put_snapshot(&k1, docs.clone(), vec![], true, 0, 0);
        cache.put_snapshot(&k2, docs, vec![], true, 0, 0);
        cache.invalidate_project("p1");
        assert!(cache.get_snapshot(&k1).is_none());
        assert!(cache.get_snapshot(&k2).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
