use std::process::Command;

fn git_stdout(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn main() {
    println!("cargo:rerun-if-env-changed=DEVPULSE_RELEASE_TAG");
    println!("cargo:rerun-if-env-changed=DEVPULSE_UPDATE_REPO");
    if let Some(head_path) = git_stdout(&["rev-parse", "--git-path", "HEAD"]) {
        println!("cargo:rerun-if-changed={head_path}");
    }
    if let Some(head_ref) = git_stdout(&["symbolic-ref", "-q", "HEAD"])
        && let Some(ref_path) = git_stdout(&["rev-parse", "--git-path", &head_ref])
    {
        println!("cargo:rerun-if-changed={ref_path}");
    }

    for path in ["refs/tags", "packed-refs"] {
        if let Some(path) = git_stdout(&["rev-parse", "--git-path", path])
            && std::path::Path::new(&path).exists()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }

    if let Some(sha) = git_stdout(&["rev-parse", "--short=7", "HEAD"]) {
        println!("cargo:rustc-env=DEVPULSE_BUILD_SHA={sha}");
    }

    let tag = std::env::var("DEVPULSE_RELEASE_TAG")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| git_stdout(&["describe", "--tags", "--exact-match"]));
    let version = tag
        .as_deref()
        .map(|t| t.strip_prefix(['v', 'V']).unwrap_or(t))
        .filter(|v| semver::Version::parse(v).is_ok())
        .unwrap_or(env!("CARGO_PKG_VERSION"));
    println!("cargo:rustc-env=DEVPULSE_VERSION={version}");
    if let Some(tag) = tag {
        println!("cargo:rustc-env=DEVPULSE_BUILD_TAG={tag}");
    }

    tauri_build::build()
}
