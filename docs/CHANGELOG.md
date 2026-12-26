# 变更记录

## Hub 原生静态二进制发布链与轻量免 Docker 部署（Hub 同步：Schema 仍为 v8，无需改库）

- **Hub 同步说明**：本次仅补齐 Hub 原生静态二进制发版流水线、轻量裸机运维脚本与部署文档，不修改 Hub 业务接口或数据库结构（Schema 仍为 v8）。存量 Docker/GHCR Hub 无需强制停服迁移；准备新装或迁移至 1 核 2G 轻量云服务器的团队可直接下载本版本 GitHub Release 静态二进制部署。
- **GitHub Release 双架构静态二进制与 SHA-256 校验**：`.github/workflows/release.yml` 在每次发版时于 `ubuntu-24.04` 与 `ubuntu-24.04-arm` 原生构建 `devpulse-hub-linux-x86_64-musl.tar.gz` 与 `devpulse-hub-linux-aarch64-musl.tar.gz`（注入完整 40 位 `DEVPULSE_BUILD_COMMIT`，执行静态链接与实跑 `/api/health` / `--healthcheck` / `SIGTERM` 冒烟），并随 Release 一并发布 `devpulse-hub-manifest.json` 与 `devpulse-hub-SHA256SUMS.txt`。
- **systemd / Caddy 模板与轻量部署文档**：新增 `deploy/hub/native/devpulse-hub.service`（专用 `devpulse` 账号、`/var/lib/devpulse-hub` 数据目录、环境变量文件、自启、journald 日志与 1 核 2G 资源上限）、`hub.env.example`、`Caddyfile.example`（自动 HTTPS、SSE `flush_interval -1` 与 `512MB` 请求体上限）及 `docs/hub-deploy.md` 第 2 节完整轻量部署、冷热备份与飞书纯出站长连接说明。
- **一键更新脚本与失败自动回滚**：新增 `deploy/hub/native/devpulse-hub-update.sh`（配套 `update.conf.example` 与 `scripts/tests/test_hub_native_update.py`），支持 `check` / `update` / `rollback` 与首次 `--install`，完整执行下载、双源 SHA-256 校验、可执行预检、旧二进制滚动备份、同目录原子替换、重启与 `/api/health` 40 位提交号严格校验，失败自动回滚恢复旧服务。

## Hub 升级脚本镜像优先默认模式与 OOM 防护（无需改库）

- **默认镜像优先，永不静默回退编译**：`deploy/hub/devpulse-upgrade.sh` 与 `deploy/hub/upgrade.conf.example` 默认设为 `UPGRADE_MODE=image`、`ALLOW_SOURCE_BUILD=false`、`IMAGE_REPO=ghcr.io/timonx-xx/devpulse-hub`；拉取、权限或 `revision` 校验失败直接中止并保持旧容器原状，绝不自动回退本机 `cargo` 编译。
- **显式编译兜底限流与内存预检**：仅当同时显式配置 `UPGRADE_MODE=build` 与 `ALLOW_SOURCE_BUILD=true` 才允许本机编译；`Dockerfile` / `docker-compose.yml` 默认限制 `CARGO_BUILD_JOBS=1` 与 `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1`（GHCR CI 保持 `4` 并发），并在编译前校验 `/proc/meminfo` 可用内存，低于 `MIN_BUILD_MEM_MB`（默认 `2048` MiB）直接报 `[OOM]` 拒绝硬编。
- **失败原因分类日志与 JSON 字段**：日志与 stdout JSON（新增 `error_class` 字段与 `[分类]` 前缀）明确区分 `OOM`（含 `SIGKILL`/退出码 `137` 与内存预检不足，不再误报超时）、`网络`、`校验`、`权限`、`超时`、`配置`、`取消`；运维从旧脚本切换至镜像模式的确切步骤见 [hub-deploy.md](hub-deploy.md#从旧版编译模式升级到默认镜像模式运维确切步骤)。

## 换服务器完整迁移向导与客户端更换 Hub 地址（需同步升级 Hub）

- **Hub 同步升级要求（Schema v8 · `hub_migration`）**：使用整站迁移向导前，请先将旧 Hub 升级至包含 `hub_migration` 能力的镜像（启动自动备份 `hub.db.pre-v8-*.bak`），并用同一提交的 GHCR 镜像在新服务器启动全新空白 Hub，再升级桌面端；仅使用客户端「更换中心地址」时兼容旧版 Hub 的 `team_id` 校验，完整迁移向导需新旧 Hub 均具备 `hub_migration`。
- **旧 Hub 一键冻结与加密迁移包（`.dpmig`）**：超级管理员可一键只读冻结旧中心（业务写入与飞书回调统一返回 `423 Locked` 防双写，同时断开旧中心飞书 WebSocket 长连接防双机器人）并生成 Argon2id + XChaCha20-Poly1305 加密迁移包，完整覆盖团队元数据、成员账号与密码哈希、项目/权限/环境分支、共享知识库、协作胶囊与全部加密附件对象（含 >256 KiB 磁盘大附件）、共享中心全部条目/版本/文件与审计日志、飞书加密配置/绑定/卡片及多端备份密钥材料，附 5 项 SHA-256 完整性哈希与全量条目计数清单，显式标注不迁移/自动重置项。
- **空白新 Hub 隔离校验导入、飞书切连与失败回滚**：新中心先在隔离暂存库校验 5 项哈希、逐项条目计数及飞书/备份密文解密能力，通过后原子恢复磁盘附件、`.hub-secret.key` 与 SQLite 主库、清空旧令牌并在新中心自动重连飞书长连接；校验失败零污染新中心，旧中心支持一键回滚解冻继续服务并重连飞书。
- **客户端更换 Hub 地址与成员迁移引导**：「团队」页「团队中心地址」卡片、右上角菜单、迁移冻结/封存顶栏横幅与离线重连页均支持测试连接与 `team_id` 一致性校验（不一致硬拦截防连错团队），支持原地切换地址并一步重新登录/同步（保留本机目录绑定与历史任务）；迁移完成自动生成可复制的 Markdown 迁移报告与成员切换通知。运维 GHCR 镜像部署与完整步骤见 [hub-deploy.md](hub-deploy.md#8-换服务器完整迁移ghcr-镜像部署与迁移向导)。

## [0.2.62](https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.62-v2-rust.74801253) · 2026-12-25

- Windows x64 桌面新增「团队 → 备份」。管理员可设置口令、保存恢复文件、初始化、生成快照和执行只读解密演练。在线成员端定期拉取并校验加密副本，状态卡按最新快照近 24 小时回执统计成员和份数。
- 运维需[先更新 Hub](hub-deploy.md#7-多端备份上线与回滚)，确认健康接口声明 `replica_backup`，再分批更新桌面。自动化测试覆盖临时 Hub 和本地副本，未做生产团队多端及整机恢复验收。

## 已发布功能汇总

- 共享中心支持[预览安装、版本钉住、卸载与本机记录](store-install.md)。新增产品目录映射、规则遮蔽和同名技能检查，MCP 变量写入系统凭据库。请同步更新 Hub 程序以支持扩展的 Agent 范围，Schema 仍为 v7。
- 团队、项目、知识库、飞书、共享中心、设置、概览和新任务页精简常驻说明。离线、权限、未绑定和更新失败仍有醒目提示。
- Agent 设置与首装引导可复制安装和登录指引。内置命令支持确认后在 macOS 终端或 Windows PowerShell 中执行，结束后自动扫描和探测。没有适配当前平台的固定命令时仅提供复制。
- 共享中心新增独立 JSON 配置文件导入。上架、发版、回滚和恢复上架的警告确认均绑定内容摘要，Hub 写入前复扫，读取历史版本时核对清单与文件哈希。请同步更新 Hub，旧版 v7 服务端没有确认摘要校验。
- 共享中心上架改进（**先升级 Hub 到 Schema v7，再升级桌面端**）：
  - 上架弹窗分「填写内容」「预览并确认」两步，预览列出每个文件的新增、修改、删除和差异；缺少必填项时写明还差什么。
  - 可从本机导入：扫描 Claude、Codex、Gemini 用户目录与所选项目的规则、技能和 MCP，勾选后逐条上架；只读，本机路径不上传。手动填写保留。
  - 支持上架 MCP 模板：只有命令、地址与变量名，没有填值的地方；从本机导入时，变量、请求头、参数和地址里的密钥会在读取时去掉。
  - 上架前做安全扫描，团队中心收到后再扫一次：密钥、脚本里的高危命令和不可见控制字符直接拦截，IP、设备标识、提示词注入等须确认后才能发布。扫描只匹配已知模式，不代表内容安全。
  - 条目详情新增「历史版本」（发布者、内容哈希、扫描结论、逐版改动、回滚）与「操作记录」；列表新增「我的上架」「安装记录」视图和审计日志入口。回滚会把旧内容作为新版本发布，历史不删改。安装记录只存本机，不统计安装人数。
  - 管理员入口「未加入项目的条目」改名为「下架其他项目的条目」，并说明能看到什么、能做什么。
- 新增全局搜索面板（⌘K / Ctrl+K 或左栏搜索图标）：一次搜索任务、协作胶囊、飞书待处理、知识库全文与共享中心，可按项目、Agent、环境、状态、时间、胶囊类别筛选，只看与我相关或包含已归档；右侧预览分支与合并状态、增删行数，可直接打开或分叉。原侧栏筛选框保留，入口移到任务列表标题旁。
- 修复飞书黄灯误亮：飞书里已完成、已解决、已勾选或已删除（含整张子表被删）的条目，以及已移除项目的条目不再算待处理，存量随本次升级一并收起，可在飞书页「飞书已完结」查看。灯旁显示条数，悬停写明来源文档；点灯在搜索面板逐条处理，点导航直达待处理列表。
- 修复更新后反复弹「首装就绪检查」：完成标记存入本机数据库，老用户自动补记，只有真首装或在设置里手动重新检查才显示。
- 修复启动时把 Agent 误报为未登录：探测超时或进程未就绪时显示「检测中」并自动重试，只有 CLI 明确回答未登录才提示登录；未就绪的结论不缓存，回到窗口会自动复检。
- 共享中心不可用时显示团队中心正在运行的版本、构建提交与缺少的能力，并以接口是否真的可用为准。Hub `/api/health` 新增 `schema`、`commit`，接口应答禁止中间层缓存；更新脚本会核对正在运行的程序，代码最新但容器没重建时不再报「已是最新」。
- 修复更新成功后仍弹「更新失败，已回滚」并把旧程序写回磁盘的问题：启动时以当前实际运行版本为准，已是目标版本就清除记录、绝不回滚；只有安装失败且仍在旧版时才恢复，恢复前先校验备份。取消「新版连续启动失败自动退回旧版」。更新相关界面的版本号只显示 `v0.2.x`，不再带旧分支后缀。
- **先升级 Hub，再升级桌面端（Hub Schema v6）**：团队角色改为超级管理员（唯一）、管理员、成员三层。任免与停用管理员、管理员邀请码和关闭团队仅限超级管理员；移交需本人验密、对方确认。升级时最早创建的已启用管理员成为超级管理员，未用完的管理员邀请码作废。
- 团队页新增「共享中心」：可上架规则与技能，选择通用或项目专属，支持发新版本、撤回、推荐和下架。专属条目仅项目成员可见，未加入的管理员只能凭标题与发布者下架。
- 团队页「更多操作」新增审计日志，记录成员、项目与共享中心的管理操作；普通成员只看到与自己相关的记录。
- 修复：管理员可通过离职轮换接口吊销超级管理员或其他管理员的设备，现按角色校验。
- 新任务页就绪行改为显示本地目录、当前分支与 Agent 状态，不再显示本机名；未绑定目录时显示「未绑定」并可直接绑定。
- 设置 →「Agent」每行直接显示规则、Skills、MCP 与冲突计数，点击徽标进入对应分区；冲突分区写明哪一方生效、另一方在哪里，并列出有冲突的项目。扫描只读，启停仍只保存在 DevPulse 本机。
- 设置 →「数据目录」重排，并新增「执行区目录」单独选择：更换只对新任务生效，已有任务不搬迁；全新安装优先使用非系统盘。
- 任务详情「更多操作」新增「分叉会话」：复制已结束的回合到新任务，沿用原项目、Agent 与模型，在基于原会话当前提交的新工作区里继续，标题加「（分叉）」。原会话不受影响，运行中也可分叉（只取已结束的回合）；未提交的改动不会带过来。Codex 使用原生分叉保留完整上下文，其他 Agent 随首条消息附带文字历史。
- 分栏宽度均可拖动：左侧栏（含任务列表）、会话主区（两侧把手，居中伸缩）、右侧信息 / 后台任务 / 改动面板、知识库条目列表与问答栏、分支列表、飞书文档列表、设置分类。宽度存本机，双击把手恢复默认，方向键微调；都有最小与最大宽度，窗口变窄时不会挤没主内容。
- 任务页新增「后台任务」面板：Agent 运行的命令与子智能体统一登记启动、结果、退出码和用时，顶部汇总，按运行中 / 已完成分组折叠，点开可看命令与实时输出，并可停止。右上角图层图标在它与会话信息之间切换。Claude 回合结束后仍在跑的后台命令会继续跟踪，不再随 10 分钟空闲回收中断。
- 桌面端界面整体换新：中性灰底与单一强调色，统一侧栏、任务行、状态灯、悬浮卡、新任务页、会话页、设置、菜单、弹窗、Toast 与加载态，深浅双主题同步；修复会话页需求栏被页头遮住的问题。规格与对照清单见 [design-system.md](design-system.md)。
- 团队全员完整加密副本、分级信封解密、签名哈希链与一键重建 Hub（R0–R3）：
  - **R0（完整加密快照三级信封生成分发校验）**：`devpulse-core` 新增纯 Rust 跨平台密码学原语（Ed25519/X25519/XChaCha20-Poly1305/HKDF/HMAC/Argon2id/JCS）、幂次桶填充双哈希 CAS、L1/L2/L3 三级信封、`SealedHubVault`（Sign-then-Encrypt + AAD）、`SnapshotBundleManifest`、四层完整性签名验真流水线、L0 反模式排除护栏与零明文 `LocalReplicaStore`；Hub 升级至 Schema v4（升级前自动物理备份 `hub.db.pre-v4-*.bak`）并新增 `/api/replica/{devices/register,keys,vault,snapshot/build,snapshot}`。
  - **R1（Shamir 法定人数 / 恢复主口令解封 L3 与一键重建 Hub）**：落地 GF(2^8) Shamir `M-of-N` 门限分片与托管端到端加密信封、256-bit CSPRNG 恢复主口令卡（强制 `Argon2id >= 256 MiB` 拒绝低熵弱口令）、`TeamEpochCertificate` 证书链、`dp-rebind://` 签名重绑口令与防回滚棘轮；Hub 新增空白实例专用 `/api/recovery/{status,init,import-blobs,import-events,finalize}`（原子恢复 `.hub-secret.key` 与飞书配置、签发 `epoch+1` 并退役旧 Hub 签名子钥、finalize 后永久锁定）、老设备 Ed25519 免密挑战归队 `/api/auth/device-{challenge,verify}`、防脑裂自锁围栏 `/api/replica/fencing-check` 与两类离职轮换核销 `/api/replica/offboard/rotate`。
  - **R2（签名事件日志哈希链增量同步与离线 DAG 合并）**：实现 `SignedReplicaEvent`（外置 `hub_receipt` 保障离线子链补推零改写）、`hub_bridge` 硬作用域白名单、因果 Merkle-DAG 确定性全序合并与撤权优先隔离审计、手动文档 LCA 整行三方合并、并发乐观认领 `merge_note` 楼层收敛与 `#H-pending-*` 正式号别名映射；Hub 新增 `/api/replica/{handshake,events,events/push,blobs/fetch,blobs/upload,state-manifest}` 与零业务字段盲化 SSE 事件 `replica.stream_updated`；桌面端补齐 `Online/Degraded/Rebinding` 三态与 `pending_signed_outbox`。
  - **R3（多设备同步二期共用底座、容量修剪与整机销毁演练门禁）**：抽离 `ReplicaTransport` 与 `PersonalSyncEngine`，个人多设备二期复用同一加密 CAS 内核支持 Git 私有密文仓（兼容读取一期 `SYNC_FORMAT=1`）与 Hub 盲中继 `/api/replica/personal/{push,pull}`（Hub 与管理员零明文可见）；落地 1 GiB 软配额 / 85% 水位 / 180 天已淘汰中间修订修剪器；固化五幕「Hub 整机销毁实战演练」全自动门禁测试（AC-1～AC-7）并更新部署、迁移与同步活文档。
- 飞书群聊提单默认入池、卡片按钮闭环、免绑定止损权限与多维表全周期异步回写（F1–F4）：
  - **F1 群聊分流与引用鉴权**：团队群聊只 `@机器人` 一律默认无主入待认领池并写入项目飞书多维表，绝不自动启动任何成员本机 Agent（支持自然表达 `@机器人 #项目名 问题描述`，未写项目按群级绑定/提单人最近项目/唯一活跃绑表非默认项目解析，永不落 `#default`）；`@机器人 @某成员` 废除未绑定回落发消息人逻辑，已绑多维表项目走定向待接手卡片；收紧团队版与个人版卡片引用回复身份白名单（无关路人拦截、非执行人不可提权改代码，未绑定原提单人可引用补充）。
  - **F2 卡片按钮闭环与免绑止损**：新增 `S1`–`S7c` 全周期卡片（`feishu_capsule_cards` + 不透明令牌表 `feishu_capsule_card_tokens` + `card_revision` 本地事务 CAS <5ms 返回、并发抢单单胜者 + 败者自动刷卡）；原提单人即使未绑定 DevPulse 账号亦可凭飞书 `open_id` 点击 `[取消提单]` / `[停止 / 取消]`，并在 `capsule_events` 留痕真实飞书名（告别「已注销成员」）；超 20KB 分析报告自动将旧卡转为无按钮导航头并把按钮锚点迁移至末片新卡；个人版 `allow_others=true` 下原发起同事可点击停止但不可点执行。
  - **F3 多维表异步回写 Outbox 与桌面端反向联动**：新增 `bitable_writeback_outbox` 覆盖认领/释放/补充/完成/取消五阶段异步回写（指数退避、同阶段合并、防乒乓保护窗口、单选列同义词自适应与 400 自动剥离状态列重试，补充说明严格插在 `[DevPulse:…]` 幂等标记前）；新建团队飞书源绑定默认开启 `writeback_enabled=true`；新增 `POST /api/capsules/{id}/release` 与桌面端「释放回待认领池」按钮，桌面端认领/释放/完成/删除均通过 `card_revision` CAS 反向更新飞书群卡片；桌面端删除飞书源待认领项改为软取消（`status=cancelled` + 多维表作废回写），2 分钟轮询绝不僵尸复活。
  - **Hub 迁移顺序**：`devpulse-hub` schema 版本升至 v3（启动前自动备份 `hub.db.pre-v3-<ms>.bak` 并支持失败回滚），团队部署**先升级 Hub，再升级桌面端**。详见 [feishu-docs.md](feishu-docs.md)。
- 分功能提交纪律与按模块拆分提交：
  - 派活基础提示词（`prompts/base.md`）内置精简版分功能提交纪律（每完成一个功能点单独提交、写清 Conventional Commits 功能摘要、不攒大提交），总 token 仍控制在 ≤ 380 上限内。
  - 任务完成时自动检查工作区未提交改动：跨多模块（≥ 2 个模块）或业务文件数超阈值（> 8 个）时追加 `commit_split_hint` 并在任务页顶部提示拆分提交；一键提交弹窗支持按目录/模块预分组展示、按组勾选或切入「按模块分批提交」模式顺序提交，每批独立生成对应变更记录并在有剩余改动时支持继续提交下一批。
  - 单提交跨多模块在弹窗、后端一键提交与 `pre-commit` 钩子中统一只提示不阻断。
- 提单与协作胶囊风险止漏及四阶段瘦身（P0-P4）：
  - **两项风险止漏**：Runner 新增 `env_guard` 对 PDS 只读中继与 Grafana/Loki MCP 强制按提单/胶囊目标环境对齐，禁止无环境省略参数默认查询生产（`prod`）日志，`test` 等非生产单据查询 `prod` 日志拦截（0 次穿透）；Hub SSE 与 `/api/events` 对胶囊事件按当前项目成员实时过滤（撤权立即失效，实时与重连回填均 0 泄漏），禁止无项目全员广播且总线仅传事件类型、项目、短码与更新时间（不含正文、标题、回复或 Patch）。
  - **四阶段瘦身与兼容迁移**：`CapsuleContext` 容器内升级至 `version=2`（兼容 `schema_version`），默认改为有仓代码指针（仓/分支/完整 SHA/≤20 关键文件 + 截断标记）、环境部署证据与同源免仓运维摘要（未验证建议显式标注），不再默认附带 `recent_commits` 历史串、内联 `diff.summary` 或完整任务结果全文；写入端规范化至 ≤2 KiB 目标并输出明确 `trim_notices`，超硬限拒绝且不静默丢弃验收要点；列表分页精简，历史 v1 记录只做无损读取投影不改库（`?include_legacy=1` 脱敏展示未知扩展）。接收端 `prepare_restore_with_context` 核验远端归属防同名异仓、支持浅克隆按精确 SHA 补取、严禁分支漂移静默替换；`kb_mcp` 支持同次任务补读去重。新增默认关闭的项目开关 `allow_unpushed_patch` 与加密限时未推送 Patch 附件（`/api/capsules/{id}/patch`，≤64 KiB、≤24h 且不超胶囊有效期、双端密钥/忽略/二进制/生成物扫描、仅指定有仓接收人、接收端只读校验预览不自动应用不送模型、撤销/过期即清）。任务结果拆分短结论与原文，新增所有者按需分页接口 `GET /api/feishu/dispatches/{id}/result` 与本机 `task_read_result_page`。
- 多分支环境知识快照与基础底座（P0+P1）：
  - **P0 基础底座**：Hub 新增 SQLite 1 写 4 读连接池；`kb_env_blobs_v1` 升级前先 `wal_checkpoint(TRUNCATE)` + `VACUUM INTO '<db>.bak-kb-env-v1'` 一致性备份，显式关外键单事务将旧词条与全部 `hub_kb_revisions` 正文统一抽入 `hub_kb_blobs` 去重并核对行数与 `PRAGMA foreign_key_check`（绝不清零修订历史），配 30 天墓碑清理、单篇 20 版保留与 1 小时孤儿 Blob GC；`GET /api/kb/entries` 支持 `<= 200` 游标分页（默认不含正文）+ `POST /api/kb/blobs/batch`（`<= 50` 哈希 / `<= 4 MiB` + 成员权限隔离），拉取中断 0 误删本地既有镜像；新建 `devpulse-core::sanitize` 多行 PEM / 短密码 DSN & KV / JWT 专用脱敏管线；收紧 H4 隐私口径，未加入私有项目的团队管理员访问/删除其知识库与环境配置一律返回 `403`。
  - **P1 环境分支快照**：新增 `hub_project_env_branches` 与项目级映射管理接口（`GET/PUT /api/projects/{id}/envs`、`POST .../envs/guess`、`DELETE .../envs/{env_key}`），自动猜测分支仅落 `candidate` 候选、管理员确认后激活并原子迁入旧单快照；单分支或未启用映射保持单快照且隐藏切换器；启用映射后 `POST /api/kb/sync` 拒绝旧版无分支客户端（`426 Upgrade Required`）并以 `mapping_version + expected_head -> new_head` CAS 原子防倒退（`409` 冲突，时间戳仅作展示不死锁，非快进强推跳过并支持管理员 `force_reset`）；`env_key` 贯穿同环境清理、游标查询、`_shared` / `envs/<env_key>` 本地镜像、搜索、问答与缓存键；知识库页为多环境项目（含免仓库成员）提供环境切换器，「团队 → 项目」新增「环境分支」配置弹窗。
- 设置 →「关于」更新设置修正：更新源固定为 `Timonx-xx/devpulse`（仅只读展示，移除仓库输入框与保存/恢复默认按钮）；「接收预发布版本」默认关闭并将老配置中已开启的旧键重置为关闭，仅用户手动开启后生效；正式版通道优先读取 `/releases/latest` 元信息并保留 `releases/latest/download/latest.json` 直连兜底，确保正式版 Release（含带 `-v2-rust.<sha>` 后缀标签）默认可检出且不被误标为「预发布」。
- 设置 →「连接器」改造为自定义模式：移除 PDS / Grafana / Apifox 等预设卡片，改为空状态 +「添加连接器」入口；支持自定义 MCP 服务地址（HTTP）与本地命令（Stdio）、无鉴权 / 环境变量名 / 系统凭据库令牌及适用项目范围，添加保存后进入列表并支持编辑、启停、删除与测试连接；已有已配置的旧版 PDS / Grafana 自动迁移为自定义条目继续可用，未配置的旧预设不再显示；派活按需挂载与输出限流逻辑不变。
- 左栏任务列表可在「按状态」与「按项目」分组间切换：项目组显示任务数与运行中数，可折叠，本地与团队的同一项目归为一组并标注徽标，无项目任务归入「未关联项目」；分组方式与折叠状态会记住，个人与团队空间通用。
- 大知识库（700+ 篇）文档库与健康度新增前后端异步缓存、单次快速首屏与分批保鲜进度条（先展示已有数据，后台同步镜像与校验保鲜）；设置页 pre-commit 钩子列表复用统一项目去重逻辑并展示「本地 / 团队」徽标；设置页重开默认回到首项「外观与常规」。
- 个人空间补齐左栏「本机快照」入口与任务顶栏/菜单「快照」创建入口；创建胶囊预览正确识别已绑定团队仓库不再误报「本机未绑定该仓库」；输入框底栏右侧固定分组防发送按钮挤换行，并缓存预热 Agent 模型列表消除切换 Antigravity 时的「正在读取」闪烁。
- 同一项目的本地登记与团队项目自动归并，任务、飞书绑定与本机目录都会保留；各处项目选择器只显示一项，并标注「本地」「团队」。
- 团队项目卡片完整显示本地代码目录与仓库地址，点击即可复制；飞书文档页修复页签错位、筛选栏不对齐与窄窗口重叠。
- 飞书群提单与需求确认会保存写入进度，连接中断后可通过原请求找回多维表记录。详见[重试说明](feishu-docs.md)。
- 派活提示词增加输出纪律：结论先行，日志只贴关键行，Diff 先看 `--stat`，测试只报失败项，不复述大段代码。
- PDS 等连接器的 `tools/call` 成功结果默认限制约 2000 token；列表截断时注明总条数与缩小范围的方式，错误信息与 `tools/list` 不截断。见 [pds-mcp.md](pds-mcp.md)。
- 全 Rust 重写：core / runner / hub / Tauri 桌面壳 + React UI，v1 封存于 tag `v1-pds-final`。
- 单人派活闭环：codex app-server 多轮、纠偏、审批、步骤流、Diff 审阅、临时会话。
- 任务栏分桶、系统通知、概览页。
- 自托管团队中心：账号、邀请码、通讯录、#H 胶囊接力、团队任务动态。
- Git 面板：提交图、分支、合并（撤销点 + 合并前钩子）、fetch/pull/push。
- docs 强建议：项目百科、docs 骨架生成、内置 git/文档规范提示词。
- Windows NSIS 安装包（未签名）。
- GitHub 私有仓多设备异步同步：增量游标、确定性冲突合并、公开仓拦截，附配置教程。
- 桌面 UI 重做：深浅双主题（默认跟随系统，可在设置切换）、自绘图标；左栏 288 可拖可收、窄窗自动让位；悬浮输入框；全部页面统一视觉。
- 概览重做：实时（待处理可直接审批、链路拓扑、进行中与最近完成）、用量（任务、回合、时长、近一年热力图）、额度。
- 项目百科升级为项目知识库：全文检索、分类与标签、决策 / 架构 / 踩坑 / 契约模板、站内编辑、派活时附带相关条目、关联代码改动后标记待更新。约定见 [knowledge-base.md](knowledge-base.md)。
- 模型改为列表选择：从 codex 拉取可用模型与各自支持的推理强度，默认值以 codex 配置为准；新任务、会话与设置页共用，下一回合即生效。
- 任务与会话可带图片和文件附件：选择、拖放、粘贴，最多 10 个。
- 记录每回合 Token（输入、缓存、输出、推理），用量页可按任务或 Token 查看，并按模型汇总；本版本之前的回合没有记录。
- 额度页显示 codex 官方限额的已用比例、重置时间与套餐。
- 链路图重做：我 → 本机 codex → 项目为执行主线，团队中心与同步仓为状态支线；执行中有慢速流光沿连线滑过，请求确认、回合结束与同步完成时各有一次提示，遵循系统“减弱动态效果”。
- 代码与分支页重做：会话分支分组折叠并默认不进提交图，提交按日期分组，详情在侧栏查看；优化获取/拉取/推送等操作反馈（按钮内加载动画与「…中」提示、顶部操作状态条显示进行中步骤与用时、完成后展示具体更新提交/分支明细、失败归因与一键重试，切页后状态保留）。
- 设置页重做：按外观、执行引擎、规范与知识库、项目、多设备同步、关于分类。
- 协作胶囊升级为左栏一级入口「协作胶囊」（任务页顶栏亦提供「胶囊」直达按钮），支持单人零中心模式本机快照（`#L-xx`）与团队中心模式（`#H-xx`）双态使用：自动采集项目、分支、最近提交、改动文件清单与限长 Diff 摘要（自动跳过 `.env`/私钥/凭据文件）及任务上下文，卡片化展示，并支持一键基于隔离工作区恢复现场继续派活与复制结构化 Markdown。
- 飞书文档绑定（个人版先行、团队版预留）：设置页支持填写飞书自建应用 App ID/Secret（独立 Encrypt-then-MAC 加密存储，不落 SQLite 与明文日志）与本地 OAuth 身份绑定；侧栏新增「飞书文档」页支持按项目绑定多维表（自动枚举全部子表并可切换/聚合、条目按子表分组）/云文档/电子表格/知识库链接、本地定时轮询感知评论/`@提及`（自动解析 `ou_` 为真实人名并按绑定 `open_id` 精准筛选 `@我`）与条目变更、条目卡片展示所属子表/状态/跟进人并一键带完整上下文转 DevPulse 任务、自动同步正文进项目知识库 `docs/feishu/`；Hub 预留中心事件回调（含挑战与验签幂等）与成员 OAuth 绑定接口。指南见 [feishu-docs.md](feishu-docs.md)。
- 任务栏条目显示处理 agent（按实际执行引擎与模型）；悬停或 Tab 聚焦时出现任务卡片：标题、状态、项目、agent 与模型、分支、相对基线的改动统计、最近提交。在其他设备上执行的任务不显示改动与提交。
- 知识库多目录索引、`.ai`/`docs` 骨架开关与数据目录可配置迁移：自动发现项目根 `docs/` 与根/子项目 `.ai/`，实行分层派活权重（`AGENT_RULES`/`sop` 高权重注入、变更流水降权、历史快照只检索）；支持设置开关控制新项目/无目录时自动补齐 `.ai`（规则入口+SOP 模板）与 `docs` 骨架；设置页新增「数据目录」支持自定义保存位置、Windows C 盘提示、SQLite `VACUUM INTO` 一致迁移、库内路径改写、`git worktree repair` 与热切换。
- 知识库列表与分栏优化：分类「契约」改名「接口」；筛选分为类型页签与可多选的属性开关（派活必读 / 需复核 / 仅供检索）两层；显示名统一为规范 / 操作规程 / 接口 / 参考文档 / 故障复盘，数据键不变；列表可按分类 / 目录 / 接口模块分组并折叠，状态按项目记住；接口条目显示方法色标、名称、完整路径与所属模块；条目列表与问答面板可拖拽调宽，双击恢复默认。
- Hub Docker 部署与团队页重做：新增多阶段 `Dockerfile`、`docker-compose.yml`（7878 端口、`/data` 命名卷、`--healthcheck` 与 `SIGTERM` 优雅退出）及教程 [hub-deploy.md](hub-deploy.md)；Hub 补齐成员永久注销（`DELETE /api/members/{id}`）与邀请码作废（`DELETE /api/invites/{code}` / `POST /api/invites/{code}/revoke`、`invites.revoked_at` 兼容迁移与完整状态列表）；桌面端「团队」页重做信息架构（顶部讲清三种用法：单人不用连 / 加入已有团队 / 自己部署中心，部署 3 步指引含 Docker/裸机/源码一键复制命令与内嵌初始化管理员），已连接态提供独立「邀请码」管理区（按角色/次数/有效期生成、状态筛选、一键复制给同事的邀请文案与随时作废）及通讯录成员注销/角色/停用/强制下线管理，全量大白话文案并适配深浅双主题。
- 设置页「PDS MCP」改为「连接器」列表，PDS 为首个连接器；团队管理顶栏只留 项目 / 通讯录 / 邀请码 / 飞书 / 动态 页签与连接状态，连接其他团队、断开、退出、关闭收进右上角菜单。
- PDS MCP 可选只读数据源插件：PDS 降级为可选 MCP 插件且不参与登录鉴权，做成默认关闭开关；开启后仅需填写 PDS 地址、环境变量名（令牌统一走系统环境变量不落盘，附一键打开系统环境变量设置与变量名/值/命令复制助手）并选择启用项目，派活时仅对已启用项目按线程注入 `config.mcp_servers.pds`（只读优先自动过滤写工具），未启用项目与临时会话零注入。契约见 [pds-mcp.md](pds-mcp.md)。
- App 内更新：启动时自动检查 GitHub Release（仓库地址可配置，默认 `Timonx-xx/devpulse`，支持预发布开关），发现新版顶部横幅提示并支持查看更新说明、一键流式下载、SHA-256 校验与启动安装/替换更新；「设置 → 关于」展示当前版本（含构建提交/标签）、更新状态、检查更新按钮与更新源配置。
- 团队版飞书 Hub 在线配置：移除 Hub 飞书环境变量依赖，新增管理员接口 `GET/PUT/DELETE /api/feishu/config`，将 App ID 及 Encrypt-then-MAC 加密后的 App Secret / Verification Token / Encrypt Key 安全存入 Hub 数据库 `feishu_config`（主密钥落 `.hub-secret.key` 0600，绝不回显明文、实时生效）；桌面端在「团队 → 飞书配置」与「设置 → 飞书文档」提供管理员配置表单、单项清除/清空及一键复制事件订阅回调地址与 OAuth 重定向地址。
- 多 Agent 支持（参考 Hermesh 21 内置 + 原生 Codex/Claude/Grok + 统一 ACP 驱动）：新增 `devpulse-runner::agents`（含 `codex`、`claude`、`antigravity`、`gemini`、`grok`、`opencode`、`cursor`、`copilot`、`goose`、`cline`、`kilo`、`amp`、`kiro`、`qwen`、`kimi`、`deepseek`、`droid`、`auggie`、`codebuddy`、`junie`、`aider` 共 21 个内置 Agent 及自定义 ACP/CLI 扩展）；增强登录 Shell PATH 与常见安装目录并发扫描发现、单 Agent 连通探测与模型目录动态拉取（支持 Codex `model/list`、ACP `availableModels`/`configOptions` 与 `grok models`）；设置页「执行引擎」支持扫描发现、一键启用/配置多个 Agent 与添加自定义 Agent；新任务页与会话页均支持自由切换 Agent 与模型（会话内切换保留同一工作区新建 Agent 会话）。
- Agent 版本管理与一键升级：新增 `devpulse-runner::agents::version` 与 Tauri 命令 `agents_check_versions` / `agent_upgrade`；设置页「Agent」自动展示各已安装 Agent 的本机版本、上游最新版本（覆盖 npm Registry、Anthropic 官方发布、GitHub Releases、PyPI 与 Homebrew）、是否有更新状态及来源链接，并按本机实际安装方式支持安全一键升级（升级前校验活跃回合与并发锁、停止空闲常驻进程，升级后自动重扫版本并可展开查看日志）。
- 飞书派活（扫码建应用 + 长连接收事件 + 卡片回消息）：新增共享协议 crate `devpulse-feishu`，实现飞书设备流扫码一步创建自建应用（最小权限 `addons` gzip+base64url 打包、本地离线 SVG 二维码、飞书/Lark 自动跟随）、纯 Rust `pbbp2.Frame` Protobuf 编解码与 WebSocket 长连接（心跳动态调参、分片重组、`biz_rt` 回执与卡片回调 toast）、卡片 JSON 2.0（`update_multi: true`、20KB 代码块围栏安全分片）与 IM API 错误码分流；个人版支持本机直连长连接、手动 6 位 `pair` 认领码、群聊 `@机器人`/引用回复与单聊派活（`#项目名`、`/new`、`/stop`、`/projects`、`/tasks`）、`GLANCE`（👀）受理与原位审批卡片；团队版由 `devpulse-hub` 维护中心长连接（管理员扫码建应用或开关启用，免公网回调 URL），按 `feishu_member_bindings` 路由到成员在线桌面端本地原子领取执行并回传结果/审批卡片，严守代码不离机红线。指南见 [feishu-docs.md](feishu-docs.md)。
- 非开发免仓库绑项目（拆开团队项目与本地检出）：新增 `WorkspaceMode::EmptyDir` 与 `Store::unbind_project_checkout` / `unbind_project_path`，团队空间项目不再强制要求本地 Git 仓库；加入团队后可直接选用中心团队项目发起任务/提单（Hub `POST /api/capsules` 新增直投项目待认领池 `to_user: null`）、看待认领池、查共享知识库与飞书文档；本地代码目录绑定下沉为「高级：开发人员可选」项并支持随时解绑；免仓库模式下任务在 `<data_dir>/workspaces/<task_id>` 本地空工作区运行、附件直接存放在空工作区 `attachments/` 内，Agent 依托团队共享知识库（`@team`/`@hub`）、项目飞书镜像（`<data_dir>/project-kb/<project_id>`）与项目级 Apifox 摘要完成粗定位与分析，全面优化新任务、团队、协作胶囊、共享知识库、飞书、代码与分支及设置页文案。
- 会话自动归档与工作区安全释放/恢复：新增 `devpulse-runner::auto_archive` 与桌面端低频巡检循环，完成/闲置满设定天数（默认 7 天，可在「设置 → 外观与常规」开关并调整 1～365 天）且工作区干净的本地会话自动归档并释放隔离 `worktree`，Git 分支完整保留并在取消归档或继续派活时自动重建恢复；有未提交改动（含未跟踪文件或进行中的合并/变基）、运行中（含等待审批）、已置顶或处于游离 HEAD 的会话永不自动归档；设置页实时展示归档前列表（待归档、即将到期、受保护及原因），支持单条置顶保护与手动立即归档。
- 项目历史按端时间线与演进记录总结：新增 `devpulse-runner::history`、`knowledge::write_generated_doc`、`KbQaService::start_custom` 与桌面端「项目知识库 → 项目历史」视图；支持顶层与子项目目录（如 `code/frontend-user`、`code/frontend-admin`、`backend`）多端自动探测与本机手动端/路径映射、按最长改动路径前缀归端与跨端多端共显、版本标签/里程碑/普通提交分级、按月/按天分组与大仓库增量分页读取，以及一键复用本机只读 Agent（或免 Agent 直接生成）将演进记录写入知识库「参考文档（`guide`）」分类。
- 飞书绑定引导补全：个人版与团队版飞书绑定页共用 `FeishuBindGuide`，绑定完成后展示明确三步下一步清单（① 前往开放平台将可用范围改为全部成员/指定部门并发布版本，附按 `app_id` 生成的飞书/Lark 直达链接与复制按钮；② 把机器人拉入群；③ 群里 `@机器人` 测试），同步更新扫码首条欢迎卡片；`devpulse-feishu` 识别拉群/发消息/可用范围受限错误码（含 `230002`、`230006`、`230013`、`230027`、`230028`、`232025`、`99991672` 等）并在 `BotStatusSnapshot` 记录 `last_send_error`，失败时直指疑似可用范围未开放并给开放平台直达链接。
- 项目历史修复与增强：修复共享知识库/团队项目点击「查看 Diff」报「未知仓库目标」问题（统一按 `project:<id>` 并兼容本地/团队项目 ID 与 `hub_project_id` 解析绑定的本地 Git 代码目录，未绑定/目录缺失/非 Git 仓库/缺提交时均给出明确可操作提示）；补全提交人邮箱展示（悬停显示邮箱、展开区完整显示与一键按人筛选）及分支级提交人筛选下拉；为「跨端重要特性」等全部里程碑/版本标签新增悬停判定依据说明（含具体命中的类型/端/文件数等），并在「端映射」旁提供「判定规则」弹窗查看全部 7 条判定标准。
- 知识库健康度看板与文案修正：新增 `devpulse-runner::kb_health` 与「项目知识库 → 健康度」视图，展示分类数量、需复核占比、无文档模块、引用排行与超长文档预警，只统计文档；协作胶囊「认领并派活」改名「认领并让 Agent 开工」；Agent 页的 CLI 路径不再显示 Windows `\\?\` 前缀。
- 连接器新增 Grafana / Loki 只读日志：设置 →「连接器」新增 Grafana / Loki 卡片（默认关闭），地址与只读令牌统一存于操作系统凭据库（macOS 系统钥匙串 / Windows 凭据管理器 / Linux 系统密钥环，绝不落明文、不降级明文文件、不写入 SQLite），支持测试连接自动枚举 Loki 数据源（兼容只读 Viewer 令牌 403 回退 `/api/frontend/settings`）与选择数据源；派活时按 L2 按需检索口径向 Codex / ACP / Claude 挂载本机回环只读 MCP（`loki_list_labels` / `loki_label_values` / `loki_query_logs`），严格限条数、时间窗与 Token 预算，绝不预塞日志到上下文。契约见 [grafana-loki.md](grafana-loki.md)。
- 一键提交流程与双轨 Git `pre-commit` 钩子：新增 `devpulse-runner::commit_flow`、`hooks`、轻量 CLI `devpulse-hook`（及桌面端 `--git-hook` 回退）与 `CommitDialog` / `PushConfirmDialog`。支持从任务改动面板（含 worktree 与 direct in-place）与「代码与分支」一键提交，提交与推送严格分离：提交前展示改动清单、diff 统计与单文件 diff，默认排除 `.env`/私钥/凭据类敏感文件并醒目告警（同时自动移出误暂存的敏感文件），基于端映射、任务标题与 diff 摘要自动生成 Conventional Commits 提交信息（允许人工修改），并按端归档变更记录至 `.ai/changes/<end>/YYYY-MM.md`（或子项目 `<end>/.ai/changes/YYYY-MM.md`，跨端归档至 `cross-end`，无目录则自动按知识库骨架创建）随同一次提交入库并触发知识库索引刷新；提交后独立「推送」按钮推送前确认远端与分支并硬禁止 force push。双轨钩子支持一键安装 `.githooks/pre-commit` + `core.hooksPath`（不覆盖已有钩子，自动链式调用 `.githooks/pre-commit.user`、原 `core.hooksPath` 或 `.git/hooks/*` 并透传其他钩子，严格 LF + POSIX `sh` 兼容 Windows Git Bash），CLI/IDE/Agent 任意入口提交均共用同一生成/去重与琐碎提交跳过逻辑（合并/变基/回滚、纯格式/空白、仅记录/锁文件自动跳过），生成失败仅报警不阻断提交；Hub `team_meta` 新增 `require_commit_hook` 团队强制策略（`GET/PUT /api/team`），管理员设强制后成员不可关闭，个人项目可在「设置 → 规范与知识库」自由开关并查看状态。
- 需求流程①拆解分发闭环：支持本地文件（`.md/.txt/.docx/.html/.json/.yaml/.csv`）与飞书文档导入到本机内存，复用本机只读 Agent（Codex / Claude Code / OpenCode / Gemini CLI）或免 Agent 快速结构拆解为带编号、标题、验收标准、原文溯源与建议端/模块的标准条目（拆解全程在本机执行，原文与代码不上传 Hub）；提供「人工确认闸」支持逐条编辑、增删、重排与多选合并（未确认绝不落库、不写多维表、不分发胶囊）；确认后可选写入飞书多维表并原子映射为 Hub 定向胶囊或项目待认领池（个人模式落本机 SQLite 迁移 0009 并支持个人多维表写入与一键转任务），认领/接手/完成自动双向回写飞书状态（处理中 / 待验收）并支持手动重试回写；桌面端在「飞书文档」、「团队 → 项目」与「项目知识库」均提供入口并实时展示 5 步流程与已分发批次状态。
- 胶囊接力节流与按需分页增量 Diff（TS-06）：`capsule::build_restore_prompt` 在精确命中提交且发送端无未提交改动时不再预塞内联 Diff 正文，仅附结构化摘要与改动文件清单，并在发送端含未提交改动或未命中提交时保留限长 Diff 摘要；新增 `capsule::read_incremental_diff` 与 `devpulse_kb` 只读 MCP 工具 `read_incremental_diff`（支持 `stat_only`、提交区间 `base_ref..head_ref` 与工作区对比，按行数/字符/Token 三重硬限分页并跳过敏感文件与路径穿越）。
- 需求流程②（偏离检测完整闭环）：新增 `devpulse-core::drift` + 迁移 `0010`（`task_requirement_links`、`task_drift_reports`）、`devpulse-runner::drift`、`devpulse-hub` 项目级 `drift_policy`（仅管理员可设强制阻断）及桌面端完整 UI；支持任务关联需求条目、验收标准、允许/禁止路径与基线文档 SHA-256 哈希（无缝直连需求流程①已确认拆解条目、项目知识库需求拆解文档、飞书需求或手动填写）；提交前与合并前执行三大确定性检查（需求单号、改动路径越界、基线哈希变化）+ 复用只读多 Agent 沙箱的 AI Diff 审计（逐条输出符合/偏离/无法判断与代码证据）；偏离时引导走需求变更流程生成 `docs/changes/cr-drift-*.md` 草稿更新基线，默认需勾选确认不静默放行也不硬阻断，管理员设强制时前后端双门禁阻断；报告同步沉淀至任务界面步骤流与知识库演进记录 `docs/guides/evolution-drift.md`。
