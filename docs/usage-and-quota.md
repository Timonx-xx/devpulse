# 模型、附件、用量与额度

## 模型与推理强度
- 列表来自 codex `model/list`，不手填；默认值再按 `config/read` 修正。该接口返回整份 codex 配置，DevPulse 只取 `model` 与 `model_reasoning_effort`。
- 选“跟随 codex 默认”时不传模型参数；线程曾指定过模型的，会显式改回默认。

## 附件
- 派活时复制到 `<数据目录>/attachments/<任务 ID>/`，删除任务时一并删除；粘贴的图片先放收件目录，启动时清空。
- 图片以 `localImage` 传给 codex，其他文件只给出路径，由 codex 自行读取。
- 上限：每次 10 个，图片 20 MB，其他文件 100 MB，不支持文件夹。附件不参与同步。

## Token 用量
- 来源是 `thread/tokenUsage/updated` 的线程累计值，减去回合开始时的累计值得到本回合用量。
- “缓存”包含在输入内，“推理”包含在输出内，合计 = 输入 + 输出。
- 只存本机 `turn_usage` 表，不同步。旧回合无法补采；其他设备执行的回合、已删除的任务不计入。

## 额度【凭据面】
`crates/devpulse-runner/src/quota.rs` 是除登录探活外唯一触及账号信息的地方：
- 由官方 `codex app-server` 用自己的登录态查询 `account/rateLimits/read`，DevPulse 不接触令牌，也不读取凭据文件。
- 只取窗口用量、重置时间、套餐、触限原因、点数与可用重置次数；账号标识、推广内容、重置券编号在解析时丢弃。
- 结果只在界面显示：不落库、不写日志、不同步、不上报团队中心。
- 只读：不兑换重置券，不修改账号设置。
- `account/rateLimits/updated` 只作为“有变化”的信号转给界面，不转发内容。
