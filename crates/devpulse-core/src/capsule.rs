//! 结构化协作胶囊（`#H-xx`）现场快照模型与脱敏/限长约束。
//!
//! 发送胶囊时自动打包：项目、分支与最近提交、改动文件清单与 Diff 摘要、任务上下文。
//! 所有敏感文件（`.env`、私钥、凭据文件）仅记录文件名提醒跳过，绝不采集内容；
//! 远端地址统一去除 authority 凭据，且各字段严格限长，防止超大载荷。

use serde::{Deserialize, Serialize};

use crate::remote::sanitize_remote;

pub const CAPSULE_CONTEXT_VERSION: u32 = 1;
pub const MAX_RECENT_COMMITS: usize = 10;
pub const MAX_DIFF_FILES: usize = 100;
pub const MAX_DIFF_SUMMARY_CHARS: usize = 16_000;
pub const MAX_PLAN_STEPS: usize = 30;
pub const MAX_GOAL_CHARS: usize = 2_000;
pub const MAX_SUMMARY_CHARS: usize = 4_000;
pub const MAX_FAILURE_CHARS: usize = 600;
pub const MAX_CONTEXT_JSON_BYTES: usize = 128 * 1024;

fn default_version() -> u32 {
    CAPSULE_CONTEXT_VERSION
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleContext {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<CapsuleProject>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<CapsuleGit>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<CapsuleDiff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<CapsuleTask>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleProject {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleCommit {
    pub hash: String,
    pub short: String,
    pub author: String,
    pub committed_at: i64,
    pub subject: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleGit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    #[serde(default)]
    pub dirty: bool,
    #[serde(default)]
    pub staged: i64,
    #[serde(default)]
    pub unstaged: i64,
    #[serde(default)]
    pub untracked: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_commits: Vec<CapsuleCommit>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleFile {
    pub path: String,
    /// `A` / `M` / `D` / `R` / `?`
    pub status: String,
    pub additions: i64,
    pub deletions: i64,
    #[serde(default)]
    pub binary: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleDiff {
    pub total_files: usize,
    pub additions: i64,
    pub deletions: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<CapsuleFile>,
    #[serde(default)]
    pub omitted_files: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub has_summary: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skipped_sensitive: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsulePlanStep {
    pub step: String,
    pub status: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CapsuleTask {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_mode: Option<String>,
    #[serde(default)]
    pub turns: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan: Vec<CapsulePlanStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
}

/// 识别可能包含密钥、凭据或环境私密配置的文件路径；采集 Diff 摘要时跳过内容读取。
pub fn is_sensitive_path(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if matches!(name, ".env.example" | ".env.sample" | ".env.template" | ".env.dist") {
        return false;
    }
    if name == ".env" || name.starts_with(".env.") || name.ends_with(".env") {
        return true;
    }
    if matches!(
        name,
        ".npmrc"
            | ".netrc"
            | ".pypirc"
            | "auth.json"
            | "credentials.json"
            | "secrets.json"
            | "secrets.yaml"
            | "secrets.yml"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
    ) {
        return true;
    }
    if name.starts_with("id_rsa.") || name.starts_with("id_ed25519.") {
        return !name.ends_with(".pub");
    }
    if [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore", ".kdbx", ".secret", ".secrets"]
        .iter()
        .any(|ext| name.ends_with(ext))
    {
        return true;
    }
    false
}

fn truncate_chars(s: &str, max: usize) -> (String, bool) {
    let mut it = s.chars();
    let out: String = it.by_ref().take(max).collect();
    let cut = it.next().is_some();
    (out, cut)
}

fn trim_opt(opt: &mut Option<String>, max: usize) {
    if let Some(s) = opt.as_mut() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            *opt = None;
        } else {
            let (out, cut) = truncate_chars(trimmed, max);
            *s = if cut { format!("{out}…") } else { out };
        }
    }
}

impl CapsuleContext {
    /// 清洗远端凭据、裁剪超长字段与列表，确保落库与传输安全有界。
    pub fn sanitize(&mut self) {
        if self.version == 0 {
            self.version = CAPSULE_CONTEXT_VERSION;
        }
        if let Some(p) = self.project.as_mut() {
            let (name, _) = truncate_chars(p.name.trim(), 120);
            p.name = name;
            p.remote_url = p
                .remote_url
                .as_deref()
                .map(sanitize_remote)
                .filter(|s| !s.is_empty())
                .map(|s| truncate_chars(&s, 300).0);
        }
        if let Some(g) = self.git.as_mut() {
            trim_opt(&mut g.branch, 200);
            trim_opt(&mut g.head_commit, 64);
            trim_opt(&mut g.base_commit, 64);
            if g.recent_commits.len() > MAX_RECENT_COMMITS {
                g.recent_commits.truncate(MAX_RECENT_COMMITS);
            }
            for c in &mut g.recent_commits {
                c.hash = truncate_chars(c.hash.trim(), 64).0;
                c.short = if c.short.trim().is_empty() {
                    c.hash.chars().take(8).collect()
                } else {
                    truncate_chars(c.short.trim(), 16).0
                };
                c.author = truncate_chars(c.author.trim(), 80).0;
                c.subject = truncate_chars(c.subject.trim(), 200).0;
            }
        }
        if let Some(d) = self.diff.as_mut() {
            if d.files.len() > MAX_DIFF_FILES {
                let extra = d.files.len() - MAX_DIFF_FILES;
                d.files.truncate(MAX_DIFF_FILES);
                d.omitted_files = d.omitted_files.saturating_add(extra);
            }
            for f in &mut d.files {
                f.path = truncate_chars(f.path.trim(), 300).0;
                f.status = truncate_chars(f.status.trim(), 4).0;
            }
            if d.total_files < d.files.len() {
                d.total_files = d.files.len() + d.omitted_files;
            }
            if d.skipped_sensitive.len() > 50 {
                d.skipped_sensitive.truncate(50);
            }
            let (sum, cut) = truncate_chars(d.summary.trim_end(), MAX_DIFF_SUMMARY_CHARS);
            d.summary = sum;
            if cut {
                d.truncated = true;
            }
            d.has_summary = d.has_summary || !d.summary.is_empty();
        }
        if let Some(t) = self.task.as_mut() {
            t.title = truncate_chars(t.title.trim(), 200).0;
            trim_opt(&mut t.status, 32);
            trim_opt(&mut t.workspace_mode, 32);
            trim_opt(&mut t.goal, MAX_GOAL_CHARS);
            trim_opt(&mut t.last_prompt, MAX_GOAL_CHARS);
            trim_opt(&mut t.last_summary, MAX_SUMMARY_CHARS);
            trim_opt(&mut t.failure, MAX_FAILURE_CHARS);
            if t.plan.len() > MAX_PLAN_STEPS {
                t.plan.truncate(MAX_PLAN_STEPS);
            }
            for step in &mut t.plan {
                step.step = truncate_chars(step.step.trim(), 300).0;
                step.status = truncate_chars(step.status.trim(), 32).0;
            }
        }
    }

    /// 列表接口使用的轻量副本：保留全部结构化指标与文件计数，省去长 Diff 正文。
    pub fn for_list(&self) -> Self {
        let mut lite = self.clone();
        if let Some(d) = lite.diff.as_mut() {
            d.has_summary = d.has_summary || !d.summary.is_empty();
            d.summary.clear();
            if d.files.len() > 8 {
                let extra = d.files.len() - 8;
                d.files.truncate(8);
                d.omitted_files = d.omitted_files.saturating_add(extra);
            }
        }
        if let Some(g) = lite.git.as_mut()
            && g.recent_commits.len() > 3
        {
            g.recent_commits.truncate(3);
        }
        if let Some(t) = lite.task.as_mut() {
            trim_opt(&mut t.goal, 240);
            trim_opt(&mut t.last_prompt, 240);
            trim_opt(&mut t.last_summary, 280);
            if t.plan.len() > 5 {
                t.plan.truncate(5);
            }
        }
        lite
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_path_detection() {
        for sensitive in [
            ".env",
            ".env.local",
            "backend/.env.production",
            "certs/server.pem",
            "keys/private.key",
            ".ssh/id_rsa",
            "config/credentials.json",
            "auth.json",
            ".npmrc",
        ] {
            assert!(is_sensitive_path(sensitive), "should detect {sensitive}");
        }
        for safe in [
            ".env.example",
            ".env.sample",
            ".env.template",
            "src/main.rs",
            ".ssh/id_rsa.pub",
            "docs/overview.md",
            "crates/devpulse-hub/src/main.rs",
        ] {
            assert!(!is_sensitive_path(safe), "should allow {safe}");
        }
    }

    #[test]
    fn sanitize_strips_remote_and_bounds_diff() {
        let mut ctx = CapsuleContext {
            version: 0,
            project: Some(CapsuleProject {
                name: "  devpulse ".into(),
                remote_url: Some("https://changeme:changeme@example.org/team/devpulse.git".into()),
            }),
            git: Some(CapsuleGit {
                branch: Some(" v2-rust ".into()),
                head_commit: Some("abcdef1234567890".into()),
                base_commit: None,
                dirty: true,
                staged: 1,
                unstaged: 2,
                untracked: 0,
                recent_commits: (0..15)
                    .map(|i| CapsuleCommit {
                        hash: format!("commit{i:04}"),
                        short: String::new(),
                        author: "alice".into(),
                        committed_at: i,
                        subject: format!("feat: {i}"),
                    })
                    .collect(),
            }),
            diff: Some(CapsuleDiff {
                total_files: 1,
                additions: 10,
                deletions: 2,
                files: vec![CapsuleFile { path: "a.rs".into(), status: "M".into(), additions: 10, deletions: 2, binary: false }],
                omitted_files: 0,
                summary: "x".repeat(MAX_DIFF_SUMMARY_CHARS + 50),
                truncated: false,
                has_summary: false,
                skipped_sensitive: vec![],
            }),
            task: Some(CapsuleTask {
                title: "demo".into(),
                goal: Some("  ".into()),
                ..Default::default()
            }),
        };
        ctx.sanitize();
        assert_eq!(ctx.version, CAPSULE_CONTEXT_VERSION);
        assert_eq!(ctx.project.as_ref().unwrap().name, "devpulse");
        assert_eq!(ctx.project.as_ref().unwrap().remote_url.as_deref(), Some("https://example.org/team/devpulse.git"));
        assert_eq!(ctx.git.as_ref().unwrap().recent_commits.len(), MAX_RECENT_COMMITS);
        assert_eq!(ctx.git.as_ref().unwrap().recent_commits[0].short, "commit00");
        assert!(ctx.diff.as_ref().unwrap().truncated);
        assert!(ctx.diff.as_ref().unwrap().has_summary);
        assert_eq!(ctx.diff.as_ref().unwrap().summary.chars().count(), MAX_DIFF_SUMMARY_CHARS);
        assert!(ctx.task.as_ref().unwrap().goal.is_none());

        let lite = ctx.for_list();
        assert!(lite.diff.as_ref().unwrap().summary.is_empty());
        assert!(lite.diff.as_ref().unwrap().has_summary);
        assert_eq!(lite.git.as_ref().unwrap().recent_commits.len(), 3);
    }
}
