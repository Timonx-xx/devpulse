//! 一次性唤醒（Wake）配置网页渲染器。
//!
//! 同时供本机 `bot_gateway`（`http://<host>:17880/wake/{ticket}`）与团队 Hub
//! （`https://<hub>/wake/{ticket}`）复用，零外部资源依赖，支持深浅色自适应。
//! 默认仅展示 Webhook 地址，签名密钥自动生成并同 Auth 头、角色过滤、内网开关收纳进折叠高级项。

/// HTML 文本转义，防止 Bot 名称或指纹中的特殊字符注入页面。
pub fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// 渲染有效的 30 分钟一次性唤醒 Webhook 配置页面。
pub fn render_wake_setup_page(
    bot_name: &str,
    fingerprint: Option<&str>,
    expires_at_ms: i64,
    remaining_sec: i64,
    channel_label: &str,
) -> String {
    let safe_name = escape_html(if bot_name.trim().is_empty() {
        "Bot"
    } else {
        bot_name.trim()
    });
    let safe_channel = escape_html(channel_label);
    let fp_badge = fingerprint
        .filter(|s| !s.trim().is_empty())
        .map(|fp| format!(r#"<span class="pill">指纹 {}</span>"#, escape_html(fp)))
        .unwrap_or_default();
    let remain = remaining_sec.max(0);
    let init_mm = remain / 60;
    let init_ss = remain % 60;

    format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<meta name="referrer" content="no-referrer" />
<title>配置唤醒 Webhook · {safe_name} · Miaomo</title>
<style>
:root {{
  color-scheme: light dark;
  --bg: #f6f7f9;
  --card: #ffffff;
  --raised: #f2f4f7;
  --border: #dfe3ea;
  --text: #14181f;
  --muted: #5c6675;
  --accent: #2563eb;
  --accent-hover: #1d4ed8;
  --ok-bg: #ecfdf3;
  --ok-fg: #067647;
  --ok-bd: #abefc6;
  --warn-bg: #fffaeb;
  --warn-fg: #b54708;
  --err-bg: #fef3f2;
  --err-fg: #b42318;
  --mono: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
}}
@media (prefers-color-scheme: dark) {{
  :root {{
    --bg: #0f1115;
    --card: #161920;
    --raised: #1e222b;
    --border: #2a303c;
    --text: #f3f5f8;
    --muted: #98a2b3;
    --accent: #3b82f6;
    --accent-hover: #60a5fa;
    --ok-bg: #052e1c;
    --ok-fg: #6ce9a6;
    --ok-bd: #084c2e;
    --warn-bg: #2b1d07;
    --warn-fg: #fec84b;
    --err-bg: #2c1012;
    --err-fg: #fda29b;
  }}
}}
* {{ box-sizing: border-box; }}
body {{
  margin: 0;
  min-height: 100vh;
  display: grid;
  place-items: center;
  padding: 24px 16px;
  background: var(--bg);
  color: var(--text);
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Noto Sans SC", sans-serif;
  line-height: 1.5;
}}
.card {{
  width: 100%;
  max-width: 540px;
  background: var(--card);
  border: 1px solid var(--border);
  border-radius: 16px;
  padding: 24px;
  box-shadow: 0 12px 32px rgba(0, 0, 0, .08);
}}
.head {{
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 12px;
  flex-wrap: wrap;
  margin-bottom: 12px;
}}
.brand {{
  font-size: 13px;
  font-weight: 600;
  color: var(--muted);
  letter-spacing: .02em;
}}
h1 {{
  margin: 0 0 6px;
  font-size: 20px;
  font-weight: 650;
}}
.sub {{
  margin: 0 0 16px;
  font-size: 13px;
  color: var(--muted);
}}
.pills {{
  display: flex;
  align-items: center;
  gap: 8px;
  flex-wrap: wrap;
  margin-bottom: 16px;
}}
.pill {{
  display: inline-flex;
  align-items: center;
  padding: 3px 10px;
  border-radius: 999px;
  font-size: 12px;
  background: var(--raised);
  color: var(--muted);
  border: 1px solid var(--border);
}}
.pill.warn {{
  background: var(--warn-bg);
  color: var(--warn-fg);
  border-color: transparent;
  font-variant-numeric: tabular-nums;
}}
.pill.ok {{
  background: var(--ok-bg);
  color: var(--ok-fg);
  border-color: var(--ok-bd);
}}
.field {{
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin-bottom: 14px;
}}
label.lbl {{
  font-size: 13px;
  font-weight: 600;
}}
.hint {{
  font-size: 12px;
  color: var(--muted);
}}
input[type="text"], input[type="url"] {{
  width: 100%;
  height: 38px;
  padding: 0 12px;
  border-radius: 10px;
  border: 1px solid var(--border);
  background: var(--raised);
  color: var(--text);
  font-size: 13px;
  font-family: inherit;
}}
input.mono {{ font-family: var(--mono); }}
input:focus {{
  outline: none;
  border-color: var(--accent);
}}
.row-inline {{
  display: flex;
  gap: 8px;
  align-items: center;
}}
.row-inline input {{ flex: 1; min-width: 0; }}
.check {{
  display: flex;
  align-items: flex-start;
  gap: 8px;
  margin: 4px 0 0;
  font-size: 13px;
  color: var(--muted);
  cursor: pointer;
}}
.check input {{ margin-top: 3px; accent-color: var(--accent); }}
details.adv {{
  margin: 12px 0 16px;
  border: 1px solid var(--border);
  border-radius: 10px;
  background: var(--raised);
}}
details.adv summary {{
  padding: 10px 12px;
  font-size: 13px;
  font-weight: 500;
  color: var(--muted);
  cursor: pointer;
  user-select: none;
  list-style: none;
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
}}
details.adv summary::-webkit-details-marker {{ display: none; }}
details.adv summary::after {{
  content: "展开";
  font-size: 12px;
  color: var(--muted);
}}
details.adv[open] summary::after {{ content: "收起"; }}
.adv-body {{
  padding: 12px;
  border-top: 1px solid var(--border);
  background: var(--card);
  border-radius: 0 0 10px 10px;
}}
.priv-badge {{
  display: none;
  margin-top: 4px;
  font-size: 12px;
  color: var(--ok-fg);
}}
.priv-badge.show {{ display: inline-block; }}
.btn {{
  height: 38px;
  padding: 0 14px;
  border-radius: 10px;
  border: 1px solid var(--border);
  background: var(--raised);
  color: var(--text);
  font-size: 13px;
  font-weight: 500;
  cursor: pointer;
  white-space: nowrap;
}}
.btn:hover:not(:disabled) {{ opacity: .9; }}
.btn.primary {{
  width: 100%;
  background: var(--accent);
  border-color: transparent;
  color: #ffffff;
  font-weight: 600;
}}
.btn.primary:hover:not(:disabled) {{ background: var(--accent-hover); }}
.btn:disabled {{ opacity: .55; cursor: not-allowed; }}
.alert {{
  padding: 10px 12px;
  border-radius: 10px;
  font-size: 13px;
  margin-bottom: 14px;
  display: none;
}}
.alert.err {{
  display: block;
  background: var(--err-bg);
  color: var(--err-fg);
}}
.alert.ok {{
  display: block;
  background: var(--ok-bg);
  color: var(--ok-fg);
  border: 1px solid var(--ok-bd);
}}
.done-box {{
  display: none;
  flex-direction: column;
  gap: 12px;
}}
.done-box.show {{ display: flex; }}
.kv {{
  padding: 12px;
  border-radius: 10px;
  background: var(--raised);
  border: 1px solid var(--border);
  font-size: 12px;
  word-break: break-all;
}}
.kv code {{ font-family: var(--mono); }}
</style>
</head>
<body>
<main class="card">
  <div class="head">
    <span class="brand">Miaomo · 通知唤醒</span>
    <span class="pill warn" id="countdown">剩余 {init_mm:02}:{init_ss:02}</span>
  </div>
  <h1>为「{safe_name}」配置通知唤醒</h1>
  <p class="sub">
    填写接收通知的 Webhook 地址即可完成配置，签名密钥已自动生成；此链接单次有效，提交后立即失效。
  </p>
  <div class="pills">
    <span class="pill">{safe_channel}</span>
    {fp_badge}
    <span class="pill">单次有效</span>
  </div>

  <div id="errBox" class="alert" role="alert"></div>

  <form id="wakeForm" novalidate>
    <div class="field">
      <label class="lbl" for="url">Webhook 地址</label>
      <input id="url" class="mono" type="text" inputmode="url" required placeholder="https://example.com/wake，也可粘贴整段 curl 或说明" autocomplete="off" />
      <span class="hint">公网使用 HTTPS 域名；本机回环、局域网或 Tailscale 地址会自动放行。</span>
      <span id="privHint" class="priv-badge">已自动识别为本机 / 内网地址</span>
    </div>

    <div class="field">
      <label class="lbl" for="auth">Authorization 请求头（可选）</label>
      <input id="auth" class="mono" type="text" placeholder="例如 Bearer &lt;token&gt;" autocomplete="off" spellcheck="false" />
      <span class="hint">平台要求鉴权时填写，只粘贴 token 会自动补上 Bearer。留空则不携带，之前配置的也会清除。</span>
    </div>

    <details class="adv" id="wakeAdv">
      <summary>高级选项（签名密钥、角色过滤、内网开关）</summary>
      <div class="adv-body">
        <div class="field">
          <label class="lbl" for="secret">签名密钥（HMAC-SHA256，已自动生成）</label>
          <div class="row-inline">
            <input id="secret" class="mono" type="text" required minlength="16" placeholder="至少 16 位随机密钥" autocomplete="off" />
            <button type="button" class="btn" id="genBtn">随机生成</button>
            <button type="button" class="btn" id="copySecretBtn">复制</button>
          </div>
          <span class="hint">请求头附带 X-Miaomo-Signature / X-Miaomo-Timestamp / X-Miaomo-Wake-Id。</span>
        </div>

        <div class="field">
          <label class="lbl" for="role">角色过滤 as_role（可选）</label>
          <input id="role" class="mono" type="text" placeholder="留空表示匹配全部角色，例如 ops" autocomplete="off" />
        </div>

        <label class="check">
          <input id="allowPrivate" type="checkbox" />
          <span>允许唤醒本机回环（127.0.0.1 / ::1）或局域网 / Tailscale 地址</span>
        </label>
      </div>
    </details>

    <button type="submit" class="btn primary" id="submitBtn">保存配置</button>
  </form>

  <section id="doneBox" class="done-box">
    <div class="alert ok">通知唤醒已保存，本次一次性链接已自动失效。</div>
    <div class="kv">
      <div><strong>Bot：</strong>{safe_name}</div>
      <div><strong>Webhook：</strong><code id="doneUrl"></code></div>
      <div><strong>网络范围：</strong><span id="donePriv"></span></div>
      <div style="margin-top:8px;display:flex;align-items:center;gap:8px;flex-wrap:wrap;">
        <strong>签名密钥：</strong>
        <code id="doneSecret"></code>
        <button type="button" class="btn" id="copyDoneSecretBtn" style="height:28px;padding:0 10px;font-size:12px;">复制密钥</button>
      </div>
    </div>
    <p class="sub">现在可以关闭此页面，回到 Miaomo 桌面端「设置 → Bot」点击「测试唤醒」验证送达。</p>
  </section>
</main>
<script>
(function () {{
  const expiresAt = {expires_at_ms};
  const countdownEl = document.getElementById('countdown');
  const form = document.getElementById('wakeForm');
  const errBox = document.getElementById('errBox');
  const doneBox = document.getElementById('doneBox');
  const urlEl = document.getElementById('url');
  const secretEl = document.getElementById('secret');
  const authEl = document.getElementById('auth');
  const roleEl = document.getElementById('role');
  const allowEl = document.getElementById('allowPrivate');
  const privHintEl = document.getElementById('privHint');
  const submitBtn = document.getElementById('submitBtn');
  const genBtn = document.getElementById('genBtn');
  const copySecretBtn = document.getElementById('copySecretBtn');
  const copyDoneSecretBtn = document.getElementById('copyDoneSecretBtn');

  function genHex(bytesLen) {{
    const arr = new Uint8Array(bytesLen);
    if (window.crypto && window.crypto.getRandomValues) {{
      window.crypto.getRandomValues(arr);
    }} else {{
      for (let i = 0; i < arr.length; i++) arr[i] = Math.floor(Math.random() * 256);
    }}
    return Array.from(arr, (b) => b.toString(16).padStart(2, '0')).join('');
  }}

  secretEl.value = genHex(24);
  genBtn.addEventListener('click', () => {{
    secretEl.value = genHex(24);
    copySecretBtn.textContent = '复制';
  }});
  copySecretBtn.addEventListener('click', async () => {{
    try {{
      await navigator.clipboard.writeText(secretEl.value);
      copySecretBtn.textContent = '已复制';
      setTimeout(() => {{ copySecretBtn.textContent = '复制'; }}, 1500);
    }} catch (_) {{}}
  }});
  copyDoneSecretBtn.addEventListener('click', async () => {{
    try {{
      await navigator.clipboard.writeText(document.getElementById('doneSecret').textContent || '');
      copyDoneSecretBtn.textContent = '已复制';
      setTimeout(() => {{ copyDoneSecretBtn.textContent = '复制密钥'; }}, 1500);
    }} catch (_) {{}}
  }});

  urlEl.addEventListener('input', () => {{
    const v = urlEl.value.trim().toLowerCase();
    const isPriv = /^https?:\/\/(127\.|localhost\b|\[::1\]|10\.|192\.168\.|100\.|172\.(1[6-9]|2\d|3[01])\.)/.test(v);
    if (isPriv) {{
      allowEl.checked = true;
      privHintEl.classList.add('show');
    }} else {{
      privHintEl.classList.remove('show');
    }}
  }});

  function tick() {{
    const left = Math.max(0, Math.ceil((expiresAt - Date.now()) / 1000));
    const m = String(Math.floor(left / 60)).padStart(2, '0');
    const s = String(left % 60).padStart(2, '0');
    countdownEl.textContent = left > 0 ? ('剩余 ' + m + ':' + s) : '已过期';
    if (left <= 0) {{
      submitBtn.disabled = true;
      showErr('此一次性链接已过期，请回到 Miaomo 桌面端「设置 → Bot」重新生成。');
    }}
  }}
  const timer = setInterval(tick, 1000);
  tick();

  function showErr(msg) {{
    errBox.className = 'alert err';
    errBox.textContent = msg;
  }}
  function clearErr() {{
    errBox.className = 'alert';
    errBox.textContent = '';
  }}

  form.addEventListener('submit', async (ev) => {{
    ev.preventDefault();
    clearErr();
    const url = urlEl.value.trim();
    const secret = secretEl.value.trim();
    if (!url) {{ showErr('请填写唤醒 Webhook 地址'); return; }}
    if (secret.length < 16) {{ showErr('签名密钥至少需要 16 个字符'); return; }}
    submitBtn.disabled = true;
    submitBtn.textContent = '正在试响…';
    try {{
      const resp = await fetch(window.location.pathname, {{
        method: 'POST',
        headers: {{ 'Content-Type': 'application/json' }},
        body: JSON.stringify({{
          url,
          secret,
          auth_header: authEl.value.trim() || null,
          as_role: roleEl.value.trim(),
          allow_private: allowEl.checked,
        }}),
      }});
      const data = await resp.json().catch(() => ({{}}));
      if (!resp.ok) {{
        showErr(data.error || ('保存失败（HTTP ' + resp.status + '）'));
        submitBtn.disabled = false;
        submitBtn.textContent = '保存配置';
        return;
      }}
      clearInterval(timer);
      countdownEl.className = 'pill ok';
      countdownEl.textContent = '已完成';
      form.style.display = 'none';
      document.getElementById('doneUrl').textContent = data.url || url;
      document.getElementById('donePriv').textContent = (data.allow_private ?? allowEl.checked) ? '允许本机 / 内网 / Tailscale' : '仅公网 HTTPS';
      document.getElementById('doneSecret').textContent = data.secret || secret;
      doneBox.classList.add('show');
    }} catch (e) {{
      showErr('网络异常，无法连接 Miaomo：' + (e && e.message ? e.message : String(e)));
      submitBtn.disabled = false;
      submitBtn.textContent = '保存配置';
    }}
  }});
}})();
</script>
</body>
</html>
"#
    )
}

/// 渲染失效 / 已使用 / 已过期的一次性唤醒链接错误页。
pub fn render_wake_invalid_page(reason: &str) -> String {
    let safe_reason = escape_html(reason);
    format!(
        r#"<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<meta name="referrer" content="no-referrer" />
<title>唤醒链接已失效 · Miaomo</title>
<style>
:root {{
  color-scheme: light dark;
  --bg: #f6f7f9; --card: #ffffff; --border: #dfe3ea; --text: #14181f; --muted: #5c6675; --err-bg: #fef3f2; --err-fg: #b42318;
}}
@media (prefers-color-scheme: dark) {{
  :root {{
    --bg: #0f1115; --card: #161920; --border: #2a303c; --text: #f3f5f8; --muted: #98a2b3; --err-bg: #2c1012; --err-fg: #fda29b;
  }}
}}
body {{
  margin: 0; min-height: 100vh; display: grid; place-items: center; padding: 24px 16px;
  background: var(--bg); color: var(--text);
  font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Noto Sans SC", sans-serif;
}}
.card {{
  width: 100%; max-width: 460px; background: var(--card); border: 1px solid var(--border);
  border-radius: 16px; padding: 24px;
}}
.badge {{
  display: inline-block; padding: 3px 10px; border-radius: 999px; font-size: 12px;
  background: var(--err-bg); color: var(--err-fg); margin-bottom: 12px;
}}
h1 {{ margin: 0 0 8px; font-size: 18px; }}
p {{ margin: 0; font-size: 13px; color: var(--muted); line-height: 1.6; }}
</style>
</head>
<body>
<main class="card">
  <span class="badge">链接不可用</span>
  <h1>一次性唤醒链接已失效或已使用</h1>
  <p>{safe_reason}。请返回 Miaomo 桌面端「设置 → Bot → 唤醒配置」重新生成新的 30 分钟一次性链接。</p>
</main>
</body>
</html>
"#
    )
}

/// 整理用户填写的 Authorization：裸 token 自动补 `Bearer `；粘贴整行 `Authorization: …` 时去掉头名并原样保留其后内容。
/// 只用于用户输入入口，不能对已保存的值重复调用。
pub fn normalize_auth(raw: &str) -> Result<Option<String>, String> {
    let v = raw.trim().trim_matches(['"', '\'', '`']).trim();
    if v.is_empty() {
        return Ok(None);
    }
    if !v.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        return Err("Authorization 含有换行或非英文字符，请重新复制".into());
    }
    const NAME: &str = "authorization:";
    if v.get(..NAME.len()).is_some_and(|h| h.eq_ignore_ascii_case(NAME)) {
        let rest = v[NAME.len()..].trim();
        return Ok((!rest.is_empty()).then(|| rest.to_owned()));
    }
    Ok(Some(if v.contains(' ') { v.to_owned() } else { format!("Bearer {v}") }))
}

/// 从提交的 JSON 读取 Authorization。正式字段是 `auth_header`，同时接受 `authorization` / `Authorization` / `key`；
/// 都没填时从 `url` 粘贴内容里拆（见 [`split_webhook`]）。
/// 类型不对时报错，避免丢掉鉴权却仍返回成功。只用于用户或 Bot 输入入口。
pub fn auth_from_json(v: &serde_json::Value) -> Result<Option<String>, String> {
    for key in ["auth_header", "authorization", "Authorization", "key"] {
        match v.get(key) {
            None | Some(serde_json::Value::Null) => {}
            Some(serde_json::Value::String(s)) => {
                if let Some(auth) = normalize_auth(s)? {
                    return Ok(Some(auth));
                }
            }
            Some(_) => return Err(format!("{key} 需为字符串，例如 \"Bearer <token>\"")),
        }
    }
    Ok(v["url"].as_str().and_then(|raw| split_webhook(raw).1))
}

/// 把粘贴的整段内容（curl 命令、说明文字、JSON）拆成唤醒地址与 Authorization。
/// 只有地址时原样返回，保证普通输入不受影响。
pub fn split_webhook(raw: &str) -> (String, Option<String>) {
    let raw = raw.trim();
    let lower = raw.to_ascii_lowercase();
    let Some(start) = [lower.find("https://"), lower.find("http://")].into_iter().flatten().min() else {
        return (raw.to_owned(), None);
    };
    let stop = |c: char| c.is_whitespace() || "\"'<>`\\，。；、）".contains(c);
    let rest = &raw[start..];
    let url = rest[..rest.find(stop).unwrap_or(rest.len())].trim_end_matches([')', ',', '.', ';']);
    let auth = ["bearer ", "basic "].into_iter().find_map(|scheme| {
        lower.match_indices(scheme).find_map(|(at, _)| {
            if lower[..at].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric()) {
                return None;
            }
            let token: String = raw[at + scheme.len()..]
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || "._~+/=-".contains(*c))
                .collect();
            let name = if scheme == "basic " { "Basic" } else { "Bearer" };
            (token.len() >= 6).then(|| format!("{name} {token}"))
        })
    });
    (url.to_owned(), auth)
}

/// 本机与 Hub 发出的唤醒请求使用同一份载荷。`text` 供直接把请求体当提示词的接收端使用，不含任何消息正文。
pub fn wake_payload(bot_id: &str, device_id: Option<&str>, as_role: &str, intent: &str, waiting: i64, wake_id: &str, ts: i64) -> serde_json::Value {
    let text = match intent {
        "test" => "这是一条测试唤醒，无需处理。".to_owned(),
        "room.speak" => "群聊轮到你发言，请运行 miaomo-bot pull 查看并回复。".to_owned(),
        "news.approval_needed" => "任务触发待审批操作，请运行 miaomo-bot pull 查看；常规操作可用 miaomo-bot remote approve 代审批，危险操作需提醒主人在桌面确认。".to_owned(),
        _ => format!("你有 {} 条新消息，请运行 miaomo-bot pull 查看，处理完用 miaomo-bot ack 确认。", waiting.max(1)),
    };
    serde_json::json!({
        "bot_id": bot_id,
        "device_id": device_id,
        "as_role": (!as_role.is_empty()).then_some(as_role),
        "intent": intent,
        "waiting_count": waiting,
        "pending_count": waiting,
        "wake_id": wake_id,
        "timestamp": ts,
        "text": text,
    })
}

/// 第 `failed` 次失败（从 1 起）后的等待毫秒数：2 秒起步，最长 5 分钟。
pub fn retry_delay_ms(failed: usize) -> i64 {
    [2_000, 5_000, 15_000, 60_000, 300_000][failed.saturating_sub(1).min(4)]
}

/// 唤醒被拒时说明是否带了鉴权，便于区分「没配」与「对方不认」。
pub fn http_error(code: i64, auth_sent: bool) -> String {
    match (code, auth_sent) {
        (401 | 403, true) => format!("HTTP {code}：已携带 Authorization，但对方未接受，请检查 token 是否正确或过期"),
        (401 | 403, false) => format!("HTTP {code}：未配置 Authorization，请在唤醒配置中填写"),
        _ => format!("HTTP {code}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_input_is_normalized() {
        let n = |s: &str| normalize_auth(s).unwrap();
        assert_eq!(n(" tok_123 ").as_deref(), Some("Bearer tok_123"));
        assert_eq!(n("Bearer tok_123").as_deref(), Some("Bearer tok_123"));
        assert_eq!(n("authorization: Bearer tok").as_deref(), Some("Bearer tok"));
        assert_eq!(n("Authorization: raw-key").as_deref(), Some("raw-key"));
        assert_eq!(n("  "), None);
        assert!(normalize_auth("Bearer a\nb").is_err());
    }

    #[test]
    fn auth_field_aliases_are_accepted() {
        use serde_json::json;
        let f = |v| auth_from_json(&v);
        for key in ["auth_header", "authorization", "Authorization", "key"] {
            assert_eq!(f(json!({ key: "tok" })).unwrap().as_deref(), Some("Bearer tok"), "{key}");
        }
        assert_eq!(f(json!({"auth_header": null, "authorization": "Bearer a"})).unwrap().as_deref(), Some("Bearer a"));
        assert_eq!(f(json!({"auth_header": "Bearer a", "authorization": "Bearer b"})).unwrap().as_deref(), Some("Bearer a"));
        assert_eq!(f(json!({"url": "https://example.com"})).unwrap(), None);
        assert!(f(json!({"authorization": {"token": "x"}})).is_err());
        let pasted = "curl -X POST https://bot.example.com/wake -H 'Authorization: Bearer tok_123'";
        assert_eq!(f(json!({"url": pasted})).unwrap().as_deref(), Some("Bearer tok_123"));
        assert_eq!(f(json!({"url": pasted, "key": "other-key"})).unwrap().as_deref(), Some("Bearer other-key"));
    }

    #[test]
    fn webhook_paste_is_split() {
        let auth = Some("Bearer abc.def-1".to_owned());
        for raw in [
            "https://a.example.com/hook?x=1\nAuthorization: Bearer abc.def-1",
            "地址：https://a.example.com/hook?x=1，密钥：bearer abc.def-1",
            r#"{"url":"https://a.example.com/hook?x=1","authorization":"Bearer abc.def-1"}"#,
        ] {
            assert_eq!(split_webhook(raw), ("https://a.example.com/hook?x=1".into(), auth.clone()), "{raw}");
        }
        assert_eq!(split_webhook(" http://127.0.0.1:87/w "), ("http://127.0.0.1:87/w".into(), None));
        assert_eq!(split_webhook("not a url"), ("not a url".into(), None));
    }

    #[test]
    fn retry_backs_off_to_five_minutes() {
        assert_eq!((1..=6).map(retry_delay_ms).collect::<Vec<_>>(), [2000, 5000, 15000, 60000, 300000, 300000]);
    }

    #[test]
    fn wake_setup_page_escapes_html_and_contains_form() {
        let html = render_wake_setup_page(
            "<Muse & Co>",
            Some("ab12 cd34"),
            1_800_000_000_000,
            1800,
            "团队 Hub · 跨设备 HTTPS",
        );
        assert!(html.contains("&lt;Muse &amp; Co&gt;"));
        assert!(!html.contains("<Muse & Co>"));
        assert!(html.contains("ab12 cd34"));
        assert!(html.contains("id=\"wakeForm\""));
        assert!(html.contains("<details class=\"adv\" id=\"wakeAdv\">"));
        assert!(!html.to_lowercase().contains("hermesh"));
        assert!(html.contains("剩余 30:00"));
    }

    #[test]
    fn wake_invalid_page_escapes_reason() {
        let html = render_wake_invalid_page("票据已过期 <script>");
        assert!(html.contains("&lt;script&gt;"));
        assert!(!html.contains("<script>"));
    }
}
