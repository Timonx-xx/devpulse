//! Git 远端仅用于项目匹配，保留路径中的 @，去除 authority 中的身份信息。
pub fn sanitize_remote(raw: &str) -> String {
    let raw = raw.split(['?', '#']).next().unwrap_or_default().trim();
    if raw.contains('\\') || raw.chars().any(char::is_control) {
        return String::new();
    }
    if let Some((scheme, rest)) = raw.split_once("://") {
        if !matches!(scheme.to_ascii_lowercase().as_str(), "http" | "https" | "ssh" | "git" | "git+ssh" | "ssh+git") {
            return String::new();
        }
        let Some((authority, path)) = rest.split_once('/') else { return String::new() };
        let host = authority.rsplit('@').next().unwrap_or_default();
        if host.is_empty() || host.contains(char::is_whitespace) {
            return String::new();
        }
        return format!("{scheme}://{host}/{path}");
    }
    let Some((authority, path)) = raw.split_once(':') else { return String::new() };
    let host = authority.rsplit('@').next().unwrap_or_default();
    if authority.contains('/')
        || host.len() <= 1
        || matches!(host, ".." | "file")
        || !host.chars().all(|c| c.is_alphanumeric() || ".-_".contains(c))
        || path.is_empty()
    {
        return String::new();
    }
    format!("{host}:{path}")
}

/// 归一化仓库远端标识（忽略协议、用户名、`.git`、尾斜杠与大小写），用于跨设备/SSH 与 HTTPS 匹配同一项目。
pub fn canonical_remote(raw: &str) -> Option<String> {
    let clean = sanitize_remote(raw);
    let s = clean.trim().trim_end_matches('/');
    if s.is_empty() {
        return None;
    }
    let body = if let Some((_, rest)) = s.split_once("://") {
        rest.to_string()
    } else if let Some((host, path)) = s.split_once(':') {
        // scp 写法：host:org/repo.git（排除 Windows 盘符 C:\）
        if host.len() <= 1 || host.contains('/') || host.contains('\\') {
            return None;
        }
        format!("{host}/{path}")
    } else {
        return None;
    };
    let lower = body.trim_end_matches('/').to_ascii_lowercase();
    let stripped = lower.strip_suffix(".git").unwrap_or(&lower).trim_end_matches('/');
    (!stripped.is_empty()).then(|| stripped.to_string())
}

/// 两个远端是否指向同一仓库。在 [`same_remote`] 基础上忽略协议默认端口；
/// SSH 与 HTTP(S) 的端口本就不同，跨协议时不比较端口。
pub fn same_repo(a: &str, b: &str) -> bool {
    fn locate(raw: &str) -> Option<(bool, String, Option<String>, String)> {
        let clean = sanitize_remote(raw).to_ascii_lowercase();
        let scheme = clean.split_once("://").map(|(s, _)| s.to_string());
        let ssh = !matches!(scheme.as_deref(), Some("http" | "https" | "git"));
        let canonical = canonical_remote(raw)?;
        let (authority, path) = canonical.split_once('/')?;
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
            _ => (authority, None),
        };
        let default = match scheme.as_deref() {
            Some("http") => "80",
            Some("https") => "443",
            _ => "22",
        };
        let path = path.trim_matches('/');
        (!path.is_empty()).then(|| (ssh, host.to_string(), port.filter(|p| *p != default).map(str::to_string), path.to_string()))
    }
    match (locate(a), locate(b)) {
        (Some((ssh_a, host_a, port_a, path_a)), Some((ssh_b, host_b, port_b, path_b))) => {
            host_a == host_b && path_a == path_b && (ssh_a != ssh_b || port_a == port_b)
        }
        _ => false,
    }
}

pub fn same_remote(a: &str, b: &str) -> bool {
    match (canonical_remote(a), canonical_remote(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

/// 启动时修正旧版本已保存的项目元数据。只更新实际发生变化的行。
pub fn scrub_stored_remotes(conn: &rusqlite::Connection, hub: bool) -> rusqlite::Result<()> {
    let tables: &[(&str, &str)] = if hub {
        &[("team_tasks", "project_remote"), ("capsules", "project_remote")]
    } else {
        &[("projects", "remote_url")]
    };
    let tx = conn.unchecked_transaction()?;
    for (table, column) in tables {
        let mut stmt = tx.prepare(&format!("SELECT rowid, {column} FROM {table} WHERE {column} IS NOT NULL"))?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?;
        let mut update = tx.prepare(&format!("UPDATE {table} SET {column}=?1 WHERE rowid=?2"))?;
        for row in rows {
            let (id, raw) = row?;
            let clean = sanitize_remote(&raw);
            if clean != raw {
                update.execute((&clean, id))?;
            }
        }
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_credentials_only_from_authority() {
        for (raw, expected) in [
            ("https://changeme:changeme@example.org:8443/a@b.git", "https://example.org:8443/a@b.git"),
            ("https://changeme@example.org/a", "https://example.org/a"),
            ("ssh://changeme@[::1]:22/a", "ssh://[::1]:22/a"),
            ("changeme@example.org:a/b.git", "example.org:a/b.git"),
            ("https://example.org/a@b.git", "https://example.org/a@b.git"),
            ("/tmp/a@b", ""),
            ("file:///Users/private/repo", ""),
            ("../local.git", ""),
            (r"C:\work\repo", ""),
            (r"\\server\share", ""),
            ("https://private/repo.git?token=test#frag", "https://private/repo.git"),
            ("git@gitlab:team/repo#ref", "gitlab:team/repo"),
        ] {
            assert_eq!(sanitize_remote(raw), expected);
            assert_eq!(sanitize_remote(expected), expected);
        }
    }

    #[test]
    fn canonical_remote_matches_ssh_and_https() {
        assert!(!same_remote("/tmp/a", "/tmp/b"));
        assert!(same_remote("git@github.com:Team/DevPulse.git", "https://changeme@github.com/team/devpulse"));
        assert!(same_remote("ssh://git@gitlab.example.org/group/app.git", "https://gitlab.example.org/group/app/"));
        assert!(!same_remote("https://github.com/team/a.git", "https://github.com/team/b.git"));
    }
}
