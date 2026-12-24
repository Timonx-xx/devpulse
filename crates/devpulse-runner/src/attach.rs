//! 任务附件：派活时把用户选中的文件复制一份到数据目录 `attachments/<任务>/`，再把路径交给 codex。
//!
//! 只在本机流转，不参与任何同步；任务删除时一并清除。图片走 `localImage`，其余文件以路径形式写进消息。

use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use devpulse_core::ids::new_id;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// 文件清单文本块的起始标记；引擎回显用户消息时据此剔除。
pub const FILES_TAG: &str = "<devpulse-attachments>";
pub const MAX_COUNT: usize = 10;
const MAX_IMAGE: u64 = 20 * 1024 * 1024;
const MAX_FILE: u64 = 100 * 1024 * 1024;

type Res<T> = std::result::Result<T, String>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub path: String,
    /// `image`（作为图像输入）/ `file`
    pub kind: String,
    pub size: u64,
}

/// 按文件头识别模型可直接看的图像格式。
fn image_mime(head: &[u8]) -> Option<&'static str> {
    match head {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

fn mime_of(p: &Path) -> Option<&'static str> {
    let mut head = [0u8; 12];
    let n = std::io::Read::read(&mut std::fs::File::open(p).ok()?, &mut head).ok()?;
    image_mime(&head[..n])
}

pub fn inspect(path: &str) -> Res<Attachment> {
    let p = Path::new(path);
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.into());
    let m = p.metadata().map_err(|e| format!("无法读取 {name}：{e}"))?;
    if !m.is_file() {
        return Err(format!("{name} 是文件夹，请选择文件"));
    }
    let image = mime_of(p).is_some();
    let max = if image { MAX_IMAGE } else { MAX_FILE };
    if m.len() > max {
        return Err(format!("{name} 超过 {} MB", max / 1024 / 1024));
    }
    Ok(Attachment { name, path: path.into(), kind: if image { "image" } else { "file" }.into(), size: m.len() })
}

fn safe_name(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_control() || r#"/\\:*?"<>|"#.contains(c) { '_' } else { c }).take(120).collect();
    let s = s.trim_matches(['.', ' ']).to_string();
    if s.is_empty() { "附件".into() } else { s }
}

/// 剪贴板内容没有路径，先落到收件目录；应用下次启动时清空。
pub fn stash(data_dir: &Path, name: &str, b64: &str) -> Res<Attachment> {
    if b64.len() as u64 > MAX_IMAGE / 3 * 4 + 4 {
        return Err("粘贴的内容超过 20 MB".into());
    }
    let bytes = STANDARD.decode(b64).map_err(|_| "粘贴的内容无法识别".to_string())?;
    let dir = data_dir.join("attachments").join("inbox").join(new_id());
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let p = dir.join(safe_name(name));
    std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
    inspect(&p.to_string_lossy())
}

pub fn clear_inbox(data_dir: &Path) {
    let _ = std::fs::remove_dir_all(data_dir.join("attachments").join("inbox"));
}

pub fn task_dir(data_dir: &Path, task_id: &str) -> PathBuf {
    data_dir.join("attachments").join(task_id)
}

/// 复制到指定附件根目录（如普通任务的 `attachments/<任务>`，或免仓库任务的 `<空工作区>/attachments`）。
/// 任何一个失败则整体放弃，不留半份。
pub fn collect_into(root_dir: &Path, paths: &[String]) -> Res<Vec<Attachment>> {
    if paths.len() > MAX_COUNT {
        return Err(format!("一次最多添加 {MAX_COUNT} 个附件"));
    }
    if paths.is_empty() {
        return Ok(vec![]);
    }
    let checked = paths.iter().map(|p| inspect(p)).collect::<Res<Vec<_>>>()?;
    let base = root_dir.join(new_id());
    let mut out = Vec::new();
    for (i, a) in checked.into_iter().enumerate() {
        let dir = base.join(i.to_string());
        let dst = dir.join(safe_name(&a.name));
        if let Err(e) = std::fs::create_dir_all(&dir).and_then(|_| std::fs::copy(&a.path, &dst)) {
            let _ = std::fs::remove_dir_all(&base);
            return Err(format!("复制 {} 失败：{e}", a.name));
        }
        out.push(Attachment { path: dst.to_string_lossy().into_owned(), ..a });
    }
    Ok(out)
}

/// 复制到任务的附件目录。任何一个失败则整体放弃，不留半份。
pub fn collect(data_dir: &Path, task_id: &str, paths: &[String]) -> Res<Vec<Attachment>> {
    collect_into(&task_dir(data_dir, task_id), paths)
}

/// 仅按文件头放行可预览媒体，不影响发送给模型时的图像/文件分类。
fn preview_mime(bytes: &[u8]) -> Option<&'static str> {
    image_mime(bytes).or(match bytes {
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => Some("audio/wav"),
        [b'I', b'D', b'3', ..] | [0xff, 0xfb | 0xf3 | 0xf2, ..] => Some("audio/mpeg"),
        [b'O', b'g', b'g', b'S', ..] => Some("audio/ogg"),
        [_, _, _, _, b'f', b't', b'y', b'p', b'M', b'4', b'A', ..] => Some("audio/mp4"),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some("video/mp4"),
        [0x1a, 0x45, 0xdf, 0xa3, ..] => Some("video/webm"),
        _ => None,
    })
}

pub fn preview(path: &str) -> Res<String> {
    use std::io::Read;
    if inspect(path)?.size > MAX_IMAGE {
        return Err("仅支持预览 20 MB 以内的媒体".into());
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path).and_then(|f| f.take(MAX_IMAGE + 1).read_to_end(&mut bytes)).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_IMAGE {
        return Err("文件超过预览限制".into());
    }
    let mime = preview_mime(&bytes).ok_or("不支持该媒体格式")?;
    Ok(format!("data:{mime};base64,{}", STANDARD.encode(bytes)))
}

/// 组装为 codex 的用户输入。
pub fn inputs(list: &[Attachment]) -> Vec<Value> {
    let mut out: Vec<Value> = list.iter().filter(|a| a.kind == "image").map(|a| json!({"type": "localImage", "path": a.path})).collect();
    let files: Vec<String> = list.iter().filter(|a| a.kind != "image").map(|a| format!("- {}：{}", a.name, a.path)).collect();
    if !files.is_empty() {
        let text = format!("{FILES_TAG}\n用户随消息附上的文件（只读副本，需要时按路径读取；不要写入该目录）：\n{}\n</devpulse-attachments>", files.join("\n"));
        out.push(json!({"type": "text", "text": text, "text_elements": []}));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_checks_media_headers() {
        assert_eq!(preview_mime(b"RIFF0000WAVE"), Some("audio/wav"));
        assert_eq!(preview_mime(b"0000ftypisom"), Some("video/mp4"));
        assert_eq!(preview_mime(b"<html>"), None);
    }

    #[test]
    fn collect_copies_and_builds_inputs() {
        let root = std::env::temp_dir().join(format!("dp-att-{}", new_id()));
        std::fs::create_dir_all(&root).unwrap();
        let png = root.join("图.txt"); // 以内容而非扩展名识别
        std::fs::write(&png, [0x89, b'P', b'N', b'G', 1, 2, 3]).unwrap();
        let csv = root.join("a b.csv");
        std::fs::write(&csv, "x,y").unwrap();
        let p = |x: &Path| x.to_string_lossy().into_owned();

        let got = collect(&root, "t1", &[p(&png), p(&csv)]).unwrap();
        assert_eq!((got[0].kind.as_str(), got[1].kind.as_str(), got[1].name.as_str()), ("image", "file", "a b.csv"));
        std::fs::remove_file(&csv).unwrap();
        assert_eq!(std::fs::read_to_string(&got[1].path).unwrap(), "x,y");
        let i = inputs(&got);
        assert_eq!(i[0], json!({"type": "localImage", "path": got[0].path}));
        assert!(i[1]["text"].as_str().unwrap().starts_with(FILES_TAG));
        assert!(preview(&got[0].path).unwrap().starts_with("data:image/png;base64,") && preview(&got[1].path).is_err());

        assert!(inspect(&p(&root)).unwrap_err().contains("文件夹"));
        assert!(collect(&root, "t2", &[p(&png), p(&csv)]).is_err());
        assert!(!task_dir(&root, "t2").exists());
        let s = stash(&root, "../../截图.png", &STANDARD.encode([0x89, b'P', b'N', b'G'])).unwrap();
        assert!(Path::new(&s.path).starts_with(root.join("attachments/inbox")) && s.kind == "image");
        clear_inbox(&root);
        assert!(!Path::new(&s.path).exists() && Path::new(&got[0].path).exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
