//! 共享中心上架：在本机读取技能目录并先行校验，未通过的内容不会离开本机。

use std::path::Path;

use devpulse_core::store_pkg::{MAX_FILE, MAX_FILES, MAX_TOTAL, PkgFile, SKILL_FILE};
use devpulse_core::store_scan::{self, Inspection, Metadata, ScanReport};
use serde::Serialize;

#[derive(Serialize)]
pub struct SkillDir {
    name: String,
    files: Vec<PkgFile>,
}

/// 本机校验与扫描，返回发布预览。命中的原文不会进入报告。
#[tauri::command]
pub async fn store_check(kind: String, agents: Vec<String>, files: Vec<PkgFile>, metadata: Metadata) -> Result<Inspection, String> {
    tauri::async_runtime::spawn_blocking(move || store_scan::inspect(&kind, &agents, &files, &metadata).map(|x| x.0))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn store_check_metadata(metadata: Metadata) -> ScanReport {
    store_scan::scan(&metadata, None)
}

#[tauri::command]
pub async fn store_read_skill(dir: String) -> Result<SkillDir, String> {
    tauri::async_runtime::spawn_blocking(move || read_skill(Path::new(&dir))).await.map_err(|e| e.to_string())?
}

fn read_skill(root: &Path) -> Result<SkillDir, String> {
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
