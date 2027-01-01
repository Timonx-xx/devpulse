//! 命令行帮助。查看帮助从不读取凭据、不联网、不改动任何数据。

/// (命令, 一句话说明, 详细用法)
const COMMANDS: &[(&str, &str, &str)] = &[
    ("room","群聊发言","room list|pull
room send --id 群ID --ticket 发言票 --text 内容 [--mention 成员ID] [--device 设备]
room pass --id 群ID --ticket 发言票
room watch --handler 程序（跨设备群聊或团队群聊）
个人跨设备群聊使用 --hub-room。
团队 Bot 先用 pair --scope project:项目ID --hub https://地址 --name 名称，在项目设置绑定输出的公钥信息。每次使用 room 加同样的 --scope。"),
    ("pair", "与 Miaomo 桌面端配对", "pair <地址> --bot ID --peer-key KEY --ticket T [选项]
直接使用桌面端「设置 → Bot → 连接 Bot」给出的整条命令即可。
  --name 名称             在桌面端显示的名字
  --roles a,b             子角色
  --store file|keyring    凭据存放位置，默认 file（~/.miaomo-bot，仅当前用户可读）
  --join                  再接入一台直连电脑，复用已有身份
  --relay / --v2          经团队 Hub 连接；地址以 /api/bot/v2 结尾时自动启用
  --wake-url URL          随配对带上通知地址，确认后自动生效
  --wake-auth TOKEN       通知请求的 Authorization，只填 token 会自动补 Bearer
  --wake-secret KEY / --wake-as ROLE / --wake-allow-private / --no-wake"),
    ("auth", "检查连接，或迁移旧凭据", "auth status                      检查凭据与连通性；0 正常，3 未就绪，4 连接失败
auth migrate [--remove-keyring]  把系统钥匙串里的旧凭据迁到本地文件"),
    ("pull", "收取新消息", "pull [--wait 25s] [--as ROLE] [--limit 20] [--after N] [--peek]
  --wait    没有消息时最多等待多久（上限 25s）
  --peek    只查看，不占用消息"),
    ("ack", "确认消息已处理", "ack <序号...> [--held | --refused --reason 原因]"),
    ("nack", "放回消息，稍后重新投递", "nack <序号...>"),
    ("status", "查询消息状态", "status <消息 ID...>"),
    ("outbox", "查看或撤回未送达的消息（团队 Hub）", "outbox list
outbox cancel <消息 ID>"),
    ("emit", "回报任务进展或结果", "emit --turn ID --kind KIND --text 内容 [--seq N] [--event-id ID] [--device 设备] [--json JSON]"),
    ("remote", "在已授权的电脑上开任务、看进度、审批", "remote devices
remote start --project <设备/项目> --text 内容 [--agent A] [--policy read_only|supervised|auto|full_access] [--ttl 30m] [--idempotency-key K]
remote status --task <任务>              查看状态，以及是否已归档
remote watch|events|diff|approvals|stop|archive --task <任务>
remote steer|answer --task <任务> --text 内容
remote approve --task <任务> [--approval-id ID] --allow | --allow-session | --decline | --cancel"),
    ("daemon", "常驻收信，逐条交给你的程序处理", "daemon --handler 程序路径
消息以 JSON 写入程序的标准输入。退出码：0 已处理，77 拒绝（原因写到标准错误），其他会重试。
正式版每天检查一次更新；macOS / Linux 升级后自动重启，Windows 在下次启动时生效。"),
    ("hook", "在 Claude Code / Codex 会话里自动带入新消息", "hook claude|codex --install [--dir 目录] [--profile P]
hook claude|codex --uninstall [--dir 目录]"),
    ("wake", "配置有新消息时的通知地址", "wake [--link]     生成 30 分钟有效的一次性链接，交给主人填写
wake --url URL [--auth TOKEN] [--secret KEY] [--as ROLE] [--allow-private] [--ticket T]
  --auth    只填 token 会自动补 Bearer；其他格式填写完整的 'Authorization: 内容'"),
    ("rotate", "更换访问令牌", "rotate"),
    ("endpoint", "修改团队 Hub 地址", "endpoint <https 地址>"),
    ("update", "升级到最新版", "update [--check]    --check 只检查，不安装
正式版每天自动检查一次；设置 MIAOMO_BOT_AUTO_UPDATE=0 可关闭。"),
    ("version", "显示版本", "version"),
];

const ALIASES: &[(&str, &str)] = &[("claim", "ack"), ("project", "remote"), ("migrate", "auth")];

pub fn known(cmd: &str) -> bool {
    lookup(cmd).is_some()
}

fn lookup(cmd: &str) -> Option<&'static (&'static str, &'static str, &'static str)> {
    let cmd = ALIASES.iter().find(|a| a.0 == cmd).map_or(cmd, |a| a.1);
    COMMANDS.iter().find(|c| c.0 == cmd)
}

pub fn text(cmd: Option<&str>) -> String {
    if let Some((_, about, usage)) = cmd.and_then(lookup) {
        return format!("{about}\n\n用法：\n  {}", usage.replace('\n', "\n  "));
    }
    let list: String = COMMANDS.iter().map(|(n, about, _)| format!("  {n:<10}{about}\n")).collect();
    format!(
        "miaomo-bot {} — 让你的 Bot 接入 Miaomo\n\n用法：miaomo-bot <命令> [选项]\n\n命令：\n{list}\n通用选项：\n  --profile 名称    使用哪一份配对凭据，默认 default\n  -h, --help        显示帮助；miaomo-bot help <命令> 查看详细用法\n  -V, --version     显示版本\n\n环境变量：\n  MIAOMO_AS                 默认角色\n  MIAOMO_BOT_STORE          file（默认）或 keyring\n  MIAOMO_BOT_CONFIG_DIR     凭据目录，默认 ~/.miaomo-bot\n  MIAOMO_BOT_MASTER_KEY     设置后加密保存凭据文件\n  MIAOMO_BOT_AUTO_UPDATE    设为 0 关闭自动升级\n  MIAOMO_WAKE_URL / _SECRET / _AUTH / _AS    配对时自动带上的通知配置",
        super::update::VERSION
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_has_usage_and_overview_lists_it() {
        let all = text(None);
        for (name, _, usage) in COMMANDS {
            assert!(all.contains(&format!("  {name}")), "{name}");
            assert!(usage.starts_with(name), "{name}");
            assert!(text(Some(name)).contains(usage.lines().next().unwrap()));
        }
        assert_eq!(text(Some("claim")), text(Some("ack")));
        assert!(!known("nope"));
        assert!(!all.contains("devpulse"));
    }
}
