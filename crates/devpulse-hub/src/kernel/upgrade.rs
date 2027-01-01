use rusqlite::Connection;
use std::path::Path;

// Increase before shipping any new schema or data migration.
pub const VERSION: i64 = 15;

pub fn run(
    db: &mut Connection,
    path: &Path,
    migrate: impl FnOnce(&mut Connection) -> Result<(), String>,
) -> Result<(), String> {
    let version: i64 = db
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    if version > VERSION {
        return Err("数据库版本较新，请先升级 Hub".into());
    }
    let populated: bool = db
        .query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master)", [], |r| {
            r.get(0)
        })
        .map_err(|e| e.to_string())?;
    let backup = if version < VERSION && populated && path.is_file() {
        let dest = path.with_extension(format!(
            "db.pre-v{VERSION}-{}.bak",
            devpulse_core::ids::now_ms()
        ));
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
            .create_new(true)
            .write(true)
            .open(&dest)
            .map_err(|e| format!("创建升级备份失败：{e}"))?;
        if let Err(e) = db.backup("main", &dest, None) {
            let _ = std::fs::remove_file(&dest);
            return Err(format!("升级备份失败：{e}"));
        }
        eprintln!("Hub 升级备份 {}", dest.display());
        Some(dest)
    } else {
        None
    };
    let result = migrate(db).and_then(|()| {
        if version < VERSION {
            db.pragma_update(None, "user_version", VERSION)
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    });
    if let (Err(error), Some(dest)) = (&result, backup) {
        if !db.is_autocommit() {
            db.execute_batch("ROLLBACK")
                .map_err(|e| format!("{error}，回滚失败：{e}，备份 {}", dest.display()))?;
        }
        db.restore("main", &dest, None::<fn(rusqlite::backup::Progress)>)
            .map_err(|e| format!("{error}，恢复失败：{e}，备份 {}", dest.display()))?;
        return Err(format!("{error}，已回滚，备份 {}", dest.display()));
    }
    result
}

#[test]
fn restores_committed_ddl_and_wal_rows() {
    let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("hub.db");
    let mut db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE old(x); INSERT INTO old VALUES(42)")
        .unwrap();
    let err = run(&mut db, &path, |db| {
        db.execute_batch("DROP TABLE old; CREATE TABLE partial(x)")
            .unwrap();
        Err("fault".into())
    })
    .unwrap_err();
    assert!(err.contains("已回滚"), "{err}");
    drop(db);
    let db = Connection::open(&path).unwrap();
    assert_eq!(
        db.query_row("SELECT x FROM old", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        42
    );
    assert!(db.prepare("SELECT * FROM partial").is_err());
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(db);
    std::fs::remove_dir_all(dir).unwrap();
}
