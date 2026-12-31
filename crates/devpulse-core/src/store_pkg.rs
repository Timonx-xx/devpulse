//! 共享中心条目包：桌面端与 Hub 共用同一套校验、脚本识别与摘要，避免两端标准不同。

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

use crate::store_mcp::{self, McpTemplate};

pub const RULE_FILE: &str = "RULE.md";
pub const SKILL_FILE: &str = "SKILL.md";
/// 安装到共享文件时圈定范围的标记前缀，正文不得出现。
pub const MARKER: &str = "devpulse-store:";
pub const MARKER_MIAOMO: &str = "miaomo-store:";
pub const MAX_RULE: usize = 64 * 1024;
pub const MAX_FILE: usize = 1024 * 1024;
pub const MAX_TOTAL: usize = 5 * 1024 * 1024;
pub const MAX_PLUGIN_FILE: usize = crate::plugin_pkg::MAX_PLUGIN_FILE_BYTES;
pub const MAX_PLUGIN_TOTAL: usize = crate::plugin_pkg::MAX_PLUGIN_TOTAL_BYTES;
pub const MAX_FILES: usize = 200;

/// 传输用文件；`exec` 为上传时的可执行位，仅用于识别脚本。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PkgFile {
    pub path: String,
    /// Base64
    pub content: String,
    #[serde(default)]
    pub exec: bool,
}

impl PkgFile {
    pub fn new(path: String, bytes: &[u8], exec: bool) -> Self {
        Self { path, content: STANDARD.encode(bytes), exec }
    }
}

/// 字段按字母序声明，序列化结果即规范形式。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileMeta {
    pub path: String,
    pub script: bool,
    pub sha256: String,
    pub size: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub agents: Vec<String>,
    pub files: Vec<FileMeta>,
    pub format: u32,
    pub kind: String,
    /// 仅 MCP 条目有；其他条目不写出，摘要与旧版一致
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<McpTemplate>,
    /// 仅标准插件（`kind = "plugin"`）有；其他条目不写出，确保历史条目 digest 100% 不变
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin: Option<crate::plugin_pkg::PluginSummaryMeta>,
}

impl Manifest {
    pub fn digest(&self) -> String {
        hex(&serde_json::to_vec(self).unwrap_or_default())
    }
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// 校验并生成清单；返回的文件内容与清单中的顺序一致。
pub fn build(kind: &str, agents: &[String], files: &[PkgFile], mcp: Option<&McpTemplate>) -> Result<(Manifest, Vec<Vec<u8>>), String> {
    let (inspection, blobs) = crate::store_scan::inspect_with_mcp(kind, agents, files, &Default::default(), mcp)?;
    if inspection.report.blocked() {
        return Err("内容未通过安全扫描".into());
    }
    Ok((inspection.manifest, blobs))
}

pub(crate) fn assemble(kind: &str, agents: &[String], files: &[PkgFile], mcp: Option<&McpTemplate>) -> Result<(Manifest, Vec<Vec<u8>>), String> {
    let main = match kind {
        "rule" => RULE_FILE,
        "skill" => SKILL_FILE,
        "mcp" => "",
        "plugin" => crate::plugin_pkg::PLUGIN_MANIFEST_FILE,
        _ => return Err("未知条目类型".into()),
    };
    let mut agents: Vec<String> = if kind == "plugin" && agents.is_empty() {
        vec!["all".into()]
    } else {
        agents.to_vec()
    };
    agents.sort();
    agents.dedup();
    if agents.is_empty() || agents.iter().any(|a| a != "all" && crate::agent_layouts::layout(a).is_none()) {
        return Err("请选择有效的 Agent".into());
    }
    if kind == "mcp" {
        if !files.is_empty() {
            return Err("MCP 条目不能附带文件".into());
        }
        let mcp = mcp.ok_or("缺少 MCP 模板")?;
        store_mcp::validate(mcp)?;
        return Ok((Manifest { agents, files: Vec::new(), format: 1, kind: kind.into(), mcp: Some(mcp.clone()), plugin: None }, Vec::new()));
    }
    if mcp.is_some() {
        return Err("只有 MCP 条目可以包含 MCP 模板".into());
    }
    if files.len() > MAX_FILES {
        return Err(format!("文件过多，最多 {MAX_FILES} 个"));
    }
    let (max_single, max_total, max_single_label, max_total_label) = if kind == "plugin" {
        (MAX_PLUGIN_FILE, MAX_PLUGIN_TOTAL, "8 MiB", "15 MiB")
    } else {
        (MAX_FILE, MAX_TOTAL, "1 MiB", "5 MiB")
    };
    let mut decoded = BTreeMap::new();
    let mut total = 0;
    for (i, f) in files.iter().enumerate() {
        check_path(&f.path).map_err(|e| format!("第 {} 个文件：{e}", i + 1))?;
        // Base64 膨胀三分之一，解码前先挡住超大内容
        if f.content.len() > max_single / 3 * 4 + 16 {
            return Err(format!("第 {} 个文件超过 {max_single_label}", i + 1));
        }
        let bytes = STANDARD.decode(&f.content).map_err(|_| format!("第 {} 个文件内容编码无效", i + 1))?;
        if bytes.len() > max_single {
            return Err(format!("第 {} 个文件超过 {max_single_label}", i + 1));
        }
        total += bytes.len();
        if total > max_total {
            return Err(format!("合计超过 {max_total_label}"));
        }
        if decoded.insert(f.path.clone(), (bytes, f.exec)).is_some() {
            return Err(format!("第 {} 个文件与其他文件重名", i + 1));
        }
    }
    check_collisions(decoded.keys())?;
    let body = decoded.get(main).ok_or_else(|| format!("缺少 {main}"))?;
    let text = std::str::from_utf8(&body.0).map_err(|_| format!("{main} 需为 UTF-8 文本"))?;
    if text.trim().is_empty() {
        return Err(format!("{main} 不能为空"));
    }
    if kind == "rule" {
        if decoded.len() != 1 {
            return Err(format!("规则只能包含 {RULE_FILE}"));
        }
        if text.len() > MAX_RULE {
            return Err("规则超过 64 KiB".into());
        }
        if text.contains(MARKER) || text.contains(MARKER_MIAOMO) {
            return Err(format!("规则正文不能包含「{MARKER}」或「{MARKER_MIAOMO}」标记"));
        }
    }
    let plugin_meta = if kind == "plugin" {
        let verified = crate::plugin_pkg::verify_plugin_decoded(&decoded, None, false)?;
        Some(verified.summary_meta())
    } else {
        None
    };
    let (mut metas, mut contents) = (Vec::new(), Vec::new());
    for (path, (bytes, exec)) in decoded {
        metas.push(FileMeta { script: is_script(&path, &bytes, exec), sha256: hex(&bytes), size: bytes.len(), path });
        contents.push(bytes);
    }
    Ok((Manifest { agents, files: metas, format: 1, kind: kind.into(), mcp: None, plugin: plugin_meta }, contents))
}

/// 仅作提醒，不代表安全检测。
pub fn is_script(path: &str, bytes: &[u8], exec: bool) -> bool {
    const EXT: [&str; 21] = [
        "sh", "bash", "zsh", "fish", "ps1", "psm1", "bat", "cmd", "py", "rb", "pl", "php", "lua", "js", "mjs", "cjs", "ts",
        "exe", "dll", "vbs", "command",
    ];
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    exec || bytes.starts_with(b"#!") || EXT.contains(&ext.as_str())
}

/// 单个路径段在 macOS、Linux 与 Windows 上均可安全落盘。
pub fn valid_segment(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.len() == 1 && matches!(n.as_bytes()[0], b'0'..=b'9'));
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT");
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg.len() <= 120
        && !reserved
        && !seg.ends_with(['.', ' '])
        && !seg.starts_with(' ')
        && !seg.chars().any(|c| c.is_control() || "<>:\"|?*\\".contains(c))
}

fn check_path(path: &str) -> Result<(), String> {
    if path.len() > 240 || !path.split('/').all(valid_segment) {
        return Err("文件路径不可用".into());
    }
    Ok(())
}

/// 拒绝仅大小写不同的重名（含目录），以及同名文件与目录并存。
fn check_collisions<'a>(paths: impl Iterator<Item = &'a String>) -> Result<(), String> {
    let mut seen: BTreeMap<String, (&str, bool)> = BTreeMap::new();
    for path in paths {
        let ends = path.match_indices('/').map(|(i, _)| (i, false)).chain([(path.len(), true)]);
        for (end, is_file) in ends {
            let part = &path[..end];
            if let Some((old, old_file)) = seen.insert(part.to_lowercase(), (part, is_file))
                && (old != part || old_file || is_file)
            {
                return Err("存在重名的文件或目录".into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(path: &str, body: &str) -> PkgFile {
        PkgFile::new(path.into(), body.as_bytes(), false)
    }
    fn pkg(kind: &str, files: &[PkgFile]) -> Result<Manifest, String> {
        build(kind, &["codex".into(), "claude".into()], files, None).map(|x| x.0)
    }

    #[test]
    fn digest_ignores_input_order_and_tracks_content() {
        let a = pkg("skill", &[f("SKILL.md", "说明"), f("run", "#!/bin/sh\necho 1")]).unwrap();
        let b = build("skill", &["claude".into(), "codex".into(), "codex".into()], &[f("run", "#!/bin/sh\necho 1"), f("SKILL.md", "说明")], None).unwrap().0;
        assert_eq!(a.digest(), b.digest());
        assert_eq!(a.files.iter().map(|x| x.script).collect::<Vec<_>>(), [false, true]);
        assert_ne!(a.digest(), pkg("skill", &[f("SKILL.md", "说明2"), f("run", "#!/bin/sh\necho 1")]).unwrap().digest());
        let mut exec = f("tool", "x");
        exec.exec = true;
        assert!(pkg("skill", &[f("SKILL.md", "说明"), exec]).unwrap().files[1].script);
    }

    #[test]
    fn mcp_packages_carry_template_only() {
        let t = McpTemplate { command: "npx".into(), args: vec!["-y".into(), "x@1.0.0".into()], transport: "stdio".into(), ..Default::default() };
        let agents = ["claude".to_string()];
        let m = build("mcp", &agents, &[], Some(&t)).unwrap().0;
        let mut other = t.clone();
        other.args[1] = "x@1.0.1".into();
        assert_ne!(m.digest(), build("mcp", &agents, &[], Some(&other)).unwrap().0.digest());
        assert!(build("mcp", &agents, &[f("a", "x")], Some(&t)).is_err());
        assert!(build("rule", &agents, &[f("RULE.md", "x")], Some(&t)).is_err());
        // 旧条目的清单不含 mcp 字段，摘要不变
        let rule = serde_json::to_string(&pkg("rule", &[f("RULE.md", "x")]).unwrap()).unwrap();
        assert!(!rule.contains("mcp"));
    }

    #[test]
    fn rejects_unsafe_paths_and_collisions() {
        for bad in ["../a", "/a", "a/../b", "a//b", "a\\b", "C:/a", "nul.txt", "sub/COM1", "a.", "a ", "a\u{0}b", ""] {
            assert!(pkg("skill", &[f("SKILL.md", "x"), f(bad, "x")]).is_err(), "{bad:?}");
        }
        for pair in [["a.md", "A.md"], ["Dir/a", "dir/b"], ["x", "x/y"], ["a.md", "a.md"]] {
            assert!(pkg("skill", &[f("SKILL.md", "x"), f(pair[0], "x"), f(pair[1], "x")]).is_err(), "{pair:?}");
        }
        assert!(pkg("skill", &[f("SKILL.md", "x"), f("d/a", "x"), f("d/b", "x"), f("common.md", "x")]).is_ok());
    }

    #[test]
    fn accepts_all_registered_layouts_and_wildcard() {
        let mut seen = std::collections::HashSet::new();
        for id in crate::agent_layouts::LAYOUTS.iter().map(|l|l.id.as_str()).chain(["all"]) {
            assert!(seen.insert(id), "重复布局 {id}");
            assert!(build("rule", &[id.into()], &[f("RULE.md", "x")], None).is_ok(), "{id}");
        }
        assert!(seen.contains("cursor"));
    }

    #[test]
    fn enforces_kind_and_size_limits() {
        assert!(pkg("rule", &[f("RULE.md", "用中文写提交说明")]).is_ok());
        for bad in [
            pkg("rule", &[]),
            pkg("rule", &[f("RULE.md", " \n")]),
            pkg("rule", &[f("RULE.md", "x"), f("b.md", "x")]),
            pkg("rule", &[f("RULE.md", &"x".repeat(MAX_RULE + 1))]),
            pkg("rule", &[f("RULE.md", "<!-- devpulse-store:end -->")]),
            pkg("skill", &[f("README.md", "x")]),
            pkg("skill", &[f("SKILL.md", "x"), f("big", &"x".repeat(MAX_FILE + 1))]),
            pkg("mcp", &[]),
            build("rule", &["not-registered".into()], &[f("RULE.md", "x")], None).map(|x| x.0),
        ] {
            assert!(bad.is_err());
        }
        let many: Vec<_> = (0..MAX_FILES).map(|i| f(&format!("f{i}"), "x")).chain([f("SKILL.md", "x")]).collect();
        assert!(pkg("skill", &many).is_err());
        let heavy: Vec<_> = (0..6).map(|i| f(&format!("f{i}"), &"x".repeat(MAX_FILE))).chain([f("SKILL.md", "x")]).collect();
        assert!(pkg("skill", &heavy).is_err());
    }
}
