use devpulse_core::bot::{Frame, Identity, hash, random};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    env,
    io::Write,
    process::{Command, Stdio},
    time::Duration,
};
use zeroize::{Zeroize, Zeroizing};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
#[derive(Serialize, Deserialize)]
struct Profile {
    endpoint: String,
    bot: String,
    peer: String,
    token: String,
    key: Identity,
    relay: bool,
}
impl Drop for Profile {
    fn drop(&mut self) {
        self.token.zeroize()
    }
}
fn arg(name: &str) -> Option<String> {
    let args: Vec<_> = env::args().collect();
    args.windows(2)
        .find(|a| a[0] == name)
        .map(|a| a[1].clone())
        .or_else(|| {
            args.iter()
                .find_map(|s| s.strip_prefix(&format!("{name}=")).map(String::from))
        })
}
fn need(name: &str) -> Result<String> {
    arg(name).ok_or_else(|| format!("缺少 {name}").into())
}
const KEYRING_SERVICE: &str = "dev.miaomo.bot.client";
const LEGACY_KEYRING_SERVICE: &str = "dev.devpulse.bot.client";

fn profile_name() -> String {
    arg("--profile").unwrap_or_else(|| "default".into())
}
fn entry() -> Result<keyring::Entry> {
    Ok(keyring::Entry::new(KEYRING_SERVICE, &profile_name())?)
}
fn legacy_entry() -> Result<keyring::Entry> {
    Ok(keyring::Entry::new(LEGACY_KEYRING_SERVICE, &profile_name())?)
}
fn load_profile_raw(vault: &keyring::Entry) -> Result<String> {
    match vault.get_password() {
        Ok(raw) => Ok(raw),
        Err(keyring::Error::NoEntry) => Ok(legacy_entry()?.get_password()?),
        Err(err) => Err(err.into()),
    }
}
fn wait() -> Result<i64> {
    let s = arg("--wait").unwrap_or_else(|| "0".into());
    Ok(if let Some(t) = s.strip_suffix('s') {
        t.parse::<i64>()?.saturating_mul(1000)
    } else {
        s.parse()?
    }
    .clamp(0, 25000))
}
impl Profile {
    async fn call(&self, op: &str, mut v: Value) -> Result<Value> {
        if !v.is_object() {
            return Err("需要 JSON 对象".into());
        }
        let token = if op == "pair/claim" {
            need("--ticket")?
        } else {
            self.token.clone()
        };
        v["token"] = json!(token);
        let op = if self.relay && op != "pair/claim" {
            v["action"] = json!(op);
            "rpc"
        } else {
            op
        };
        let f = self.key.seal(&self.bot, &self.peer, op, &v)?;
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(35))
            .build()?;
        let mut response = http
            .post(format!("{}/{op}", self.endpoint))
            .header("X-Miaomo-Protocol", "1")
            .header("X-DevPulse-Protocol", "1")
            .header("X-Bot-Token-Hash", hash(&self.token))
            .bearer_auth(&token)
            .json(&f)
            .send()
            .await?
            .error_for_status()?;
        while response.status().as_u16() == 202 {
            tokio::time::sleep(Duration::from_millis(800)).await;
            response = http
                .post(format!("{}/result", self.endpoint))
                .header("X-Miaomo-Protocol", "1")
                .header("X-DevPulse-Protocol", "1")
                .bearer_auth(&self.token)
                .json(&json!({"bot":self.bot,"request":f.id}))
                .send()
                .await?
                .error_for_status()?;
        }
        let reply: Frame = response.json().await?;
        if reply.bot != self.bot || reply.op != "reply" {
            return Err("unexpected response".into());
        }
        let mut data = self.key.open(&reply, &self.peer, 86400000)?;
        if data["request"] != f.id || data["result"]["error"].is_string() {
            return Err("请求未获授权或响应不匹配".into());
        }
        if self.relay {
            // Only retire the pair after authenticating the complete reply.
            let _ = http
                .post(format!("{}/received", self.endpoint))
                .header("X-Miaomo-Protocol", "1")
                .header("X-DevPulse-Protocol", "1")
                .bearer_auth(&self.token)
                .json(&json!({"bot":self.bot,"request":f.id}))
                .timeout(Duration::from_secs(3))
                .send()
                .await;
        }
        Ok(data["result"].take())
    }
    async fn pull(&self, ms: i64) -> Result<Value> {
        let role = arg("--as")
            .or_else(|| env::var("MIAOMO_AS").ok().filter(|v| !v.is_empty()))
            .or_else(|| env::var("DEVPULSE_AS").ok().filter(|v| !v.is_empty()));
        self.call("commands/pull",json!({"wait":ms,"as":role,"after":arg("--after").map(|s|s.parse::<i64>()).transpose()?.unwrap_or(0)})).await
    }
    async fn daemon(&self) -> Result<Value> {
        let handler = need("--handler")?;
        loop {
            let list = match self.pull(25000).await {
                Ok(l) => l,
                Err(err) => {
                    eprintln!("{err}");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    continue;
                }
            };
            for item in list.as_array().ok_or("commands")? {
                let mut child = Command::new(&handler).stdin(Stdio::piped()).spawn()?;
                let mut stdin = child.stdin.take().ok_or("stdin")?;
                self.call("commands/ack", json!({"seq":item["cmd_seq"]}))
                    .await?;
                stdin.write_all(item.to_string().as_bytes())?;
                drop(stdin);
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            if self.relay {
                tokio::time::sleep(Duration::from_secs(2)).await
            }
        }
    }
}
pub async fn run() -> Result<()> {
    let cmd = env::args().nth(1).unwrap_or_default();
    if cmd.is_empty() || cmd == "--help" {
        println!(
            "miaomo-bot (兼容别名 devpulse-bot) pair ENDPOINT --bot ID --peer-key KEY --ticket T [--name Muse] [--roles a,b] [--relay]\npull [--wait 25s] [--as ROLE] | ack --seq N | emit --turn ID --seq N --kind KIND --text TEXT | daemon --handler FILE | rotate | endpoint URL | remote devices|start|watch|steer|answer|stop|archive --json JSON | wake --ticket T --url URL --secret KEY\n使用 --profile NAME 隔离多个绑定（角色环境变量支持 MIAOMO_AS / DEVPULSE_AS）"
        );
        return Ok(());
    }
    let vault = entry()?;
    if cmd == "pair" {
        let endpoint = env::args()
            .nth(2)
            .ok_or("endpoint")?
            .trim_end_matches('/')
            .to_owned();
        let relay = env::args().any(|a| a == "--relay");
        let url = reqwest::Url::parse(&endpoint)?;
        if !matches!(url.scheme(), "http" | "https")
            || relay && url.scheme() != "https"
            || url.password().is_some()
        {
            return Err("invalid endpoint".into());
        }
        let profile = Profile {
            endpoint,
            bot: need("--bot")?,
            peer: need("--peer-key")?,
            token: format!("dpb_{}", hex::encode(random::<32>()?)),
            key: Identity::generate()?,
            relay,
        };
        let roles: Vec<_> = arg("--roles")
            .unwrap_or_default()
            .split(',')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let v=profile.call("pair/claim",json!({"token_hash":hash(&profile.token),"profile":{"name":arg("--name").unwrap_or_else(||"Muse".into()),"sub_roles":roles,"capabilities":{"steer":true,"questions":true,"todo_plan":true,"git_pointers":true}}})).await?;
        vault.set_password(&Zeroizing::new(serde_json::to_string(&profile)?))?;
        println!("{v}");
        return Ok(());
    }
    let mut p: Profile = serde_json::from_str(&Zeroizing::new(load_profile_raw(&vault)?))?;
    if cmd == "rotate" {
        let token = format!("dpb_{}", hex::encode(random::<32>()?));
        p.call("rotate", json!({"next_hash":hash(&token)})).await?;
        p.token.zeroize();
        p.token = token;
        vault.set_password(&Zeroizing::new(serde_json::to_string(&p)?))?;
        p.pull(0).await?;
        println!("令牌已轮换");
        return Ok(());
    }
    if cmd == "endpoint" && p.relay {
        let url = reqwest::Url::parse(&env::args().nth(2).ok_or("endpoint")?)?;
        if url.scheme() != "https" || url.password().is_some() {
            return Err("HTTPS required".into());
        }
        p.endpoint = url.to_string().trim_end_matches('/').into();
        p.pull(0).await?;
        vault.set_password(&Zeroizing::new(serde_json::to_string(&p)?))?;
        return Ok(());
    }
    let mut payload: Value = serde_json::from_str(&arg("--json").unwrap_or_else(|| "{}".into()))?;
    if !payload.is_object() {
        return Err("需要 JSON 对象".into());
    }
    if let Some(text) = arg("--text") {
        payload["text"] = json!(text)
    }
    let v=match cmd.as_str(){
 "pull"=>p.pull(wait()?).await?,
 "ack"|"claim"=>p.call("commands/ack",json!({"seq":need("--seq")?.parse::<i64>()?})).await?,
 "emit"=>p.call("events",json!({"events":[{"turn":need("--turn")?,"kind":need("--kind")?,"seq":need("--seq")?.parse::<i64>()?,"payload":payload}]})).await?,
 "remote"=>p.call(&format!("owner/{}",env::args().nth(2).ok_or("action")?),payload).await?,
 "daemon"=>p.daemon().await?,
 "wake"=>p.call("wake/configure",json!({"ticket":need("--ticket")?,"url":need("--url")?,"secret":need("--secret")?})).await?,
 _=>return Err("unknown command".into())
 };
    println!("{v}");
    Ok(())
}
