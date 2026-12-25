//! 从本机 Agent 目录与项目目录导入规则、技能到共享中心的上架草稿。
//!
//! 只读：清单来自 `discovery_cache` 的扫描结果，正文只能按清单内的路径读取，不接受任意路径。
//! 读到的内容只回到本机界面，用户预览并确认后才会上传。

use std::path::{Path, PathBuf};

use devpulse_core::store_pkg::{MAX_FILE, MAX_FILES, MAX_RULE, MAX_TOTAL, PkgFile, RULE_FILE, SKILL_FILE};
use serde::Serialize;

use super::discovery_cache::{
    MAX_RULE_FILE_BYTES, ParsedNativeContext, display_with_tilde, normalize_path_key, read_text_capped, scan_skills_in_dir,
};

/// 共享中心支持的三类 Agent，与 `store_pkg::AGENTS` 一致。
pub use devpulse_core::store_pkg::AGENTS;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LocalItem {
    /// `rule` | `skill`
    pub kind: String,
    /// 读取该文件的 Agent；同一文件被多个 Agent 读取时合并为一项
    pub agents: Vec<String>,
    /// `user` | `project`
    pub source: String,
    pub name: String,
    pub description: String,
    /// 展示用路径，用户目录写作 `~`
    pub path: String,
    /// 读取正文时原样传回
    pub raw_path: String,
    pub bytes: u64,
    /// 不能上架的原因
    pub blocked: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SkillDir {
    pub name: String,
    pub files: Vec<PkgFile>,
}

/// 汇总各 Agent 的扫描结果；插件自带的技能不是用户自己的内容，不列出。
pub fn list(parsed: &[(&str, ParsedNativeContext)], root: Option<&Path>, home: Option<&Path>) -> Vec<LocalItem> {
    let mut out: Vec<LocalItem> = Vec::new();
    let mut push = |agent: &str, item: LocalItem| {
        let key = normalize_path_key(&item.raw_path);
        match out.iter_mut().find(|x| normalize_path_key(&x.raw_path) == key) {
            Some(old) if old.agents.iter().any(|a| a == agent) => {}
            Some(old) => old.agents.push(agent.into()),
            None => out.push(item),
        }
    };
    let root_key = root.map(|r| normalize_path_key(&r.to_string_lossy()));
    let source = |raw: &str| {
        let inside = root_key.as_deref().is_some_and(|r| Path::new(&normalize_path_key(raw)).starts_with(r));
        if inside { "project" } else { "user" }.to_string()
    };
    for (agent, ctx) in parsed {
        for r in &ctx.profile.rules {
            push(agent, rule_item(agent, source(&r.raw_path), r.path.clone(), r.raw_path.clone(), r.bytes));
        }
        for s in &ctx.profile.skills {
            // 单文件命令与清单引用没有 SKILL.md，不是完整技能目录
            if s.source != "plugin_bundled" && Path::new(&s.raw_path).file_name().is_some_and(|n| n == SKILL_FILE) {
                push(agent, skill_item(agent, source(&s.raw_path), s.name.clone(), s.description.clone(), s.path.clone(), s.raw_path.clone()));
            }
        }
    }
    for (kind, name, desc, path, bytes) in gemini_cli(home) {
        let (disp, raw) = (display_with_tilde(&path, home), crate::storage::display_path(&path));
        push("gemini", if kind == "rule" {
            rule_item("gemini", "user".into(), disp, raw, bytes)
        } else {
            skill_item("gemini", "user".into(), name, desc, disp, raw)
        });
    }
    out.sort_by(|a, b| (&a.kind, &a.source, &a.path).cmp(&(&b.kind, &b.source, &b.path)));
    out
}

/// 独立 Gemini CLI 的用户目录；`discovery_cache` 只覆盖 `~/.gemini/config`。
fn gemini_cli(home: Option<&Path>) -> Vec<(&'static str, String, String, PathBuf, u64)> {
    let Some(dir) = home.map(|h| h.join(".gemini")) else { return Vec::new() };
    let rule = dir.join("GEMINI.md");
    let mut out = Vec::new();
    if let Some((_, bytes, _)) = read_text_capped(&rule, MAX_RULE_FILE_BYTES) {
        out.push(("rule", String::new(), String::new(), rule, bytes));
    }
    out.extend(scan_skills_in_dir(&dir.join("skills"), None, false).into_iter().map(|(n, d, p, _)| ("skill", n, d, p, 0)));
    out
}

fn rule_item(agent: &str, source: String, path: String, raw_path: String, bytes: u64) -> LocalItem {
    // AGENTS.md 这类固定文件名不能当条目名，留空由用户填写
    let stem = Path::new(&path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let generic = ["agents", "agents.override", "claude", "claude.local", "gemini"].contains(&stem.to_ascii_lowercase().as_str());
    LocalItem {
        kind: "rule".into(), agents: vec![agent.into()], source, name: if generic { String::new() } else { stem },
        description: String::new(), path, raw_path, bytes,
        blocked: (bytes > MAX_RULE as u64).then(|| "超过 64 KiB，请拆分后再上架".into()),
    }
}

fn skill_item(agent: &str, source: String, name: String, description: String, path: String, raw_path: String) -> LocalItem {
    LocalItem { kind: "skill".into(), agents: vec![agent.into()], source, name, description, path, raw_path, bytes: 0, blocked: None }
}

/// 读取清单内某一项的正文；不在清单内的路径一律拒绝。
pub fn read(items: &[LocalItem], raw_path: &str) -> Result<SkillDir, String> {
    let want = normalize_path_key(raw_path);
    let item = items.iter().find(|i| normalize_path_key(&i.raw_path) == want).ok_or("该文件不在扫描结果中，请重新扫描")?;
    if let Some(reason) = &item.blocked {
        return Err(reason.clone());
    }
    let path = Path::new(&item.raw_path);
    if item.kind == "skill" {
        let dir = path.parent().ok_or("技能目录无效")?;
        return Ok(SkillDir { name: item.name.clone(), ..read_skill(dir)? });
    }
    let (text, ..) = read_text_capped(path, MAX_RULE as u64).ok_or("文件已变化或无法读取，请重新扫描")?;
    Ok(SkillDir { name: item.name.clone(), files: vec![PkgFile::new(RULE_FILE.into(), text.as_bytes(), false)] })
}

pub fn read_skill(root: &Path) -> Result<SkillDir, String> {
    if !root.join(SKILL_FILE).is_file() {
        return Err(format!("所选目录没有 {SKILL_FILE}"));
    }
    let (mut files, mut total) = (Vec::new(), 0);
    walk(root, "", &mut files, &mut total)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(SkillDir { name, files })
}

fn walk(dir: &Path, prefix: &str, files: &mut Vec<PkgFile>, total: &mut u64) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("读取 {} 失败：{e}", if prefix.is_empty() { "目录" } else { prefix });
    for entry in std::fs::read_dir(dir).map_err(failed)? {
        let entry = entry.map_err(failed)?;
        let name = entry.file_name().into_string().map_err(|_| "存在无法识别的文件名")?;
        if matches!(name.as_str(), ".git" | ".DS_Store" | "Thumbs.db" | "__pycache__") {
            continue;
        }
        let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        // DirEntry::metadata 不跟随符号链接
        let meta = entry.metadata().map_err(failed)?;
        if meta.is_symlink() {
            return Err(format!("{path} 是符号链接，不能上架"));
        }
        if meta.is_dir() {
            if path.matches('/').count() > 16 {
                return Err(format!("{path} 目录层级过深"));
            }
            walk(&entry.path(), &path, files, total)?;
            continue;
        }
        if !meta.is_file() {
            return Err(format!("{path} 不是普通文件"));
        }
        *total += meta.len();
        // 先按元数据拦截，避免把超大目录读进内存
        if meta.len() > MAX_FILE as u64 || *total > MAX_TOTAL as u64 || files.len() >= MAX_FILES {
            return Err(format!("{path} 超出限制：最多 {MAX_FILES} 个文件，单个 1 MiB，合计 5 MiB"));
        }
        #[cfg(unix)]
        let exec = std::os::unix::fs::PermissionsExt::mode(&meta.permissions()) & 0o111 != 0;
        #[cfg(not(unix))]
        let exec = false;
        let bytes = std::fs::read(entry.path()).map_err(|e| format!("读取 {path} 失败：{e}"))?;
        files.push(PkgFile::new(path, &bytes, exec));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn reads_skill_directory_and_refuses_symlinks_and_oversize() {
    let tmp = std::env::temp_dir().join(devpulse_core::ids::new_id());
    let root = tmp.join("review");
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    assert!(read_skill(&root).is_err());
    std::fs::write(root.join("SKILL.md"), "审查").unwrap();
    std::fs::write(root.join(".git/config"), "x").unwrap();
    std::fs::write(root.join("scripts/run.sh"), "echo 1").unwrap();
    let got = read_skill(&root).unwrap();
    assert_eq!(got.name, "review");
    assert_eq!(got.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["SKILL.md", "scripts/run.sh"]);
    assert!(devpulse_core::store_pkg::build("skill", &["claude".into()], &got.files).unwrap().0.files[1].script);
    std::fs::write(root.join("big"), vec![0; MAX_FILE + 1]).unwrap();
    assert!(read_skill(&root).is_err());
    std::fs::remove_file(root.join("big")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&tmp, root.join("link")).unwrap();
        assert!(read_skill(&root).err().unwrap().contains("符号链接"));
    }
    std::fs::remove_dir_all(tmp).unwrap();
}

#[cfg(test)]
#[test]
fn lists_agent_dirs_and_reads_only_listed_paths() {
    use super::DriverKind;
    use super::discovery_cache::{AgentExtensionOverrides, AgentProfileCache};
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (tmp.path().join("home"), tmp.path().join("repo"));
    let put = |p: PathBuf, body: &str| {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    put(home.join(".gemini/GEMINI.md"), "用中文");
    put(home.join(".gemini/skills/deploy/SKILL.md"), "---\nname: deploy\ndescription: 部署\n---\n步骤");
    put(home.join(".gemini/config/plugins/x/skills/bundled/SKILL.md"), "插件自带");
    put(root.join("AGENTS.md"), "项目规范");
    put(root.join(".claude/rules/commit.md"), "提交规范");
    put(root.join(".claude/skills/review/SKILL.md"), "审查");
    put(root.join(".claude/skills/review/run.sh"), "echo 1");
    put(root.join(".claude/rules/big.md"), &"x".repeat(MAX_RULE + 1));
    put(root.join("private.md"), "不在清单");
    let cache = AgentProfileCache::new();
    let ov = AgentExtensionOverrides::default();
    // 只传项目目录，避免受本机 CODEX_HOME 等环境变量影响
    let parsed: Vec<_> = AGENTS.iter()
        .map(|a| (*a, cache.get_or_scan_with_home(a, DriverKind::Acp, None, Some(&root), (*a == "gemini").then_some(home.as_path()), &ov, true)))
        .collect();
    let items = list(&parsed, Some(&root), Some(&home));
    let brief = |i: &LocalItem| format!("{}|{}|{}|{}", i.kind, i.source, i.name, i.agents.join("+"));
    let got: Vec<_> = items.iter().filter(|i| i.source == "project" || i.agents == ["gemini"]).map(brief).collect();
    for want in ["rule|project||codex+gemini", "rule|project|commit|claude", "rule|user||gemini", "skill|project|review|claude", "skill|user|deploy|gemini"] {
        assert!(got.iter().any(|g| g == want), "缺少 {want}：{got:?}");
    }
    assert!(!got.iter().any(|g| g.contains("bundled")));
    let find = |name: &str| items.iter().find(|i| i.name == name).unwrap();
    assert_eq!(read(&items, &find("commit").raw_path).unwrap().files[0].path, RULE_FILE);
    assert_eq!(read(&items, &find("review").raw_path).unwrap().files.len(), 2);
    assert!(read(&items, &find("big").raw_path).unwrap_err().contains("64 KiB"));
    assert!(read(&items, &root.join("private.md").to_string_lossy()).is_err());
}
