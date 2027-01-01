use super::*;
/// 立即拉取并投递当前到期的 Outbox 回写任务（单次批处理，返回已处理条数；支持测试直接驱动）。
pub(crate) async fn drain_writeback_outbox_once(hub: &Hub, api: &FeishuBotApi) -> usize {
    #[allow(clippy::type_complexity)]
    let batch: Vec<(String, String, String, String, String, String, String, i64, i64)> = {
        let now = now_ms();
        let lease_until = now + outbox_lease_ms();
        let mut conn = hub.db();
        let res: rusqlite::Result<Vec<_>> = (|| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            let mut st = tx.prepare(
                "SELECT id, capsule_id, app_token, table_id, record_id, stage, payload_json, attempts, created_at
                 FROM adapter_outbox
                 WHERE adapter='feishu' AND blocked_at IS NULL AND next_retry_at <= ?1 AND lease_until <= ?1
                 ORDER BY created_at ASC
                 LIMIT 20",
            )?;
            let rows: Vec<_> = st
                .query_map([now], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, i64>(8)?,
                    ))
                })?
                .filter_map(Result::ok)
                .collect();
            drop(st);
            for (oid, ..) in &rows {
                tx.execute(
                    "UPDATE adapter_outbox SET lease_until=?1, updated_at=?2 WHERE id=?3",
                    params![lease_until, now, oid],
                )?;
            }
            tx.commit()?;
            Ok(rows)
        })();
        res.unwrap_or_default()
    };

    let processed = batch.len();
    for (oid, capsule_id, app_token, table_id, record_id, stage, payload_raw, attempts, created_at) in batch {
        let payload: Value = serde_json::from_str(&payload_raw).unwrap_or(Value::Null);
        let intake_config: IntakeFieldConfig = payload
            .get("intake_config")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default();
        let exec_res: Result<Value, String> = if let Some(file_type) = table_id.strip_prefix(COMMENT_OUTBOX_TABLE_PREFIX) {
            perform_comment_writeback(api, &app_token, file_type, &record_id, &stage, &payload)
                .await
                .map(|mode| {
                    json!({
                        "attempted": true,
                        "ok": true,
                        "stage": stage,
                        "target": "drive_comment",
                        "mode": mode.as_str(),
                        "comment_id": record_id,
                        "at": now_ms(),
                    })
                })
        } else {
            match stage.as_str() {
                "claim" => {
                    // 优先读取胶囊当前认领人的实时飞书绑定与显示名，确保成员补绑飞书后自动带上最新 open_id
                    let (live_oid, live_name): (Option<String>, Option<String>) = {
                        let db = hub.db();
                        db.query_row(
                            "SELECT b.open_id, u.display_name
                             FROM capsules c
                             JOIN users u ON u.id = c.to_user
                             LEFT JOIN feishu_member_bindings b ON b.user_id = u.id
                             WHERE c.id = ?1",
                            [&capsule_id],
                            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<String>>(1)?)),
                        )
                        .optional()
                        .ok()
                        .flatten()
                        .unwrap_or((None, None))
                    };
                    let payload_oid = payload
                        .get("assignee_open_id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let claimer_oid_owned = live_oid
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or(payload_oid)
                        .map(str::to_string);
                    let claimer_name_owned = live_name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !devpulse_feishu::parser::is_placeholder_feishu_name(s))
                        .or_else(|| {
                            payload
                                .get("assignee_name")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                        })
                        .unwrap_or("成员")
                        .to_string();
                    let claimer_oid = claimer_oid_owned.as_deref();
                    let claimer_name = claimer_name_owned.as_str();
                    perform_claim_writeback(
                        api,
                        &app_token,
                        &table_id,
                        &record_id,
                        claimer_oid,
                        claimer_name,
                        &intake_config,
                    )
                        .await
                        .map(|o| {
                            if let Some(ref updated_rec) = o.updated_record {
                                let observed = devpulse_feishu::parser::harvest_bitable_raw_feishu_names(
                                    std::slice::from_ref(updated_rec),
                                );
                                if !observed.is_empty() {
                                    let healed = {
                                        let db = hub.db();
                                        crate::feishu::refresh_bound_feishu_names(&db, &observed, None, &[])
                                    };
                                    if healed > 0 {
                                        hub.stream.notify_team("contacts.updated", "feishu-sync");
                                    }
                                }
                            }
                            let mut rep = json!({
                                "attempted": true,
                                "ok": true,
                                "stage": "claim",
                                "assignee_written": o.assignee_written,
                                "at": now_ms(),
                            });
                            if let Some(ref field) = o.assignee_field {
                                rep["assignee_field"] = json!(field);
                            }
                            if let Some(ftype) = o.assignee_field_type {
                                rep["assignee_field_type"] = json!(ftype);
                            }
                            if let Some(ref raw_name) = o.feishu_raw_assignee_name {
                                rep["feishu_raw_assignee_name"] = json!(raw_name);
                            }
                            if let Some(ref rb) = o.readback_open_id {
                                rep["assignee_readback_open_id"] = json!(rb);
                            }
                            if o.assignee_written {
                                if !devpulse_feishu::parser::is_placeholder_feishu_name(claimer_name) {
                                    rep["assignee_name"] = json!(claimer_name.trim());
                                }
                                if let Some(oid) = claimer_oid {
                                    rep["assignee_open_id"] = json!(oid);
                                }
                            }
                            if o.assignee_skipped_unbound {
                                rep["assignee_skipped"] = json!("unbound");
                            }
                            rep
                        })
                }
                "release" => perform_release_writeback(api, &app_token, &table_id, &record_id, &payload, &intake_config)
                    .await
                    .map(|status_written| {
                        let mut rep = json!({"attempted": true, "ok": true, "stage": "release", "at": now_ms()});
                        if let Some(st) = status_written {
                            rep["status_written"] = json!(st);
                        }
                        if payload.get("restore_assignee_open_ids").is_some()
                            || payload.get("restore_assignee_name").is_some()
                        {
                            rep["restored_previous_assignee"] = json!(true);
                        }
                        rep
                    }),
                "supplement" => {
                    let actor_name = payload.get("actor_name").and_then(Value::as_str).unwrap_or("成员");
                    let text = payload.get("text").and_then(Value::as_str).unwrap_or("");
                    perform_supplement_writeback(api, &app_token, &table_id, &record_id, actor_name, text)
                        .await
                        .map(|()| json!({"attempted": true, "ok": true, "stage": "supplement", "at": now_ms()}))
                }
                "done" => {
                    let note = payload.get("note").and_then(Value::as_str);
                    perform_done_writeback(api, &app_token, &table_id, &record_id, note, &intake_config)
                        .await
                        .map(|()| json!({"attempted": true, "ok": true, "stage": "done", "at": now_ms()}))
                }
                "cancel" => {
                    let actor_name = payload.get("actor_name").and_then(Value::as_str).unwrap_or("操作人");
                    perform_cancel_writeback(api, &app_token, &table_id, &record_id, actor_name, &intake_config)
                        .await
                        .map(|o| {
                            json!({
                                "attempted": true,
                                "ok": true,
                                "stage": "cancel",
                                "actor_name": actor_name,
                                "status_written": o.status_written,
                                "group_written": o.group_written,
                                "note_written": o.note_written,
                                "desc_marked": o.desc_marked,
                                "degraded": o.degraded,
                                "at": now_ms(),
                            })
                        })
                }
                crate::collab::SYNC_STAGE => {
                    crate::collab::perform_sync(hub, api, (&app_token, &table_id, &record_id), &capsule_id, &intake_config).await
                }
                other => Err(format!("未知回写阶段：{other}")),
            }
        };

        match exec_res {
            Ok(report) => {
                let _ = hub.db().execute("DELETE FROM adapter_outbox WHERE id=?1", [&oid]);
                record_last_writeback(hub, &capsule_id, &report);
                // 断网恢复或 Hub 重启后经 Outbox 补写成功时，同步自愈原位飞书群卡片，防止多维表已推进但卡片停留在旧态
                if matches!(stage.as_str(), "claim" | "release" | "done" | "cancel") {
                    let cur_rev: Option<i64> = hub
                        .db()
                        .query_row(
                            "SELECT card_revision FROM feishu_capsule_cards WHERE capsule_id=?1",
                            [&capsule_id],
                            |r| r.get(0),
                        )
                        .optional()
                        .ok()
                        .flatten();
                    if let Some(rev) = cur_rev {
                        let _ = crate::feishu_bot::sync_capsule_card_now(hub, &capsule_id, rev).await;
                    }
                }
            }
            Err(err_msg) => {
                let next_attempts = attempts + 1;
                let now = now_ms();
                let blocked = is_permanent_writeback_error(&err_msg) || now - created_at >= OUTBOX_GIVE_UP_MS;
                let backoffs = outbox_backoff_ms();
                let step = (attempts.max(0) as usize).min(backoffs.len() - 1);
                let next_retry_at = now + backoffs[step];
                let kept = hub
                    .db()
                    .execute(
                        "UPDATE adapter_outbox
                         SET attempts=?1, next_retry_at=?2, lease_until=0, last_error=?3, updated_at=?4, blocked_at=?5
                         WHERE id=?6",
                        params![next_attempts, next_retry_at, err_msg, now, blocked.then_some(now), oid],
                    )
                    .unwrap_or(0);
                if kept == 0 {
                    // 发送期间已被更新的状态取代，不再把旧失败写回胶囊
                    continue;
                }
                let report = json!({
                    "state": if blocked { "blocked" } else { "retrying" },
                    "next_retry_at": (!blocked).then_some(next_retry_at),
                    "attempted": true,
                    "ok": false,
                    "stage": stage,
                    "attempts": next_attempts,
                    "error": err_msg,
                    "at": now,
                });
                record_last_writeback(hub, &capsule_id, &report);
            }
        }
    }
    processed
}

/// 启动后台 Outbox 异步回写协程（收到 notify 立即投递，并每 5 秒检查退避重试）。
pub fn spawn_writeback_worker(hub: Hub) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(outbox_tick_duration());
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = hub.writeback_notify.notified() => {},
                _ = tick.tick() => {},
            }
            let (closed, frozen) = {
                let db = hub.db();
                let closed: bool = db
                    .query_row("SELECT EXISTS(SELECT 1 FROM team_closure)", [], |r| r.get(0))
                    .unwrap_or(false);
                (closed, crate::migration::is_write_frozen(&db))
            };
            if closed {
                break;
            }
            if frozen {
                continue;
            }
            crate::collab::settle(&hub).await;
            let Some(api) = hub.feishu_api() else {
                continue;
            };
            while crate::adapters::ChannelAdapter::drain(&api,&hub).await > 0 {}
        }
    });
}
