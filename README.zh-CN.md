<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="apps/desktop/src/brand/dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="apps/desktop/src/brand/light.svg">
  <img alt="DevPulse" src="apps/desktop/src/brand/light.svg" width="76" height="76">
</picture>

# DevPulse

**面向研发团队与个人开发者的桌面 AI 派活工作台**

[English](README.md) · **简体中文**

</div>

---

## 项目定位

**DevPulse**（`v2-rust`）是一套基于 **全 Rust 核心 + Tauri 2 + React + SQLite** 构建的桌面 AI 研发派活工作台，专门服务于**没有内部 Bot 基建、不想维护大模型中转网关，但需要多线程派活、代码审阅与跨人现场接力**的研发团队与个人开发者：

- **单人零中心，装上即用**：本地 SQLite（WAL）即是全部存储。直接复用本机已登录的官方 `codex` CLI（通过 `codex app-server` stdio JSON-RPC 通信），DevPulse 不读取、不转存、不代理任何模型凭据与个人订阅。
- **团队自托管 Hub（按需启用）**：单个轻量 Rust 二进制（`devpulse-hub`），提供团队账号、邀请码准入、通讯录在线状态、`#H-xx` 协作胶囊接力与成员任务动态。
- **同步状态、执行驻留、不搬资产**：AI 会话始终在代码所在的本机执行；无论是连接团队 Hub 还是开启个人多设备同步，源代码、提示词、对话正文、Diff 与本机路径一律不出本机。
- **研发侧零侵入**：照常使用你顺手的命令行、IDE 或第三方 Git 客户端。不强制分支命名，不做员工监控，也不做拟人化 AI 管家。

> **关于 v1 版本**：旧版 v1（Go 后端 + 企业内网 PDS 对接）已完整封存于 tag `v1-pds-final` / 分支 `archive/v1-pds`（详见 [`SEALED-V1.md`](SEALED-V1.md)）。当前 `v2-rust` 为从零重写的全 Rust 架构。

---

## 核心功能

### 1. 单人 AI 派活与审阅闭环
- **三种工作区模式**：支持**隔离 Git Worktree**（自动创建 `devpulse/<短ID>` 分支，不污染主工作区）、**原地修改当前目录**，以及**临时会话**（支持 Diff 预览，空闲后可一键转正为独立持久化任务并保留 Git 基线）。
- **多轮与运行中纠偏**：发起任务、多轮追问、**运行中实时追加纠偏**（`turn/steer`）、随时中止、开启新上下文续跑，应用重启后自动收敛状态并支持线程续接。
- **结构化步骤流**：支持 Markdown 回复、思考摘要、命令执行与文件改动折叠组、计划清单、图片与文件附件（选择、拖放或粘贴，单次最多 10 个），以及从本机 `codex` 动态拉取模型与推理强度。
- **权限档位与内联审批**：内置 `受控（Supervised）`、`自动（Auto，默认工作区可写 + 按需审批）`、`完全放行（Full Access）` 三档；高风险命令或越界写入触发审批卡，支持允许一次、本会话允许或拒绝。
- **分桶任务栏与全局概览**：左栏按 `置顶 / 待处理 / 进行中 / 已结束 / 已归档` 分桶，显示处理 Agent 标识，悬停弹出分支、改动统计与最近提交卡片，窗口失焦时发送系统通知；概览页汇总待审批项、实时执行链路拓扑图、近一年任务/Token 热力图与官方 Codex 只读额度窗口。

### 2. 自托管团队中心（`devpulse-hub`）
- **单二进制 + SQLite WAL**：零外部数据库依赖，一条命令或一个容器即可跑起整个团队中心。
- **首管理员锁定与邀请码准入**：首位成员在桌面端执行「初始化中心」后自动成为管理员并锁定公开初始化接口；其余成员统一凭邀请码加入（支持限定角色、可用次数、有效期与随时作废）。
- **桌面端直接管理成员**：在「团队 → 通讯录 / 邀请码」直接查看在线状态、调整成员角色（管理员 / 普通成员）、停用或恢复账号、吊销设备令牌（`dph_*` SHA-256 哈希落库、Argon2 密码哈希、30 天有效期与连续失败限流），并同步团队任务动态摘要。

### 3. 协作胶囊（`#L-xx` 本机快照 / `#H-xx` 团队接力）
- **单人/团队双态可用**：左栏一级入口「协作胶囊」（任务页顶栏亦可一键发起），单人模式支持保存 `#L-xx` 本机现场快照，连接 Hub 后支持向指定队友投递 `#H-xx` 协作胶囊（仅收发双方可见，支持 `待接收 → 处理中 → 已完成 / 已退回` 状态流转与回复）。
- **自动打包结构化现场**：自动采集归一化远端地址、当前分支、`HEAD` 提交、最近提交记录、改动文件清单与限长 Diff 摘要，并**自动跳过敏感文件内容**（`.env`、私钥、凭据文件仅标记跳过，不读正文）。
- **一键恢复隔离工作区**：接收方跨 SSH/HTTPS 自动匹配本地仓库，基于胶囊基线一键建好隔离 Worktree 继续派活，不改动主检出分支；也可一键复制结构化 Markdown 发到群聊或单据。

### 4. 飞书文档绑定（个人版先行 · 团队版预留）
- **独立加密凭据保险箱**：接入飞书开放平台企业自建应用的**纯只读权限**（云文档、多维表、电子表格、云空间评论、知识库与本人基础身份）。`App Secret` 与 OAuth 令牌采用 Encrypt-then-MAC 独立加密存于 `.feishu-vault.enc`（Unix `0600`），绝不写入 SQLite、明文日志或同步仓。
- **多维表全子表枚举与 `@我` 识别**：通过本机回环端口（默认 `127.0.0.1:17879`）完成 OAuth 绑定，按项目绑定多维表（自动枚举全部子表，支持聚合或单子表切换）、云文档、电子表格或知识库链接；本地定时轮询感知评论、富文本 `@提及`（自动将 `ou_*` 解析为真实人名并精准筛选 `@我`）与记录变更。
- **一键带上下文转任务 & 同步知识库**：点击任意 Bug、需求或评论卡片即可携带所属子表、状态、优先级、跟进人与原文链接一键转成派活任务；勾选同步后自动将文档正文落入 `docs/feishu/*.md`。`devpulse-hub` 已同步预留 `/api/feishu/*` 成员绑定与签名事件回调接口。详见 [`docs/feishu-docs.md`](docs/feishu-docs.md)。

### 5. 随仓演进的项目知识库
- **Git 仓库即唯一事实源**：直接读写项目仓库内的 `docs/`（以及 `.ai/` 等子目录）Markdown 文档，随代码一起提交与 Code Review，不引入黑盒外置向量库。
- **四类模板与代码保鲜检测**：支持全文检索、标签过滤、站内编辑与 `决策 / 架构 / 故障复盘 / 接口` 四类模板；通过文件头 `covers`（或正文反引号路径）追踪关联代码，代码变更而文档未更新时自动标记「需复核」，并在合并分支前提醒。
- **派活自动按需注入**：发起任务或追问时按词项相关度自动挑选最多 4 篇相关文档附带给 AI（规范与操作规程为派活必读，变更日志降权，历史归档仅供检索不注入）。详见 [`docs/knowledge-base.md`](docs/knowledge-base.md)。

### 6. 可视化 Git 与合并前规范门禁
- **清爽的提交图与分支管理**：按日期分组展示提交图（默认折叠隐藏 `devpulse/*` 会话分支）、按前缀分组展示分支树与领先/落后计数；获取（Fetch）、拉取（Pull）、推送（Push）带顶部实时步骤耗时条、更新明细与失败一键重试。
- **安全撤销点**：合并、拉取与删除分支前自动打下 `refs/devpulse/undo/*` 与 `refs/devpulse/restore/*` 引用，误操作可安全回退。
- **合并前门禁钩子**：将任务分支合入主检出前自动执行预检——校验 Conventional Commits、拦截疑似硬编码密钥、提醒未同步的 `covers` 文档，并支持项目自定义 `.devpulse/hooks/pre-merge*` 脚本。

---

## 界面预览（截图占位）

> 深浅双主题真实运行截图预留于 `docs/screenshots/` 目录；补充截图文件后取消下方单元格内的 `<img>` 注释即可直接渲染。

| 派活会话与结构化步骤流 | 全局概览、执行链路图与额度 |
| --- | --- |
| _截图占位：`docs/screenshots/01-task-dispatch.png`_<br>多轮 `codex` 步骤流、运行中纠偏、命令/文件内联审批卡与基线 Diff 审阅面板。<!-- <img src="docs/screenshots/01-task-dispatch.png" alt="派活会话与结构化步骤流"> --> | _截图占位：`docs/screenshots/02-overview-topology.png`_<br>「我 → 本机 codex → 项目」流光链路图、待审批聚合、近一年 Token 热力图与官方额度窗口。<!-- <img src="docs/screenshots/02-overview-topology.png" alt="全局概览、执行链路图与额度"> --> |

| `#H-xx` / `#L-xx` 协作胶囊 | 飞书文档绑定与一键转任务 |
| --- | --- |
| _截图占位：`docs/screenshots/03-handoff-capsules.png`_<br>分支/提交/改动文件结构化现场卡片、敏感文件自动跳过提示与一键恢复隔离 Worktree。<!-- <img src="docs/screenshots/03-handoff-capsules.png" alt="协作胶囊"> --> | _截图占位：`docs/screenshots/04-feishu-docs.png`_<br>多维表子表聚合与切换、`@我` 精准筛选、同步 `docs/feishu/` 与卡片一键带上下文转任务。<!-- <img src="docs/screenshots/04-feishu-docs.png" alt="飞书文档绑定"> --> |

| 项目知识库与保鲜追踪 | 代码与分支 Git 面板 |
| --- | --- |
| _截图占位：`docs/screenshots/05-knowledge-base.png`_<br>随仓 `docs/` 全文检索、决策/架构/故障复盘/接口四类模板与 `covers` 代码保鲜状态标记。<!-- <img src="docs/screenshots/05-knowledge-base.png" alt="项目知识库"> --> | _截图占位：`docs/screenshots/06-git-branches.png`_<br>日期分组提交图、分支前缀折叠、合并前钩子检查、撤销恢复点与拉取/推送进度明细。<!-- <img src="docs/screenshots/06-git-branches.png" alt="代码与分支 Git 面板"> --> |

---

## 安装与运行

### 前置依赖

运行 DevPulse 桌面端的电脑需预先准备好：

1. **Git**：已安装并在系统 `PATH` 中可用。
2. **官方 OpenAI Codex CLI**：已安装并完成本机登录：
   ```bash
   npm install -g @openai/codex
   codex login
   ```
   *（DevPulse 会自动从登录 Shell / Windows 注册表 `PATH` 及 npm 平台二进制目录定位 `codex`，也可通过环境变量 `DEVPULSE_CODEX_BIN` 显式指定。）*

### 方式一：下载安装包（macOS & Windows）

第一次安装按 [首装引导](docs/getting-started.md) 做即可（含 Windows SmartScreen 放行、选择 ChatGPT / Gemini / Grok / OpenCode、邀请码加入团队、飞书扫码与可用范围发布）。

前往 [**GitHub Releases**](https://github.com/Timonx-xx/devpulse/releases) 下载对应平台安装包：

- **macOS**：`DevPulse_<版本>_aarch64.dmg`（Apple Silicon）或 `DevPulse_<版本>_x64.dmg`（Intel）。
- **Windows**：`DevPulse_<版本>_x64-setup.exe`（当前用户级 NSIS 安装包，无需管理员权限；缺少 WebView2 时会自动联网引导安装）。
  - *说明*：当前 Windows 安装包暂未购买代码签名证书，首次运行若弹出 Windows SmartScreen 提示「已保护你的电脑」，点击 **更多信息 → 仍要运行** 即可。

安装完成后，可在应用内 **设置 → 关于** 检查新版本并自动校验 SHA-256 下载更新。

### 方式二：从源码构建运行

环境要求：
- **Rust 1.95+**（Edition 2024）
- **Node.js 20+** 与 **pnpm**
- 对应平台的 [Tauri v2 系统构建依赖](https://v2.tauri.app/start/prerequisites/)（macOS 需 Xcode Command Line Tools；Windows 需 MSVC Build Tools 与 WebView2）

```bash
git clone -b v2-rust https://github.com/Timonx-xx/devpulse.git
cd devpulse

# 运行全工作区测试
cargo test --workspace

# 启动桌面工作台开发模式
cd apps/desktop
pnpm install
pnpm tauri dev
```

如需打包 macOS `.app`/`.dmg` 或在 macOS 上通过 `cargo-xwin` 交叉编译 Windows NSIS 安装包，详见 [`docs/build-and-release.md`](docs/build-and-release.md)。

---

## 部署团队中心 Hub（Docker）

`devpulse-hub` 为可选组件。当团队需要统一账号、邀请码、`#H-xx` 协作胶囊接力与成员任务动态时，可在内网主机或云服务器上用 Docker 一键部署。

> **数据边界**：Hub 仅在 `/data/hub.db`（SQLite WAL）保存账号、邀请码、协作胶囊与任务状态摘要，不存储代码、不存储会话正文、不代理任何个人模型订阅。

### 1. 使用 Docker Compose 快速启动（推荐）

在仓库根目录（`v2-rust` 分支）执行：

```bash
docker compose up -d --build
```

验证服务健康状态：

```bash
docker compose ps
curl -s http://127.0.0.1:7878/api/health
# 首次部署返回示例：
# {"initialized":false,"ok":true,"service":"devpulse-hub","version":"0.1.0"}
```

默认配置说明：
- 容器内监听 `0.0.0.0:7878` 并映射到宿主机 `7878` 端口（可通过 `DEVPULSE_HUB_PORT=17878 docker compose up -d` 调整对外端口）。
- 容器以非 root 用户 `devpulse`（`UID/GID 10001`）运行，默认使用命名卷 `devpulse-hub-data:/data` 持久化 SQLite 数据库。
  - 若改为挂载宿主机目录（如 `./hub-data:/data`），请先赋权给 UID `10001`：
    ```bash
    mkdir -p ./hub-data && sudo chown -R 10001:10001 ./hub-data
    ```
- 团队版飞书配置（App ID / App Secret / Verification Token / Encrypt Key）由管理员在 DevPulse 客户端 **「团队 → 飞书配置」** 或 **「设置 → 飞书文档」** 在线填写，Hub 以 Encrypt-then-MAC 加密存入 `/data/hub.db`（主密钥位于 `/data/.hub-secret.key`，`0600` 权限），不再依赖环境变量，页面直接提供可复制的飞书开放平台回调地址。

### 2. 单容器 `docker build` & `docker run`

```bash
docker build -t devpulse-hub:local .

docker run -d \
  --name devpulse-hub \
  --restart unless-stopped \
  -p 7878:7878 \
  -v devpulse-hub-data:/data \
  devpulse-hub:local
```

*（无 Docker 环境也可直接原生编译运行：`cargo run --release -p devpulse-hub -- --listen 0.0.0.0:7878 --data ./hub-data`。）*

### 3. HTTPS 反向代理与首次管理员初始化

- **网络接入**：局域网内可直接连接 `http://<服务器IP>:7878`；跨公网部署建议将容器端口仅绑定本机（`127.0.0.1:7878:7878`），前置 Caddy 或 Nginx 提供 HTTPS。
- **创建首个管理员**：
  1. 打开 DevPulse 桌面端 → 左侧 **团队** → **初始化中心**。
  2. 填写团队中心地址（如 `https://hub.example.com`）、用户名、显示名与密码（至少 6 位），点击 **连接**。
  3. 首位初始化用户自动获得 **管理员** 角色，同时 `/api/setup` 自动锁定。
  4. 管理员在 **团队 → 邀请码**（或通讯录）生成邀请码发给同事，同事在 **团队 → 邀请码加入** 填入即可完成注册。

---

## 个人多设备同步（基于 GitHub 私有仓）

一个人同时使用多台电脑（例如公司 Windows 主机 + 家里 Mac）时，可以用一个专用的 **GitHub 私有仓库**充当异步状态信箱——无需额外部署服务器，两台设备也不必同时在线。

### 同步边界（结构化白名单）

同步导出采用严格的**结构化字段白名单**，而非对自由文本做正则脱敏：

| 会跨设备同步 | 绝不出本机（仅留本地） |
| --- | --- |
| 项目名、仓库归一化地址的单向 UUIDv5（`repo_key`） | 仓库真实地址、本机目录路径 |
| 任务状态、置顶、归档与最近活跃时间 | 任务标题 |
| 会话状态、执行设备名、`devpulse/*` 自动分支名 | 自定义分支名、引擎线程 ID、基线提交 |
| 回合序号、状态、失败分类与起止时间 | 提示词、AI 回复、步骤明细、附件、Diff、源代码 |
| 你填写的设备显示名称 | 临时会话的一切数据 |

### 三步启用

1. **创建专用 GitHub 私有空仓库**（例如 `devpulse-sync`，**Visibility 必须选 Private**，不勾选 README，不要与代码仓混用）。
   - *公开仓防呆拦截*：DevPulse 在启用和每次推送前都会匿名探测该仓库，一旦发现可匿名读取（公开仓）将直接拒绝同步。
2. **让每台设备的系统 `git` 能免交互访问该仓库**（DevPulse 只调用系统 `git`，不保存任何 Git 账号凭据）：
   - **SSH**：配置本机公钥到 GitHub，有口令的私钥先加入 `ssh-agent`（地址形如 `git@github.com:<owner>/devpulse-sync.git`）；或
   - **HTTPS**：执行 `gh auth login && gh auth setup-git` 或通过系统 Git Credential Manager 登录（地址形如 `https://github.com/<owner>/devpulse-sync.git`，严禁将 Token 拼进 URL）。
   - 终端验证无报错即可：`git ls-remote git@github.com:<owner>/devpulse-sync.git`
3. **在每台设备的 DevPulse 中开启**：
   - 打开 **设置 → 多设备同步（GitHub 私有仓）**，填入私有仓地址与本机名称（如 `公司台式机`、`家里 Mac`），点击 **启用同步**。
   - 应用运行期间默认每 2 分钟自动同步一次（也可随时点 **立即同步**）。每台设备只写 `devices/<设备ID>/` 下的自有追加日志，Git 层零合并冲突，状态按确定性序自动收敛。

冲突决胜规则与设备恢复步骤详见 [`docs/github-sync.md`](docs/github-sync.md)。

---

## 代码结构与文档导航

```text
.
├── crates/
│   ├── devpulse-core/     # 领域模型（空间/项目/任务/会话/回合/条目）、UUIDv7、SQLite WAL 与变更日志游标
│   ├── devpulse-runner/   # Codex app-server 派活引擎、Git 工作树与钩子、知识库检索、飞书直连与私有仓同步
│   └── devpulse-hub/      # 自托管团队中心（Axum + SQLite WAL、Argon2、邀请码、#H-xx 胶囊与事件轮询）
├── apps/
│   └── desktop/           # Tauri 2 桌面壳（src-tauri）+ React 19 / TypeScript 工作台界面（src）
└── docs/                  # 项目说明、构建发布与专项配置指南
```

### 进阶文档

- [`docs/getting-started.md`](docs/getting-started.md) — 首装引导：下载安装、SmartScreen 放行、选择 Agent、邀请码加入团队、飞书扫码与可用范围
- [`docs/overview.md`](docs/overview.md) — 一分钟项目速览与当前能力现状
- [`docs/build-and-release.md`](docs/build-and-release.md) — macOS 打包、Windows 交叉编译（`cargo-xwin`）与 Hub 编译说明
- [`docs/knowledge-base.md`](docs/knowledge-base.md) — 项目知识库文件头约定、`covers` 代码保鲜规则与派活注入机制
- [`docs/feishu-docs.md`](docs/feishu-docs.md) — 飞书自建应用只读权限清单、本地 OAuth 配置与 Hub 团队预留接口
- [`docs/github-sync.md`](docs/github-sync.md) — GitHub 私有仓多设备异步同步完整教程与排障指南
- [`docs/usage-and-quota.md`](docs/usage-and-quota.md) — 模型选择、附件限制、Token 统计口径与账号额度凭据面边界

---

## 致谢

感谢 [Hermesh](https://github.com/hermeshai/hermesh) 社区。DevPulse 在任务派发和多 Agent 协作方面借鉴了其交互设计，独立实现相关功能，未复制 Hermesh 的视觉素材、标志或品牌形象。Hermesh 采用 [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0) 许可证，此归属说明仅适用于 Hermesh，详见 [NOTICE](NOTICE)。

## 许可证

开源许可证待公开发布前最终选定（当前 [`Cargo.toml`](Cargo.toml) 暂标为 `UNLICENSED`；正式开源发布时请在仓库根目录补充 `LICENSE` 文件并同步更新 `workspace.package.license`，如 MIT 或 Apache-2.0）。
