//! 扫描并导入本机 Claude Code / Codex 原生会话。只在用户主动点击时读取；正文只写入本机库。
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use devpulse_core::model::ProjectView;
use devpulse_core::store::imports::{ImportSession, ImportedTurn};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::Engine;
use crate::git;

const MAX_FILES: usize = 600;
const MAX_LINE: usize = 32 * 1024 * 1024;
const MAX_TEXT: usize = 200_000;
const MAX_TURNS: usize = 1000;
const MAX_IMPORT: usize = 200;

#[derive(Debug, Clone, Serialize)]
pub struct NativeSession {
    pub engine: String,
    pub id: String,
    pub title: String,
    pub turns: usize,
    pub started_at: i64,
    pub last_at: i64,
    pub branch: Option<String>,
    /// 由其他程序调用产生（非终端里手动对话），界面默认不勾选。
    pub automated: bool,
    /// 已在喵陌中的任务。
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Group {
    pub dir: String,
    pub display: String,
    pub exists: bool,
    pub project_id: Option<String>,
    pub project_name: Option<String>,
    pub sessions: Vec<NativeSession>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Pick {
    pub engine: String,
    pub id: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Outcome {
    pub imported: usize,
    pub skipped: usize,
    pub failed: Vec<String>,
    /// 只导入一条时直接打开它。
    pub task_id: Option<String>,
}

#[derive(Debug, Default)]
struct Parsed {
    cwd: String,
    branch: Option<String>,
    title: Option<String>,
    automated: bool,
    skip: bool,
    turns: Vec<ImportedTurn>,
}

fn clip(s: &str) -> String {
    s.trim().chars().take(MAX_TEXT).collect()
}

fn stamp(v: &Value) -> i64 {
    v.as_str().and_then(crate::quota::parse_rfc3339_ms).unwrap_or(0)
}

fn texts(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(xs) => xs
            .iter()
            .filter(|b| b["type"].as_str().is_none_or(|t| matches!(t.to_ascii_lowercase().as_str(), "text" | "input_text" | "output_text")))
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// 客户端注入的包装内容不是用户说的话。
fn injected(s: &str) -> bool {
    let s = s.trim_start();
    s.is_empty()
        || [
            "<command-", "<local-command", "<system-reminder>", "<bash-", "<task-notification", "<environment_context>", "<user_instructions>",
            "# AGENTS.md instructions", "[Request interrupted", "Caveat: The messages below",
        ]
        .iter()
        .any(|p| s.starts_with(p))
}

impl Parsed {
    fn user(&mut self, text: &str, at: i64) {
        if injected(text) || self.turns.len() >= MAX_TURNS {
            return;
        }
        self.turns.push(ImportedTurn { prompt: clip(text), replies: vec![], started_at: at, ended_at: at });
    }

    fn agent(&mut self, text: &str, at: i64) {
        if let Some(t) = self.turns.last_mut().filter(|_| !text.trim().is_empty()) {
            t.replies.push(clip(text));
            t.ended_at = t.ended_at.max(at);
        }
    }

    fn title(&self) -> String {
        let raw = self.title.as_deref().filter(|t| !t.trim().is_empty()).or_else(|| self.turns.first().map(|t| t.prompt.as_str()));
        raw.and_then(|t| t.lines().map(str::trim).find(|l| !l.is_empty())).unwrap_or("未命名会话").chars().take(60).collect()
    }
}

fn lines(path: &Path, mut each: impl FnMut(Value), wanted: &[&str]) -> std::io::Result<()> {
    let mut r = BufReader::with_capacity(256 * 1024, File::open(path)?);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if r.read_until(b'\n', &mut buf)? == 0 {
            return Ok(());
        }
        if buf.len() > MAX_LINE {
            continue;
        }
        let Ok(s) = std::str::from_utf8(&buf) else { continue };
        if wanted.iter().any(|w| s.contains(w))
            && let Ok(v) = serde_json::from_str(s)
        {
            each(v);
        }
    }
}

fn parse_claude(path: &Path) -> std::io::Result<Parsed> {
    let mut p = Parsed::default();
    lines(
        path,
        |v| match v["type"].as_str() {
            Some("custom-title") => p.title = v["customTitle"].as_str().map(str::to_owned),
            Some("ai-title") if p.title.is_none() => p.title = v["aiTitle"].as_str().map(str::to_owned),
            Some(kind @ ("user" | "assistant")) => {
                if [&v["isSidechain"], &v["isMeta"], &v["isCompactSummary"]].iter().any(|b| b.as_bool() == Some(true)) {
                    return;
                }
                if p.cwd.is_empty() {
                    p.cwd = v["cwd"].as_str().unwrap_or_default().to_owned();
                    p.automated = v["entrypoint"].as_str().is_some_and(|e| e.starts_with("sdk"));
                }
                if let Some(b) = v["gitBranch"].as_str().filter(|b| !b.is_empty() && *b != "HEAD") {
                    p.branch = Some(b.to_owned());
                }
                let (text, at) = (texts(&v["message"]["content"]), stamp(&v["timestamp"]));
                if kind == "user" { p.user(&text, at) } else { p.agent(&text, at) }
            }
            _ => {}
        },
        &["\"type\":\"user\"", "\"type\":\"assistant\"", "-title\""],
    )?;
    Ok(p)
}

fn parse_codex(path: &Path) -> std::io::Result<Parsed> {
    let mut p = Parsed::default();
    // 旧版只有 user_message / agent_message，新版为 item_completed；两者并存时以新版为准
    let mut legacy = Parsed::default();
    lines(
        path,
        |v| {
            let (body, at) = (&v["payload"], stamp(&v["timestamp"]));
            match (v["type"].as_str(), body["type"].as_str()) {
                (Some("session_meta"), _) if p.cwd.is_empty() => {
                    p.cwd = body["cwd"].as_str().unwrap_or_default().to_owned();
                    p.branch = body["git"]["branch"].as_str().map(str::to_owned);
                    let source = &body["source"];
                    p.skip = source.is_object() || body["originator"].as_str().is_some_and(|o| o.starts_with("devpulse") || o.starts_with("miaomo"));
                    p.automated = !matches!(source.as_str(), Some("cli"));
                }
                (Some("event_msg"), Some("item_completed")) => {
                    let item = &body["item"];
                    match item["type"].as_str() {
                        Some("UserMessage") => p.user(&texts(&item["content"]), at),
                        Some("AgentMessage") => p.agent(&texts(&item["content"]), at),
                        _ => {}
                    }
                }
                (Some("event_msg"), Some("user_message")) => legacy.user(body["message"].as_str().unwrap_or_default(), at),
                (Some("event_msg"), Some("agent_message")) => legacy.agent(body["message"].as_str().unwrap_or_default(), at),
                _ => {}
            }
        },
        &["\"session_meta\"", "\"UserMessage\"", "\"AgentMessage\"", "\"user_message\"", "\"agent_message\""],
    )?;
    if p.turns.is_empty() {
        p.turns = legacy.turns;
    }
    Ok(p)
}

fn parse(engine: &str, path: &Path) -> Option<Parsed> {
    let p = if engine == "claude" { parse_claude(path) } else { parse_codex(path) }.ok()?;
    (!p.skip && !p.cwd.is_empty() && !p.turns.is_empty()).then_some(p)
}

/// 会话编号取自文件名，只接受 UUID 形态，避免拼出任意路径。
fn session_id(engine: &str, path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let id = if engine == "claude" { stem } else { stem.strip_prefix("rollout-")?.get(20..)? };
    (id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')).then(|| id.to_owned())
}

fn walk(dir: &Path, depth: u8, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(ty) = e.file_type() else { continue };
        if ty.is_dir() && depth > 0 {
            walk(&e.path(), depth - 1, out);
        } else if ty.is_file() && e.path().extension().is_some_and(|x| x == "jsonl") {
            out.push(e.path());
        }
    }
}

fn files(home: &Path) -> Vec<(&'static str, String, PathBuf)> {
    let env = |k: &str, d: &str| std::env::var_os(k).map(PathBuf::from).filter(|p| p.is_dir()).unwrap_or_else(|| home.join(d));
    let mut out = Vec::new();
    for (engine, root, depth) in
        [("claude", env("CLAUDE_CONFIG_DIR", ".claude").join("projects"), 1), ("codex", env("CODEX_HOME", ".codex").join("sessions"), 3)]
    {
        let mut found = Vec::new();
        walk(&root, depth, &mut found);
        out.extend(found.into_iter().filter_map(|p| Some((engine, session_id(engine, &p)?, p))));
    }
    out
}

/// 工作区副本（linked worktree）归到主仓库。
fn repo_root(dir: &Path) -> PathBuf {
    let main = git::run(dir, &["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .ok()
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| p.file_name().is_some_and(|n| n == ".git"))
        .and_then(|p| p.parent().map(Path::to_path_buf));
    main.or_else(|| git::toplevel(dir).ok()).unwrap_or_else(|| dir.to_path_buf())
}

fn match_project<'a>(projects: &'a [ProjectView], dir: &Path) -> Option<&'a ProjectView> {
    projects
        .iter()
        .filter(|p| p.local_path.as_deref().is_some_and(|l| !l.trim().is_empty() && dir.starts_with(l)))
        .max_by_key(|p| p.local_path.as_deref().map_or(0, str::len))
}

fn scan_in(home: &Path, days: u32, projects: &[ProjectView], known: &HashMap<String, HashMap<String, String>>) -> Vec<Group> {
    let since = SystemTime::now() - Duration::from_secs(u64::from(days.clamp(1, 3650)) * 86_400);
    let mut recent: Vec<_> = files(home)
        .into_iter()
        .filter_map(|f| {
            let at = f.2.metadata().ok()?.modified().ok()?;
            (at >= since).then_some((at, f))
        })
        .collect();
    recent.sort_by_key(|f| std::cmp::Reverse(f.0));
    recent.truncate(MAX_FILES);

    let next = std::sync::atomic::AtomicUsize::new(0);
    let parsed: Vec<(String, NativeSession)> = std::thread::scope(|s| {
        let workers: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    let mut out = Vec::new();
                    while let Some((_, (engine, id, path))) = recent.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                        let Some(p) = parse(engine, path) else { continue };
                        out.push((
                            p.cwd.clone(),
                            NativeSession {
                                engine: engine.to_string(),
                                id: id.clone(),
                                title: p.title(),
                                turns: p.turns.len(),
                                started_at: p.turns[0].started_at,
                                last_at: p.turns[p.turns.len() - 1].ended_at,
                                branch: p.branch,
                                automated: p.automated,
                                task_id: known.get(*engine).and_then(|m| m.get(id)).cloned(),
                            },
                        ));
                    }
                    out
                })
            })
            .collect();
        workers.into_iter().flat_map(|w| w.join().unwrap_or_default()).collect()
    });

    let mut groups: HashMap<String, Group> = HashMap::new();
    for (cwd, session) in parsed {
        groups
            .entry(cwd.clone())
            .or_insert_with(|| {
                let dir = Path::new(&cwd);
                let exists = dir.is_dir();
                let project = match_project(projects, dir)
                    .or_else(|| exists.then(|| repo_root(dir)).and_then(|root| match_project(projects, &root)));
                Group {
                    display: crate::storage::display_path(dir),
                    exists,
                    project_id: project.map(|p| p.project.id.clone()),
                    project_name: project.map(|p| p.project.name.clone()),
                    sessions: Vec::new(),
                    dir: cwd,
                }
            })
            .sessions
            .push(session);
    }
    let mut out: Vec<Group> = groups.into_values().collect();
    for g in &mut out {
        g.sessions.sort_by_key(|s| std::cmp::Reverse(s.last_at));
    }
    out.sort_by_key(|g| std::cmp::Reverse(g.sessions[0].last_at));
    out
}

fn home() -> Result<PathBuf, String> {
    crate::env::home_dir().ok_or_else(|| "未找到用户目录".into())
}

/// 最近 `days` 天的原生会话，按目录分组。
pub fn scan(engine: &Engine, days: u32) -> Result<Vec<Group>, String> {
    let (projects, known) = {
        let s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
        let mut known = HashMap::new();
        for e in ["claude", "codex"] {
            known.insert(e.to_string(), s.known_threads(e).map_err(|e| e.to_string())?);
        }
        (s.list_projects().map_err(|e| e.to_string())?, known)
    };
    Ok(scan_in(&home()?, days, &projects, &known))
}

/// 导入选中的会话；目录还不是项目时先登记为项目。
pub fn import(engine: &Engine, picks: &[Pick]) -> Result<Outcome, String> {
    import_in(engine, &home()?, picks)
}

fn import_in(engine: &Engine, home: &Path, picks: &[Pick]) -> Result<Outcome, String> {
    if picks.is_empty() || picks.len() > MAX_IMPORT {
        return Err(format!("每次可导入 1–{MAX_IMPORT} 条会话"));
    }
    let index: HashMap<(&str, String), PathBuf> = files(home).into_iter().map(|(e, id, p)| ((e, id), p)).collect();
    let mut out = Outcome::default();
    for pick in picks {
        let parsed = index
            .iter()
            .find(|((e, id), _)| *e == pick.engine && *id == pick.id)
            .and_then(|((e, _), path)| parse(e, path));
        let Some(p) = parsed else {
            out.failed.push(format!("{}：找不到会话文件", pick.id));
            continue;
        };
        match import_one(engine, pick, &p) {
            Ok((task, new)) => {
                if new { out.imported += 1 } else { out.skipped += 1 }
                out.task_id = Some(task);
            }
            Err(e) => out.failed.push(format!("{}：{e}", p.title())),
        }
    }
    if picks.len() > 1 {
        out.task_id = None;
    }
    Ok(out)
}

fn import_one(engine: &Engine, pick: &Pick, p: &Parsed) -> Result<(String, bool), String> {
    let dir = Path::new(&p.cwd);
    if !dir.is_dir() {
        return Err("原目录已不存在".into());
    }
    let root = repo_root(dir);
    let remote = git::remote_url(&root);
    let mut s = engine.store().lock().unwrap_or_else(|e| e.into_inner());
    let projects = s.list_projects().map_err(|e| e.to_string())?;
    let project = match match_project(&projects, dir).or_else(|| match_project(&projects, &root)) {
        Some(p) => p.project.id.clone(),
        None => {
            let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "项目".into());
            s.add_project(&name, &root.to_string_lossy(), remote.as_deref()).map_err(|e| e.to_string())?.project.id
        }
    };
    s.import_session(&ImportSession {
        engine: &pick.engine,
        thread_id: &pick.id,
        project_id: &project,
        cwd: &p.cwd,
        branch: p.branch.as_deref(),
        title: &p.title(),
        turns: &p.turns,
    })
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NullSink;
    impl crate::engine::EventSink for NullSink {
        fn emit(&self, _: crate::engine::EngineEvent) {}
    }

    const C: &str = "11111111-1111-4111-8111-111111111111";
    const X: &str = "22222222-2222-4222-8222-222222222222";

    fn seed(home: &Path, repo: &Path) {
        let cwd = serde_json::to_string(&repo.to_string_lossy()).unwrap();
        let claude = home.join(".claude/projects/p");
        std::fs::create_dir_all(&claude).unwrap();
        let rows = [
            format!(r#"{{"type":"user","cwd":{cwd},"gitBranch":"dev","entrypoint":"cli","timestamp":"2026-12-01T00:00:00.000Z","message":{{"content":"修一下登录\n细节"}}}}"#),
            r#"{"type":"assistant","isSidechain":true,"timestamp":"2026-12-01T00:00:01.000Z","message":{"content":[{"type":"text","text":"旁路"}]}}"#.into(),
            r#"{"type":"assistant","timestamp":"2026-12-01T00:00:02.000Z","message":{"content":[{"type":"thinking","thinking":"想"},{"type":"text","text":"已修好"}]}}"#.into(),
            r#"{"type":"user","timestamp":"2026-12-01T00:00:03.000Z","message":{"content":[{"type":"tool_result","content":"输出"}]}}"#.into(),
            r#"{"type":"user","timestamp":"2026-12-01T00:00:04.000Z","message":{"content":"<command-name>/clear</command-name>"}}"#.into(),
            "broken".into(),
        ];
        std::fs::write(claude.join(format!("{C}.jsonl")), rows.join("\n")).unwrap();
        let codex = home.join(".codex/sessions/2026/12/01");
        std::fs::create_dir_all(&codex).unwrap();
        let rows = [
            format!(r#"{{"timestamp":"2026-12-01T00:00:00.000Z","type":"session_meta","payload":{{"cwd":{cwd},"source":"cli","originator":"codex_cli_rs"}}}}"#),
            r#"{"timestamp":"2026-12-01T00:00:01.000Z","type":"event_msg","payload":{"type":"user_message","message":"重复"}}"#.into(),
            r#"{"timestamp":"2026-12-01T00:00:01.000Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"UserMessage","content":[{"type":"text","text":"写测试"}]}}}"#.into(),
            r#"{"timestamp":"2026-12-01T00:00:02.000Z","type":"event_msg","payload":{"type":"item_completed","item":{"type":"AgentMessage","content":[{"type":"Text","text":"写好了"}]}}}"#.into(),
        ];
        std::fs::write(codex.join(format!("rollout-2026-12-01T00-00-00-{X}.jsonl")), rows.join("\n")).unwrap();
        let guardian = r#"{"timestamp":"2026-12-01T00:00:00.000Z","type":"session_meta","payload":{"cwd":"/x","source":{"subagent":{}}}}
{"timestamp":"2026-12-01T00:00:01.000Z","type":"event_msg","payload":{"type":"user_message","message":"审查"}}"#;
        std::fs::write(codex.join("rollout-2026-12-01T00-00-00-33333333-3333-4333-8333-333333333333.jsonl"), guardian).unwrap();
        std::fs::write(codex.join("rollout-x.jsonl"), "").unwrap();
    }

    #[test]
    fn scans_groups_and_imports_both_clients_once() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        seed(tmp.path(), &repo);
        let found = files(tmp.path());
        // CLAUDE_CONFIG_DIR / CODEX_HOME 可能由外部环境指定，此时只验证解析
        if found.iter().filter(|f| f.1 == C || f.1 == X).count() == 2 {
            let groups = scan_in(tmp.path(), 3650, &[], &HashMap::new());
            let g = groups.iter().find(|g| g.dir == repo.to_string_lossy()).unwrap();
            assert!(g.exists && g.project_id.is_none());
            assert_eq!(g.sessions.len(), 2);
            let c = g.sessions.iter().find(|s| s.engine == "claude").unwrap();
            assert_eq!((c.title.as_str(), c.turns, c.branch.as_deref(), c.automated), ("修一下登录", 1, Some("dev"), false));
            let x = g.sessions.iter().find(|s| s.engine == "codex").unwrap();
            assert_eq!((x.title.as_str(), x.turns), ("写测试", 1));

            let store = std::sync::Arc::new(std::sync::Mutex::new(devpulse_core::Store::open_in_memory().unwrap()));
            let engine = Engine::new(store.clone(), tmp.path().join("data"), std::sync::Arc::new(NullSink));
            let picks = [Pick { engine: "claude".into(), id: C.into() }, Pick { engine: "codex".into(), id: X.into() }];
            let out = import_in(&engine, tmp.path(), &picks).unwrap();
            assert_eq!((out.imported, out.skipped, out.failed.len()), (2, 0, 0), "{:?}", out.failed);
            let again = import_in(&engine, tmp.path(), &picks[..1]).unwrap();
            assert_eq!((again.imported, again.skipped), (0, 1));
            let detail = store.lock().unwrap().task_detail(&again.task_id.unwrap()).unwrap();
            assert_eq!(detail.sessions[0].engine_thread_id.as_deref(), Some(C));
            assert_eq!(store.lock().unwrap().list_projects().unwrap().len(), 1);
            let bad = import_in(&engine, tmp.path(), &[Pick { engine: "claude".into(), id: "../x".into() }]).unwrap();
            assert_eq!(bad.failed.len(), 1);
        }
    }
}
