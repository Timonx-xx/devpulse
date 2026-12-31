use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use rusqlite::{Connection, params};

use crate::model::{BreakdownScope, BucketCount, DailyPoint, SummaryResponse, ValidatedPing};

pub const ONLINE_WINDOW_MS: i64 = 20 * 60 * 1000;
const HOUR_MS: i64 = 60 * 60 * 1000;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// 按 UTC+8（中国标准时间）切分自然日，便于后台直接核对当日新增与日活。
const TZ_OFFSET_MS: i64 = 8 * 60 * 60 * 1000;
const DAILY_RETENTION_DAYS: i64 = 90;
const TOP_LIMIT: usize = 25;

pub struct TelemetryStore {
    conn: Mutex<Connection>,
}

impl TelemetryStore {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA busy_timeout = 5000;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS installs (
                 install_id TEXT PRIMARY KEY,
                 device_model TEXT NOT NULL,
                 os_version TEXT NOT NULL,
                 os_family TEXT NOT NULL,
                 app_version TEXT NOT NULL,
                 first_seen_at INTEGER NOT NULL,
                 last_seen_at INTEGER NOT NULL,
                 ping_count INTEGER NOT NULL DEFAULT 1
             );
             CREATE INDEX IF NOT EXISTS idx_installs_last_seen ON installs(last_seen_at);
             CREATE INDEX IF NOT EXISTS idx_installs_first_seen ON installs(first_seen_at);
             CREATE INDEX IF NOT EXISTS idx_installs_os_family ON installs(os_family);
             CREATE INDEX IF NOT EXISTS idx_installs_app_version ON installs(app_version);
             CREATE TABLE IF NOT EXISTS daily_active (
                 day TEXT NOT NULL,
                 install_id TEXT NOT NULL,
                 PRIMARY KEY (day, install_id)
             );
             CREATE INDEX IF NOT EXISTS idx_daily_active_day ON daily_active(day);",
        )?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn record_ping(&self, ping: &ValidatedPing, now_ms: i64) -> rusqlite::Result<()> {
        let day = day_key_cst(now_ms);
        let cutoff_day = day_key_cst(now_ms - DAILY_RETENTION_DAYS * DAY_MS);
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO installs (
                 install_id, device_model, os_version, os_family, app_version,
                 first_seen_at, last_seen_at, ping_count
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6, 1)
             ON CONFLICT(install_id) DO UPDATE SET
                 device_model = excluded.device_model,
                 os_version = excluded.os_version,
                 os_family = excluded.os_family,
                 app_version = excluded.app_version,
                 last_seen_at = CASE
                     WHEN excluded.last_seen_at > installs.last_seen_at THEN excluded.last_seen_at
                     ELSE installs.last_seen_at
                 END,
                 ping_count = installs.ping_count + 1",
            params![
                ping.install_id,
                ping.device_model,
                ping.os_version,
                ping.os_family,
                ping.app_version,
                now_ms,
            ],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO daily_active (day, install_id) VALUES (?1, ?2)",
            params![day, ping.install_id],
        )?;
        // 仅在写入命中低频条件时修剪 90 天前的日活明细，避免每次请求扫表
        if (now_ms / 1000) % 64 == 0 {
            tx.execute("DELETE FROM daily_active WHERE day < ?1", params![cutoff_day])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn summary(&self, now_ms: i64, scope: BreakdownScope) -> rusqlite::Result<SummaryResponse> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());

        let today_start = day_start_ms_cst(now_ms);
        let day_7_start = today_start - 6 * DAY_MS;
        let day_30_start = today_start - 29 * DAY_MS;
        let online_since = now_ms - ONLINE_WINDOW_MS;
        let active_1h_since = now_ms - HOUR_MS;
        let wau_since = now_ms - 7 * DAY_MS;
        let mau_since = now_ms - 30 * DAY_MS;
        let today_key = day_key_cst(now_ms);

        let total_installs: u64 =
            conn.query_row("SELECT COUNT(*) FROM installs", [], |r| r.get::<_, i64>(0))? as u64;
        let online_now: u64 = conn.query_row(
            "SELECT COUNT(*) FROM installs WHERE last_seen_at >= ?1",
            params![online_since],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let active_1h: u64 = conn.query_row(
            "SELECT COUNT(*) FROM installs WHERE last_seen_at >= ?1",
            params![active_1h_since],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let dau: u64 = conn.query_row(
            "SELECT COUNT(*) FROM daily_active WHERE day = ?1",
            params![today_key],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let wau: u64 = conn.query_row(
            "SELECT COUNT(*) FROM installs WHERE last_seen_at >= ?1",
            params![wau_since],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let mau: u64 = conn.query_row(
            "SELECT COUNT(*) FROM installs WHERE last_seen_at >= ?1",
            params![mau_since],
            |r| r.get::<_, i64>(0),
        )? as u64;

        let new_today: u64 = conn.query_row(
            "SELECT COUNT(*) FROM installs WHERE first_seen_at >= ?1",
            params![today_start],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let new_7d: u64 = conn.query_row(
            "SELECT COUNT(*) FROM installs WHERE first_seen_at >= ?1",
            params![day_7_start],
            |r| r.get::<_, i64>(0),
        )? as u64;
        let new_30d: u64 = conn.query_row(
            "SELECT COUNT(*) FROM installs WHERE first_seen_at >= ?1",
            params![day_30_start],
            |r| r.get::<_, i64>(0),
        )? as u64;

        // 近 30 天新增 & 日活序列
        let mut new_by_day: HashMap<String, u64> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT first_seen_at FROM installs WHERE first_seen_at >= ?1",
            )?;
            let rows = stmt.query_map(params![day_30_start], |r| r.get::<_, i64>(0))?;
            for ts in rows {
                let k = day_key_cst(ts?);
                *new_by_day.entry(k).or_insert(0) += 1;
            }
        }

        let first_day_key = day_key_cst(day_30_start);
        let mut active_by_day: HashMap<String, u64> = HashMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT day, COUNT(*) FROM daily_active WHERE day >= ?1 GROUP BY day",
            )?;
            let rows = stmt.query_map(params![first_day_key], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
            })?;
            for row in rows {
                let (d, c) = row?;
                active_by_day.insert(d, c);
            }
        }

        let mut daily_series = Vec::with_capacity(30);
        for offset in 0..30 {
            let ts = day_30_start + offset * DAY_MS;
            let day = day_key_cst(ts);
            daily_series.push(DailyPoint {
                new_installs: *new_by_day.get(&day).unwrap_or(&0),
                active_installs: *active_by_day.get(&day).unwrap_or(&0),
                day,
            });
        }

        let scope_since = match scope {
            BreakdownScope::All => None,
            BreakdownScope::Days30 => Some(mau_since),
            BreakdownScope::Days7 => Some(wau_since),
            BreakdownScope::Online => Some(online_since),
        };

        let os_families = query_breakdown(&conn, "os_family", scope_since, 10)?;
        let os_versions = query_breakdown(&conn, "os_version", scope_since, TOP_LIMIT)?;
        let device_models = query_breakdown(&conn, "device_model", scope_since, TOP_LIMIT)?;
        let app_versions = query_breakdown(&conn, "app_version", scope_since, TOP_LIMIT)?;

        Ok(SummaryResponse {
            generated_at_ms: now_ms,
            timezone: "UTC+8",
            scope: scope.as_str(),
            online_window_minutes: (ONLINE_WINDOW_MS / 60_000) as u64,
            total_installs,
            online_now,
            active_1h,
            dau,
            wau,
            mau,
            new_today,
            new_7d,
            new_30d,
            daily_series,
            os_families,
            os_versions,
            device_models,
            app_versions,
            github_downloads: None,
        })
    }
}

fn query_breakdown(
    conn: &Connection,
    column: &'static str,
    since_ms: Option<i64>,
    limit: usize,
) -> rusqlite::Result<Vec<BucketCount>> {
    // 严格白名单列名，防止任何拼接风险
    let col = match column {
        "os_family" => "os_family",
        "os_version" => "os_version",
        "device_model" => "device_model",
        "app_version" => "app_version",
        _ => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    if let Some(since) = since_ms {
        let sql = format!(
            "SELECT {col}, COUNT(*) AS c FROM installs WHERE last_seen_at >= ?1 GROUP BY {col} ORDER BY c DESC, {col} ASC LIMIT ?2"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![since, limit as i64], |r| {
            Ok(BucketCount {
                label: r.get(0)?,
                count: r.get::<_, i64>(1)? as u64,
            })
        })?;
        for row in rows {
            out.push(row?);
        }
    } else {
        let sql = format!(
            "SELECT {col}, COUNT(*) AS c FROM installs GROUP BY {col} ORDER BY c DESC, {col} ASC LIMIT ?1"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(BucketCount {
                label: r.get(0)?,
                count: r.get::<_, i64>(1)? as u64,
            })
        })?;
        for row in rows {
            out.push(row?);
        }
    }
    Ok(out)
}

pub fn day_start_ms_cst(ts_ms: i64) -> i64 {
    let shifted = ts_ms + TZ_OFFSET_MS;
    let days = shifted.div_euclid(DAY_MS);
    days * DAY_MS - TZ_OFFSET_MS
}

pub fn day_key_cst(ts_ms: i64) -> String {
    let shifted = ts_ms + TZ_OFFSET_MS;
    let days = shifted.div_euclid(DAY_MS);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Howard Hinnant 算法：将 Unix Epoch 天数转为公历 (年, 月, 日)。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn civil_date_cst_matches_known_timestamps() {
        // 2026-12-31 16:00:00 UTC == 2027-01-01 00:00:00 UTC+8
        let ts = 1_798_732_800_000_i64;
        assert_eq!(day_key_cst(ts), "2027-01-01");
        assert_eq!(day_key_cst(ts - 1), "2026-12-31");
        assert_eq!(day_start_ms_cst(ts + 123_456), ts);
    }
}
