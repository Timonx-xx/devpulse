//! 同题赛马批次与参赛条目：仅本机持久化，不进 `change_log`，条目随任务级联删除。

use std::collections::{HashMap, HashSet};

use rusqlite::{OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use super::{Result, Store, StoreError};
use crate::ids::{new_id, now_ms};
use crate::model::TurnStatus;

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS race_groups (
  id                TEXT PRIMARY KEY,
  space_id          TEXT NOT NULL REFERENCES spaces(id) ON DELETE CASCADE,
  project_id        TEXT REFERENCES projects(id) ON DELETE SET NULL,
  title             TEXT NOT NULL,
  prompt            TEXT NOT NULL,
  base_ref          TEXT,
  base_commit       TEXT,
  scratch           INTEGER NOT NULL DEFAULT 0,
  read_only_start   INTEGER NOT NULL DEFAULT 0,
  status            TEXT NOT NULL DEFAULT 'running'
                    CHECK (status IN ('running','ready_to_pick','merged','picked','abandoned')),
  winner_task_id    TEXT REFERENCES tasks(id) ON DELETE SET NULL,
  target_branch     TEXT,
  undo_ref          TEXT,
  losers_cleaned_at INTEGER,
  created_at        INTEGER NOT NULL,
  updated_at        INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_race_groups_space ON race_groups(space_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_race_groups_project ON race_groups(project_id, created_at DESC);

CREATE TABLE IF NOT EXISTS race_entries (
  race_id       TEXT NOT NULL REFERENCES race_groups(id) ON DELETE CASCADE,
  ordinal       INTEGER NOT NULL CHECK (ordinal BETWEEN 1 AND 4),
  task_id       TEXT NOT NULL UNIQUE REFERENCES tasks(id) ON DELETE CASCADE,
  engine        TEXT NOT NULL,
  model         TEXT,
  effort        TEXT,
  disposition   TEXT NOT NULL DEFAULT 'pending'
                CHECK (disposition IN ('pending','winner','discarded')),
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  PRIMARY KEY (race_id, ordinal)
);
CREATE INDEX IF NOT EXISTS idx_race_entries_task ON race_entries(task_id);
"#;

/// 单场赛马的参赛路数上下限。
pub const MIN_CONTESTANTS: usize = 2;
pub const MAX_CONTESTANTS: usize = 4;

/// `status_view`：全部停下但没有一路完成且至少一路失败时，对外显示 `all_failed`。
/// 由各路最新结果实时推出、不落库，重试后自动恢复；库内仍为 `ready_to_pick`，选定与结束流程不变。
const GROUP_SELECT: &str = "SELECT id,space_id,project_id,title,prompt,base_ref,base_commit,scratch,read_only_start,status_view,winner_task_id,target_branch,undo_ref,losers_cleaned_at,created_at,updated_at FROM (SELECT g.*, CASE WHEN status='ready_to_pick' AND (
      SELECT SUM(last='failed')>0 AND SUM(last IN ('failed','interrupted'))=COUNT(*) FROM (
        SELECT COALESCE((SELECT t.status FROM turns t JOIN sessions s ON s.id=t.session_id WHERE s.task_id=e.task_id
                         ORDER BY s.created_at DESC, s.id DESC, t.ordinal DESC LIMIT 1),'') AS last
        FROM race_entries e WHERE e.race_id=g.id))
    THEN 'all_failed' ELSE status END AS status_view FROM race_groups g) race_groups";
const ENTRY_SELECT: &str = "SELECT race_id,ordinal,task_id,engine,model,effort,disposition,created_at,updated_at FROM race_entries";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaceGroup {
    pub id: String,
    pub space_id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub prompt: String,
    pub base_ref: Option<String>,
    pub base_commit: Option<String>,
    pub scratch: bool,
    pub read_only_start: bool,
    /// `running` / `ready_to_pick` / `all_failed`（全部失败，仍可重试或选定）/ `merged` / `picked` / `abandoned`
    pub status: String,
    pub winner_task_id: Option<String>,
    pub target_branch: Option<String>,
    pub undo_ref: Option<String>,
    pub losers_cleaned_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl RaceGroup {
    /// 尚未选出胜者：参赛任务不得被自动归档或配额清理。
    pub fn is_open(&self) -> bool {
        matches!(self.status.as_str(), "running" | "ready_to_pick" | "all_failed")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaceEntry {
    pub race_id: String,
    pub ordinal: i64,
    pub task_id: String,
    pub engine: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// `pending` / `winner` / `discarded`
    pub disposition: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct NewRaceGroup {
    pub space_id: String,
    pub project_id: Option<String>,
    pub title: String,
    pub prompt: String,
    pub base_ref: Option<String>,
    pub base_commit: Option<String>,
    pub scratch: bool,
    pub read_only_start: bool,
}

#[derive(Debug, Clone)]
pub struct NewRaceEntry {
    pub task_id: String,
    pub engine: String,
    pub model: Option<String>,
    pub effort: Option<String>,
}

/// 侧栏与任务页标记用的轻量归属信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaceMembership {
    pub race_id: String,
    pub ordinal: i64,
    pub total: i64,
    pub disposition: String,
    pub status: String,
    pub title: String,
}

fn row_group(r: &Row<'_>) -> rusqlite::Result<RaceGroup> {
    Ok(RaceGroup {
        id: r.get(0)?,
        space_id: r.get(1)?,
        project_id: r.get(2)?,
        title: r.get(3)?,
        prompt: r.get(4)?,
        base_ref: r.get(5)?,
        base_commit: r.get(6)?,
        scratch: r.get(7)?,
        read_only_start: r.get(8)?,
        status: r.get(9)?,
        winner_task_id: r.get(10)?,
        target_branch: r.get(11)?,
        undo_ref: r.get(12)?,
        losers_cleaned_at: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
    })
}

fn row_entry(r: &Row<'_>) -> rusqlite::Result<RaceEntry> {
    Ok(RaceEntry {
        race_id: r.get(0)?,
        ordinal: r.get(1)?,
        task_id: r.get(2)?,
        engine: r.get(3)?,
        model: r.get(4)?,
        effort: r.get(5)?,
        disposition: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

impl Store {
    /// 登记一场赛马及其全部参赛任务（同一事务）。
    pub fn create_race(
        &mut self,
        group: NewRaceGroup,
        entries: &[NewRaceEntry],
    ) -> Result<RaceGroup> {
        if !(MIN_CONTESTANTS..=MAX_CONTESTANTS).contains(&entries.len()) {
            return Err(StoreError::Invalid(format!(
                "赛马需要 {MIN_CONTESTANTS}–{MAX_CONTESTANTS} 路参赛"
            )));
        }
        let id = new_id();
        let now = now_ms();
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO race_groups(id,space_id,project_id,title,prompt,base_ref,base_commit,scratch,read_only_start,status,created_at,updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,'running',?10,?10)",
            params![
                id,
                group.space_id,
                group.project_id,
                group.title,
                group.prompt,
                group.base_ref,
                group.base_commit,
                group.scratch,
                group.read_only_start,
                now
            ],
        )?;
        for (i, e) in entries.iter().enumerate() {
            tx.execute(
                "INSERT INTO race_entries(race_id,ordinal,task_id,engine,model,effort,disposition,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,?5,?6,'pending',?7,?7)",
                params![id, i as i64 + 1, e.task_id, e.engine, e.model, e.effort, now],
            )?;
        }
        tx.commit()?;
        self.get_race(&id)
    }

    pub fn get_race(&self, race_id: &str) -> Result<RaceGroup> {
        self.conn
            .query_row(&format!("{GROUP_SELECT} WHERE id=?1"), [race_id], row_group)
            .optional()?
            .ok_or_else(|| StoreError::Invalid("这场赛马已不存在".into()))
    }

    pub fn race_entries(&self, race_id: &str) -> Result<Vec<RaceEntry>> {
        let mut stmt = self.conn.prepare(&format!(
            "{ENTRY_SELECT} WHERE race_id=?1 ORDER BY ordinal ASC"
        ))?;
        let rows = stmt
            .query_map([race_id], row_entry)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn race_entry_of_task(&self, task_id: &str) -> Result<Option<RaceEntry>> {
        Ok(self
            .conn
            .query_row(
                &format!("{ENTRY_SELECT} WHERE task_id=?1"),
                [task_id],
                row_entry,
            )
            .optional()?)
    }

    /// 任务是否属于仍未选出胜者的赛马。
    pub fn is_open_race_task(&self, task_id: &str) -> Result<bool> {
        Ok(self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM race_entries e JOIN race_groups g ON g.id=e.race_id
             WHERE e.task_id=?1 AND g.status IN ('running','ready_to_pick'))",
            [task_id],
            |r| r.get(0),
        )?)
    }

    pub fn open_race_task_ids(&self) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT e.task_id FROM race_entries e JOIN race_groups g ON g.id=e.race_id
             WHERE g.status IN ('running','ready_to_pick')",
        )?;
        let rows = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<HashSet<_>>>()?;
        Ok(rows)
    }

    /// 列出仍有参赛任务的赛马（参赛任务全被删除的批次不再展示）。
    pub fn list_races(&self, space_id: Option<&str>) -> Result<Vec<RaceGroup>> {
        let mut stmt = self.conn.prepare(&format!(
            "{GROUP_SELECT} WHERE (?1 IS NULL OR space_id=?1)
               AND EXISTS (SELECT 1 FROM race_entries e WHERE e.race_id=race_groups.id)
             ORDER BY created_at DESC"
        ))?;
        let rows = stmt
            .query_map([space_id], row_group)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 任务 ID → 赛马归属，供侧栏分组与任务页胶囊一次取全。
    pub fn race_memberships(&self) -> Result<HashMap<String, RaceMembership>> {
        let mut stmt = self.conn.prepare(
            "SELECT e.task_id,e.race_id,e.ordinal,
                    (SELECT COUNT(*) FROM race_entries x WHERE x.race_id=e.race_id),
                    e.disposition,g.status,g.title
             FROM race_entries e JOIN race_groups g ON g.id=e.race_id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    RaceMembership {
                        race_id: r.get(1)?,
                        ordinal: r.get(2)?,
                        total: r.get(3)?,
                        disposition: r.get(4)?,
                        status: r.get(5)?,
                        title: r.get(6)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        let mut rows = rows;
        let waiting: std::collections::HashSet<String> =
            rows.values().filter(|m| m.status == "ready_to_pick").map(|m| m.race_id.clone()).collect();
        for id in waiting {
            let status = self.get_race(&id)?.status;
            rows.values_mut().filter(|m| m.race_id == id).for_each(|m| m.status.clone_from(&status));
        }
        Ok(rows)
    }

    /// 任务全部回合的（状态，开始时间，结束时间），按先后排列。
    pub fn race_lane_turns(&self, task_id: &str) -> Result<Vec<(TurnStatus, Option<i64>, Option<i64>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.status,t.started_at,t.ended_at FROM turns t JOIN sessions s ON s.id=t.session_id
             WHERE s.task_id=?1 AND s.deleted_at IS NULL ORDER BY t.created_at,t.id",
        )?;
        let rows = stmt
            .query_map([task_id], |r| {
                let status = TurnStatus::parse(&r.get::<_, String>(0)?).unwrap_or(TurnStatus::Failed);
                Ok((status, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// 任务累计 Token。
    pub fn race_lane_tokens(&self, task_id: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(SUM(u.total),0) FROM turn_usage u JOIN turns t ON t.id=u.turn_id
             JOIN sessions s ON s.id=t.session_id WHERE s.task_id=?1",
            [task_id],
            |r| r.get(0),
        )?)
    }

    /// 在 `running` 与 `ready_to_pick` 之间切换；返回是否真的发生变化（用于只发一次聚合通知）。
    pub fn set_race_progress(&mut self, race_id: &str, ready: bool) -> Result<bool> {
        let (from, to) = if ready {
            ("running", "ready_to_pick")
        } else {
            ("ready_to_pick", "running")
        };
        let n = self.conn.execute(
            "UPDATE race_groups SET status=?2, updated_at=?3 WHERE id=?1 AND status=?4",
            params![race_id, to, now_ms(), from],
        )?;
        Ok(n > 0)
    }

    /// 选定胜者：其余路全部记为落选。仅未决赛马可选。
    pub fn pick_race_winner(
        &mut self,
        race_id: &str,
        winner_task_id: &str,
        merged: bool,
        target_branch: Option<&str>,
        undo_ref: Option<&str>,
    ) -> Result<RaceGroup> {
        let now = now_ms();
        let tx = self.conn.transaction()?;
        let hit = tx.execute(
            "UPDATE race_entries SET disposition='winner', updated_at=?3 WHERE race_id=?1 AND task_id=?2",
            params![race_id, winner_task_id, now],
        )?;
        if hit == 0 {
            return Err(StoreError::Invalid("该任务不属于这场赛马".into()));
        }
        tx.execute(
            "UPDATE race_entries SET disposition='discarded', updated_at=?3 WHERE race_id=?1 AND task_id<>?2",
            params![race_id, winner_task_id, now],
        )?;
        let changed = tx.execute(
            "UPDATE race_groups SET status=?2, winner_task_id=?3, target_branch=?4, undo_ref=?5, updated_at=?6
             WHERE id=?1 AND status IN ('running','ready_to_pick')",
            params![
                race_id,
                if merged { "merged" } else { "picked" },
                winner_task_id,
                target_branch,
                undo_ref,
                now
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::Invalid("这场赛马已经选定过胜者".into()));
        }
        tx.commit()?;
        self.get_race(race_id)
    }

    pub fn mark_race_losers_cleaned(&mut self, race_id: &str) -> Result<()> {
        let now = now_ms();
        self.conn.execute(
            "UPDATE race_groups SET losers_cleaned_at=?2, updated_at=?2 WHERE id=?1",
            params![race_id, now],
        )?;
        Ok(())
    }

    /// 撤销合并后恢复为待选优，全部参赛条目重新可选。
    pub fn reopen_race(&mut self, race_id: &str) -> Result<RaceGroup> {
        let now = now_ms();
        let tx = self.conn.transaction()?;
        let n = tx.execute(
            "UPDATE race_groups SET status='ready_to_pick', winner_task_id=NULL, target_branch=NULL, undo_ref=NULL,
                    losers_cleaned_at=NULL, updated_at=?2
             WHERE id=?1 AND status IN ('merged','picked','abandoned')",
            params![race_id, now],
        )?;
        if n == 0 {
            return Err(StoreError::Invalid("这场赛马尚未选定胜者，无需恢复".into()));
        }
        tx.execute(
            "UPDATE race_entries SET disposition='pending', updated_at=?2 WHERE race_id=?1",
            params![race_id, now],
        )?;
        tx.commit()?;
        self.get_race(race_id)
    }

    /// 放弃赛马：参赛任务恢复为普通任务，不再受赛马保护。
    pub fn abandon_race(&mut self, race_id: &str) -> Result<RaceGroup> {
        self.conn.execute(
            "UPDATE race_groups SET status='abandoned', updated_at=?2 WHERE id=?1 AND status IN ('running','ready_to_pick')",
            params![race_id, now_ms()],
        )?;
        self.get_race(race_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::NewTask;

    fn make_task(s: &mut Store) -> (String, String) {
        let project = match s.list_projects().unwrap().first() {
            Some(p) => p.project.id.clone(),
            None => {
                s.add_project("demo", "/tmp/race-demo", None)
                    .unwrap()
                    .project
                    .id
            }
        };
        let d = s
            .create_task(&NewTask {
                title: Some("赛马".into()),
                project_id: Some(project),
                ..Default::default()
            })
            .unwrap();
        (d.task.id, d.task.space_id)
    }

    fn change_log_len(s: &Store) -> i64 {
        s.conn
            .query_row("SELECT COUNT(*) FROM change_log", [], |r| r.get(0))
            .unwrap()
    }

    fn entry(task_id: &str, engine: &str) -> NewRaceEntry {
        NewRaceEntry {
            task_id: task_id.into(),
            engine: engine.into(),
            model: None,
            effort: None,
        }
    }

    fn race_of(s: &mut Store, n: usize) -> (RaceGroup, Vec<String>) {
        let tasks: Vec<(String, String)> = (0..n).map(|_| make_task(s)).collect();
        let entries: Vec<_> = tasks.iter().map(|(t, _)| entry(t, "codex")).collect();
        let g = s
            .create_race(
                NewRaceGroup {
                    space_id: tasks[0].1.clone(),
                    title: "并发锁".into(),
                    prompt: "重构并发锁".into(),
                    scratch: true,
                    ..Default::default()
                },
                &entries,
            )
            .unwrap();
        (g, tasks.into_iter().map(|t| t.0).collect())
    }

    #[test]
    fn pick_reopen_and_cascade_without_change_log() {
        let mut s = Store::open_in_memory().unwrap();
        let (g, tasks) = race_of(&mut s, 3);
        let before = change_log_len(&s);
        assert!(g.is_open());
        assert!(s.is_open_race_task(&tasks[0]).unwrap());
        assert_eq!(s.open_race_task_ids().unwrap().len(), 3);

        assert!(s.set_race_progress(&g.id, true).unwrap());
        assert!(
            !s.set_race_progress(&g.id, true).unwrap(),
            "重复置为待选优不算变化，避免重复通知"
        );

        let picked = s
            .pick_race_winner(
                &g.id,
                &tasks[1],
                true,
                Some("main"),
                Some("refs/devpulse/undo/1"),
            )
            .unwrap();
        assert_eq!(picked.status, "merged");
        let ds: Vec<_> = s
            .race_entries(&g.id)
            .unwrap()
            .into_iter()
            .map(|e| e.disposition)
            .collect();
        assert_eq!(ds, ["discarded", "winner", "discarded"]);
        assert!(
            s.pick_race_winner(&g.id, &tasks[0], true, None, None)
                .is_err()
        );
        assert_eq!(
            s.race_entry_of_task(&tasks[1])
                .unwrap()
                .unwrap()
                .disposition,
            "winner",
            "失败的二次选优须整体回滚"
        );
        assert!(!s.is_open_race_task(&tasks[0]).unwrap());

        s.mark_race_losers_cleaned(&g.id).unwrap();
        let again = s.reopen_race(&g.id).unwrap();
        assert_eq!(again.status, "ready_to_pick");
        assert!(
            again.winner_task_id.is_none()
                && again.undo_ref.is_none()
                && again.losers_cleaned_at.is_none()
        );
        assert!(s.reopen_race(&g.id).is_err());
        assert_eq!(s.race_memberships().unwrap()[&tasks[2]].total, 3);
        assert_eq!(change_log_len(&s), before, "赛马表不得写 change_log");

        // 项目任务是软删除、临时会话是真删除，两种都要清掉参赛记录
        let (scratch_race, scratch_tasks) = {
            let mut ids = Vec::new();
            let mut space = String::new();
            for _ in 0..2 {
                let d = s
                    .create_task(&NewTask {
                        scratch: true,
                        ..Default::default()
                    })
                    .unwrap();
                space = d.task.space_id;
                ids.push(d.task.id);
            }
            let entries: Vec<_> = ids.iter().map(|t| entry(t, "codex")).collect();
            let new = NewRaceGroup {
                space_id: space,
                title: "t".into(),
                prompt: "p".into(),
                scratch: true,
                ..Default::default()
            };
            (s.create_race(new, &entries).unwrap(), ids)
        };
        for t in tasks.iter().chain(&scratch_tasks) {
            s.delete_task(t).unwrap();
        }
        assert!(s.race_entries(&scratch_race.id).unwrap().is_empty());
        assert!(s.race_entries(&g.id).unwrap().is_empty());
        assert!(s.list_races(None).unwrap().is_empty());
    }

    #[test]
    fn rejects_out_of_range_contestants_and_foreign_winner() {
        let mut s = Store::open_in_memory().unwrap();
        let (one, space) = make_task(&mut s);
        let group = NewRaceGroup {
            space_id: space,
            title: "t".into(),
            prompt: "p".into(),
            ..Default::default()
        };
        assert!(
            s.create_race(group.clone(), &[entry(&one, "codex")])
                .is_err()
        );
        let five: Vec<_> = (0..5)
            .map(|_| entry(&make_task(&mut s).0, "codex"))
            .collect();
        assert!(s.create_race(group, &five).is_err());

        let (g, _) = race_of(&mut s, 2);
        assert!(s.pick_race_winner(&g.id, &one, true, None, None).is_err());
        assert_eq!(s.abandon_race(&g.id).unwrap().status, "abandoned");
    }

    #[test]
    fn all_failed_is_reported_only_when_no_lane_completed() {
        let mut s = Store::open_in_memory().unwrap();
        let (g, tasks) = race_of(&mut s, 2);
        let finish = |s: &mut Store, task: &str, st: TurnStatus| {
            let sid = s.current_session(task).unwrap().id;
            let t = s.start_turn(&sid, crate::model::TurnIntent::FollowUp, "x").unwrap();
            s.settle_turn_at(&t.id, st, None, None).unwrap();
        };
        s.set_race_progress(&g.id, true).unwrap();
        assert_eq!(s.get_race(&g.id).unwrap().status, "ready_to_pick");
        finish(&mut s, &tasks[0], TurnStatus::Failed);
        finish(&mut s, &tasks[1], TurnStatus::Failed);
        let now = s.get_race(&g.id).unwrap();
        assert!(now.status == "all_failed" && now.is_open());
        assert_eq!(s.race_memberships().unwrap()[&tasks[0]].status, "all_failed");
        assert!(s.is_open_race_task(&tasks[0]).unwrap());
        // 重试一路成功后恢复待选优
        finish(&mut s, &tasks[1], TurnStatus::Completed);
        assert_eq!(s.get_race(&g.id).unwrap().status, "ready_to_pick");
        // 全部由用户手动停止，不算失败
        finish(&mut s, &tasks[0], TurnStatus::Interrupted);
        finish(&mut s, &tasks[1], TurnStatus::Interrupted);
        assert_eq!(s.get_race(&g.id).unwrap().status, "ready_to_pick");
        // 失败的方案仍可选定
        finish(&mut s, &tasks[0], TurnStatus::Failed);
        assert_eq!(s.pick_race_winner(&g.id, &tasks[0], false, None, None).unwrap().status, "picked");
    }
}
