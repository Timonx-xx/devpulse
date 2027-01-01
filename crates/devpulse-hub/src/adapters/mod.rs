//! Common durable channel queue. Existing Feishu rows retain their ids, leases and retry state.
use super::*;
pub fn upgrade(db: &Connection) -> rusqlite::Result<()> {
    let legacy:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='bitable_writeback_outbox')",[],|r|r.get(0))?;
    if legacy {
        db.execute_batch("ALTER TABLE bitable_writeback_outbox RENAME TO adapter_outbox;")?;
    }
    Ok(())
}
pub fn init(db: &Connection) -> rusqlite::Result<()> {
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('adapter_outbox') WHERE name='adapter')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute_batch(
            "ALTER TABLE adapter_outbox ADD COLUMN adapter TEXT NOT NULL DEFAULT 'feishu';",
        )?;
    }
    db.execute_batch("CREATE INDEX IF NOT EXISTS adapter_pending ON adapter_outbox(adapter,next_retry_at,lease_until);
 CREATE VIEW IF NOT EXISTS bitable_writeback_outbox AS SELECT * FROM adapter_outbox WHERE adapter='feishu';
 CREATE TABLE IF NOT EXISTS external_entity_links(adapter TEXT NOT NULL,capsule TEXT NOT NULL,external_ref TEXT NOT NULL,PRIMARY KEY(adapter,capsule,external_ref));
 INSERT OR IGNORE INTO external_entity_links SELECT adapter,capsule_id,source_ref FROM adapter_outbox;
 CREATE TRIGGER IF NOT EXISTS adapter_link AFTER INSERT ON adapter_outbox BEGIN
 INSERT OR IGNORE INTO external_entity_links VALUES(NEW.adapter,NEW.capsule_id,NEW.source_ref);
 END;")
}
pub trait ChannelAdapter {
    async fn drain(&self, hub: &Hub) -> usize;
}
impl ChannelAdapter for devpulse_feishu::api::FeishuBotApi {
    async fn drain(&self, hub: &Hub) -> usize {
        crate::feishu_sync::drain_writeback_outbox_once(hub, self).await
    }
}
