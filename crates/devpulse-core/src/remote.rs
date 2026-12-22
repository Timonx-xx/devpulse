//! Git 远端仅用于项目匹配，保留路径中的 @，去除 authority 中的身份信息。
pub fn sanitize_remote(raw: &str) -> String {
    let raw = raw.trim();
    let start = raw.find("://").map_or(0, |i| i + 3);
    let rest = &raw[start..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    if let Some(at) = rest[..end].rfind('@') {
        // 无 scheme 的 scp 写法只处理 user@host:path，避免改写普通文件名。
        if start > 0 || rest[at + 1..end].contains(':') {
            return format!("{}{}", &raw[..start], &rest[at + 1..]);
        }
    }
    raw.to_owned()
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
        let mut stmt = tx.prepare(&format!("SELECT rowid, {column} FROM {table} WHERE instr({column}, '@') > 0"))?;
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
            ("/tmp/a@b", "/tmp/a@b"),
        ] {
            assert_eq!(sanitize_remote(raw), expected);
            assert_eq!(sanitize_remote(expected), expected);
        }
    }
}
