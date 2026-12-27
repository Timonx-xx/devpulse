//! 文件安装只接收由后端推导出的路径。旧内容仅在本次操作中保留，绝不存入历史。
use devpulse_core::{
    sanitize::sha256_hex,
    store_pkg::{MARKER, MAX_FILES, MAX_TOTAL},
};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempDir};
type Res<T> = Result<T, String>;
const CHANGED: &str = "本机内容已改动，未覆盖。请备份改动并还原已安装内容后重试";
fn io(e: std::io::Error) -> String {
    format!("无法读写安装目录：{e}")
}
fn link(m: &fs::Metadata) -> bool {
    // Rust std `Metadata::is_symlink()` 在 Windows 上已精确识别符号链接（IO_REPARSE_TAG_SYMLINK）
    // 与目录联接点（IO_REPARSE_TAG_MOUNT_POINT），同时避免误拦截 OneDrive / Cloud Files / 存储去重等合法重解析点（0x400）。
    m.is_symlink()
}
pub fn check(path: &Path) -> Res<bool> {
    if !path.is_absolute()
        || path
            .components()
            .any(|p| p == std::path::Component::ParentDir)
    {
        return Err("安装路径无效".into());
    }
    for p in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(p) {
            Ok(m) if link(&m) => return Err("安装路径含符号链接或重解析点，已停止".into()),
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(io(e)),
        }
    }
    Ok(true)
}

#[derive(PartialEq)]
pub enum Contents {
    Absent,
    File(String),
    Tree(BTreeMap<String, Vec<u8>>),
}
impl Contents {
    pub fn hash(&self) -> String {
        match self {
            Self::Absent => String::new(),
            Self::File(s) => sha256_hex(s.as_bytes()),
            Self::Tree(files) => sha256_hex(
                &serde_json::to_vec(
                    &files
                        .iter()
                        .map(|(p, b)| (p, sha256_hex(b)))
                        .collect::<Vec<_>>(),
                )
                .unwrap(),
            ),
        }
    }
}
pub fn read(path: &Path, skill: bool) -> Res<Contents> {
    if !check(path)? {
        return Ok(Contents::Absent);
    }
    if !skill {
        let m = fs::metadata(path).map_err(io)?;
        if !m.is_file() || m.len() > 4 * 1024 * 1024 {
            return Err("目标不是常规规则文件或文件过大".into());
        }
        return fs::read_to_string(path).map(Contents::File).map_err(io);
    }
    let mut tree = BTreeMap::new();
    let mut stack = vec![(path.to_owned(), String::new())];
    let mut total = 0;
    while let Some((dir, prefix)) = stack.pop() {
        let mut empty = true;
        for entry in fs::read_dir(dir).map_err(io)? {
            empty = false;
            let entry = entry.map_err(io)?;
            let name = format!("{prefix}{}", entry.file_name().to_str().ok_or(CHANGED)?);
            let m = fs::symlink_metadata(entry.path()).map_err(io)?;
            if link(&m) || name.len() > 240 || stack.len() > MAX_FILES {
                return Err(CHANGED.into());
            }
            if m.is_dir() {
                stack.push((entry.path(), format!("{name}/")))
            } else {
                total += m.len();
                if !m.is_file() || total > MAX_TOTAL as u64 || tree.len() >= MAX_FILES {
                    return Err(CHANGED.into());
                }
                tree.insert(name, fs::read(entry.path()).map_err(io)?);
            }
        }
        if empty {
            return Err(CHANGED.into());
        }
    }
    Ok(Contents::Tree(tree))
}

pub struct Edit {
    pub path: PathBuf,
    pub before: Contents,
    pub after: Contents,
    pub removed: String,
    pub added: String,
    pub managed: String,
}
impl Edit {
    pub fn skill(
        path: PathBuf,
        old: Option<&str>,
        new: Option<BTreeMap<String, Vec<u8>>>,
    ) -> Res<Self> {
        let before = read(&path, true)?;
        if old.is_none() && !matches!(before, Contents::Absent) {
            return Err("已有同名技能，不覆盖".into());
        }
        if old.is_some_and(|h| before.hash() != h) {
            return Err(CHANGED.into());
        }
        let after = new.map_or(Contents::Absent, Contents::Tree);
        Ok(Self {
            path,
            before,
            managed: after.hash(),
            after,
            removed: String::new(),
            added: String::new(),
        })
    }
    pub fn rule(
        path: PathBuf,
        id: &str,
        shared: bool,
        old: Option<(&str, bool)>,
        new: Option<(i64, &str)>,
    ) -> Res<Self> {
        let before = read(&path, false)?;
        let text = if let Contents::File(ref s) = before {
            s.as_str()
        } else {
            ""
        };
        if !shared && old.is_none() && !matches!(before, Contents::Absent) {
            return Err("已有同名规则，不覆盖".into());
        }
        let mut active = None;
        let mut range = None;
        let mut offset = 0;
        for line in text.split_inclusive('\n') {
            if line.contains(MARKER) {
                let line_no_eol = line
                    .strip_suffix("\r\n")
                    .or_else(|| line.strip_suffix('\n'))
                    .unwrap_or(line);
                if let Some((key, v)) = line_no_eol
                    .strip_prefix("<!-- devpulse-store:begin id=")
                    .and_then(|s| s.split_once(" v="))
                {
                    if active.is_some() || !v.ends_with(" -->") {
                        return Err(CHANGED.into());
                    }
                    active = Some((key, offset));
                } else {
                    let (key, start) = active.take().ok_or(CHANGED)?;
                    if line_no_eol != format!("<!-- devpulse-store:end id={key} -->") {
                        return Err(CHANGED.into());
                    }
                    if key == id {
                        if range.is_some() || (shared && !text[..start].ends_with('\n')) {
                            return Err(CHANGED.into());
                        }
                        let prefix_len = if !shared {
                            0
                        } else if text[..start].ends_with("\r\n") {
                            2
                        } else {
                            1
                        };
                        range = Some(start - prefix_len..offset + line.len());
                    }
                }
            }
            offset += line.len();
        }
        if active.is_some() || range.is_some() != old.is_some() {
            return Err("规则标记缺失、冲突或不完整".into());
        }
        let range = if !shared && old.is_some() {
            0..text.len()
        } else {
            range.unwrap_or(text.len()..text.len())
        };
        let removed = text[range.clone()].to_owned();
        let removed_norm = removed.replace("\r\n", "\n");
        if let Some((hash, _)) = old
            && ((sha256_hex(removed.as_bytes()) != hash && sha256_hex(removed_norm.as_bytes()) != hash)
                || (!shared && removed != text))
        {
            return Err(CHANGED.into());
        }
        let added=new.map_or_else(String::new,|(v,body)|format!("{}<!-- devpulse-store:begin id={id} v={v} -->\n{body}\n<!-- devpulse-store:end id={id} -->\n",if shared{"\n"}else{""}));
        let mut result = text.to_owned();
        result.replace_range(range, &added);
        if result.len() > 4 * 1024 * 1024 {
            return Err("规则文件过大".into());
        }
        let after = if result.is_empty() && old.is_some_and(|(_, created)| created) {
            Contents::Absent
        } else {
            Contents::File(result)
        };
        Ok(Self {
            path,
            before,
            after,
            removed,
            managed: sha256_hex(added.as_bytes()),
            added,
        })
    }
    pub fn commit(&self, save: impl FnOnce() -> Res<()>) -> Res<()> {
        let parent = self.path.parent().ok_or(CHANGED)?;
        check(parent)?;
        fs::create_dir_all(parent).map_err(io)?;
        let skill =
            matches!(self.before, Contents::Tree(_)) || matches!(self.after, Contents::Tree(_));
        let stage = TempDir::new_in(parent).map_err(io)?;
        let next = stage.path().join("new");
        let backup = stage.path().join("old");
        if let Contents::Tree(files) = &self.after {
            for (name, data) in files {
                let p = next.join(name);
                fs::create_dir_all(p.parent().unwrap()).map_err(io)?;
                fs::File::create_new(p)
                    .map_err(io)?
                    .write_all(data)
                    .map_err(io)?;
            }
        }
        if read(&self.path, skill)? != self.before {
            return Err(CHANGED.into());
        }
        let existed = !matches!(self.before, Contents::Absent);
        if skill && existed {
            fs::rename(&self.path, &backup).map_err(io)?
        }
        let write = |content: &Contents, replace: bool| -> Res<()> {
            match content {
                Contents::Absent => {
                    if !skill {
                        fs::remove_file(&self.path).map_err(io)?
                    }
                }
                Contents::File(text) => {
                    let mut tmp = NamedTempFile::new_in(parent).map_err(io)?;
                    tmp.write_all(text.as_bytes()).map_err(io)?;
                    if replace {
                        tmp.persist(&self.path)
                    } else {
                        tmp.persist_noclobber(&self.path)
                    }
                    .map_err(|e| io(e.error))?;
                }
                Contents::Tree(_) => fs::rename(&next, &self.path).map_err(io)?,
            }
            Ok(())
        };
        let mut written = false;
        let result = write(&self.after, existed).and_then(|_| {
            written = true;
            save()
        });
        if result.is_err() {
            let rollback = || -> Res<()> {
                if written && read(&self.path, skill)? != self.after {
                    return Err(CHANGED.into());
                }
                if skill {
                    if written && !matches!(self.after, Contents::Absent) {
                        fs::rename(&self.path, &next).map_err(io)?
                    }
                    if existed {
                        fs::rename(&backup, &self.path).map_err(io)?
                    }
                } else if written {
                    write(&self.before, !matches!(self.after, Contents::Absent))?
                }
                Ok(())
            };
            if rollback().is_err() {
                if let Contents::File(s) = &self.before {
                    fs::write(&backup, s).map_err(io)?
                }
                return Err(format!("回退失败，检查备份目录 {}", stage.keep().display()));
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn markers_preserve_unrelated_edits_and_reject_drift() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("AGENTS.md");
        let s = "用户文本\r\n无尾换行";
        fs::write(&p, s).unwrap();
        let a = Edit::rule(p.clone(), "a", true, None, Some((1, "one"))).unwrap();
        a.commit(|| Ok(())).unwrap();
        let b = Edit::rule(p.clone(), "b", true, None, Some((1, "two"))).unwrap();
        b.commit(|| Ok(())).unwrap();
        let update = Edit::rule(
            p.clone(),
            "a",
            true,
            Some((&a.managed, false)),
            Some((2, "new")),
        )
        .unwrap();
        update.commit(|| Ok(())).unwrap();
        assert!(Edit::rule(p.clone(), "a", true, Some((&a.managed, false)), None).is_err());
        for (key, h) in [("a", &update.managed), ("b", &b.managed)] {
            Edit::rule(p.clone(), key, true, Some((h, false)), None)
                .unwrap()
                .commit(|| Ok(()))
                .unwrap();
        }
        assert_eq!(fs::read_to_string(&p).unwrap(), s);
        assert!(a.commit(|| Err("db".into())).is_err());
        assert_eq!(fs::read_to_string(&p).unwrap(), s);
        fs::write(&p, "changed").unwrap();
        assert!(a.commit(|| Ok(())).is_err());
    }
    #[test]
    fn skill_rollback_and_local_edits() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("skill");
        let tree = BTreeMap::from([
            ("SKILL.md".into(), vec![1]),
            ("scripts/a.sh".into(), vec![2]),
        ]);
        let a = Edit::skill(p.clone(), None, Some(tree)).unwrap();
        a.commit(|| Ok(())).unwrap();
        assert!(Edit::skill(p.clone(), None, None).is_err());
        let remove = Edit::skill(p.clone(), Some(&a.managed), None).unwrap();
        assert!(remove.commit(|| Err("db".into())).is_err());
        assert!(p.join("scripts/a.sh").exists());
        fs::write(p.join("user"), "keep").unwrap();
        assert!(remove.commit(|| Ok(())).is_err());
        fs::remove_file(p.join("user")).unwrap();
        remove.commit(|| Ok(())).unwrap();
        assert!(!p.exists());
    }
    #[test]
    fn markers_handle_windows_crlf_line_endings_on_update_and_remove() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("AGENTS.md");
        fs::write(&p, "原有说明\r\n第二行").unwrap();
        let first = Edit::rule(p.clone(), "win", true, None, Some((1, "rule line"))).unwrap();
        first.commit(|| Ok(())).unwrap();
        // 模拟 Windows Git core.autocrlf 将文件整体转换为 CRLF
        let crlf = fs::read_to_string(&p).unwrap().replace("\r\n", "\n").replace('\n', "\r\n");
        fs::write(&p, crlf).unwrap();

        let upd = Edit::rule(p.clone(), "win", true, Some((&first.managed, false)), Some((2, "rule v2"))).unwrap();
        upd.commit(|| Ok(())).unwrap();
        assert!(fs::read_to_string(&p).unwrap().contains("rule v2"));

        let crlf2 = fs::read_to_string(&p).unwrap().replace("\r\n", "\n").replace('\n', "\r\n");
        fs::write(&p, crlf2).unwrap();
        Edit::rule(p.clone(), "win", true, Some((&upd.managed, false)), None)
            .unwrap()
            .commit(|| Ok(()))
            .unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "原有说明\r\n第二行");
    }

    #[cfg(unix)]
    #[test]
    fn no_symlink_parent() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("dir");
        std::os::unix::fs::symlink(dir.path(), &p).unwrap();
        assert!(Edit::rule(p.join("file"), "a", false, None, Some((1, "body"))).is_err());
    }
}
