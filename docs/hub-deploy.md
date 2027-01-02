# Miaomo Hub（原 DevPulse Hub）部署与管理教程

<a id="quick"></a>
## 一键部署自托管 Hub

Miaomo 不提供官方 Hub。单机使用无需部署。跨设备使用时，在「加入或部署团队 → 自己部署中心 → 一键部署」输入域名，复制命令到自己的 Linux 服务器。需要 Docker Compose v2、指向该服务器的域名和空闲的 TCP 80、443 端口。将示例域名换成你的域名。

适用于全新 x86_64 或 aarch64 主机。请准备 Bash、curl、tar、sha256sum、openssl、flock 和 Docker 操作权限。在空目录下载，可先查阅[脚本源码](../scripts/install-hub.sh)。已有部署请按原方式升级。

```bash
curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/scripts/install-hub.sh -o install-hub.sh && bash install-hub.sh hub.example.com
```

脚本自动配置 HTTPS，终端显示地址和初始化口令。首台电脑点「检查状态」并创建管理员。其他电脑选「连接已有 Hub → 设备配对」，用同一地址和[配对码](#pairing)连接。在「设置 → Bot」逐台授权同一 Hub v2 Bot，保存一次唤醒 Webhook 即可共用。 口令仅供首位管理员使用，不要发给其他成员。团队任务按设置同步标题和状态，普通对话、仓库和本机路径留在执行设备。

- 安装器下载最新正式版 Hub，核对 SHA-256，以非 root 身份启动。Caddy 自动签发和续期证书，转发 API、实时事件与唤醒链接。7878 只在 Compose 网络内监听。
- 在服务器执行 `cd ~/miaomo-hub && docker compose ps` 查看服务，访问 `https://hub.example.com/api/health` 核对版本。首次应看到 `initialized=false` 和 `setup_token_required=true`。多端共用唤醒配置请核对 `schema` 至少为 16。
- 证书失败先检查 A/AAAA 记录、端口占用、防火墙及 `docker compose logs proxy`。同一用户同域名重跑可恢复启动，保留口令和数据，不会自动升级。初始化前遗失口令可在服务器私下查看 `~/miaomo-hub/hub.env`，请保护此目录和 Docker 管理权限。
- 停机备份时在该目录执行 `docker compose stop`，保留整个目录与命名卷 `miaomo-hub_state`（数据库、附件、密钥）、`miaomo-hub_certificates`（证书），再执行 `docker compose start`。不要执行 `down -v`。升级时先备份，按第 2 节核验新包，替换 `server/devpulse-hub` 并执行 `docker compose up -d --build`。跨 Schema 回退须同时恢复备份。
- 验收时在第二台设备查看[共享唤醒配置](private-bots.md#shared-wake)，发送测试并核对最近记录。Webhook 必须从 Hub 容器可达，127.0.0.1 指向容器自身。

部署流程参考 [Hermesh 自托管说明](https://github.com/hermeshai/hermesh#run-your-own-server) 的 Docker、自动 TLS 和首次认领步骤。Miaomo 使用自己的团队账号、设备授权和 Bot 协议。

> **更名兼容与升级说明（v0.2.144+）**　产品更名为 **Miaomo** 后，Hub 数据库 Schema 仍为 **v12**（无需改库迁移）、`/api/health` 保留 `"service": "devpulse-hub"` 并追加 `"product": "miaomo-hub"`，同时识别 `X-Miaomo-Protocol` 与 `X-DevPulse-Protocol` 请求头。**旧版 Hub 与新版 Miaomo 客户端双向兼容，无需强制同步升级，推荐择机升级**以启用 `MIAOMO_HUB_*` 环境变量与双域名零停机切换模板。
>
> **标准插件与私人 Bot 中继升级**　单机使用本机插件或私人 Bot 直连均无需部署或同步 Hub。若团队需在共享中心上架标准插件（`.mpkg`）、启用风险插件联动停用或托管团队渠道插件，请先备份数据库再升级 Hub 至 **v0.2.143 或更新版本**（启动前自动备份 `hub.db.pre-v12-<毫秒>.bak` 并迁至 **Schema v12**，通信协议仍为 `1`；反向代理请求体建议允许至少 `22 MiB`）。启用私人 Bot 跨网中继需 v0.2.142+（Schema v11+）：反向代理保留 HTTPS、Authorization、X-Miaomo-Protocol / X-DevPulse-Protocol 和 X-Bot-Token-Hash，允许 `POST /api/bot/v1/` 下的子路径、`/api/plugins/channels/` 渠道回调和 `/api/stream` 长连接，避免记录请求体及认证头。降级前还原升级前的数据库。详见[插件开发指南](plugin-api.md)与[私人 Bot 说明](private-bots.md)。

Miaomo Hub（二进制名保持 `devpulse-hub`，容器内同步提供 `/usr/local/bin/miaomo-hub` 软链兼容）使用 Rust 和 SQLite WAL，提供账号与权限、项目、提单、协作胶囊、共享知识库、共享中心和备份接口。Hub 存储主动分享的内容（包括技能脚本）、团队元数据、加密快照和校验回执。Agent 在成员机器执行，不通过 Hub 代理模型订阅。

已有 Docker 部署直接看[面板或 Compose 更新与回滚](#7-多端备份上线与回滚)；**1 核 2G 轻量服务器免 Docker 部署**直接看[第 2 节轻量服务器原生二进制部署](#2-轻量服务器原生二进制部署免-docker推荐-1-核-2g-vps)。首次创建管理员使用的初始化口令和团队备份的恢复口令用途不同。

---

## 1. Docker Compose 快速部署（推荐）

前置要求：服务器已安装 Docker Engine 24+ 与 Docker Compose v2（`docker compose version`）。

### 1.1 拉取代码并启动

首次启动前可通过宿主机环境或部署平台按需设置 `DEVPULSE_HUB_SETUP_TOKEN`（初始化口令，**可选项，不强制要求**）：**团队内网部署可不设**（留空即可直接初始化首位管理员）；**公网部署或换机迁移前建议设置**（如 24 位以上随机口令），防止空白实例在初始化或导入迁移包前被外部抢先注册，初始化完成后可移除。`GET /api/health` 会返回 `setup_token_required`（布尔值）标明服务器是否开启了初始化口令保护：设置非空值时桌面端创建团队表单会显示必填的初始化口令输入框（对应 `POST /api/setup` 的 `setup_token` 字段与迁移导入的 `x-devpulse-setup-token` 请求头）；未设置时桌面端自动隐藏该字段不占位。若连接尚未升级的旧版 Hub（健康接口不含该标记），桌面端自动按旧行为保留选填输入框并注明兼容提示。公网访问请通过 HTTPS 传输口令与登录凭据。登录限流使用连接来源 IP 和用户名，反向代理后的用户可能共享来源 IP。

桌面端默认发送任务标题与状态，可在团队页关闭后续同步。关闭后已发送的记录仍在中心。Hub 的事件通知和飞书事件去重记录保留 30 天，服务收到请求时每小时最多清理一次。

在仓库根目录（`main` 分支）执行：

```bash
DEVPULSE_BUILD_COMMIT=$(git rev-parse HEAD) docker compose up -d --build
```

默认配置：
- 监听地址：容器内 `0.0.0.0:7878`，映射到宿主机 `7878` 端口（可通过 `DEVPULSE_HUB_PORT` 调整）。
- 数据持久化：挂载命名卷 `devpulse-hub-data` 到容器内 `/data`，数据库文件为 `/data/hub.db`（WAL 模式）。
- 运行身份：容器内以非 root 用户 `devpulse`（UID/GID `10001`）运行，并支持 `SIGTERM` 优雅退出。
- 健康检查：容器内置 `/usr/local/bin/devpulse-hub --healthcheck`，每 30 秒探测 `GET /api/health`。

### 1.2 验证服务就绪
```bash
docker compose ps
curl -s http://127.0.0.1:7878/api/health
```

首次部署会返回 `initialized: false`。已有团队应核对 `team_id`，并确认 `ok` 为真。构建时传入的 `commit` 应与目标提交一致。容器健康只说明服务可响应，不能代替功能核对。

| 使用场景 | `features` 需包含 |
| --- | --- |
| 共享中心上架与历史 | `store`、`store_mcp`、`store_scan`、`store_history` |
| 产品映射与扩展范围 | `store_layouts` |
| 共享中心标准插件上架、风险联动与团队渠道插件托管 | `store_plugins` |
| 私人 Bot 端到端加密中继 | `private_bots` |
| 多端备份状态和初始化 | `replica_backup` |
| 换服务器完整迁移向导 | `hub_migration` |

### 1.3 常用自定义项

#### 修改对外端口或使用宿主机目录挂载
通过环境变量调整宿主机端口：
```bash
DEVPULSE_HUB_PORT=17878 docker compose up -d
```

若偏好将 SQLite 数据直接落在宿主机目录（例如 `./hub-data`），先设置目录归属，再把 `docker-compose.yml` 中的 `devpulse-hub-data:/data` 改为 `./hub-data:/data`：
```bash
mkdir -p ./hub-data
sudo chown -R 10001:10001 ./hub-data
docker compose up -d
```

#### 构建镜像源 / 指定 Rust 镜像
`Dockerfile` 默认基于 `rust:1-bookworm`（需 Rust 1.95+）与 `debian:bookworm-slim`，内网或镜像加速环境可通过 `--build-arg` 覆盖：
```bash
docker build \
  --build-arg RUST_IMAGE=rust:1-bookworm \
  --build-arg RUNTIME_IMAGE=debian:bookworm-slim \
  -t devpulse-hub:local .
```

#### 环境变量一览（`MIAOMO_HUB_*` 优先，完全兼容旧 `DEVPULSE_HUB_*`）
| 变量 | 兼容旧变量 | 默认值 | 说明 |
| --- | --- | --- | --- |
| `MIAOMO_HUB_LISTEN` | `DEVPULSE_HUB_LISTEN` | `0.0.0.0:7878` | 监听地址与端口（CLI `--listen` 优先级更高） |
| `MIAOMO_HUB_DATA` | `DEVPULSE_HUB_DATA` | `/data`（裸机默认 `./hub-data`） | SQLite 数据目录（CLI `--data` 优先级更高） |
| `MIAOMO_HUB_SETUP_TOKEN` | `DEVPULSE_HUB_SETUP_TOKEN` | 无（可选） | 首次初始化/导入迁移包口令 |
| `MIAOMO_HUB_PORT` | `DEVPULSE_HUB_PORT` | `7878` | `docker-compose.yml` 宿主机映射端口 |
| `MIAOMO_PUBLIC_URL` | `DEVPULSE_PUBLIC_URL` | 按请求主机名推断 | 远程 MCP 与手机签批对外使用的地址，如 `https://hub.example.com`；反向代理未转发 `Host` / `X-Forwarded-Proto` 时必填 |
| `TZ` | — | `Asia/Shanghai` | 容器时区 |

> 团队版飞书配置（App ID / App Secret / Verification Token / Encrypt Key）不再通过环境变量配置，而是由管理员在 Miaomo 客户端 **「设置 → 飞书 → 高级与运维设置」** 在线填写，Hub 以 Encrypt-then-MAC 加密存入 `/data/hub.db`（主密钥位于 `/data/.hub-secret.key`，Unix `0600` 权限），保存后立即生效。
>
> **Hub 域名平滑迁移（零停机）**：如需将旧域名（如 `hub.old-domain.com`）切换为新域名（如 `hub.miaomo.example.com`），无需新建数据库或停服：先在反代（见 [Caddyfile.example](../deploy/hub/native/Caddyfile.example) 双域名模板）中将新旧两个域名同时指向同一个 `127.0.0.1:7878` 实例，通知成员在 Miaomo 客户端「团队菜单 → 更换团队中心地址」切换到新域名（强校验 `team_id`，保留本地仓库与任务），待全部成员切换完成后再下线旧域名。数据目录 `/var/lib/devpulse-hub` 与 Docker 命名卷 `devpulse-hub-data` 可原地继续沿用。

---

## 2. 轻量服务器原生二进制部署（免 Docker，推荐 1 核 2G VPS）

适合 **1 核 2G 及以上轻量云服务器 / 内网 Linux 虚拟机**，无需安装 Docker、containerd 或 Rust 编译环境：
- **纯静态 musl 二进制**：GitHub Release 每次发版自动产出 `miaomo-hub-linux-x86_64-musl.tar.gz` 与 `miaomo-hub-linux-aarch64-musl.tar.gz`，附带 `miaomo-hub-SHA256SUMS.txt` 与 `miaomo-hub-manifest.json`（内置完整 40 位提交号）。静态链接无宿主机 glibc 版本要求（Ubuntu / Debian / Rocky / Alma / CentOS 7+ / Alpine 通用），内置 SQLite 与 `rustls`（`webpki-roots`），不依赖宿主机 OpenSSL。
- **1 核 2G 资源基线**：常驻内存约 `20–50 MiB`，配合 systemd 默认资源上限（`MemoryHigh=512M`、`MemoryMax=1G`、`CPUQuota=90%`、`TasksMax=256`、`LimitNOFILE=65536`），与 Caddy 同机运行仍保留 `> 1.4 GiB` 内存裕量，彻底告别服务器本机编译或 Docker 引擎占内存引发的 OOM。
- **内置模板路径**：
  - systemd 单元：[deploy/hub/native/devpulse-hub.service](../deploy/hub/native/devpulse-hub.service)
  - 环境变量模板：[deploy/hub/native/hub.env.example](../deploy/hub/native/hub.env.example)
  - 一键更新与自动回滚脚本：[deploy/hub/native/devpulse-hub-update.sh](../deploy/hub/native/devpulse-hub-update.sh) 与 [update.conf.example](../deploy/hub/native/update.conf.example)
  - Caddy 自动 HTTPS 示例：[deploy/hub/native/Caddyfile.example](../deploy/hub/native/Caddyfile.example)

### 2.1 首次安装与 systemd 托管

以下以 Ubuntu / Debian 轻量服务器为例（RHEL / Rocky / Alma 同理）：

1. **创建专用低权限系统账号与目录**：
   ```bash
   sudo useradd --system --user-group --home-dir /var/lib/devpulse-hub --shell /usr/sbin/nologin --create-home devpulse
   sudo install -d -o devpulse -g devpulse -m 0750 /var/lib/devpulse-hub
   sudo install -d -o root -g devpulse -m 0750 /etc/devpulse-hub
   ```
2. **下载、校验 SHA-256 并安装静态二进制**（两种方式任选）：
   - **方式 A（推荐）：用一键更新脚本首次安装**（自动识别 `x86_64` / `aarch64`、校验 `miaomo-hub-SHA256SUMS.txt` 与 `miaomo-hub-manifest.json` 并预检可执行性）：
     ```bash
     sudo curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/deploy/hub/native/devpulse-hub-update.sh \
       -o /usr/local/bin/devpulse-hub-update.sh
     sudo chmod 0755 /usr/local/bin/devpulse-hub-update.sh
     sudo /usr/local/bin/devpulse-hub-update.sh update --install --no-restart
     ```
     > 若需固定某个发布版本，附加 `--tag v0.2.68-v2-rust.<short_sha>`；境内轻量机可附加 `--download-base https://<你的GitHub加速前缀>/https://github.com`。
   - **方式 B：手动下载与校验（x86_64 示例；ARM64 将 `x86_64` 换为 `aarch64`）**：
     ```bash
     BASE="https://github.com/Timonx-xx/miaomo/releases/latest/download"
     TMP="$(mktemp -d)"
     curl -fsSL "$BASE/miaomo-hub-SHA256SUMS.txt" -o "$TMP/miaomo-hub-SHA256SUMS.txt"
     curl -fsSL "$BASE/miaomo-hub-linux-x86_64-musl.tar.gz" -o "$TMP/miaomo-hub-linux-x86_64-musl.tar.gz"
     (cd "$TMP" && grep 'miaomo-hub-linux-x86_64-musl.tar.gz' miaomo-hub-SHA256SUMS.txt | sha256sum -c -)
     tar -xzf "$TMP/miaomo-hub-linux-x86_64-musl.tar.gz" -C "$TMP" devpulse-hub
     sudo install -m 0755 "$TMP/devpulse-hub" /usr/local/bin/devpulse-hub
     rm -rf "$TMP"
     ```
3. **配置环境变量与 systemd 单元**：
   ```bash
   sudo curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/deploy/hub/native/hub.env.example \
     -o /etc/devpulse-hub/hub.env
   sudo chown root:devpulse /etc/devpulse-hub/hub.env
   sudo chmod 0640 /etc/devpulse-hub/hub.env

   sudo curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/deploy/hub/native/devpulse-hub.service \
     -o /etc/systemd/system/devpulse-hub.service
   sudo chmod 0644 /etc/systemd/system/devpulse-hub.service
   ```
   编辑 `/etc/devpulse-hub/hub.env`：
   - 经 Caddy / Nginx 提供 HTTPS 时保持 `DEVPULSE_HUB_LISTEN=127.0.0.1:7878`；
   - 团队内网部署可保持 `DEVPULSE_HUB_SETUP_TOKEN` 注释不设；公网部署或换机迁移前，建议取消注释并填入至少 24 位随机口令，初始化完成后再注释并重启；
   - 数据目录保持 `DEVPULSE_HUB_DATA=/var/lib/devpulse-hub`（与 unit 的 `StateDirectory` 和 `ReadWritePaths` 一致）。
4. **启用开机自启、验证健康与查看日志**：
   ```bash
   sudo systemctl daemon-reload
   sudo systemctl enable --now devpulse-hub
   sudo systemctl status devpulse-hub --no-pager
   curl -fsS http://127.0.0.1:7878/api/health
   sudo journalctl -u devpulse-hub -n 50 --no-pager
   ```
   > **1 核 2G 小盘日志收敛建议**：在 `/etc/systemd/journald.conf` 设置 `SystemMaxUse=200M`、`MaxRetentionSec=14day` 后执行 `sudo systemctl restart systemd-journald`，避免长期运行撑满系统盘。

### 2.2 一键更新、健康提交号校验与失败自动回滚

配置更新脚本参数（不写任何凭据）：
```bash
sudo curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/deploy/hub/native/update.conf.example \
  -o /etc/devpulse-hub/update.conf
sudo chmod 0644 /etc/devpulse-hub/update.conf
```

日常运维命令：
```bash
# 1. 只读检查（不改动任何文件，加 --json 可供监控或脚本解析）
sudo devpulse-hub-update.sh check

# 2. 一键更新至最新正式版（或加 --tag <完整标签> 升级到指定版本）
sudo devpulse-hub-update.sh update

# 3. 手动回滚到上一次备份的旧二进制
sudo devpulse-hub-update.sh rollback

# 4. 跨数据库版本回退：连同升级前的数据库备份一起恢复（升级后的写入不再生效，另存为 hub.db.failed-<时间>）
sudo devpulse-hub-update.sh rollback --restore-db /var/lib/devpulse-hub/hub.db.pre-v<N>-<毫秒>.bak
```

脚本完整执行链路与安全护栏：
1. **下载与双源 SHA-256 校验**：拉取 `miaomo-hub-SHA256SUMS.txt` 与 `miaomo-hub-manifest.json`，先验清单哈希、交叉核对目标架构压缩包哈希，下载后再验压缩包实际 SHA-256；任一不符立即中止，不碰现有进程与二进制。 v0.2.174 起发布附件只用 `miaomo-hub-*` 文件名；若服务器上的更新脚本早于 v0.2.171，会提示找不到校验文件（现有服务不受影响），请先用最新的 `devpulse-hub-update.sh` 覆盖旧脚本。
2. **预检与备份旧二进制**：解压后先执行 `devpulse-hub --help` 验证架构与可执行性，再将当前二进制备份到 `/var/lib/devpulse-hub/backups/bin/devpulse-hub.<时间>.<提交前8位>.bak`（维护 `devpulse-hub.prev` 软链并自动按 `KEEP_BACKUPS=5` 滚动清理）。
3. **原子替换与重启**：先在 `/usr/local/bin/` 同目录写临时文件再 `mv -f` 原子替换（POSIX `rename`，避免正在运行二进制报 `ETXTBSY`），随后执行 `systemctl restart devpulse-hub`。
4. **严格校验 `/api/health` 提交号**：轮询 `http://127.0.0.1:7878/api/health`，必须同时满足 `ok: true` 且 `commit` 严格等于 `miaomo-hub-manifest.json` 中的 **40 位完整提交号**，且 systemd 未进入 `failed`。
5. **失败自动回滚**：若重启失败、健康检查超时或 `commit` 不符，脚本**自动把备份旧二进制原子写回、重启旧服务并复检旧提交健康状态**，再以非零退出码告警。
   > **跨数据库版本升级**：旧版打不开已升级的数据库，所以新版若已升级数据库再出问题，脚本会先停服，把当前库改名为 `hub.db.failed-<时间>` 留存，再用本次升级前自动生成的 `hub.db.pre-v<N>-<毫秒>.bak` 恢复，最后启动旧版。更新期间写入的数据不在恢复后的库中，只在留存文件里，结果消息会写明路径。数据库没有升级过时不会动它。
   >
   > 数据目录自动从 `/etc/devpulse-hub/hub.env` 的 `DEVPULSE_HUB_DATA` 读取，也可在 `update.conf` 设 `DATA_DIR`。自定义了 `RESTART_CMD` 的须同时设 `STOP_CMD`，否则脚本不会动数据库，只报错并给出备份路径。脚本自身不会随 Hub 更新，请重新下载一次才能获得此能力。

### 2.3 Caddy 反向代理自动 HTTPS 示例

Caddy 无需手动续签证书，单进程内存占用约 15–30 MiB，非常适合 1 核 2G 轻量机与 Hub 同机部署：

1. 安装 Caddy（Debian / Ubuntu 官方源详见 Caddy 文档，或 `apt install caddy`），复制仓库模板：
   ```bash
   sudo mkdir -p /var/log/caddy && sudo chown caddy:caddy /var/log/caddy
   sudo curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/deploy/hub/native/Caddyfile.example \
     -o /etc/caddy/Caddyfile
   ```
2. 将 `/etc/caddy/Caddyfile` 中的 `hub.example.com` 替换为你的域名（核心片段如下，完整版含日志轮转见 [Caddyfile.example](../deploy/hub/native/Caddyfile.example)）：
   ```caddyfile
   hub.example.com {
       encode zstd gzip
       request_body {
           max_size 512MB
       }
       header {
           X-Content-Type-Options "nosniff"
           Referrer-Policy "no-referrer"
           -Server
       }
       reverse_proxy 127.0.0.1:7878 {
           flush_interval -1
           transport http {
               dial_timeout 10s
               response_header_timeout 600s
               read_timeout 600s
               write_timeout 600s
           }
           header_up Host {host}
           header_up X-Real-IP {remote_host}
       }
   }
   ```
   - `flush_interval -1`：**必填**，关闭响应缓冲，确保桌面端 `/api/events` SSE 实时推送不卡顿；
   - `request_body { max_size 512MB }` 与 `600s` 超时：支持共享中心上架（≥8MB）、协作胶囊大附件与 `.dpmig` 整站迁移包上传；
   - 防火墙入站**仅需放行 `80/tcp` 与 `443/tcp`**（`7878` 仅监听 `127.0.0.1`，禁止暴露公网）。
3. 校验配置并生效：
   ```bash
   sudo caddy validate --config /etc/caddy/Caddyfile
   sudo systemctl enable --now caddy
   curl -fsS https://hub.example.com/api/health
   ```

### 2.4 数据目录备份与恢复（`/var/lib/devpulse-hub`）

数据目录内关键资产如下（**备份时务必包含隐藏文件 `.hub-secret.key`**）：
- `hub.db`（及运行中可能伴随的 `hub.db-wal`、`hub.db-shm`）：团队元数据、成员、项目、知识库、胶囊与共享中心主库；
- `.hub-secret.key`（权限 `0600`）：加密团队飞书凭据的主密钥，丢失会导致已存飞书配置无法解密；
- `attachments/`：>256 KiB 协作胶囊加密大附件磁盘对象；
- `hub.db.pre-v*.bak`：跨 Schema 升级前 Hub 自动留存的一致性快照。

**方案 A：跨大版本升级前停服整目录冷备（最稳妥）**
```bash
sudo systemctl stop devpulse-hub
umask 077
BACKUP_TAR="/var/backups/devpulse-hub-$(date +%Y%m%d%H%M%S).tar.gz"
sudo mkdir -p /var/backups
sudo tar -czf "$BACKUP_TAR" -C /var/lib/devpulse-hub --exclude='./backups' .
# 核对清单必须包含 ./hub.db 与 ./.hub-secret.key
sudo tar -tzf "$BACKUP_TAR" | grep -E '^\./(hub\.db|\.hub-secret\.key)$'
sudo systemctl start devpulse-hub
```

**方案 B：每日零停机在线热备（cron / systemd timer）**
> **严禁在 Hub 运行期间直接 `cp hub.db`**（SQLite WAL 模式下直接拷文件可能丢失未 checkpoint 事务并损坏备份）。在线热备必须使用 SQLite Online Backup API（`sqlite3 .backup` 或 `VACUUM INTO`）：
```bash
#!/usr/bin/env bash
set -euo pipefail
umask 077
STAMP="$(date +%Y%m%d%H%M%S)"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
sqlite3 /var/lib/devpulse-hub/hub.db ".timeout 5000" ".backup '${STAGE}/hub.db'"
sqlite3 "${STAGE}/hub.db" "PRAGMA integrity_check;" | grep -Fx 'ok'
cp -p /var/lib/devpulse-hub/.hub-secret.key "${STAGE}/.hub-secret.key"
if [ -d /var/lib/devpulse-hub/attachments ]; then
  cp -a /var/lib/devpulse-hub/attachments "${STAGE}/attachments"
fi
mkdir -p /var/backups/devpulse-hub
tar -czf "/var/backups/devpulse-hub/hub-${STAMP}.tar.gz" -C "$STAGE" .
# 仅保留最近 14 天本地备份，并建议同步一份到异地对象存储（S3/OSS/COS）
find /var/backups/devpulse-hub -name 'hub-*.tar.gz' -mtime +14 -delete
```

**恢复步骤（避免混入旧 `-wal`/`-shm`）**：
```bash
sudo systemctl stop devpulse-hub
sudo mv /var/lib/devpulse-hub "/var/lib/devpulse-hub.broken-$(date +%Y%m%d%H%M%S)"
sudo install -d -o devpulse -g devpulse -m 0750 /var/lib/devpulse-hub
sudo tar -xzf /var/backups/devpulse-hub/hub-<时间>.tar.gz -C /var/lib/devpulse-hub
sudo rm -f /var/lib/devpulse-hub/hub.db-wal /var/lib/devpulse-hub/hub.db-shm
sudo chown -R devpulse:devpulse /var/lib/devpulse-hub
sudo chmod 0600 /var/lib/devpulse-hub/.hub-secret.key
sudo -u devpulse sqlite3 /var/lib/devpulse-hub/hub.db 'PRAGMA integrity_check;'
sudo systemctl start devpulse-hub
curl -fsS http://127.0.0.1:7878/api/health
```

### 2.5 飞书长连接出网说明（免公网入站回调）

- **纯出站 WebSocket 长连接**：DevPulse Hub 团队版飞书机器人采用飞书开放平台 **长连接（WebSocket）模式**，由 Hub 进程主动向 `https://open.feishu.cn:443` 获取 WS 网关地址并维持出站 TLS `443` 长连接。**无需在飞书开放平台配置公网 HTTP 事件回调 URL，也无需给飞书开放服务器入站端口**——即使 Hub 部署在家庭宽带 NAT、公司内网或仅通过内网 VPN / Tailscale 供桌面端访问，飞书群 `@机器人` 提单、卡片按钮交互与多维表回写均可正常工作。
- **出网最小要求**：
  - 允许 `devpulse` 进程向公网 TCP `443` 发起出站连接（`open.feishu.cn` 及飞书动态下发的长连接网关域名 `*.feishu.cn` / `*.larkoffice.com`），并具备正常 DNS 解析；
  - 静态二进制已内置 `rustls` 与 `webpki-roots` 根证书，不依赖宿主机 OpenSSL 版本；
  - 若公司内网需经统一出口代理访问外网，在 `/etc/devpulse-hub/hub.env` 配置 `HTTPS_PROXY=http://<代理地址>:<端口>` 与 `NO_PROXY=127.0.0.1,localhost` 后重启 `devpulse-hub` 即可。
- **何时才需要公网入站 HTTPS**：仅当成员桌面端需要从公网连接 Hub，或你主动启用了传统 HTTP 回调 / OAuth 公网跳转时，才按第 2.3 节通过 Caddy 暴露 `443/tcp`。
- **单实例防双机器人纪律**：同一飞书应用同一时刻只能由 **一台** Hub 建立长连接。换服务器或做测试演练时，切勿让旧机与新机同时在线连接同一个飞书应用（参考第 8.5 节）。

### 2.6 源码裸机编译（仅无外网或自研魔改时使用）

如不便下载官方 Release 静态包，可在编译机执行：
```bash
DEVPULSE_BUILD_COMMIT=$(git rev-parse HEAD) cargo build -p devpulse-hub --release
./target/release/devpulse-hub --listen 127.0.0.1:7878 --data /var/lib/devpulse-hub
```
> 切勿在 1 核 2G 业务服务器上直接执行 `cargo build`，否则极易触发内核 OOM / `SIGKILL`。

---

## 3. HTTPS 反向代理（公网 / 跨网段推荐）

局域网内可直接填写 `http://<服务器IP>:7878`；若经公网访问，建议前置 Caddy（完整模板见第 2.3 节与 [Caddyfile.example](../deploy/hub/native/Caddyfile.example)）或 Nginx 提供 HTTPS，并将 Hub 仅绑定到本机（`127.0.0.1:7878`）。

Nginx 示例（注意关闭缓冲支持 SSE 并放宽大请求体上限）：
```nginx
server {
    listen 443 ssl http2;
    server_name hub.example.com;

    client_max_body_size 512m;

    location / {
        proxy_pass http://127.0.0.1:7878;
        proxy_http_version 1.1;
        proxy_buffering off;
        proxy_read_timeout 600s;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
}
```

---

<a id="pairing"></a>
## 设备配对与单机使用

仅在本机工作可直接使用个人空间，无需部署或连接 Hub。个人 Hub 是单独部署的单账号服务器，不会自动导入本机个人空间。升级到 Schema 17 后，原 Hub 保持团队模式，已有会话继续有效。

1. 首次部署可在「设置 → Hub」选择「个人 Hub」或「团队 Hub → 首次初始化」，或在空间切换器「加入或部署团队 → 自己部署中心」填写地址创建管理员。个人 Hub 会禁止邀请和注册其他成员；团队新成员使用管理员提供的邀请码免密创建独立账号。
2. 添加自己的电脑时，在已连接的电脑打开「设置 → Hub」（或目标空间 → 设备授权）点击「设备配对 → 生成配对码」。新电脑在「设置 → Hub」（或空间切换器「加入或部署团队 → 连接已有 Hub → 设备配对」）填写 HTTPS 地址和 16 位配对码即可免密连接。持码者可取得账号的全部权限，请勿把配对码当作团队邀请码发送。
3. 每个账号只有最新一枚码有效，5 分钟内可用一次。可作废未用码，已用码需在设备列表撤销对应授权。会话有效期为 30 天。授权 Bot、远程执行和手机签批仍需各自的授权步骤。
4. 若所有设备已断开，请由服务器运维人员核实本人身份，再在服务器执行 `devpulse-hub --data /实际数据目录 pair 用户名`。一键部署环境在安装目录运行 `docker compose exec hub devpulse-hub pair 用户名`。仅向本人私下交付终端显示的配对码。
5. 重复添加可同时连接多个个人 Hub 与团队 Hub。在「设置 → Hub」可统一查看全部已配置 Hub、区分个人/团队类型、修改地址、生成配对码或单独断开，不影响其他空间与本机个人空间。

## 4. 首次初始化与管理员日常管理

所有管理操作均可直接在 DevPulse 桌面端完成，无需登录服务器操作数据库。

### 4.1 首次初始化（创建首个管理员）
1. 打开 DevPulse 桌面端，进入左侧 **团队** 页。
2. 切换到 **初始化中心** 标签。
3. 填写团队中心地址（如 `http://192.168.1.10:7878` 或 `https://hub.example.com`）、用户名、可选显示名，按需勾选「个人 Hub」，点击创建并连接。
4. 首位初始化用户自动成为 **超级管理员**；此后 `/api/setup` 自动锁定，其他成员只能通过邀请码注册。

### 4.2 邀请码管理（团队 → 邀请码）
管理员登录后，顶栏会出现 **邀请码** 标签页（或在「通讯录」右上角点 **管理邀请码**）：
- **生成邀请码**：选择分配角色（普通成员；管理员仅限超级管理员选择）、设置可用次数（`1–100`，支持 1/5/10 快捷预设）与有效期（`1–720` 小时即最长 30 天，支持 1 小时/24 小时/3 天/7 天/30 天快捷预设），点击生成后自动复制到剪贴板。
- **邀请码列表**：查看全部邀请码及其状态（`有效` / `已用完` / `已过期` / `已作废`）、已用次数、创建人与有效期，支持按状态筛选及一键复制。
- **作废邀请码**：对不再需要的有效邀请码点击 **作废**，确认后立即失效，无法再用于注册。

新成员在桌面端 **团队 → 邀请码加入** 输入团队中心地址、邀请码、用户名及可选显示名即可加入，无需密码。

### 4.3 成员管理（团队 → 通讯录）
角色分三层：超级管理员（唯一）、管理员（多个）、成员。管理员只能管理普通成员；任免、停用、注销管理员，生成管理员邀请码和关闭团队仅限超级管理员。

- **移交超级管理员**：输入本人密码后发起，对方在 72 小时内到团队页接受。生效后原超级管理员保留为管理员，双方需重新登录。
- **超级管理员失联**：没有线上抢占入口。先停服并备份，再在服务器执行 `devpulse-hub --data ./hub-data owner set <用户名>`；Docker 部署执行 `docker compose run --rm devpulse-hub owner set <用户名>`。该操作会写入审计。
- **免密账号**（含灾备后免密归队）没有可用密码，移交请使用上面的服务器命令。
- **审计日志**：在团队页「更多操作」查看，没有修改和删除入口。能直接操作数据库文件的服务器维护者仍可绕过，因此不等同于防篡改。

通讯录可执行以下操作（不允许修改或注销自己）：
- **角色调整（设为管理员 / 改为成员）**：立即生效并强制该成员所有设备重新登录；降级为普通成员时，其此前签发的有效邀请码自动作废。
- **停用 / 启用**：停用后立即踢下线、拒绝登录与接收胶囊、从团队任务隐藏并作废其签发的有效邀请码；后续可随时点击 **启用** 恢复账号。
- **吊销令牌**：保持账号启用，但强制该成员所有已登录设备重新认证。
- **注销**：永久删除该成员账号，并清理其登录令牌、同步任务、待投递提醒与飞书绑定，同时作废其签发的有效邀请码（操作不可恢复；历史 `#H-xx` 协作胶囊完整保留，对方名字显示为「已注销成员」；原用户名可重新注册）。

### 4.4 团队飞书配置（设置 → 飞书 → 高级与运维设置）
管理员可直接在客户端内配置团队版飞书应用：
- 在表单中填写 **App ID**、**App Secret**、**Verification Token** 与 **Encrypt Key**（留空保持已存密钥不变，支持单项清除或一键清空），敏感字段经 Encrypt-then-MAC 加密存入 `/data/hub.db`，绝不回显明文，立即生效无需重启 Hub。
- 页面直接展示并支持一键复制 **事件订阅回调地址**（`<Hub地址>/api/feishu/events/callback`）与 **OAuth 重定向参考地址**，供直接填写到飞书开放平台。
- 备份数据时保留整个 `/data` 目录（同时包含 `hub.db` 与 `.hub-secret.key`）即可完整迁移已加密的飞书配置。

---

## 5. 升级与备份

**v0.2.180 升级至 Schema 16**。新增唤醒重试与响铃历史表，无需改配置。先升级 Hub 再升级桌面端，检查 `/api/health` 的 `schema` 为 16。首次启动自动产生 `hub.db.pre-v16-*.bak`；旧版 Hub 打不开新版数据库，回退时须连同该备份一起恢复。

**v0.2.176 升级至 Schema 15**。先备份数据库、对象目录与主密钥，升级 Hub 后再升级桌面和 Bot。检查 `/api/health` 的 `schema` 为 15，功能列表包含 `mesh_rooms_v1` 和 `attachment_binary_v1`。首次升级自动产生 `hub.db.pre-v15-*.bak`。新写入使用新版加密格式，旧版仍可读取原来的密文。需要降级时停服，同时还原旧二进制和升级前的数据及对象目录。不要让旧版服务直接写入新版库。群聊设备私钥保留在各自设备，Hub 备份不包含这些私钥。

> **升级到 v0.2.170（Schema v13 → v14）**：先升级 Hub，再升级桌面端。首次启动自动备份并迁移数据库。升级后访问 `/api/health`，确认 `schema` 为 `14` 且 `features` 含 `remote_mcp`、`device_rpc`、`phone_approval`。反向代理需放行 `/mcp`、`/oauth/`、`/.well-known/`、`/phone` 与 `/api/phone/`，转发 `Host` 与 `X-Forwarded-Proto`，且不要记录 `Authorization` 与请求体。手机签批和远程 MCP 必须使用 HTTPS。旧版 Hub 打不开 v14 数据库，回退时须连同升级前的备份一起恢复。远程 MCP 连接器的密钥由 Hub 保管，请按敏感数据保护数据目录与备份。

> **升级到 v0.2.130（Schema v9 → v10）**：先升级 Hub，再升级桌面端。首次启动会自动升级数据库，并在数据目录留存 `hub.db.pre-v10-<毫秒>.bak`。升级后访问 `/api/health`，确认 `schema` 为 `10` 且 `features` 含 `capsule_subtasks`。旧版 Hub 打不开 v10 数据库，需要回退时必须连同该备份一起恢复。群聊多人协作单默认开启，不想使用的项目可在桌面端「团队管理」页关闭。

面板或 Compose 请按[多端备份上线与回滚](#7-多端备份上线与回滚)先核实原卷并冷备。团队管理员只需使用桌面「团队 → 备份」。

### 用更新脚本检查与升级（默认镜像优先）

`deploy/hub/devpulse-upgrade.sh` 供更新面板或管理员调用，默认跟踪 `main` 并**默认采用 GHCR 预构建镜像模式（`UPGRADE_MODE=image`、`IMAGE_REPO=ghcr.io/timonx-xx/miaomo-hub`）**；拉取或校验失败时**绝不自动回退本机 `cargo` 编译**，防止小内存业务机触发内核 OOM/SIGKILL。

```bash
sudo install -m 755 deploy/hub/devpulse-upgrade.sh /usr/local/bin/devpulse-upgrade.sh
sudo install -m 644 deploy/hub/upgrade.conf.example /etc/devpulse-upgrade.conf   # 已有配置时不要覆盖
sudo devpulse-upgrade.sh check      # 只检查，输出一行 JSON
sudo devpulse-upgrade.sh upgrade    # 拉取代码、拉取并校验预构建镜像、切换容器、等健康检查
```

使用实际部署目录的属主账号运行；换账号时 git 会以目录属主不符为由拒绝，脚本会把原因放进 `reason`。升级前先按上文冷备数据卷。

| `status` | 含义 | 面板应显示 |
| --- | --- | --- |
| `up_to_date` | 取到了远端版本，与本地一致，且上次升级已完成 | 已是最新 |
| `update_available` | 远端有新版本 | 有新版本 |
| `upgrade_incomplete` | 代码已更新，但上次重建或健康检查没成功 | 显示 reason，进行中时禁用升级按钮 |
| `check_failed` | 没取到远端或本地版本，退出码 1 | 检查失败，并显示 `error_class` 与 `reason` |
| `upgrade_failed` | 升级没完成，退出码 1 | 升级失败，并显示 `error_class` 与 `reason` |

面板只有拿到 `up_to_date` 才能显示「已是最新」；输出为空、不是 JSON 或出现其他取值时，一律按检查失败处理。

#### 失败原因分类（`error_class` 与日志 `分类：...`）

每次失败均在 `/var/log/devpulse-upgrade.log` 记录 `升级失败｜分类：<类型>｜原因：...`，并在 stdout JSON 输出 `error_class` 及 `[<类型>]` 前缀的 `reason`：

| 分类 | 触发条件 | 建议处理 |
| --- | --- | --- |
| `OOM` | 编译前内存预检不足（`< MIN_BUILD_MEM_MB`），或子进程未到超时即被 `SIGKILL`（退出码 `137`）/ 日志含 `Out of memory` / `SIGKILL` | **优先切换镜像模式（`UPGRADE_MODE=image`）**；如确需本机编译，先扩容/释放内存并保持 `CARGO_BUILD_JOBS=1` |
| `网络` | `git ls-remote/fetch` 失败、拉取镜像或 `crates.io` 索引发生 TCP/DNS/TLS/5xx/超时 | 检查服务器到 GitHub / `ghcr.io` 的网络与代理配置后重试 |
| `校验` | 镜像 `manifest unknown`（对应提交尚未在 Actions 发布镜像）、镜像 `org.opencontainers.image.revision` 不符、Compose 解析镜像不符、或 `/api/health` 返回的 `commit` 不一致 | 检查 GitHub Actions「Hub image」是否已为该提交推送镜像，或检查 `docker-compose.override.yml` |
| `权限` | `ghcr.io` 返回 `denied` / `unauthorized` / `permission denied` | 用部署账号执行 `docker login ghcr.io`（仅授予 `read:packages`） |
| `超时` | 阶段运行达到 `BUILD_TIMEOUT` / `SWITCH_TIMEOUT` 上限 | 查看 `/var/log/devpulse-upgrade.log` 定位卡顿阶段 |
| `配置` | 未开 `ALLOW_SOURCE_BUILD=true` 却选了 `build`、目录有本地未提交改动、锁占用或参数格式非法 | 按 `reason` 修正 `/etc/devpulse-upgrade.conf` 或工作区状态 |
| `取消` | 收到 `TERM` / `INT` / `HUP` 主动取消 | 确认锁已释放、旧容器正常后按需重试 |

- 部署目录有本地改动时拒绝升级。自定义端口、挂载请写进 `.env` 或 `docker-compose.override.yml`。
- 面板调用的是服务器上安装的脚本。仓库更新后，待当前任务退出再重新执行上面的第一条 `install`，保留原配置。若面板内嵌了旧命令，改为调用已安装的脚本。使用 Linux、GNU `timeout`、`flock`、Docker Compose v2 和 BuildKit。所有入口须共用同一个 `STATE_DIR`。
- 日志默认在 `/var/log/devpulse-upgrade.log`，进度同时写到 stderr，stdout 只供解析最终 JSON。面板应持续读取 stderr，后台执行升级，避免 HTTP 请求超时中断任务。升级前的源码保留在 `refs/devpulse-upgrade/<时间>`，不能代替旧镜像与数据冷备。

### 从旧版编译模式升级到默认镜像模式（运维确切步骤）

若服务器此前安装过旧版 `devpulse-upgrade.sh`（默认空 `IMAGE_REPO` 导致走本机 `cargo` 编译并在小内存机器上 `SIGKILL`/OOM），请按以下 6 步一次性切换到镜像优先模式：

1. **确认无残留升级进程并先冷备数据卷**：
   ```bash
   ps -eo pid,ppid,etime,stat,comm --forest | grep -E 'devpulse-upgrade|docker|cargo|rustc'
   lslocks -o PID,PATH | grep /var/lib/devpulse-upgrade/lock || true
   ```
   确认没有正在运行的旧升级任务（如有卡死的旧构建按下方指引先安全终止），并按第 7.2 节完成原卷冷备。
2. **拉取仓库最新脚本与 Compose 模板（不触发编译）**：
   ```bash
   cd /opt/DevPulse
   git fetch origin main
   git checkout main && git pull --ff-only origin main
   ```
3. **覆盖更新系统安装的升级脚本（保留现有 `/etc/devpulse-upgrade.conf` 不覆盖）**：
   ```bash
   sudo install -m 755 /opt/DevPulse/deploy/hub/devpulse-upgrade.sh /usr/local/bin/devpulse-upgrade.sh
   ```
4. **备份并更新 `/etc/devpulse-upgrade.conf` 明确启用镜像模式**：
   ```bash
   sudo cp -p /etc/devpulse-upgrade.conf "/etc/devpulse-upgrade.conf.bak-$(date +%Y%m%d%H%M%S)"
   ```
   编辑 `/etc/devpulse-upgrade.conf`，删除旧的注释行并确保包含以下 4 项（按实际镜像仓库名替换 `IMAGE_REPO`）：
   ```ini
   UPGRADE_MODE=image
   ALLOW_SOURCE_BUILD=false
   IMAGE_REPO=ghcr.io/timonx-xx/miaomo-hub
   PULL_TIMEOUT=300
   ```
   > 说明：即使旧配置暂未显式写 `IMAGE_REPO`，新版脚本也已默认采用 `UPGRADE_MODE=image` 与 `ghcr.io/timonx-xx/miaomo-hub`，且拉取失败绝不回退本机编译；显式写入 `/etc/devpulse-upgrade.conf` 便于运维审计与明确锁定行为。
5. **（如包为私有）配置 GHCR 只读登录**：
   用实际执行升级的部署账号运行一次 `docker login ghcr.io`（Token 仅需 `read:packages` 权限；切勿把凭据写入 `/etc/devpulse-upgrade.conf`）。若为公开包可跳过此步。
6. **核对配置并执行镜像模式升级**：
   ```bash
   grep -E '^(UPGRADE_MODE|ALLOW_SOURCE_BUILD|IMAGE_REPO|PULL_TIMEOUT|BRANCH)=' /etc/devpulse-upgrade.conf
   devpulse-upgrade.sh check
   devpulse-upgrade.sh upgrade
   ```
   观察 `/var/log/devpulse-upgrade.log` 应出现 `升级模式：image（镜像优先，拉取失败不自动回退编译；目标镜像=ghcr.io/...:sha-...）`，并完成 `拉取镜像` → `切换` → `健康检查`（全程零本机 Rust 编译）。

### 卡在 Updating crates.io index 时

**不要重复点升级，也不要同时手动执行 Compose。** 例如源码已经到 `122d442`，旧容器仍然 healthy，只能说明旧进程还在服务。先在原 Compose 项目中核实（按配置调整路径、端口）：

```bash
cd /opt/DevPulse
git rev-parse HEAD
docker compose ps devpulse-hub
curl -fsS --max-time 5 http://127.0.0.1:7878/api/health
ps -eo pid,ppid,etime,stat,comm --forest | grep -E 'bash|timeout|docker|buildx|cargo|rustc'
lslocks -o PID,PATH | grep /var/lib/devpulse-upgrade/lock
tail -n 60 -f /var/log/devpulse-upgrade.log    # Ctrl-C 仅退出跟踪
```

1. 比对 health 的 `commit` 和 HEAD。查看日志里的升级 PID，用 `ps -p "$pid" -o pid,ppid,etime,stat,args` 和 `pstree -p "$pid"` 核实命令、运行时间和子进程。新脚本静默时约每 20 秒写一次心跳，表明脚本仍在等待。下载或编译行变化才说明构建在推进。BuildKit 可能在另一台主机，宿主机看不到 cargo 也可能正常。旧脚本会缓冲输出，没有心跳。不要仅凭锁文件存在判断正在运行，更不要删锁。
2. **只在构建或拉取阶段取消。** 新脚本优先等限时退出。需提前取消时，将 `pid` 设为已核实的本次升级脚本 PID，再执行 `kill -TERM "$pid"`。脚本会转发信号，等待子进程退出并报告失败。旧面板若运行 `docker compose up -d --build`，先确认仍在 BuildKit 构建、旧容器 ID 未变且尚未开始重建，优先用面板的构建取消功能，或向已核实的本次 Compose 客户端 PID 单独发 TERM。旧命令可能随时进入切换，阶段不明时不要强杀。禁止批量杀进程、停止 Docker、执行 `down -v` 或清卷。
3. 等待进程树退出、锁释放，复查容器 ID、health、日志与 `devpulse-upgrade.sh check`。构建（默认 1800 秒）或拉取（300 秒）超时会自动中止本次尝试，保留原容器、已更新的源码及 `incomplete` 标记。原容器若已因冷备停机，仍需按原配置恢复服务。确认原因排除后只重试一次。
4. 若已进入切换（默认 120 秒）或健康检查（默认 60 次），先查看 `docker compose logs --tail=100 devpulse-hub` 和迁移结果。此时不能假设旧容器仍在。脚本会提示恢复，避免自动降级已迁移的数据库。按第 7.4 节保留故障卷、恢复冷备并切回旧镜像。

### 依赖网络与离线重试

在实际构建网络检查 DNS、代理、证书和到 `https://index.crates.io/config.json`、`static.crates.io` 的访问。宿主机能访问不代表 BuildKit 能访问。默认使用稀疏索引，Cargo HTTP 超时 30 秒、网络重试 3 次。按需在 `/etc/devpulse-upgrade.conf` 调整 `CARGO_HTTP_TIMEOUT`、`CARGO_NET_RETRY`、`BUILD_TIMEOUT`、`HEARTBEAT` 和 `SWITCH_TIMEOUT`（时间单位为秒）。

新 Dockerfile 首次联网构建会在同一 BuildKit builder 缓存 registry 和 Git 依赖。缓存齐全时可设置 `CARGO_NET_OFFLINE=true` 跳过 Cargo 联网。换 builder、清缓存或锁文件引入新包后可能缺包，改回 `false` 联网补齐。该选项不覆盖基础镜像、Dockerfile 前端或 apt 下载。

### GHCR 预构建镜像（Linux amd64，默认）与显式本机编译兜底（ARM64 / 离线）

**默认镜像模式（Linux amd64 推荐）**：
1. 在目标仓库的 Actions 手动运行 `main` 上的 **Hub image**，或设置仓库变量 `PUBLISH_HUB_IMAGE=true` 为每次 `main` 推送自动构建。需允许工作流写入 Packages。工作流启动临时容器验证 `/api/health` 和完整 40 位提交后才推送 `ghcr.io/<小写组织>/<小写仓库名>-hub:sha-<完整提交>`。旧提交不会自动补发。
2. 确认目标提交已发布且部署账号可拉取（私有包用部署账号单独执行 `docker login ghcr.io`，只授 `read:packages`，凭据不写入配置）。
3. 脚本默认 `UPGRADE_MODE=image` 与 `IMAGE_REPO=ghcr.io/timonx-xx/miaomo-hub`：依次核对 Compose 解析结果、拉取镜像、核对 `org.opencontainers.image.revision` 标签，再执行 `docker compose up -d --no-build --pull never` 并严格校验 `/api/health` 的完整 `commit`。**镜像未发布、拉取断网、权限拒绝或 revision 不符时立即停止并保留旧容器，绝不自动回退编译。**

**显式开启本机源码编译兜底（仅限 ARM64 或离线自建，须保证足够内存）**：
若确需在服务器上本机编译，必须在 `/etc/devpulse-upgrade.conf` **同时显式配置**以下两项开关与限流参数：
```ini
UPGRADE_MODE=build
ALLOW_SOURCE_BUILD=true
CARGO_BUILD_JOBS=1
CARGO_CODEGEN_UNITS=1
MIN_BUILD_MEM_MB=2048
```
- 启动 `docker compose build` 前，脚本先读取 `/proc/meminfo` 的 `MemAvailable`：若低于 `MIN_BUILD_MEM_MB`（默认 `2048` MiB），直接报 `[OOM]` 中止，**绝不硬编**；
- `Dockerfile` 与 `docker-compose.yml` 默认将 `CARGO_BUILD_JOBS=1`、`CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1` 压至单并发以降低峰值内存（GitHub Actions `hub-image.yml` 仍传 `jobs=4` 保持 3 分钟快构建）；
- 如编译中途仍因宿主机内存耗尽被 `SIGKILL`（退出码 `137`），脚本会明确归类为 `[OOM]` 而非误报超时，且旧容器保持原状。

## 6. 常见问题

| 现象 | 排查与处理 |
| --- | --- |
| 容器启动报 `Permission denied` 无法写入 `/data` | 使用宿主机目录挂载时，执行 `sudo chown -R 10001:10001 ./hub-data`（容器以 UID `10001` 运行） |
| 桌面端提示「无法连接团队中心」 | 确认服务器防火墙已放行 `7878` 端口，并在宿主机 `curl http://127.0.0.1:7878/api/health` 验证 |
| 登录连续失败后提示 429 | 同一用户名 60 秒固定窗口内最多允许失败 5 次，等待窗口结束即可重试 |
| 成员被误停用 | 管理员在 **团队 → 通讯录** 点击该成员行的 **启用**，成员重新登录即可 |
| 共享中心提示程序缺少能力，但更新面板显示已是最新 | 代码更新了但容器没有重建。按第 7 节重建，再按 1.2 核对能力 |
| 成员或管理员忘记密码 | 普通成员可由团队管理员在 **团队 → 通讯录 → 更多操作 → 重置密码**（`POST /api/members/{id}/reset-password`）生成一次性临时密码并立刻踢下线旧设备、解除登录锁定；管理员账号由超级管理员在同一位置重置；成员登录后在通讯录本人行点 **改密码**（`POST /api/auth/change-password`）修改为个人密码 |
| 超级管理员或全部管理员忘记密码 | 联系运维先停服并冷备整个数据目录（禁止清空数据库），在服务器执行 `devpulse-hub --data <数据目录> password reset <用户名>`（Docker 部署可用 `docker compose run --rm devpulse-hub --data /data password reset <用户名>`），获取一次性临时密码后重启服务并提醒登录后立即修改密码 |

## 桌面与 Hub 升级顺序

先升级 Hub，再分批升级桌面。协议号独立于安装包版本。桌面登录和恢复连接前读取匿名 GET /api/health，成功结果按地址缓存 60 秒。业务请求和 SSE 携带 X-DevPulse-Protocol，Hub 对越界请求返回 426。

遇到 HTTP 426 时，核对桌面发送的协议号是否在 Hub 声明的 `protocol_min` 和 `protocol_max` 之间。先更新协议范围落后的一端。

### 权限、上架与备份边界

- 超级管理员可移交所有权。普通管理员不能任免、停用或注销其他管理员，也不能关闭团队。
- 反向代理需允许至少 22 MiB 的请求体（标准插件 `.mpkg` 单包上限 15 MiB，Base64 JSON 传输约 20–22 MiB；仅用规则/技能/MCP 时至少 8 MiB）。上架或发布新版本时，Hub 对内容独立复扫并对 `.mpkg` 插件执行 Ed25519 验签，详见[共享中心指南](store-install.md)。恢复上架也会复扫。
- 当前数据库为 Schema v12（v11 → v12 扩充 `store_items` 支持 `'plugin'` 标准插件条目、风险停用同步与团队渠道插件状态，启动升级前自动备份 `hub.db.pre-v12-*.bak`；v10 → v11 新增私人 Bot 加密中继信箱；v9 → v10 新增协作需求与子任务；v8 → v9 为 `hub_feishu_bindings` 新增 `intake_config_json`）。副本相关附表在启动时幂等建立。同一 Schema 更新不一定触发自动数据库备份，运维需先冷备。
- 共享中心条目与审计保存在 `hub.db`，不在成员加密快照中；换服务器请使用[第 8 节换服务器完整迁移向导](#8-换服务器完整迁移ghcr-镜像部署与迁移向导)或整卷冷备。

## 升级失败与恢复入口

1. 单实例停服，冷备整个数据卷（含隐藏文件、WAL、.hub-secret.key），保留旧镜像。保证有足够空间容纳整库副本。
2. 启动新版时，已有库跨 schema 版本会在首条迁移前通过 SQLite Backup API 写入同目录 `hub.db.pre-v版本-毫秒.bak`，包含已提交 WAL。备份失败停止启动。迁移报错自动恢复并退出。检查启动日志中的路径和回滚结果。已回滚可直接换回旧镜像。
3. 进程异常中断或自动恢复失败时，先停止所有实例并另存故障卷。选择本次升级前的备份，用 `sqlite3 "$BACKUP" 'PRAGMA integrity_check;'` 确认返回 ok。新建空数据卷，复制该文件为 hub.db，恢复配套的 .hub-secret.key（权限 0600）及其他配置并保持服务账号属主。不要混入故障库的 -wal、-shm。也可直接恢复完整冷备卷。
4. 挂载恢复卷并启动匹配的旧镜像。验证 /api/health 的 team_id、管理员登录、项目和飞书配置，再开放写入。恢复会丢弃备份之后的写入。备份含敏感数据，限制访问，验收后按保留策略清理。

## 7. 多端备份上线与回滚

**先更新 Hub，验收后再更新桌面。** 桌面安装包不会更新容器。团队管理员无需服务器账号，备份检查、初始化和只读演练全部在「团队 → 备份」内完成。运维负责以下部署和整卷冷备。两种部署方式任选一种。

### 7.1 在现有面板更新

1. 在容器面板打开正在提供服务的 Compose 项目，记录项目名、镜像 ID、源提交、启动参数、端口映射、环境变量引用和反向代理配置。把运行中的镜像另打回滚标签并保留原项目配置。记录健康接口的团队 ID。切勿将令牌或密钥贴入工单。
2. 查看容器挂载详情。目标必须是 `/data`，逻辑挂载为 `devpulse-hub-data:/data`。实际卷名可能带项目名前缀，使用面板显示的原卷。不要新建同名项目。预留冷备、镜像和数据库空间。
3. 暂停写入并停止服务，在卷管理中导出**整个原卷**到受限存储。核对含 `hub.db`、隐藏文件 `.hub-secret.key` 和存在的 WAL、SHM、附件等，保留属主和权限。确认备份可读再继续。
4. 在原项目选择对应发布标签或其准确提交，使用仓库 Dockerfile 重新构建，构建参数 `DEVPULSE_BUILD_COMMIT` 填完整提交号。如面板只支持镜像，先由运维构建并推到自己的镜像库，再选择新镜像摘要。保留原卷、容器端口 7878、环境和代理前缀，重建该服务。单纯刷新源码或重启容器不会更新二进制。
5. 按 7.3 验收。若失败，在面板停止新容器，保留故障卷，切回回滚镜像和原项目配置。数据库不兼容时按 7.4 恢复到新卷。不要点清空数据、删除卷或重新创建团队。

### 7.2 运维使用 Compose 更新

在原部署仓库和原 Compose 项目上下文执行，沿用相同的项目名、配置文件与环境文件。先确认工作区干净，`RELEASE_TAG` 由运维设为 GitHub Releases 中完整标签。以下示例针对命名卷，绑定目录挂载请改用存储平台的整目录冷备。

```bash
set -eu
: "${RELEASE_TAG:?请先指定完整发布标签}"
git fetch --tags
git diff --quiet && git diff --cached --quiet || exit 1
git rev-parse --verify "$RELEASE_TAG^{commit}"
cid=$(docker compose ps -q devpulse-hub)
test -n "$cid"
vol=$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/data"}}{{.Name}}{{end}}{{end}}' "$cid")
test -n "$vol"
docker volume inspect "$vol" >/dev/null
rollback="devpulse-hub:rollback-$(date +%Y%m%d%H%M%S)"
image=$(docker inspect -f '{{.Config.Image}}' "$cid")
docker image tag "$(docker inspect -f '{{.Image}}' "$cid")" "$rollback"
old=$(git rev-parse HEAD)
umask 077
archive=$(mktemp -d)
printf '记录原提交、镜像、回滚标签、原卷、冷备位置 %s %s %s %s %s\n' "$old" "$image" "$rollback" "$vol" "$archive"
docker pull debian:bookworm-slim
docker compose stop devpulse-hub
docker run --rm -v "$vol:/data:ro" debian:bookworm-slim tar czf - -C /data . >"$archive/data.tgz"
tar tzf "$archive/data.tgz" >"$archive/files"
grep -Fx './hub.db' "$archive/files"
grep -Fx './.hub-secret.key' "$archive/files"
git switch --detach "$RELEASE_TAG"
export DEVPULSE_BUILD_COMMIT=$(git rev-parse HEAD)
docker compose build devpulse-hub
docker compose up -d --no-build --force-recreate devpulse-hub
docker compose ps devpulse-hub
```

保存输出的回滚信息并将冷备移到受限持久存储，勿只留在临时目录。若构建失败且尚未替换容器，切回原提交后启动原容器。

### 7.3 验收与产品内自检

- 从桌面实际访问的基址检查 `GET /api/health`，保留部署子路径，例如 `https://<团队域名>/devpulse/api/health`。确认 `ok` 为真、`commit` 对应目标、`features` 包含 `replica_backup`、团队 ID 未变。若意外出现空团队，立即停服检查挂载。这里的 `initialized` 仅说明团队已创建。
- 升级管理员桌面，进入「团队 → 备份」。卡片读取鉴权的 `GET /api/replica/status`。接口不可用时先检查登录、反代和镜像，不能据此判断没有副本。Hub 启动会补表，不会自动创建恢复根或首份快照。
- 仅在显示「尚未初始化」时，由管理员输入并确认至少 12 字符的独立强口令，点「保存恢复文件并一键初始化」，选择全新文件名。原生层生成随机恢复根，用 Argon2id 和 XChaCha20-Poly1305 加密保存为 `.dp-recovery`，回读通过才提交恢复公钥。Hub 在管理员授权下用一次性创世签名身份封存密钥库并创建快照。文件和口令分开离线保管，均不上传。网络中断请先刷新并用保留的文件演练，避免误用未生效的文件。
- 分批升级成员桌面。保持登录，启动约 15 秒后和其后每 15 分钟检查一次，也可点「同步到本机」。最新密文包保存在数据目录 `team-replicas/<team_id>/replica.db` 的 `backup_slot`。首次信任已认证连接提供的签名公钥，后续检测签名变化或回退会拒收。签名、密钥库外层、密文哈希与 Merkle 校验及落盘回读通过才提交回执。生产使用 HTTPS。
- 卡片只统计最新快照最近 24 小时内有效账号的客户端自报回执，同一账号同一安装去重。多台设备可属于同一成员。零回执也可能是客户端离线、未升级或回执过期。快照超过 24 小时会提示过期。Hub 每小时检查一次，距上次快照满一天且数据有变化时自动生成新快照；管理员也可手动生成，生成后重新统计。Hub 只保留最新一份完整快照，更早的只留最近 14 份签名清单。快照沿用已封存的飞书凭据；凭据改过后备份页会提示，管理员用恢复文件和口令点「重新封存」即可更新。保留定期整卷备份。
- 在管理员端选择「只读恢复演练」，提供同一团队文件和口令，确认最新快照能校验授权、打开密钥库并解密各流。演练不会重建 Hub。口令状态代表配置记录，不能证明文件仍在。已有其他恢复方案的团队继续使用原流程，卡片不会覆盖初始化。尚未记录大小的快照显示未知。恢复根和主口令均不可通过状态接口取回。

### 7.4 回滚

保持停写。先停止新服务，另存故障卷并确认是否已有新增写入。若数据兼容且无跨版本迁移，使用 7.2 记录的变量恢复原镜像和配置。以下适用于可重新打标签的 Compose 构建镜像。

```bash
docker compose stop devpulse-hub
git switch --detach "$old"
docker image tag "$rollback" "$image"
docker compose up -d --no-build --pull never --force-recreate devpulse-hub
```

若需回退数据库，**在启动旧镜像前**先恢复升级前整卷。将下列命令生成的新卷作为原 Compose 项目中 `devpulse-hub-data` 的外部卷（顶层卷设置 `external: true` 和实际 `name`），确认挂载后再启动。旧卷保留用于核对差异。冷备之后的写入需先评估和补录。

```bash
restored=$(docker volume create)
docker run --rm -i -v "$restored:/data" debian:bookworm-slim tar xzf - -C /data <"$archive/data.tgz"
printf '恢复卷 %s\n' "$restored"
```

验收原团队 ID、管理员登录、项目和飞书配置，再开放写入。禁止 `docker compose down -v`。不要把恢复接口当作初始化备份入口。

### 7.5 服务器丢失后从备份重建

适用于旧服务器和冷备都不可用的情况。旧服务器仍能运行时请用换服务器迁移，数据更完整。

1. 部署一个全新的空白 Hub（版本须在 `/api/health` 的 `features` 中列出 `backup_restore`），不要点「创建团队」。
2. 在曾同步过备份的桌面打开「团队 → 备份」；已经连不上旧中心时，在重新登录页也有同样入口。点「服务器丢失？从备份重建团队中心」，填写新地址、新 Hub 的初始化口令（如有设置）和备份恢复口令，再选择 `.dp-recovery` 文件。
3. 中途断开可以直接重试，会从头重建。完成后恢复入口自动锁定，备份以新中心的身份重新封存，不用再初始化。
4. 备份不含密码。完成页会列出每位未停用成员的新密码，只显示一次，请复制后分别发给本人。成员在「更换中心地址」填入新地址并用新密码登录。

恢复范围是快照时刻的成员、项目、知识库、胶囊、需求、小附件和飞书配置。共享中心、审计日志和大于 256 KiB 的附件不在其中。旧服务器若重新启动，不要再让成员连接，成员桌面会拒绝它的旧快照。

---

## 8. 换服务器完整迁移（GHCR 镜像部署与迁移向导）

当团队需要更换云主机、迁移内网机器或更换域名时，推荐使用 **Hub 整站迁移向导**（`hub_migration`，Schema v8）。整个流程在桌面端可视化引导完成，无需手工拆库，且全程防双写、防双机器人、防连错团队。

> **Hub 同步升级要求**：开始迁移前，**旧 Hub 与新 Hub 均需运行包含 `hub_migration` 能力（Schema v8）的镜像**；桌面端需升级至包含迁移向导与地址切换校验的版本。建议顺序：**先冷备并升级旧 Hub → 用同一提交的 GHCR 镜像部署空白新 Hub → 升级超级管理员与成员桌面端**。

### 8.1 新服务器拉取 GHCR 镜像部署全新空白 Hub（Linux amd64）

ARM64 服务器暂改用源码构建（`DEVPULSE_BUILD_COMMIT=<完整40位提交> docker compose up -d --build`）。Linux amd64 服务器推荐直接拉取 GitHub Actions 验证并推送到 GHCR 的预构建镜像，免去在业务服务器上编译 Rust：

1. **确认目标镜像提交号**：在 GitHub Actions「Hub image」确认 `main` 上对应提交（40 位完整 SHA，记为 `TARGET_SHA`）已通过构建与洁净拉取验证。私有包先用具备 `read:packages` 权限的账号登录：
   ```bash
   docker login ghcr.io
   ```
2. **准备部署目录与配置（仅用于全新空白新中心）**：
   ```bash
   mkdir -p /opt/devpulse-hub-new && cd /opt/devpulse-hub-new

   cat > .env <<'EOF'
   DEVPULSE_HUB_IMAGE=ghcr.io/timonx-xx/miaomo-hub:sha-<替换为完整40位提交号>
   DEVPULSE_HUB_PORT=7878
   # 强烈建议设置一次性强口令，防止空白新中心在导入迁移包前被公网未授权初始化
   DEVPULSE_HUB_SETUP_TOKEN=<替换为至少24位随机口令>
   TZ=Asia/Shanghai
   EOF

   cat > docker-compose.yml <<'EOF'
   services:
     devpulse-hub:
       image: "${DEVPULSE_HUB_IMAGE}"
       container_name: devpulse-hub
       restart: unless-stopped
       ports:
         - "127.0.0.1:${DEVPULSE_HUB_PORT:-7878}:7878"
       environment:
         DEVPULSE_HUB_LISTEN: "0.0.0.0:7878"
         DEVPULSE_HUB_DATA: "/data"
         DEVPULSE_HUB_SETUP_TOKEN: "${DEVPULSE_HUB_SETUP_TOKEN:-}"
         TZ: "${TZ:-Asia/Shanghai}"
       volumes:
         - devpulse-hub-data:/data
       healthcheck:
         test: ["CMD", "/usr/local/bin/devpulse-hub", "--healthcheck"]
         interval: 30s
         timeout: 5s
         start_period: 5s
         retries: 3
   volumes:
     devpulse-hub-data:
   EOF
   ```
3. **拉取镜像并启动（禁止本地误构建）**：
   ```bash
   docker compose pull devpulse-hub
   docker compose up -d --no-build --pull never devpulse-hub
   docker compose ps
   ```
4. **配置 HTTPS 反向代理与大请求体上限**：
   Nginx/Caddy 转发至 `127.0.0.1:7878` 时，如团队包含较多胶囊附件，请将单次请求体上限放宽至至少 `512M`（Nginx：`client_max_body_size 512m; proxy_read_timeout 600s;`），避免上传 `.dpmig` 迁移包时被代理返回 413/504。
5. **核对空白新中心健康状态**：
   ```bash
   curl -fsS https://<新域名>/api/health
   ```
   必须同时满足：`ok: true`、`initialized: false`、`closed: false`、`schema >= 8`、且 `features` 包含 `"hub_migration"`。**切勿在浏览器或客户端对新中心点击「初始化中心」**，保持空白状态供迁移向导导入。

### 8.2 使用桌面端「换服务器完整迁移向导」执行搬迁

仅团队**超级管理员**可执行导出、冻结、封存与回滚：

1. **打开向导**：进入 **团队管理**，点右上角 **团队菜单 → 迁移到新服务器…**（或「备份」页底部入口；v0.2.138 及更早版本在「项目」页顶部卡片点 **迁移服务器…**）。
2. **第 1 步 · 检查范围与探测新中心**：
   - 核对旧中心实时条目统计与迁移范围清单；
   - 填写新服务器地址并点 **探测新中心**，确认显示「新中心就绪：全新空白实例」；
   - 设置至少 8 位**迁移包加密口令**（支持一键随机生成与复制；导出和导入共用），如新中心设置了 `DEVPULSE_HUB_SETUP_TOKEN` 一并填入；
   - 保持勾选 **「导出前自动只读冻结旧中心并断开旧中心飞书长连接」**。
3. **第 2 步 · 冻结旧中心并一键生成 `.dpmig` 迁移包**：
   - 点击 **冻结旧中心并一键生成迁移包** 并选择本地保存路径；
   - 旧中心立即切入只读冻结态（所有业务写入与飞书回调返回 `HTTP 423 Locked` 防双写），同时**立即断开旧中心飞书 WebSocket 长连接**（防止双机器人同时响应）；
   - 原生层将加密迁移包以 `0600` 权限落盘并回读验签，展示数据库/主密钥/附件集合 SHA-256 哈希与完整条目计数清单。
4. **第 3 步 · 导入新中心并校验计数哈希**：
   - 点击 **开始导入新中心并校验**（支持中途中断后重新加载已有 `.dpmig` 文件续传）；
   - 新中心先在隔离暂存库解密并逐项核验 5 项 SHA-256 哈希、全量条目计数、飞书加密配置与多端备份密钥材料的可解密性；**任何一项失败立即中止且新中心保持完全空白**；
   - 校验全部通过后，原子落盘全部胶囊加密附件对象（回读验签）、替换 `.hub-secret.key` 与主库、重建只读连接池、清空旧登录令牌，并在勾选开启时**于新中心自动重连飞书长连接**。
5. **第 4 步 · 封存旧中心、切换本机与导出迁移报告**：
   - 核对新旧中心逐项计数对比表（全部 ✓ 一致）；
   - 点击 **封存旧中心并向成员广播新地址**（旧中心进入 `migrated` 只读封存态并在 `/api/health` 广播 `migrated_to`，在线成员顶栏立刻出现一键切换提示）；
   - 点击 **将本机切换到新中心并重新登录** 验收；
   - 一键复制 **Markdown 迁移报告**（留档审计）与 **成员切换通知**（发到团队群）。

### 8.3 数据迁移范围清单（显式边界）

| 数据类别 | 换服务器迁移向导（`.dpmig`） | 多端加密备份快照（灾备兜底） | 迁移后说明与注意事项 |
| --- | :---: | :---: | --- |
| 团队元数据、`team_id`、超级管理员归属 | ✅ 完整迁移 | ✅ 包含 | 保持同一 `team_id`，防成员连错团队 |
| 成员账号与密码哈希、停用状态、有效邀请码 | ✅ 完整迁移 | ⚠️ 不含密码哈希 | 整站迁移后成员用**原用户名与密码**直接登录 |
| 项目、成员权限、环境分支映射、共享知识库与修订 | ✅ 完整迁移 | ✅ 包含 | 全部保留，成员本机仓库目录绑定自动续用 |
| 协作胶囊、回复、需求拆解批次与 ≤256 KiB 小附件 | ✅ 完整迁移 | ✅ 包含 | 完整保留编号 `#H-xx` 与状态 |
| 协作胶囊 **>256 KiB 大附件加密磁盘对象** | ✅ 完整迁移并回读验签 | ❌ 仅元数据哈希 | 随 `.dpmig` 打包迁移并校验 `attachments_merkle_sha256` |
| **共享中心**条目、历史版本、文件对象与审计日志 | ✅ 完整迁移 | ❌ 不包含 | 多端备份快照不含共享中心与审计，换服务必走迁移向导或整卷冷备 |
| 飞书应用加密配置（`.hub-secret.key` + 密文）、成员绑定、项目飞书源、卡片状态 | ✅ 完整迁移 | ✅ 含密文（不含卡片运行态） | 长连接（WebSocket）旧中心自动断开、新中心自动重连 |
| 多端备份密钥材料（`replica_*` 清单/保险箱/证书链） | ✅ 完整迁移 | ✅ 自身即快照 | 原 `.dp-recovery` 恢复文件与口令继续有效 |
| 在线登录令牌（`tokens`）、临时限流/OAuth state/绑定口令 | ❌ 安全清零 | ❌ 不包含 | 防跨中心重放；成员切新地址后重新登录一次即可 |
| 飞书开放平台 **HTTP 事件回调 URL** / OAuth 重定向地址 | ❌ 外部平台配置 | ❌ 外部平台配置 | 如除 WebSocket 外额外配了公网回调 URL，请到飞书开放平台改为新 Hub 地址 |
| 成员本机代码仓库、本地任务与桌面端普通对话 | ❌ 驻留成员本机 | ❌ 驻留成员本机 | 从不上传 Hub；原地切换地址后保留原团队空间与目录绑定（注：仅团队飞书派活的 Agent 本轮最终回复经凭据脱敏后保存在 Hub 的 `feishu_dispatches.result_full` 以便渲染卡片与本人查阅，随整站迁移保留） |

### 8.4 成员端地址切换与 `team_id` 一致性校验

- **在线成员（旧中心已封存或冻结）**：打开「团队管理」页顶部会出现迁移横幅，点 **立即切换到新地址**（或点右上角 **团队菜单 → 更换中心地址…**）。
- **离线/旧中心已关机成员**：进入「重新连接」页，直接把地址框改为新地址并点 **测试连接并校验团队**。
- **防连错团队护栏**：点击 **测试连接并校验团队** 时客户端探测新中心 `/api/health` 并强制比对 `team_id`。若目标中心属于其他团队，系统直接拦截切换（防止混用本地项目空间）；确认 `team_id` 一致后，输入原用户名密码点击 **切换并重新登录** 即可自动同步项目与共享知识库，**本机代码目录绑定与历史任务零丢失**。

### 8.5 迁移失败回滚与防双机器人纪律

- **导入前或导入校验失败**：新中心保持完全空白、旧中心数据原封未动。超级管理员在迁移向导左下角点击 **回滚：解冻旧中心继续服务**（对应 `POST /api/migration/unfreeze`），旧中心立即恢复读写并自动重连飞书长连接。
- **新中心已成功导入但决定回退旧中心**：**必须先在服务器停止新 Hub 容器（`docker compose stop devpulse-hub`）**，确认新中心飞书长连接已下线后，再对旧中心执行解冻回滚，严禁新旧两台 Hub 同时连着同一个飞书机器人。
- 迁移彻底验收稳定后，新中心可将 `.env` 中的 `DEVPULSE_HUB_SETUP_TOKEN` 移除（已完成导入后 `/api/migration/import` 与 `/api/setup` 均已永久锁定），并离线妥善保管或安全删除本地 `.dpmig` 迁移包文件。
