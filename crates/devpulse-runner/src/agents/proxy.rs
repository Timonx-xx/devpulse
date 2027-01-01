//! 单 Agent 代理：每个 Agent 可独立选择跟随系统、直连或自定义代理。
//! 密码只存本机 0600 凭据文件；带账号或 SOCKS5 的上游由本机回环桥接，Agent 子进程只看到 `http://127.0.0.1:端口`。
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use devpulse_core::Store;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const META: &str = "agent_proxies";
const MAX_HEAD: usize = 32 * 1024;
const DIAL_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Inherit,
    Direct,
    Custom,
}

/// 可回显的代理设置，不含密码。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentProxy {
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub no_proxy: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub has_password: bool,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Upstream {
    socks: bool,
    host: String,
    port: u16,
    auth: Option<(String, String)>,
}

fn registry() -> &'static RwLock<HashMap<String, AgentProxy>> {
    static REG: OnceLock<RwLock<HashMap<String, AgentProxy>>> = OnceLock::new();
    REG.get_or_init(Default::default)
}

fn secret_id(agent: &str) -> String {
    format!("agent-proxy-{}", agent.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_', "-"))
}

/// 启动时载入已保存的设置。
pub fn load(store: &Store) {
    let map = read(store);
    *registry().write().unwrap_or_else(|e| e.into_inner()) = map;
}

fn read(store: &Store) -> HashMap<String, AgentProxy> {
    store.meta_get(META).ok().flatten().and_then(|raw| serde_json::from_str(&raw).ok()).unwrap_or_default()
}

pub fn get(agent: &str) -> AgentProxy {
    registry().read().unwrap_or_else(|e| e.into_inner()).get(agent).cloned().unwrap_or_default()
}

pub fn all() -> HashMap<String, AgentProxy> {
    registry().read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// `password`：`None` 保留已存密码，空串清除。
pub fn save(store: &mut Store, agent: &str, mut p: AgentProxy, password: Option<&str>) -> Result<AgentProxy, String> {
    let previous = get(agent);
    p.url = p.url.trim().trim_end_matches('/').to_string();
    p.no_proxy = p.no_proxy.trim().to_string();
    p.username = p.username.trim().to_string();
    if p.no_proxy.len() > 1000 || p.no_proxy.chars().any(char::is_control) {
        return Err("不走代理的地址过长或包含换行".into());
    }
    if p.username.len() > 200 || password.is_some_and(|s| s.len() > 200) {
        return Err("代理账号或密码过长".into());
    }
    if p.mode == Mode::Custom {
        parse(&p.url, None)?;
    }
    p.has_password = match password {
        Some("") => false,
        Some(_) => true,
        None => previous.has_password,
    } && p.mode == Mode::Custom
        && !p.username.is_empty();
    match password.filter(|s| !s.is_empty() && p.has_password) {
        Some(secret) => crate::bot_gateway::save_secret_0600(&secret_id(agent), secret)?,
        None if !p.has_password && previous.has_password => crate::bot_gateway::delete_secret_compat(&secret_id(agent)),
        None => {}
    }
    let mut map = read(store);
    if p.mode == Mode::Inherit {
        map.remove(agent);
    } else {
        map.insert(agent.to_string(), p.clone());
    }
    let raw = serde_json::to_string(&map).map_err(|e| e.to_string())?;
    store.meta_set(META, Some(&raw)).map_err(|e| e.to_string())?;
    *registry().write().unwrap_or_else(|e| e.into_inner()) = map;
    Ok(p)
}

fn parse(raw: &str, auth: Option<(String, String)>) -> Result<Upstream, String> {
    let u = url::Url::parse(raw).map_err(|_| "代理地址格式无效，例如 http://127.0.0.1:7890 或 socks5://127.0.0.1:1080")?;
    if !u.username().is_empty() || u.password().is_some() {
        return Err("请把代理账号和密码填到下方输入框，不要写进地址".into());
    }
    if !matches!(u.path(), "" | "/") || u.query().is_some() {
        return Err("代理地址只需协议、主机和端口".into());
    }
    let socks = match u.scheme() {
        "http" => false,
        "socks5" | "socks5h" => true,
        _ => return Err("仅支持 http:// 与 socks5:// 代理".into()),
    };
    let host = u.host_str().filter(|h| !h.is_empty()).ok_or("代理地址缺少主机")?;
    let port = u.port().unwrap_or(if socks { 1080 } else { 80 });
    Ok(Upstream { socks, host: host.trim_matches(['[', ']']).to_string(), port, auth })
}

fn vars(url: &str, no_proxy: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for k in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        out.push((k.to_string(), url.to_string()));
        out.push((k.to_lowercase(), url.to_string()));
    }
    out.push(("NO_PROXY".into(), no_proxy.to_string()));
    out.push(("no_proxy".into(), no_proxy.to_string()));
    out
}

fn proxy_url(agent: &str, p: &AgentProxy, password: Option<&str>) -> Result<String, String> {
    let auth = if p.username.is_empty() {
        None
    } else {
        let pw = match password {
            Some(s) => s.to_string(),
            None if p.has_password => {
                crate::bot_gateway::read_secret_compat(&secret_id(agent)).map_err(|_| "读取代理密码失败，请重新填写")?
            }
            None => String::new(),
        };
        Some((p.username.clone(), pw))
    };
    let up = parse(&p.url, auth)?;
    if up.socks || up.auth.is_some() {
        Ok(format!("http://127.0.0.1:{}", bridge(up)?))
    } else {
        Ok(p.url.clone())
    }
}

/// 该 Agent 子进程需要覆盖的代理变量；跟随系统时为空。自定义代理不可用时指向必然失败的地址，
/// 绝不静默回退到直连。
pub fn env_for(agent: &str) -> Vec<(String, String)> {
    let p = get(agent);
    match p.mode {
        Mode::Inherit => Vec::new(),
        Mode::Direct => vars("", "*"),
        Mode::Custom => {
            let no = crate::env::ensure_loopback_no_proxy(Some(p.no_proxy.as_str()).filter(|s| !s.is_empty()));
            match proxy_url(agent, &p, None) {
                Ok(url) => vars(&url, &no),
                Err(e) => {
                    crate::oplog::warn("agent", &format!("{agent} 代理不可用：{e}"));
                    vars("http://127.0.0.1:9", &no)
                }
            }
        }
    }
}

/// 用当前填写的设置访问该 Agent 的官方域名，返回毫秒数；任何 HTTP 响应都算连通。
pub async fn test(agent: &str, p: AgentProxy, password: Option<&str>) -> Result<u64, String> {
    let target = match agent {
        "codex" => "https://api.openai.com/v1/models",
        "claude" => "https://api.anthropic.com/v1/models",
        "gemini" | "antigravity" => "https://generativelanguage.googleapis.com/",
        "grok" => "https://api.x.ai/v1/models",
        _ => "https://www.gstatic.com/generate_204",
    };
    let mut b = reqwest::Client::builder().timeout(Duration::from_secs(15)).redirect(reqwest::redirect::Policy::none());
    match p.mode {
        Mode::Inherit => {
            let (env, _) = tokio::task::spawn_blocking(crate::env::resolve_proxy_env_overrides).await.unwrap_or_default();
            if let Some((_, url)) = env.iter().find(|(k, v)| k == "HTTPS_PROXY" && !v.is_empty()) {
                b = b.proxy(reqwest::Proxy::all(url).map_err(|_| "系统代理地址无效")?);
            }
        }
        Mode::Direct => b = b.no_proxy(),
        Mode::Custom => {
            let url = proxy_url(agent, &p, password)?;
            b = b.no_proxy().proxy(reqwest::Proxy::all(&url).map_err(|_| "代理地址无效")?);
        }
    }
    let client = b.build().map_err(|e| e.to_string())?;
    let started = Instant::now();
    client.get(target).send().await.map_err(|e| {
        if e.is_timeout() { "连接超时，请检查代理是否开启" } else { "连接失败，请检查代理地址、账号和密码" }.to_string()
    })?;
    Ok(started.elapsed().as_millis() as u64)
}

// ------------------------------------------------------------ 回环桥接

fn bridge(up: Upstream) -> Result<u16, String> {
    static BRIDGES: OnceLock<Mutex<HashMap<Upstream, u16>>> = OnceLock::new();
    let mut map = BRIDGES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(port) = map.get(&up) {
        return Ok(*port);
    }
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|e| format!("无法启动本机代理桥接：{e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let target = up.clone();
    std::thread::Builder::new()
        .name("agent-proxy".into())
        .spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
            rt.block_on(async move {
                let Ok(listener) = TcpListener::from_std(listener) else { return };
                loop {
                    match listener.accept().await {
                        Ok((conn, _)) => {
                            let up = target.clone();
                            tokio::spawn(async move {
                                let _ = serve(conn, up).await;
                            });
                        }
                        Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
                    }
                }
            });
        })
        .map_err(|e| e.to_string())?;
    map.insert(up, port);
    Ok(port)
}

async fn read_head(conn: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = conn.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(at + 4);
            buf.truncate(at);
            return Some((String::from_utf8(buf).ok()?, rest));
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
    }
}

async fn serve(mut conn: TcpStream, up: Upstream) -> std::io::Result<()> {
    let Ok(Some((head, rest))) = tokio::time::timeout(DIAL_TIMEOUT, read_head(&mut conn)).await else {
        return Ok(());
    };
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut it = first.split(' ');
    let (method, target) = (it.next().unwrap_or_default(), it.next().unwrap_or_default());
    let connect = method.eq_ignore_ascii_case("CONNECT");
    let headers: Vec<&str> = lines
        .filter(|l| {
            let name = l.split(':').next().unwrap_or_default().trim().to_ascii_lowercase();
            !matches!(name.as_str(), "proxy-authorization" | "proxy-connection") && (connect || name != "connection")
        })
        .collect();

    let dialed = tokio::time::timeout(DIAL_TIMEOUT, async {
        if !up.socks {
            return TcpStream::connect((up.host.as_str(), up.port)).await.ok().map(|s| (s, first.to_string()));
        }
        if connect {
            let (h, p) = split_host(target, 443)?;
            return socks5(&up, &h, p).await.map(|s| (s, String::new()));
        }
        let u = url::Url::parse(target).ok()?;
        let s = socks5(&up, u.host_str()?.trim_matches(['[', ']']), u.port_or_known_default()?).await?;
        let path = &u[url::Position::BeforePath..url::Position::AfterQuery];
        Some((s, format!("{method} {path} HTTP/1.1")))
    })
    .await
    .ok()
    .flatten();
    let Some((mut out, line)) = dialed else {
        return conn.write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    };
    if up.socks && connect {
        conn.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
    } else {
        let mut req = line + "\r\n";
        for h in &headers {
            req.push_str(h);
            req.push_str("\r\n");
        }
        if !connect {
            req.push_str("Connection: close\r\n");
        }
        if let (false, Some((user, pass))) = (up.socks, &up.auth) {
            let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
            req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
        }
        req.push_str("\r\n");
        out.write_all(req.as_bytes()).await?;
    }
    if !rest.is_empty() {
        out.write_all(&rest).await?;
    }
    tokio::io::copy_bidirectional(&mut conn, &mut out).await.map(|_| ())
}

fn split_host(raw: &str, default: u16) -> Option<(String, u16)> {
    let (h, p) = match raw.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') || h.starts_with('[') => (h, p.parse().ok()?),
        _ => (raw, default),
    };
    Some((h.trim_matches(['[', ']']).to_string(), p))
}

async fn socks5(up: &Upstream, host: &str, port: u16) -> Option<TcpStream> {
    let mut s = TcpStream::connect((up.host.as_str(), up.port)).await.ok()?;
    s.write_all(if up.auth.is_some() { &[5, 2, 0, 2] } else { &[5, 1, 0] }).await.ok()?;
    let mut two = [0u8; 2];
    s.read_exact(&mut two).await.ok()?;
    match (two, &up.auth) {
        ([5, 0], _) => {}
        ([5, 2], Some((user, pass))) => {
            let mut b = vec![1, u8::try_from(user.len()).ok()?];
            b.extend_from_slice(user.as_bytes());
            b.push(u8::try_from(pass.len()).ok()?);
            b.extend_from_slice(pass.as_bytes());
            s.write_all(&b).await.ok()?;
            s.read_exact(&mut two).await.ok()?;
            if two[1] != 0 {
                return None;
            }
        }
        _ => return None,
    }
    let mut b = vec![5, 1, 0];
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => {
            b.push(1);
            b.extend_from_slice(&ip.octets());
        }
        Ok(std::net::IpAddr::V6(ip)) => {
            b.push(4);
            b.extend_from_slice(&ip.octets());
        }
        Err(_) => {
            b.push(3);
            b.push(u8::try_from(host.len()).ok()?);
            b.extend_from_slice(host.as_bytes());
        }
    }
    b.extend_from_slice(&port.to_be_bytes());
    s.write_all(&b).await.ok()?;
    let mut head = [0u8; 4];
    s.read_exact(&mut head).await.ok()?;
    if head[1] != 0 {
        return None;
    }
    let skip = match head[3] {
        1 => 4,
        4 => 16,
        3 => s.read_u8().await.ok()? as usize,
        _ => return None,
    };
    let mut tail = vec![0u8; skip + 2];
    s.read_exact(&mut tail).await.ok()?;
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_resolve_to_isolated_env_and_reject_inline_credentials() {
        let mut store = Store::open_in_memory().unwrap();
        assert!(env_for("proxy-test").is_empty());
        let direct = AgentProxy { mode: Mode::Direct, ..Default::default() };
        save(&mut store, "proxy-test", direct, None).unwrap();
        let env = env_for("proxy-test");
        assert!(env.contains(&("NO_PROXY".into(), "*".into())) && env.contains(&("HTTPS_PROXY".into(), String::new())));
        assert!(env_for("proxy-other").is_empty());

        let custom = |url: String| AgentProxy { mode: Mode::Custom, url, no_proxy: "corp.example".into(), ..Default::default() };
        save(&mut store, "proxy-test", custom("http://127.0.0.1:7890/".into()), None).unwrap();
        let env = env_for("proxy-test");
        assert!(env.contains(&("https_proxy".into(), "http://127.0.0.1:7890".into())));
        let no = &env.iter().find(|(k, _)| k == "NO_PROXY").unwrap().1;
        assert!(no.contains("corp.example") && no.contains("127.0.0.1"));

        let inline = format!("http://{}{}h:1", "u:p", "@");
        for bad in [inline, "https://h:1".into(), "ftp://h".into(), "x".into(), "http://h:1/path".into()] {
            assert!(save(&mut store, "proxy-test", custom(bad), None).is_err());
        }
        save(&mut store, "proxy-test", AgentProxy::default(), None).unwrap();
        assert!(env_for("proxy-test").is_empty());
    }

    #[tokio::test]
    async fn bridges_authenticated_socks5_to_plain_http_proxy() {
        let socks = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = socks.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut c, _) = socks.accept().await.unwrap();
            let mut hello = [0u8; 4];
            c.read_exact(&mut hello).await.unwrap();
            assert_eq!(hello, [5, 2, 0, 2]);
            c.write_all(&[5, 2]).await.unwrap();
            let mut auth = [0u8; 7];
            c.read_exact(&mut auth).await.unwrap();
            assert_eq!(&auth, &[1, 2, b'm', b'e', 2, b'p', b'w']);
            c.write_all(&[1, 0]).await.unwrap();
            let mut req = [0u8; 5 + 12 + 2];
            c.read_exact(&mut req).await.unwrap();
            assert_eq!(&req[..5], &[5, 1, 0, 3, 12]);
            assert_eq!(&req[5..17], b"example.test");
            c.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
            let mut ping = [0u8; 4];
            c.read_exact(&mut ping).await.unwrap();
            c.write_all(&ping).await.unwrap();
        });
        let up = Upstream { socks: true, host: "127.0.0.1".into(), port, auth: Some(("me".into(), "pw".into())) };
        let local = bridge(up.clone()).unwrap();
        assert_eq!(bridge(up).unwrap(), local);
        let mut c = TcpStream::connect(("127.0.0.1", local)).await.unwrap();
        c.write_all(b"CONNECT example.test:443 HTTP/1.1\r\nHost: example.test\r\n\r\n").await.unwrap();
        let (head, _) = read_head(&mut c).await.unwrap();
        assert!(head.starts_with("HTTP/1.1 200"));
        c.write_all(b"ping").await.unwrap();
        let mut back = [0u8; 4];
        c.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"ping");
    }

    #[tokio::test]
    async fn bridge_adds_basic_auth_for_http_upstream() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = upstream.local_addr().unwrap().port();
        let seen = tokio::spawn(async move {
            let (mut c, _) = upstream.accept().await.unwrap();
            let (head, _) = read_head(&mut c).await.unwrap();
            c.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
            head
        });
        let local = bridge(Upstream { socks: false, host: "127.0.0.1".into(), port, auth: Some(("me".into(), "pw".into())) }).unwrap();
        let mut c = TcpStream::connect(("127.0.0.1", local)).await.unwrap();
        c.write_all(b"CONNECT a.test:443 HTTP/1.1\r\nProxy-Authorization: Basic evil\r\n\r\n").await.unwrap();
        let head = seen.await.unwrap();
        assert!(head.starts_with("CONNECT a.test:443 HTTP/1.1") && head.contains("Proxy-Authorization: Basic bWU6cHc=") && !head.contains("evil"));
    }
}
