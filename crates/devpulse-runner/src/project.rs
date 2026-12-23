//! 项目规范：docs/ 骨架引导、项目文档读取（百科信息源）、合并前钩子检查。

use std::path::{Path, PathBuf};

use regex::Regex;
use serde::Serialize;

use crate::git;

/// 内置派活提示词（git 规范 + 文档规范 + 工作方式），作为 codex `developerInstructions` 注入。
pub const BASE_PROMPT: &str = include_str!("prompts/base.md");

#[derive(Debug, Clone, Serialize)]
pub struct DocsState {
    pub has_docs_dir: bool,
    pub has_overview: bool,
    pub has_changelog: bool,
    pub has_agents_md: bool,
    pub files: Vec<String>,
}

pub fn docs_state(root: &Path) -> DocsState {
    let docs = root.join("docs");
    let mut files = Vec::new();
    collect_md(&docs, &docs, &mut files, 0);
    files.sort();
    DocsState {
        has_docs_dir: docs.is_dir(),
        has_overview: docs.join("overview.md").is_file(),
        has_changelog: docs.join("CHANGELOG.md").is_file(),
        has_agents_md: root.join("AGENTS.md").is_file() || root.join("CLAUDE.md").is_file(),
        files,
    }
}

fn collect_md(base: &Path, dir: &Path, out: &mut Vec<String>, depth: usize) {
    if depth > 4 || out.len() > 500 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_md(base, &p, out, depth + 1);
        } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("md"))
            && let Ok(rel) = p.strip_prefix(base)
        {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

/// docs/ 下已存在文档的真实路径；越界路径与指向 docs/ 之外的符号链接一律拒绝。
pub fn doc_path(root: &Path, rel: &str) -> std::io::Result<PathBuf> {
    if rel.contains("..") || rel.starts_with('/') || rel.starts_with('\\') || !rel.to_ascii_lowercase().ends_with(".md") {
        return Err(std::io::Error::other("非法文档路径"));
    }
    let docs = root.join("docs").canonicalize()?;
    let p = docs.join(rel).canonicalize()?;
    if !p.starts_with(&docs) {
        return Err(std::io::Error::other("非法文档路径"));
    }
    Ok(p)
}

/// 读取 docs/ 下的 Markdown。
pub fn read_doc(root: &Path, rel: &str) -> std::io::Result<String> {
    std::fs::read_to_string(doc_path(root, rel)?)
}

/// 创建 docs/ 骨架（只补缺失文件，不覆盖已有内容）。返回新建的文件列表。
pub fn scaffold_docs(root: &Path, project_name: &str) -> std::io::Result<Vec<String>> {
    let mut created = Vec::new();
    let docs = root.join("docs");
    std::fs::create_dir_all(&docs)?;
    let files: [(PathBuf, String); 3] = [
        (
            docs.join("overview.md"),
            format!(
                "# {project_name} 项目速览\n\n> 一分钟读懂本项目：定位、架构、怎么跑、现状。行为变化时原位更新本文。\n\n## 定位\n\n（这个项目解决什么问题、给谁用）\n\n## 架构\n\n（主要模块与依赖关系）\n\n## 本地运行\n\n```bash\n# 安装依赖 / 启动 / 测试命令\n```\n\n## 现状\n\n（已完成能力、进行中事项、已知问题）\n"
            ),
        ),
        (docs.join("CHANGELOG.md"), "# 变更记录\n\n## 未发布\n\n- 初始化项目文档骨架\n".to_string()),
        (
            root.join("AGENTS.md"),
            format!(
                "# {project_name} 协作规范（AGENTS.md）\n\n面向在本仓库工作的开发者与 AI Coding Agent。\n\n## 动手前必读\n\n- docs/overview.md\n\n## Git\n\n- 提交信息使用 Conventional Commits：`<type>(<scope>): <中文摘要>`。\n- 不提交真实凭据，只提交 `.env.example`。\n\n## 文档\n\n- 行为、接口、配置变化时同步更新 docs/，并在 docs/CHANGELOG.md 追加记录。\n\n## 常用命令\n\n- 构建：\n- 测试：\n"
            ),
        ),
    ];
    for (path, content) in files {
        if !path.exists() {
            std::fs::write(&path, content)?;
            created.push(path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(created)
}

#[derive(Debug, Clone, Serialize)]
pub struct HookFinding {
    /// `warn`（提示可继续）/ `block`（建议中止）
    pub level: String,
    pub rule: String,
    pub message: String,
}

/// 合并钩子输出：stderr 优先（失败原因通常在此），再附 stdout，截断到 600 字符。
fn hook_output(stdout: &[u8], stderr: &[u8]) -> String {
    let err = String::from_utf8_lossy(stderr).trim().to_string();
    let out = String::from_utf8_lossy(stdout).trim().to_string();
    let joined = match (err.is_empty(), out.is_empty()) {
        (true, true) => "（无输出）".to_string(),
        (false, true) => err,
        (true, false) => out,
        (false, false) => format!("{err}\n{out}"),
    };
    joined.chars().take(600).collect()
}

const SECRET_PATTERN: &str = r"(-----BEGIN (RSA|EC|OPENSSH|DSA|PGP) PRIVATE KEY-----|sk-[A-Za-z0-9]{20,}|ghp_[A-Za-z0-9]{36}|glpat-[A-Za-z0-9_-]{20,}|AKIA[0-9A-Z]{16})";

/// 合并 `branch` 到当前分支前的钩子检查：提交信息规范、疑似密钥、docs 同步、项目自定义钩子。
pub fn pre_merge_check(repo: &Path, branch: &str) -> Vec<HookFinding> {
    let mut out = Vec::new();
    let range = format!("HEAD..{branch}");
    let subjects = git::run(repo, &["log", "--format=%s", &range]).unwrap_or_default();
    let conv = Regex::new(r"^(feat|fix|docs|refactor|test|chore|perf|build|ci|style|revert)(\([^)]+\))?!?: .+").unwrap();
    let bad: Vec<&str> = subjects.lines().filter(|s| !s.is_empty() && !conv.is_match(s) && !s.starts_with("Merge ")).collect();
    if subjects.trim().is_empty() {
        out.push(HookFinding { level: "warn".into(), rule: "empty".into(), message: format!("{branch} 相对当前分支没有新提交") });
    }
    if !bad.is_empty() {
        out.push(HookFinding {
            level: "warn".into(),
            rule: "commit-message".into(),
            message: format!("{} 条提交信息不符合 Conventional Commits，例如：{}", bad.len(), bad[0]),
        });
    }
    let diff = git::run(repo, &["diff", "-U0", &format!("HEAD...{branch}")]).unwrap_or_default();
    let secret = Regex::new(SECRET_PATTERN).unwrap();
    if diff.lines().any(|l| l.starts_with('+') && !l.starts_with("+++") && secret.is_match(l)) {
        out.push(HookFinding { level: "block".into(), rule: "secret".into(), message: "新增代码中疑似包含明文密钥或私钥".into() });
    }
    let files = git::run(repo, &["diff", "--name-only", &format!("HEAD...{branch}")]).unwrap_or_default();
    let code_changed = files.lines().any(|f| !f.starts_with("docs/") && !f.ends_with(".md"));
    let docs_changed = files.lines().any(|f| f.starts_with("docs/"));
    if !repo.join("docs").is_dir() {
        out.push(HookFinding { level: "warn".into(), rule: "docs-missing".into(), message: "项目缺少 docs/ 目录（强建议创建：项目百科与大屏以 docs 为信息源）".into() });
    } else if code_changed && !docs_changed {
        out.push(HookFinding { level: "warn".into(), rule: "docs-sync".into(), message: "代码有改动但 docs/ 未更新，请确认是否需要同步文档".into() });
    }
    let stale = crate::knowledge::affected(repo, branch);
    if !stale.is_empty() {
        let more = if stale.len() > 5 { format!(" 等 {} 篇", stale.len()) } else { String::new() };
        out.push(HookFinding {
            level: "warn".into(),
            rule: "docs-stale".into(),
            message: format!("改动触及这些文档的关联代码，但文档没有一起更新：{}{more}", stale.iter().take(5).cloned().collect::<Vec<_>>().join("、")),
        });
    }
    // 项目自定义钩子：.devpulse/hooks/pre-merge(.sh|.ps1|.cmd)，非零退出视为阻断
    for name in ["pre-merge", "pre-merge.sh", "pre-merge.cmd", "pre-merge.ps1"] {
        let hook = repo.join(".devpulse").join("hooks").join(name);
        if hook.is_file() {
            let mut cmd = if name.ends_with(".ps1") {
                let mut c = std::process::Command::new("powershell");
                c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&hook);
                c
            } else if name.ends_with(".cmd") {
                let mut c = std::process::Command::new("cmd");
                c.arg("/C").arg(&hook);
                c
            } else {
                let mut c = std::process::Command::new("sh");
                c.arg(&hook);
                c
            };
            cmd.arg(branch).current_dir(repo).env("PATH", crate::env::tool_path());
            match crate::env::quiet_std(&mut cmd).output() {
                Ok(o) if o.status.success() => {}
                Ok(o) => out.push(HookFinding {
                    level: "block".into(),
                    rule: "custom-hook".into(),
                    message: format!("自定义钩子 {name} 未通过（退出码 {}）：{}", o.status.code().map_or("信号终止".into(), |c| c.to_string()), hook_output(&o.stdout, &o.stderr)),
                }),
                Err(e) => out.push(HookFinding { level: "warn".into(), rule: "custom-hook".into(), message: format!("无法执行 {name}：{e}") }),
            }
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_output_prefers_stderr_and_keeps_stdout() {
        assert_eq!(hook_output(b"", b"lint failed"), "lint failed");
        assert_eq!(hook_output(b"3 errors", b""), "3 errors");
        assert_eq!(hook_output(b"details", b"lint failed\n"), "lint failed\ndetails");
        assert_eq!(hook_output(b"", b""), "（无输出）");
    }

    #[cfg(unix)]
    #[test]
    fn failing_custom_hook_reports_stderr() {
        let dir = std::env::temp_dir().join(format!("dp-hook-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join(".devpulse/hooks")).unwrap();
        git::run(&dir, &["init", "-q", "-b", "main"]).unwrap();
        git::run(&dir, &["-c", "user.name=t", "-c", "user.email=t@e", "commit", "-q", "--allow-empty", "-m", "feat: init"]).unwrap();
        git::run(&dir, &["branch", "feat"]).unwrap();
        std::fs::write(dir.join(".devpulse/hooks/pre-merge.sh"), "echo 'stdout line'\necho 'tests failed' >&2\nexit 3\n").unwrap();
        let f = pre_merge_check(&dir, "feat");
        let hook = f.iter().find(|x| x.rule == "custom-hook").expect("hook finding");
        assert_eq!(hook.level, "block");
        assert!(hook.message.contains("tests failed") && hook.message.contains("stdout line") && hook.message.contains("3"), "{}", hook.message);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
