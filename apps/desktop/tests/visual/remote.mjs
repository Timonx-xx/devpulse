/** 远程使用、Bot 授权有效期、历史会话导入与单 Agent 代理的巡检场景（数据均为虚构）。 */
const DAY = 86_400_000;
const text = (label) => `[...document.querySelectorAll("button")].filter(b => b.textContent.trim().includes(${JSON.stringify(label)})).at(-1)?.click()`;

export function remoteScenes(now) {
  const bot = (id, name, x) => ({
    id, url: "", enabled: 1, created_at: now, allowed_agents: [], history: [], binding_state: "connected", mode: "hub_v2", space: "s1", bot_pub_key: id, fingerprint: "3F2A 91BC", seen: now - 60_000, pending: 0,
    authorized: now - 5 * DAY, projects: [{ id: "p1", name: "支付网关", remote: true }], profile: { name }, max_runtime_mode: "supervised", grant_ttl_ms: 30 * DAY, grant_expires: now + 25 * DAY, grant_expired: false, ...x,
  });
  const cmd = {
    hub_spaces: [{ space_id: "sp-team", team_id: "tm", name: "演练团队", url: "https://hub.example.com", connected: true, user: { id: "m1", name: "林舟", role: "admin" } }],
    "private_bot:list": [bot("b1", "Muse"), bot("b2", "值班助手", { binding_state: "grant_expired", grant_expires: now - DAY, grant_expired: true })],
    "private_bot:account_bots": [], "private_bot:device_info": { device_slug: "demo-mac" },
    "private_bot:invite": { id: "b7", command: "miaomo-bot pair demo-ticket", expires_at: now + 900_000 },
    "remote_access:devices": [
      { id: "d1", name: "本机", os: "macos", self: true, online: true, last_seen_at: now, fingerprint: "7C10 55DE", allowed: false, changed: false },
      { id: "d2", name: "书房主机", os: "windows", self: false, online: true, last_seen_at: now, fingerprint: "A9E4 02B7", allowed: true, last_used_at: now - DAY, changed: false },
      { id: "d3", name: "旧笔记本", os: "linux", self: false, online: false, last_seen_at: now - 9 * DAY, fingerprint: "11F0 C3D8", allowed: false, changed: true },
    ],
    "remote_access:phones": [{ id: "ph1", name: "我的手机", created_at: now - 3 * DAY, last_used_at: now - 3_600_000 }],
    "remote_access:mcp_list": { url: "https://hub.example.com/mcp", connectors: [{ bot: "b9", name: "Claude 网页版", bot_pub_key: "k", enabled: true, last_used_at: now - DAY, clients: "Claude" }] },
    "remote_access:call": { name: "书房主机", app: "0.2.170", projects: [{ id: "p1", name: "支付网关" }, { id: "p2", name: "运营后台" }], agents: [
      { id: "codex", name: "Codex", found: true, enabled: true, version: "1.2.0", installable: true, queued: false },
      { id: "claude", name: "Claude Code", found: true, enabled: false, version: "2.1.0", installable: true, queued: true },
    ] },
    native_sessions_scan: [
      { dir: "/w/pay", display: "~/work/pay-gateway", exists: true, project_id: "p1", project_name: "支付网关", sessions: [
        { engine: "claude", id: "1", title: "补齐支付回调幂等键", turns: 12, started_at: now - DAY, last_at: now - DAY, automated: false, task_id: null },
        { engine: "codex", id: "2", title: "排查订单导出偶发空列", turns: 5, started_at: now - 2 * DAY, last_at: now - 2 * DAY, automated: false, task_id: "t3" },
      ] },
      { dir: "/w/old", display: "~/work/retired-tool", exists: false, sessions: [{ engine: "claude", id: "3", title: "整理发布脚本", turns: 3, started_at: now, last_at: now, automated: false, task_id: null }] },
    ],
    agent_proxy_get: { mode: "custom", url: "http://127.0.0.1:7890", no_proxy: ".corp.example", username: "", has_password: false },
    agent_upgrades_queued: [],
  };
  const pane = (p) => ({ kind: "settings", pane: p });
  const scroll = `document.querySelector('[data-testid="remote-access"]')?.scrollIntoView()`;
  return [
    ["rooms", {kind:"rooms"}, undefined, {space:"sp-local",cmd:{
      "private_bot:list": [bot("b1","Claude",{peer:"a"}),bot("b2","Gemini",{peer:"b"})],
      "private_bot:rooms": [{id:"r1",name:"支付网关评审",members:["b1","b2"],lead:"b1",rounds:2,pending:[],proposal:"为重复回调补充并发测试",history:[
        {author:"",text:"回调偶尔重复到达，应该先检查哪里？",at:now-120000},
        {author:"b1",text:"先核对订单号和渠道流水号。同一笔支付的两次通知应命中同一个幂等键。",at:now-95000},
        {author:"b2",text:"建议补一条并发测试，同时发送两次相同的回调，确认只记账一次。",at:now-45000,conclusion:true},
        {author:"",text:"/派活 为重复回调补充并发测试",at:now}]}]}}],
    ["bots", pane("bot"), undefined, { cmd }],
    ["bots-empty", pane("bot"), undefined, { cmd: { ...cmd, "private_bot:list": [] } }],
    ["bots-wizard-all", pane("bot"), [text("连接 Bot"), `document.querySelector('[aria-label="授权所有项目"]')?.click()`], { cmd }],
    ["bots-wizard-scope", pane("bot"), [text("连接 Bot"), `document.querySelector(".bot-ttl")?.scrollIntoView()`], { cmd }],
    ["bots-wake", pane("bot"), [text("唤醒配置")], { cmd: { ...cmd, "private_bot:wake_status": { wake_configured: true, wake_summary: { url: "https://bot.example.com/wake", has_auth_header: true }, wake_history: [], ticket_active: false } } }],
    ["bots-remote", pane("bot"), scroll, { cmd }],
    ["bots-device", pane("bot"), text("管理 Agent"), { cmd }],
    ["agent-import", pane("engine"), text("选择会话…"), { cmd }],
    ["agent-detail", pane("engine"), `document.querySelector('.agent-row-btn')?.click()`, { cmd }],
  ];
}
