use super::*;

pub fn personal(db: &Connection) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM personal_hub)", [], |r| {
        r.get(0)
    })
}

pub fn require_team(db: &Connection) -> Result<(), ApiError> {
    if personal(db)? {
        return Err(bad("个人 Hub 只允许本人配对设备"));
    }
    Ok(())
}

fn generate(db: &Connection, user: &User, issuer: Option<String>) -> Result<Value, ApiError> {
    ensure_open(db)?;
    let raw = uuid::Uuid::new_v4().simple().to_string();
    let code = format!(
        "{}-{}-{}-{}",
        &raw[..4],
        &raw[4..8],
        &raw[8..12],
        &raw[28..]
    );
    let expires = now_ms() + 300_000;
    db.execute("INSERT OR REPLACE INTO pairing_codes(user_id,code_hash,issuer,expires_at) VALUES (?1,?2,?3,?4)",
        params![user.id,sha(&code.replace('-', "")),issuer,expires])?;
    audit::log_user(
        db,
        user,
        "device.pair_issue",
        &user.id,
        json!({"cli":issuer.is_none()}),
    )?;
    Ok(json!({"code":code,"expires_at":expires}))
}

pub fn from_cli(hub: &Hub, name: &str) -> Result<String, ApiError> {
    let mut db = hub.db();
    let tx = db.transaction()?;
    let user = tx.query_row("SELECT id,username,display_name,role FROM users WHERE username=?1 AND id NOT IN (SELECT user_id FROM disabled_users)",[name],read_user).optional()?.ok_or_else(||bad("账号不存在或已停用"))?;
    let data = generate(&tx, &user, None)?;
    tx.commit()?;
    Ok(data["code"].as_str().unwrap().into())
}

fn read_user(r: &rusqlite::Row<'_>) -> rusqlite::Result<User> {
    Ok(User {
        id: r.get(0)?,
        username: r.get(1)?,
        display_name: r.get(2)?,
        role: r.get(3)?,
    })
}

pub async fn issue(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction()?;
    let user = hub.auth_db(&tx, &headers)?;
    let data = generate(&tx, &user, Some(sha(bearer(&headers)?)))?;
    tx.commit()?;
    Ok(Json(data))
}

pub async fn cancel(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    db.execute("DELETE FROM pairing_codes WHERE user_id=?1", [user.id])?;
    Ok(Json(json!({"ok":true})))
}

#[derive(Deserialize)]
pub struct Claim {
    code: String,
    device: String,
}

pub async fn redeem(State(hub): State<Hub>, Json(req): Json<Claim>) -> ApiResult {
    let code = req.code.trim().replace('-', "").to_ascii_lowercase();
    if req.device.trim().is_empty()
        || req.device.len() > 128
        || code.len() != 16
        || !code.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(bad("请检查设备标识和配对码格式"));
    }
    let mut db = hub.db();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    ensure_open(&tx)?;
    let now = now_ms();
    let user=tx.query_row("SELECT u.id,u.username,u.display_name,u.role FROM pairing_codes p JOIN users u ON u.id=p.user_id
        WHERE p.code_hash=?1 AND p.expires_at>?2 AND u.id NOT IN (SELECT user_id FROM disabled_users)
        AND (p.issuer IS NULL OR EXISTS(SELECT 1 FROM tokens t WHERE t.token_hash=p.issuer AND t.user_id=u.id AND t.created_at>?3))",
        params![sha(&code),now,now-TOKEN_TTL],read_user).optional()?.ok_or_else(||bad("配对码无效、已使用或已过期"))?;
    tx.execute("DELETE FROM pairing_codes WHERE user_id=?1", [&user.id])?;
    let token = hub.issue_token(&tx, &user.id, Some(&req.device))?;
    let (team_id, team_name) = projects::load_team_meta(&tx)?;
    let is_personal = personal(&tx)?;
    audit::log_user(&tx, &user, "device.paired", &user.id, json!({}))?;
    tx.commit()?;
    Ok(Json(
        json!({"token":token,"user":user.json(),"team_id":team_id,"team_name":team_name,"personal":is_personal}),
    ))
}

pub async fn sessions(State(hub): State<Hub>, headers: HeaderMap) -> ApiResult {
    let db = hub.db();
    let user = hub.auth_db(&db, &headers)?;
    let current = sha(bearer(&headers)?);
    let mut st=db.prepare("SELECT token_hash,device,created_at,last_seen FROM tokens WHERE user_id=?1 AND created_at>?2 ORDER BY created_at DESC")?;
    let devices=st.query_map(params![user.id,now_ms()-TOKEN_TTL],|r|{
        let hash:String=r.get(0)?;
        Ok(json!({"id":sha(&hash),"current":hash==current,"device":r.get::<_,Option<String>>(1)?,"created_at":r.get::<_,i64>(2)?,"last_seen":r.get::<_,i64>(3)?}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Json(json!({"devices":devices,"personal":personal(&db)?})))
}

pub async fn revoke(
    State(hub): State<Hub>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    let mut db = hub.db();
    let tx = db.transaction()?;
    let user = hub.auth_db(&tx, &headers)?;
    let hash = tx
        .prepare("SELECT token_hash FROM tokens WHERE user_id=?1 AND token_hash<>?2")?
        .query_map(params![user.id, sha(bearer(&headers)?)], |r| {
            r.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .find(|h| sha(h) == id)
        .ok_or_else(|| bad("设备不存在或为当前会话"))?;
    tx.execute("DELETE FROM tokens WHERE token_hash=?1", [hash])?;
    audit::log_user(&tx, &user, "device.revoked", &user.id, json!({}))?;
    tx.commit()?;
    Ok(Json(json!({"ok":true})))
}
