use super::*;
use crate::ids::now_ms;
use crate::model::{NewTask, TaskDetail, TurnIntent, TurnStatus};

const EXACT: UsageEvidence = UsageEvidence { cache_read: true, calls_exact: true, effort_reported: false };

fn all_time() -> UsageQuery {
    UsageQuery { edges: vec![0, now_ms() + 60_000], ..Default::default() }
}

fn task(s: &mut Store, project: Option<&str>, engine: &str) -> TaskDetail {
    s.create_task(&NewTask {
        title: Some(format!("{engine} 任务")),
        project_id: project.map(str::to_string),
        engine: Some(engine.into()),
        scratch: project.is_none(),
        ..Default::default()
    })
    .unwrap()
}

/// 跑完一轮并写入用量：输入 = 100 新 + 300 缓存读 + 写入。
fn turn(s: &mut Store, d: &TaskDetail, model: &str, effort: Option<&str>, write: Option<i64>, ev: UsageEvidence) -> String {
    let t = s.start_turn(&d.sessions[0].id, TurnIntent::Start, "提示词").unwrap();
    let cached = if ev.cache_read { 300 } else { 0 };
    let input = 100 + cached + write.unwrap_or(0);
    let u = TurnUsage {
        turn_id: t.id.clone(),
        model: Some(model.into()),
        effort: effort.map(str::to_string),
        input,
        cached,
        cache_write: write,
        output: 50,
        reasoning: 20,
        total: input + 50,
        calls: 2,
        ..Default::default()
    };
    // 重复上报不重复计数
    s.set_turn_usage(&TurnUsage { input: 1, output: 1, cached: 0, cache_write: None, ..u.clone() }, ev).unwrap();
    s.set_turn_usage(&u, ev).unwrap();
    s.finish_turn(&t.id, TurnStatus::Completed, None).unwrap();
    t.id
}

#[test]
fn every_dimension_adds_up_to_the_same_total() {
    let mut s = Store::open_in_memory().unwrap();
    let a = s.add_project("alpha", "/tmp/usage-a", None).unwrap().project.id;
    let b = s.add_project("beta", "/tmp/usage-b", None).unwrap().project.id;
    let (ta, tb) = (task(&mut s, Some(&a), "claude"), task(&mut s, Some(&b), "opencode"));
    turn(&mut s, &ta, "claude-opus-4-6", Some("high"), Some(200), EXACT);
    turn(&mut s, &ta, "claude-opus-4-6-20260101", Some("medium"), None, EXACT);
    // 没有上报缓存的记录不拉低命中率
    turn(&mut s, &tb, "anthropic/claude-opus-4-6", None, None, UsageEvidence::default());

    let st = s.usage_stats(&all_time()).unwrap();
    let sum = &st.sum;
    assert_eq!((sum.input, sum.output, sum.total), (600 + 400 + 100, 150, 1250));
    assert_eq!((sum.fresh, sum.cache_read, sum.cache_write), (300, Some(600), Some(200)));
    assert_eq!(sum.cache_base, 1000);
    assert_eq!((sum.tasks, sum.turns, sum.turns_recorded, sum.completed), (2, 3, 3, 3));
    assert_eq!((sum.requests, sum.requests_estimated), (6, true));
    let same = |parts: Vec<i64>| assert_eq!(parts.iter().sum::<i64>(), 1250);
    same(st.models.iter().map(|m| m.sum.total).collect());
    same(st.projects.iter().map(|p| p.sum.total).collect());
    same(st.engines.iter().map(|p| p.sum.total).collect());
    same(st.buckets.clone());
    same(st.days.iter().map(|d| d.1).collect());
    // 厂家按模型归类，不看 Agent；日期快照与同一模型合并
    let keys: Vec<_> = st.models.iter().map(|m| (m.vendor.as_str(), m.name.as_str(), m.effort.as_str())).collect();
    assert_eq!(
        keys,
        [("Anthropic", "Claude Opus 4.6", "high"), ("Anthropic", "Claude Opus 4.6", "medium"), ("Anthropic", "Claude Opus 4.6", "")]
    );
    assert!(st.models[0].effort_requested && !st.models[2].effort_requested);

    let only = |filter| s.usage_stats(&UsageQuery { filter, ..all_time() }).unwrap();
    let f = only(UsageFilter { engine: Some("opencode".into()), ..Default::default() });
    assert_eq!((f.sum.total, f.projects.len()), (150, 1));
    assert_eq!((f.sum.cache_read, f.sum.cache_write), (None, None), "未上报不等于 0");
    assert_eq!(f.directory.len(), 2, "脱敏目录不随筛选变化");
    let f = only(UsageFilter { project: Some(st.projects[0].key.clone()), ..Default::default() });
    assert_eq!(f.sum.total, st.projects[0].sum.total);
}

#[test]
fn deleting_a_task_keeps_numbers_without_identity() {
    let mut s = Store::open_in_memory().unwrap();
    let p = s.add_project("alpha", "/tmp/usage-del", None).unwrap().project.id;
    let (a, b) = (task(&mut s, Some(&p), "codex"), task(&mut s, Some(&p), "codex"));
    let first = turn(&mut s, &a, "gpt-5.4", Some("high"), None, EXACT);
    turn(&mut s, &a, "gpt-5.4", Some("high"), None, EXACT);
    turn(&mut s, &b, "gpt-5.4", Some("high"), None, EXACT);
    s.record_aux_usage(&AuxUsage {
        purpose: "drift_audit".into(),
        project_id: Some(p.clone()),
        task_id: Some(a.task.id.clone()),
        engine: "codex".into(),
        status: "completed".into(),
        started_at: now_ms(),
        ended_at: now_ms(),
        usage: TurnUsage { input: 10, output: 5, calls: 1, ..Default::default() },
        evidence: EXACT,
    })
    .unwrap();
    let before = s.usage_stats(&all_time()).unwrap();
    assert_eq!((before.sum.tasks, before.sum.turns), (2, 3), "辅助调用不计任务与回合");
    s.delete_task(&a.task.id).unwrap();
    // 删除后迟到的用量不得把标识写回台账
    let late = TurnUsage { turn_id: first.clone(), input: 999, output: 1, ..Default::default() };
    s.set_turn_usage(&late, EXACT).unwrap();

    let after = s.usage_stats(&all_time()).unwrap();
    assert_eq!(after.sum, before.sum);
    assert_eq!(after.projects[0].name, "alpha");
    assert_eq!(after.tasks.iter().filter(|t| t.task_id.is_none()).count(), 1);
    let leaked: i64 = s
        .conn
        .query_row(
            "SELECT COUNT(*) FROM usage_runs WHERE task_id=?1 OR task_key=?1 OR turn_id=?2",
            [&a.task.id, &first],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(leaked, 0);
}

#[test]
fn closing_a_scratch_session_removes_its_usage() {
    let mut s = Store::open_in_memory().unwrap();
    let d = task(&mut s, None, "codex");
    turn(&mut s, &d, "gpt-5.4", None, None, EXACT);
    assert_eq!(s.usage_stats(&all_time()).unwrap().sum.turns, 1);
    s.delete_task(&d.task.id).unwrap();
    let st = s.usage_stats(&all_time()).unwrap();
    assert_eq!((st.sum.turns, st.sum.total), (0, 0));
}

#[test]
fn ranges_split_at_edges_and_compare_with_previous() {
    let mut s = Store::open_in_memory().unwrap();
    let mut aux = |at: i64, n: i64| {
        s.record_aux_usage(&AuxUsage {
            purpose: "kb_qa".into(),
            engine: "codex".into(),
            status: "completed".into(),
            started_at: at,
            ended_at: at + 1,
            usage: TurnUsage { input: n, output: 0, calls: 1, ..Default::default() },
            evidence: EXACT,
            ..Default::default()
        })
        .unwrap()
    };
    for (at, n) in [(50, 7), (100, 1), (199, 2), (200, 4), (300, 100)] {
        aux(at, n);
    }
    let q = UsageQuery { edges: vec![100, 200, 300], previous: Some((0, 100)), ..Default::default() };
    let st = s.usage_stats(&q).unwrap();
    assert_eq!(st.buckets, [3, 4], "左闭右开");
    assert_eq!((st.sum.total, st.previous.unwrap().total), (7, 7));
    assert_eq!(st.first_at, Some(50));
    for edges in [vec![], vec![1], vec![2, 1]] {
        assert!(s.usage_stats(&UsageQuery { edges, ..Default::default() }).is_err());
    }
}

#[test]
fn upgrade_backfills_existing_turns_once() {
    let mut s = Store::open_in_memory().unwrap();
    let p = s.add_project("alpha", "/tmp/usage-up", None).unwrap().project.id;
    let (codex, acp) = (task(&mut s, Some(&p), "codex"), task(&mut s, Some(&p), "opencode"));
    let gone = task(&mut s, Some(&p), "codex");
    for d in [&codex, &acp, &gone] {
        turn(&mut s, d, "gpt-5.4", Some("high"), None, UsageEvidence::default());
    }
    s.delete_task(&gone.task.id).unwrap();
    // 回到升级前：没有台账，也没有缓存写入列
    s.conn
        .execute_batch("DROP TABLE usage_tokens; DROP TABLE usage_runs; ALTER TABLE turn_usage DROP COLUMN cache_write;")
        .unwrap();
    s.conn.execute_batch(SCHEMA).unwrap();

    let st = s.usage_stats(&all_time()).unwrap();
    assert_eq!((st.sum.turns, st.sum.total), (2, 300), "已删除的任务不回填");
    assert_eq!(st.sum.cache_write, None);
    let of = |e: &str| st.engines.iter().find(|g| g.key == e).unwrap().sum.clone();
    assert_eq!((of("codex").cache_read, of("opencode").cache_read), (Some(0), None), "旧数据的 0 只对会上报的引擎成立");
}

/// 15 万次运行的单次查询耗时。手动运行：`cargo test --release -p devpulse-core usage_query_speed -- --ignored --nocapture`
#[test]
#[ignore = "性能测量，不进常规测试"]
fn usage_query_speed() {
    let s = Store::open_in_memory().unwrap();
    s.conn
        .execute_batch(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<150000)
             INSERT INTO usage_runs(id,task_key,purpose,project_id,engine,status,started_at,ended_at)
             SELECT i,'t'||(i/4),'turn','p'||(i%48),'codex','completed',1700000000000+i*400000,1700000060000+i*400000 FROM n;
             INSERT INTO usage_tokens(run_id,model,effort,input_fresh,cache_read,output,requests,requests_exact)
             SELECT id,'gpt-5.'||(id%8),CASE id%3 WHEN 0 THEN 'high' ELSE 'low' END,100,900,50,3,1 FROM usage_runs;",
        )
        .unwrap();
    let edges: Vec<i64> = (0..=31).map(|i| 1_728_464_000_000 + i * 12 * 86_400_000).collect();
    let at = std::time::Instant::now();
    let st = s.usage_stats(&UsageQuery { edges, ..Default::default() }).unwrap();
    println!("{} 次运行，{:?}", st.sum.turns, at.elapsed());
}

#[test]
fn activity_rows_match_the_ledger_total() {
    let mut s = Store::open_in_memory().unwrap();
    let p = s.add_project("alpha", "/tmp/usage-act", None).unwrap().project.id;
    let (kept, gone) = (task(&mut s, Some(&p), "claude"), task(&mut s, Some(&p), "codex"));
    turn(&mut s, &kept, "claude-opus-4-6", Some("high"), Some(200), EXACT);
    turn(&mut s, &gone, "gpt-5.4", Some("low"), None, EXACT);
    s.delete_task(&gone.task.id).unwrap();
    s.record_aux_usage(&AuxUsage {
        purpose: "side_chat".into(),
        project_id: Some(p.clone()),
        task_id: Some(kept.task.id.clone()),
        engine: "claude".into(),
        status: "completed".into(),
        started_at: now_ms(),
        ended_at: now_ms(),
        usage: TurnUsage { input: 30, cached: 10, output: 5, total: 35, ..Default::default() },
        evidence: EXACT,
    })
    .unwrap();

    let rows = s.turn_activity(0).unwrap();
    let st = s.usage_stats(&all_time()).unwrap();
    let sum = |f: fn(&TurnUsage) -> i64| rows.iter().filter_map(|r| r.usage.as_ref()).map(f).sum::<i64>();
    assert_eq!((sum(|u| u.total), sum(|u| u.input), sum(|u| u.output)), (st.sum.total, st.sum.input, st.sum.output));
    assert_eq!(rows.iter().filter(|r| r.purpose == "turn").count() as i64, st.sum.turns);
    assert!(rows.iter().all(|r| r.project_key.as_deref() == Some(st.projects[0].key.as_str())));
    assert!(rows.iter().any(|r| r.purpose == "side_chat" && r.task_id.is_empty()));
}

/// 回合结束、停止任务、重启恢复都要把台账从 running 收口；历史残留在启动时补上。
#[test]
fn runs_are_settled_with_their_turns() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u.db");
    let mut s = Store::open(&path).unwrap();
    let d = task(&mut s, None, "grok");
    let run = |s: &Store, t: &str| -> (String, bool) {
        s.conn.query_row("SELECT status, ended_at IS NOT NULL FROM usage_runs WHERE turn_id=?1", [t], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    };
    let done = turn(&mut s, &d, "grok-4", None, None, EXACT);
    assert_eq!(run(&s, &done), ("completed".into(), true));
    let t = s.start_turn(&d.sessions[0].id, TurnIntent::FollowUp, "x").unwrap().id;
    assert_eq!(run(&s, &t), ("running".into(), false));
    s.converge_task_stopped(&d.task.id, None, None).unwrap();
    assert_eq!(run(&s, &t), ("interrupted".into(), true));

    let crashed = s.start_turn(&d.sessions[0].id, TurnIntent::FollowUp, "y").unwrap().id;
    s.conn.execute("UPDATE usage_runs SET status='running', ended_at=NULL WHERE turn_id=?1", [&done]).unwrap();
    drop(s);
    let s = Store::open(&path).unwrap();
    assert_eq!(run(&s, &done), ("completed".into(), true));
    assert_eq!(run(&s, &crashed), ("interrupted".into(), true));
}
