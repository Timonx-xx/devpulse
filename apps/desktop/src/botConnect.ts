/** Bot 接入文案与粘贴解析：纯函数，便于测试。 */
export type BotBrand = "claude" | "codex" | "grok" | "openclaw" | "muse" | "custom";

export const BOT_BRANDS: { value: BotBrand; label: string; hint?: string }[] = [
  { value: "claude", label: "Claude Code", hint: "可自动带入新消息" },
  { value: "codex", label: "Codex", hint: "可自动带入新消息" },
  { value: "grok", label: "Grok" },
  { value: "openclaw", label: "OpenClaw" },
  { value: "muse", label: "Muse" },
  { value: "custom", label: "其他 Bot" },
];

const RAW = "https://raw.githubusercontent.com/Timonx-xx/miaomo/main/scripts";
export const INSTALL_SCRIPT_SH = `curl -fsSL ${RAW}/install-bot.sh | sh`;
export const INSTALL_SCRIPT_PS = `irm ${RAW}/install-bot.ps1 | iex`;
// 旧版没有 update 命令，会直接报错退出，从而走安装脚本升级；用不存在的 profile 避免旧版读取真实凭据
export const INSTALL_SH = `miaomo-bot update --profile __update >/dev/null 2>&1 || ${INSTALL_SCRIPT_SH}; export PATH="$HOME/.local/bin:$PATH"`;
export const INSTALL_PS = `$d = Join-Path $env:LOCALAPPDATA 'miaomo-bot'; if ((Test-Path $d) -and (($env:Path -split ';') -notcontains $d)) { $env:Path = "$d;$env:Path" }; $ok = $false; try { miaomo-bot update --profile __update 2>&1 | Out-Null; $ok = $LASTEXITCODE -eq 0 } catch {}; if (-not $ok) { ${INSTALL_SCRIPT_PS} }`;

/** 安装与配对合成一条命令；已是最新版时跳过下载，旧版先升级。 */
export function pairCommand(command: string, brand: BotBrand, windows = false): string {
  const name = BOT_BRANDS.find((b) => b.value === brand)?.label;
  const named = brand === "custom" || command.includes("--name") ? command : `${command} --name '${name}'`;
  return windows ? `${INSTALL_PS}; ${named}` : `${INSTALL_SH}; ${named}`;
}

export function buildBotPrompt(command: string, brand: BotBrand, deviceSlug?: string): string {
  const lines = [
    `请接入我的 Miaomo 桌面端${deviceSlug ? `（设备标识：${deviceSlug}）` : ""}：`,
    "1. 在终端运行下面的命令。它会先安装 miaomo-bot 或把旧版升级到最新（校验 SHA-256，装到用户目录），再完成配对，15 分钟内有效：",
    pairCommand(command, brand),
    "   Windows 请改用 PowerShell：",
    pairCommand(command, brand, true),
    "   如果你有通知 Webhook，可在配对命令后加 `--wake-url <通知地址>`（需要鉴权再加 `--wake-auth`），我确认后自动生效。",
    "2. 把返回的 6 位确认码（sas）和指纹发给我，我在桌面端输入确认；",
    "3. 我确认后，运行 `miaomo-bot auth status` 完成首次连通校验。",
  ];
  if (brand === "claude" || brand === "codex") {
    lines.push(`4. 在你的工作目录运行 \`miaomo-bot hook ${brand} --install\`，以后打开会话、提交消息或准备结束时会自动带入我发来的新消息；停用时运行 \`miaomo-bot hook ${brand} --uninstall\`。`);
  } else {
    lines.push("4. 之后用 `miaomo-bot pull --wait 25s` 收消息，处理完用 `miaomo-bot ack <序号>` 确认。");
  }
  return lines.join("\n");
}

/** 从整段文字（curl 命令、说明、JSON）里拆出唤醒地址与 Authorization。只含地址时返回 null。 */
export function parseWakePaste(raw: string): { url: string; auth: string } | null {
  const url = raw.match(/https?:\/\/[^\s"'<>`\\，。；、）]+/i)?.[0]?.replace(/[),.;]+$/, "");
  const auth = raw.match(/\b(Bearer|Basic)\s+([A-Za-z0-9._~+/=-]{6,})/i);
  if (!url || !auth) return null;
  return { url, auth: `${auth[1][0].toUpperCase()}${auth[1].slice(1).toLowerCase()} ${auth[2]}` };
}

export const TTL_OPTIONS = [
  { value: "7", label: "7 天" },
  { value: "30", label: "30 天" },
  { value: "90", label: "90 天" },
  { value: "0", label: "长期有效" },
];

export function ttlOf(ms?: number | null): string {
  return ms ? String(Math.round(ms / 86_400_000)) : "0";
}

export function grantText(b: { grant_expires?: number | null; grant_expired?: boolean }, now = Date.now()): string {
  if (!b.grant_expires) return "长期有效";
  const left = b.grant_expires - now;
  if (b.grant_expired || left <= 0) return "授权已到期";
  const days = Math.ceil(left / 86_400_000);
  return days <= 1 ? `授权还剩约 ${Math.max(1, Math.round(left / 3_600_000))} 小时` : `授权还剩 ${days} 天`;
}
