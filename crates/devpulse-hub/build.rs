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

fn is_valid_semver(version: &str) -> bool {
    let (before_build, build) = match version.split_once('+') {
        Some((b, m)) => (b, Some(m)),
        None => (version, None),
    };
    let (core, pre) = match before_build.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (before_build, None),
    };

    let mut core_parts = core.split('.');
    for _ in 0..3 {
        let Some(seg) = core_parts.next() else {
            return false;
        };
        if seg.is_empty()
            || !seg.bytes().all(|b| b.is_ascii_digit())
            || (seg.len() > 1 && seg.starts_with('0'))
        {
            return false;
        }
    }
    if core_parts.next().is_some() {
        return false;
    }

    if let Some(pre) = pre {
        if pre.is_empty() {
            return false;
        }
        for seg in pre.split('.') {
            if seg.is_empty()
                || !seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return false;
            }
            if seg.bytes().all(|b| b.is_ascii_digit()) && seg.len() > 1 && seg.starts_with('0') {
                return false;
            }
        }
    }

    if let Some(build) = build {
        if build.is_empty() {
            return false;
        }
        for seg in build.split('.') {
            if seg.is_empty()
                || !seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            {
                return false;
            }
        }
    }

    true
}

fn main() {
    println!("cargo:rerun-if-env-changed=MIAOMO_RELEASE_TAG");
    println!("cargo:rerun-if-env-changed=DEVPULSE_RELEASE_TAG");
    println!("cargo:rerun-if-env-changed=MIAOMO_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=DEVPULSE_BUILD_COMMIT");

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

    let env_tag = std::env::var("MIAOMO_RELEASE_TAG")
        .ok()
        .or_else(|| std::env::var("DEVPULSE_RELEASE_TAG").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let tag = env_tag
        .clone()
        .or_else(|| git_stdout(&["describe", "--tags", "--exact-match"]));
    let version = tag
        .as_deref()
        .map(|t| t.strip_prefix(['v', 'V']).unwrap_or(t))
        .filter(|v| is_valid_semver(v))
        .unwrap_or_else(|| {
            if let Some(ref bad) = env_tag {
                println!(
                    "cargo:warning=MIAOMO_RELEASE_TAG `{bad}` 不是合法 SemVer 2.0.0，已回退 CARGO_PKG_VERSION"
                );
            }
            env!("CARGO_PKG_VERSION")
        });
    println!("cargo:rustc-env=MIAOMO_HUB_VERSION={version}");
}
