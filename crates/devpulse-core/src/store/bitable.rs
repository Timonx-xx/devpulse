//! 仅本机保存写入意图。跨网络请求不持有 SQLite 锁，飞书请求标识在首次 POST 前持久化。
use crate::{Store, StoreError, ids::now_ms};
use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::{LazyLock, Mutex},
};

pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS bitable_operations (
  operation TEXT PRIMARY KEY, fingerprint TEXT NOT NULL, response TEXT, created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS bitable_writes (
  operation TEXT NOT NULL REFERENCES bitable_operations(operation) ON DELETE CASCADE,
  ordinal INTEGER NOT NULL, destination TEXT NOT NULL, client_token TEXT NOT NULL UNIQUE,
  record_id TEXT, created_at INTEGER NOT NULL, PRIMARY KEY(operation,ordinal)
);
"#;

static ACTIVE: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

pub struct Operation(String);
impl Drop for Operation {
    fn drop(&mut self) {
        ACTIVE.lock().unwrap().remove(&self.0);
    }
}

pub struct Write {
    pub token: String,
    pub retry: bool,
    pub record: Option<String>,
}

fn digest(input: &[u8]) -> String {
    format!("{:x}", Sha256::digest(input))
}

impl Operation {
    pub fn begin(
        db: &Connection,
        scope: &[&str],
        key: Option<&str>,
        payload: &impl serde::Serialize,
    ) -> Result<(Self, Option<String>), StoreError> {
        let fingerprint = digest(&serde_json::to_vec(payload)?);
        let key = key.unwrap_or(&fingerprint);
        if key.trim().is_empty() || key.len() > 128 {
            return Err(StoreError::Invalid("幂等键不能为空或超过 128 字节".into()));
        }
        let id = digest(&serde_json::to_vec(&(scope, key))?);
        if !ACTIVE.lock().unwrap().insert(id.clone()) {
            return Err(StoreError::Invalid("同一请求正在处理，请稍后重试".into()));
        }
        let op = Self(id);
        db.execute(
            "INSERT INTO bitable_operations(operation,fingerprint,created_at) VALUES (?1,?2,?3)
                    ON CONFLICT(operation) DO NOTHING",
            params![op.0, fingerprint, now_ms()],
        )?;
        let (saved, reply): (String, Option<String>) = db.query_row(
            "SELECT fingerprint,response FROM bitable_operations WHERE operation=?1",
            [&op.0],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        if saved != fingerprint {
            return Err(StoreError::Invalid(
                "幂等键已用于其他内容，请检查原始提交".into(),
            ));
        }
        Ok((op, reply))
    }

    pub fn started(&self, db: &Connection) -> rusqlite::Result<bool> {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM bitable_writes WHERE operation=?1)",
            [&self.0],
            |r| r.get(0),
        )
    }

    pub fn prepare(
        &self,
        db: &Connection,
        ordinal: usize,
        destination: &[&str],
    ) -> Result<Write, StoreError> {
        let ordinal = ordinal as i64;
        let dest = digest(&serde_json::to_vec(destination)?);
        let inserted = db.execute(
            "INSERT INTO bitable_writes(operation,ordinal,destination,client_token,created_at)
            VALUES (?1,?2,?3,?4,?5) ON CONFLICT(operation,ordinal) DO NOTHING",
            params![
                self.0,
                ordinal,
                dest,
                uuid::Uuid::new_v4().to_string(),
                now_ms()
            ],
        )?;
        let saved = db
            .query_row(
                "SELECT client_token,record_id FROM bitable_writes
            WHERE operation=?1 AND ordinal=?2 AND destination=?3",
                params![self.0, ordinal, dest],
                |r| {
                    Ok(Write {
                        token: r.get(0)?,
                        record: r.get(1)?,
                        retry: inserted == 0,
                    })
                },
            )
            .optional()?;
        saved.ok_or_else(|| StoreError::Invalid("重试目标已改变，请核对原多维表".into()))
    }

    pub fn finish(
        &self,
        db: &Connection,
        response: &impl serde::Serialize,
    ) -> Result<(), StoreError> {
        if db.execute(
            "UPDATE bitable_operations SET response=?2 WHERE operation=?1 AND response IS NULL",
            params![self.0, serde_json::to_string(response)?],
        )? != 1
        {
            return Err(StoreError::Invalid("请求已完成，请刷新".into()));
        }
        Ok(())
    }
}

impl Write {
    pub fn save(&self, db: &Connection, record: &str) -> Result<(), StoreError> {
        if record.trim().is_empty()
            || db.execute(
                "UPDATE bitable_writes SET record_id=?2
            WHERE client_token=?1 AND (record_id IS NULL OR record_id=?2)",
                params![self.token, record],
            )? != 1
        {
            return Err(StoreError::Invalid(
                "飞书记录 ID 不一致，请核对多维表".into(),
            ));
        }
        Ok(())
    }
}

impl Store {
    pub fn begin_confirmation(
        &self,
        project: &str,
        key: Option<&str>,
        payload: &impl serde::Serialize,
    ) -> Result<(Operation, Option<String>), StoreError> {
        self.get_project(project)?;
        Operation::begin(&self.conn, &["local", project], key, payload)
    }
    pub fn prepare_write(
        &self,
        op: &Operation,
        ordinal: usize,
        target: &[&str],
    ) -> Result<Write, StoreError> {
        op.prepare(&self.conn, ordinal, target)
    }
    pub fn save_write(&self, write: &Write, id: &str) -> Result<(), StoreError> {
        write.save(&self.conn, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_restart_resumes_receipts_and_checks_target_and_payload() {
        let path = std::env::temp_dir().join(format!("dp-intent-{}.sqlite", crate::ids::new_id()));
        let scope = ["dispatch", "project", "member"];
        let target = ["app", "table"];
        let token = {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(SCHEMA).unwrap();
            let (op, reply) = Operation::begin(&db, &scope, None, &"body").unwrap();
            assert!(reply.is_none());
            let write = op.prepare(&db, 0, &target).unwrap();
            assert!(!write.retry);
            write.save(&db, "rec1").unwrap();
            assert!(write.save(&db, "other").is_err());
            let next = op.prepare(&db, 1, &target).unwrap();
            assert_ne!(write.token, next.token);
            next.token
        };
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(SCHEMA).unwrap();
            let (op, _) = Operation::begin(&db, &scope, None, &"body").unwrap();
            assert_eq!(
                op.prepare(&db, 0, &target).unwrap().record.as_deref(),
                Some("rec1")
            );
            assert!(op.prepare(&db, 1, &["other"]).is_err());
            let retry = op.prepare(&db, 1, &target).unwrap();
            assert!(retry.retry && retry.record.is_none());
            assert_eq!(retry.token, token);
            assert!(Operation::begin(&db, &scope, None, &"body").is_err());
            retry.save(&db, "rec2").unwrap();
            op.finish(&db, &"ok").unwrap();
            drop(op);
            assert_eq!(
                Operation::begin(&db, &scope, None, &"body")
                    .unwrap()
                    .1
                    .as_deref(),
                Some("\"ok\"")
            );
            assert!(
                Operation::begin(&db, &["dispatch", "p", "other"], None, &"body")
                    .unwrap()
                    .1
                    .is_none()
            );
        }
        std::fs::remove_file(path).unwrap();
    }
}
