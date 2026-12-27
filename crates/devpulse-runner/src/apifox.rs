//! Local, opt-in API reference shared by a repository's linked worktrees.
use crate::{env, git};
use devpulse_core::ids::now_ms;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Snapshot {
    pub updated: i64,
    pub docs: BTreeMap<String, String>,
}

fn cache_dir() -> Result<PathBuf, String> {
    Ok(env::home_dir()
        .ok_or("无法定位用户目录")?
        .join(".devpulse/apifox"))
}

fn cache(root: &Path) -> Result<PathBuf, String> {
    let dir = cache_dir()?;
    let repo = git::run(
        root,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map(PathBuf::from)
    .unwrap_or_else(|_| root.to_owned());
    let key = repo.canonicalize().map_err(|e| e.to_string())?;
    Ok(dir.join(hex::encode(Sha256::digest(
        key.as_os_str().as_encoded_bytes(),
    ))))
}

/// 按逻辑项目 ID 定位缓存文件（免仓库团队项目也可导入与复用 Apifox 接口摘要）。
fn cache_by_project_id(project_id: &str) -> Result<PathBuf, String> {
    let clean = project_id.trim();
    if clean.is_empty() {
        return Err("无效的项目 ID".into());
    }
    let dir = cache_dir()?;
    let key = format!("project:{clean}");
    Ok(dir.join(hex::encode(Sha256::digest(key.as_bytes()))))
}

pub(crate) fn load(root: &Path) -> Option<Snapshot> {
    if !env::home_dir()?.join(".devpulse/apifox").is_dir() {
        return None;
    }
    serde_json::from_slice(&fs::read(cache(root).ok()?).ok()?).ok()
}

pub(crate) fn load_by_project_id(project_id: &str) -> Option<Snapshot> {
    if !env::home_dir()?.join(".devpulse/apifox").is_dir() {
        return None;
    }
    serde_json::from_slice(&fs::read(cache_by_project_id(project_id).ok()?).ok()?).ok()
}

// Keep a field allowlist. Never persist examples, headers' values or authentication settings.
fn line(v: &Value) -> String {
    v.as_str()
        .unwrap_or_default()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(180)
        .collect()
}
fn schema(v: &Value) -> String {
    if let Some(props) = v["properties"].as_object() {
        return props
            .iter()
            .take(60)
            .map(|(name, p)| format!("{} {}", name, line(&p["type"])))
            .collect::<Vec<_>>()
            .join(", ");
    }
    if v["type"] == "array" {
        return format!("array {}", line(&v["items"]["$ref"]));
    }
    format!("{} {}", line(&v["type"]), line(&v["$ref"]))
}
fn convert(project: &str, spec: &Value) -> Result<Snapshot, String> {
    let mut docs = BTreeMap::new();
    let mut total_bytes = 0;
    for (path, item) in spec["paths"].as_object().ok_or("无效的 OpenAPI 文档")? {
        for method in [
            "get", "post", "put", "delete", "patch", "head", "options", "trace",
        ] {
            let op = &item[method];
            if !op.is_object() {
                continue;
            }
            let name = [&op["summary"], &op["description"], &op["operationId"]]
                .into_iter()
                .map(line)
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            let title = format!("{} {path} {name}", method.to_uppercase());
            // Apifox 导出的目录在 `x-apifox-folder`，标准 OpenAPI 用首个 tag。
            let module = [&op["x-apifox-folder"], &op["tags"][0]]
                .into_iter()
                .map(|v| line(v).replace(['"', '\''], ""))
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            let (module_head, module_text) = if module.is_empty() {
                Default::default()
            } else {
                (format!("api_module: \"{module}\"\n"), format!(" · 模块 {module}"))
            };
            let mut body = format!(
                "---\ncategory: contract\ntags: [Apifox, 接口]\n{module_head}---\n# {title}\n\nApifox 项目 {project} · {}{module_text}\n",
                line(&op["operationId"])
            );
            for params in [&item["parameters"], &op["parameters"]] {
                for p in params.as_array().into_iter().flatten() {
                    body.push_str(&format!(
                        "- {} {} {} {}\n",
                        line(&p["in"]),
                        line(&p["name"]),
                        schema(&p["schema"]),
                        if p["required"] == true { "必填" } else { "" }
                    ));
                }
            }
            let mut content = |label: &str, v: &Value| {
                body.push_str(&format!("\n{label} {}\n", line(&v["description"])));
                for (mime, m) in v["content"].as_object().into_iter().flatten() {
                    let s = &m["schema"];
                    let resolved = s["$ref"]
                        .as_str()
                        .and_then(|r| r.strip_prefix('#'))
                        .and_then(|r| spec.pointer(r))
                        .unwrap_or(s);
                    body.push_str(&format!("- {mime} {}\n", schema(resolved)));
                }
            };
            if op["requestBody"].is_object() {
                content("请求", &op["requestBody"])
            }
            for (status, response) in op["responses"].as_object().into_iter().flatten() {
                content(status, response)
            }
            total_bytes += body.len();
            if total_bytes > 16 * 1024 * 1024 || docs.len() >= 10000 {
                return Err("接口摘要超过 16 MiB 或 10000 条".into());
            }
            let hash = hex::encode(Sha256::digest(path));
            docs.insert(
                format!("@apifox/{project}/{method}-{}.md", &hash[..16]),
                body,
            );
        }
    }
    if docs.is_empty() {
        return Err("未导出任何 HTTP 接口".into());
    }
    Ok(Snapshot {
        updated: now_ms(),
        docs,
    })
}

async fn update_file(file: PathBuf, project: Option<String>) -> Result<usize, String> {
    let Some(id) = project else {
        match fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => return Ok(0),
        }
    };
    if id.is_empty() || id.len() > 20 || !id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("请填写数字项目 ID".into());
    }
    let cli = env::find_tool("apifox").ok_or("未找到 apifox，请安装 apifox-cli 并登录")?;
    let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
    let out = tmp.path().join("api.json");
    let mut cmd = tokio::process::Command::new(cli);
    env::isolate_process_group(env::quiet_tokio(&mut cmd));
    let mut child = cmd
        .current_dir(tmp.path())
        .env("PATH", env::tool_path())
        .args([
            "export",
            "--project",
            &id,
            "--format",
            "openapi",
            "--oas-version",
            "3.0",
            "--output",
        ])
        .arg(&out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "无法启动 Apifox CLI")?;
    match tokio::time::timeout(Duration::from_secs(60), child.wait()).await {
        Err(_) => {
            env::kill_process_tree(&mut child).await;
            return Err("Apifox 导出超时".into());
        }
        Ok(Ok(status)) if status.success() => {}
        _ => return Err("导出失败，请检查 apifox 登录状态、项目权限与 CLI 版本".into()),
    }
    if fs::metadata(&out).map_err(|_| "未生成接口文档")?.len() > 16 * 1024 * 1024 {
        return Err("接口文档超过 16 MiB".into());
    }
    let spec = serde_json::from_slice(&fs::read(out).map_err(|e| e.to_string())?)
        .map_err(|_| "无法解析 OpenAPI JSON")?;
    let snap = convert(&id, &spec)?;
    let dir = file.parent().unwrap();
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let tmp = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer(tmp.as_file(), &snap).map_err(|e| e.to_string())?;
    tmp.persist(file).map_err(|e| e.to_string())?;
    Ok(snap.docs.len())
}

pub async fn update(root: &Path, project: Option<String>) -> Result<usize, String> {
    let file = cache(root)?;
    update_file(file, project).await
}

/// 支持免仓库（按 `project_id` 缓存）与已绑本地仓库（按 git common dir 缓存）的统一 Apifox 刷新/清除入口。
pub async fn update_for(local_root: Option<&Path>, project_id: &str, project: Option<String>) -> Result<usize, String> {
    if let Some(root) = local_root {
        if project.is_none()
            && let Ok(pf) = cache_by_project_id(project_id)
        {
            let _ = fs::remove_file(pf);
        }
        update(root, project).await
    } else {
        let file = cache_by_project_id(project_id)?;
        update_file(file, project).await
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{knowledge, project};
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn import_dispatch_disable() {
        // Isolate CLI discovery and cache from the developer's own HOME.
        if std::env::var_os("DP_APIFOX_TEST_CHILD").is_none() {
            let home = tempfile::tempdir().unwrap();
            let cli = home.path().join("apifox");
            fs::write(&cli,r#"#!/bin/sh
[ "$1" = export ] && [ "$3" = 123 ] || exit 1
cat > "$9" <<'EOF'
{"paths":{"/orders":{"get":{"summary":"订单查询","tags":["交易/订单"],"parameters":[{"name":"orderId","in":"query","example":"private-value"}],"responses":{"200":{"description":"ok"}}}}}}
EOF
"#).unwrap();
            fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("apifox::tests::import_dispatch_disable")
                .env("DP_APIFOX_TEST_CHILD", "1")
                .env("HOME", home.path())
                .env("PATH", format!("{}:/usr/bin:/bin", home.path().display()))
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(knowledge::list(root).is_empty());
        assert_eq!(update(root, Some("123".into())).await.unwrap(), 1);
        assert!(update(root, Some("456".into())).await.is_err());
        let api = knowledge::list(root)[0].api.clone().unwrap();
        assert_eq!((api.method.as_str(), api.path.as_str()), ("GET", "/orders"));
        assert_eq!((api.name.as_str(), api.module.as_str()), ("订单查询", "交易/订单"));
        let hits = knowledge::search(root, "orderId");
        assert_eq!(hits.len(), 1);
        let picked = knowledge::relevant(root, "订单查询 /orders", 6);
        assert!(knowledge::render(&picked).contains("orderId"));
        assert!(
            !project::read_doc(root, &picked[0].path)
                .unwrap()
                .contains("private-value")
        );
        update(root, None).await.unwrap();
        assert!(knowledge::relevant(root, "订单查询 /orders", 6).is_empty());
    }
}
