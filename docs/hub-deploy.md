# DevPulse Hub 部署与管理教程

DevPulse Hub 是 DevPulse v2 的自托管团队中心（单 Rust 二进制 + SQLite WAL），提供账号与权限、邀请码、通讯录在线状态、`#H-xx` 协作胶囊接力与团队任务动态同步。

Hub **不存储代码、不存储会话内容、不代理个人模型订阅**，仅保存账号、邀请码、协作胶囊与任务元数据。

---

## 1. Docker Compose 快速部署（推荐）

前置要求：服务器已安装 Docker Engine 24+ 与 Docker Compose v2（`docker compose version`）。

### 1.1 拉取代码并启动

首次启动前可通过宿主机环境或部署平台设置 `DEVPULSE_HUB_SETUP_TOKEN`。设置非空值后，首位管理员须在团队页填写初始化口令，API 对应 `POST /api/setup` 的 `setup_token` 字段。未设置时保留首次注册流程。请通过 HTTPS 传输口令与登录凭据。登录限流使用连接来源 IP 和用户名，反向代理后的用户可能共享来源 IP。

桌面端默认发送任务标题与状态，可在团队页关闭后续同步。关闭后已发送的记录仍在中心。Hub 的事件通知和飞书事件去重记录保留 30 天，服务收到请求时每小时最多清理一次。

在仓库根目录（`main` 分支）执行：

```bash
docker compose up -d --build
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

正常返回示例（首次部署 `initialized` 为 `false`）：
```json
{"commit":null,"features":["owner","audit","store","store_mcp","store_scan","store_history"],"initialized":false,"ok":true,"schema":7,"service":"devpulse-hub","version":"0.2.0"}
```

`healthy` 只说明有程序在运行，不说明是哪一版。`commit` 是构建当前程序的源码提交，应与部署目录的 `git rev-parse HEAD` 一致；没有这个字段说明运行的仍是旧程序。更新脚本会自动传入并核对，手动升级请执行：
```bash
git pull && DEVPULSE_BUILD_COMMIT=$(git rev-parse HEAD) docker compose up -d --build
```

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

#### 环境变量一览
| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `DEVPULSE_HUB_LISTEN` | `0.0.0.0:7878` | 监听地址与端口（CLI `--listen` 优先级更高） |
| `DEVPULSE_HUB_DATA` | `/data`（裸机默认 `./hub-data`） | SQLite 数据目录（CLI `--data` 优先级更高） |
| `DEVPULSE_HUB_PORT` | `7878` | `docker-compose.yml` 宿主机映射端口 |
| `TZ` | `Asia/Shanghai` | 容器时区 |

> 团队版飞书配置（App ID / App Secret / Verification Token / Encrypt Key）不再通过环境变量配置，而是由管理员在 DevPulse 客户端 **「团队 → 飞书配置」** 或 **「设置 → 飞书文档」** 在线填写，Hub 以 Encrypt-then-MAC 加密存入 `/data/hub.db`（主密钥位于 `/data/.hub-secret.key`，Unix `0600` 权限），保存后立即生效。

---

## 2. 二进制裸机部署（可选）

如果服务器不方便运行 Docker，可直接编译单二进制：

```bash
cargo build -p devpulse-hub --release
./target/release/devpulse-hub --listen 0.0.0.0:7878 --data ./hub-data
```

可配合 `systemd` 托管（收到 `SIGTERM` 会自动优雅退出并完成连接收尾）。

---

## 3. HTTPS 反向代理（公网 / 跨网段推荐）

局域网内可直接填写 `http://<服务器IP>:7878`；若经公网访问，建议前置 Nginx / Caddy 提供 HTTPS，并将 Hub 仅绑定到本机（如 `127.0.0.1:7878:7878`）。

Caddy 示例（自动签发证书）：
```caddyfile
hub.example.com {
    reverse_proxy 127.0.0.1:7878
}
```

Nginx 示例：
```nginx
server {
    listen 443 ssl http2;
    server_name hub.example.com;

    location / {
        proxy_pass http://127.0.0.1:7878;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
    }
}
```

---

## 4. 首次初始化与管理员日常管理

所有管理操作均可直接在 DevPulse 桌面端完成，无需登录服务器操作数据库。

### 4.1 首次初始化（创建首个管理员）
1. 打开 DevPulse 桌面端，进入左侧 **团队** 页。
2. 切换到 **初始化中心** 标签。
3. 填写团队中心地址（如 `http://192.168.1.10:7878` 或 `https://hub.example.com`）、用户名、显示名和密码（至少 6 位），点击 **连接**。
4. 首位初始化用户自动成为 **超级管理员**；此后 `/api/setup` 自动锁定，其他成员只能通过邀请码注册。

### 4.2 邀请码管理（团队 → 邀请码）
管理员登录后，顶栏会出现 **邀请码** 标签页（或在「通讯录」右上角点 **管理邀请码**）：
- **生成邀请码**：选择分配角色（普通成员；管理员仅限超级管理员选择）、设置可用次数（`1–100`，支持 1/5/10 快捷预设）与有效期（`1–720` 小时即最长 30 天，支持 1 小时/24 小时/3 天/7 天/30 天快捷预设），点击生成后自动复制到剪贴板。
- **邀请码列表**：查看全部邀请码及其状态（`有效` / `已用完` / `已过期` / `已作废`）、已用次数、创建人与有效期，支持按状态筛选及一键复制。
- **作废邀请码**：对不再需要的有效邀请码点击 **作废**，确认后立即失效，无法再用于注册。

新成员在桌面端 **团队 → 邀请码加入** 输入团队中心地址、邀请码、用户名、显示名和密码即可加入。

### 4.3 成员管理（团队 → 通讯录）
角色分三层：超级管理员（唯一）、管理员（多个）、成员。管理员只能管理普通成员；任免、停用、注销管理员，生成管理员邀请码和关闭团队仅限超级管理员。

- **移交超级管理员**：输入本人密码后发起，对方在 72 小时内到团队页接受。生效后原超级管理员保留为管理员，双方需重新登录。
- **超级管理员失联**：没有线上抢占入口。先停服并备份，再在服务器执行 `devpulse-hub --data ./hub-data owner set <用户名>`；Docker 部署执行 `docker compose run --rm devpulse-hub owner set <用户名>`。该操作会写入审计。
- **灾备重建后**：免密归队的账号没有可用密码，不能线上发起移交，同样使用上述命令。
- **审计日志**：在团队页「更多操作」查看，没有修改和删除入口。能直接操作数据库文件的服务器维护者仍可绕过，因此不等同于防篡改。

通讯录可执行以下操作（不允许修改或注销自己）：
- **角色调整（设为管理员 / 改为成员）**：立即生效并强制该成员所有设备重新登录；降级为普通成员时，其此前签发的有效邀请码自动作废。
- **停用 / 启用**：停用后立即踢下线、拒绝登录与接收胶囊、从团队任务隐藏并作废其签发的有效邀请码；后续可随时点击 **启用** 恢复账号。
- **吊销令牌**：保持账号启用，但强制该成员所有已登录设备重新认证。
- **注销**：永久删除该成员账号，并清理其登录令牌、同步任务、待投递提醒与飞书绑定，同时作废其签发的有效邀请码（操作不可恢复；历史 `#H-xx` 协作胶囊完整保留，对方名字显示为「已注销成员」；原用户名可重新注册）。

### 4.4 团队飞书配置（团队 → 飞书配置 / 设置 → 飞书文档）
管理员可直接在客户端内配置团队版飞书应用：
- 在表单中填写 **App ID**、**App Secret**、**Verification Token** 与 **Encrypt Key**（留空保持已存密钥不变，支持单项清除或一键清空），敏感字段经 Encrypt-then-MAC 加密存入 `/data/hub.db`，绝不回显明文，立即生效无需重启 Hub。
- 页面直接展示并支持一键复制 **事件订阅回调地址**（`<Hub地址>/api/feishu/events/callback`）与 **OAuth 重定向参考地址**，供直接填写到飞书开放平台。
- 备份数据时保留整个 `/data` 目录（同时包含 `hub.db` 与 `.hub-secret.key`）即可完整迁移已加密的飞书配置。

---

## 5. 升级与备份

### 备份数据库
SQLite 使用 WAL 模式，建议在容器停止时备份，或使用 `sqlite3` 在线热备（避免直接拷走不完整的 `-wal` 文件）：

```bash
# 方式 A：短暂停机备份命名卷
docker compose stop devpulse-hub
docker run --rm \
  -v "$(basename "$PWD")_devpulse-hub-data:/data:ro" \
  -v "$PWD/backups:/backup" \
  debian:bookworm-slim \
  tar czf "/backup/hub-$(date +%Y%m%d-%H%M%S).tar.gz" -C /data .
docker compose start devpulse-hub
```

### 升级版本
```bash
git pull
docker compose up -d --build
```
Hub 启动时会自动对旧版 `hub.db` 执行无损兼容补列（如 `capsules.context_json`、`invites.revoked_at`），无需手工执行迁移脚本。

### 用更新脚本检查与升级

`deploy/hub/devpulse-upgrade.sh` 供更新面板或管理员调用，默认跟踪 `main`。

```bash
sudo install -m 755 deploy/hub/devpulse-upgrade.sh /usr/local/bin/devpulse-upgrade.sh
sudo install -m 644 deploy/hub/upgrade.conf.example /etc/devpulse-upgrade.conf   # 已有配置时不要覆盖
sudo devpulse-upgrade.sh check      # 只检查，输出一行 JSON
sudo devpulse-upgrade.sh upgrade    # 拉代码、重建容器、等健康检查
```

用拥有 `/opt/DevPulse` 的账号运行；换账号时 git 会以目录属主不符为由拒绝，脚本会把原因放进 `reason`。升级前先按上文备份数据。

| `status` | 含义 | 面板应显示 |
| --- | --- | --- |
| `up_to_date` | 取到了远端版本，与本地一致，且上次升级已完成 | 已是最新 |
| `update_available` | 远端有新版本 | 有新版本 |
| `upgrade_incomplete` | 代码已更新，但上次重建或健康检查没成功 | 升级未完成，请重试 |
| `check_failed` | 没取到远端或本地版本，退出码 1 | 检查失败，并显示 `reason` |
| `upgrade_failed` | 升级没完成，退出码 1 | 升级失败，并显示 `reason` |

面板只有拿到 `up_to_date` 才能显示「已是最新」；输出为空、不是 JSON 或出现其他取值时，一律按检查失败处理。

- 配置写着已删除的旧分支 `v2-rust` 时，脚本自动改成 `main`，原文件备份为 `/etc/devpulse-upgrade.conf.bak-<时间>`。
- 部署目录有本地改动时拒绝升级。自定义端口、挂载请写进 `.env` 或 `docker-compose.override.yml`。
- 失败后不会自动退回旧版，因为数据库可能已迁移。升级前的代码版本保留在 `refs/devpulse-upgrade/<时间>`。
- 日志在 `/var/log/devpulse-upgrade.log`。

### 旧更新面板改为跟踪 main

服务器上自行部署的旧面板不在本仓库里，升级 Hub 不会改到它。先找出写着旧分支名的文件：

```bash
sudo grep -rnI --exclude-dir=.git --exclude-dir=target "v2-rust" /opt /etc/systemd/system /etc/cron* /var/spool/cron /usr/local 2>/dev/null
sudo grep -rlI --exclude-dir=.git "devpulse-upgrade" /opt /etc /usr/local /root 2>/dev/null
git -C /opt/DevPulse branch --show-current; git -C /opt/DevPulse config --get-all remote.origin.fetch
```

第二条列出的文件里，写入 `/var/log/devpulse-upgrade.log` 的就是面板或它调用的脚本。推荐把其中的检查、升级命令换成上面的脚本；只想最小改动时：

1. 备份该文件，把跟踪分支 `v2-rust` 改成 `main`（`origin/v2-rust` 改成 `origin/main`）。版本号标签 `v…-v2-rust.…` 里的同名片段不要改。
2. 找到比较版本的判断，补上「远端版本为空即检查失败」，不要让空值落进「已是最新」分支。
3. 让部署目录切到 `main`：

```bash
cd /opt/DevPulse && git status --short      # 有改动先处理
git remote set-branches origin main && git fetch origin
git checkout -B main origin/main
```

4. 改的是 systemd 单元时执行 `sudo systemctl daemon-reload`，再重启面板服务。

---

## 6. 常见问题

| 现象 | 排查与处理 |
| --- | --- |
| 容器启动报 `Permission denied` 无法写入 `/data` | 使用宿主机目录挂载时，执行 `sudo chown -R 10001:10001 ./hub-data`（容器以 UID `10001` 运行） |
| 桌面端提示「无法连接团队中心」 | 确认服务器防火墙已放行 `7878` 端口，并在宿主机 `curl http://127.0.0.1:7878/api/health` 验证 |
| 登录连续失败后提示 429 | 同一用户名 60 秒固定窗口内最多允许失败 5 次，等待窗口结束即可重试 |
| 成员被误停用 | 管理员在 **团队 → 通讯录** 点击该成员行的 **启用**，成员重新登录即可 |
| 共享中心提示程序缺少能力，但更新面板显示已是最新 | 代码更新了但容器没有重建。按 1.2 执行重建命令，再确认 `/api/health` 的 `features` 含 `store` |
| 全部管理员忘记密码 | 在宿主机备份 `hub.db` 后如需重置，清空 `/data/hub.db*` 重启容器再重新初始化 |

## 桌面与 Hub 升级顺序

先升级 Hub，再分批升级桌面。协议号独立于安装包版本。桌面登录和恢复连接前读取匿名 GET /api/health，成功结果按地址缓存 60 秒。业务请求和 SSE 携带 X-DevPulse-Protocol，Hub 对越界请求返回 426。

| 桌面协议 | Hub 接受范围 | 操作 |
| --- | --- | --- |
| 旧版无请求头 | 当前 1–1 | 保留旧接口兼容，尽快更新桌面 |
| 当前 1 | 旧版无范围或上限低于 1 | 先升级 Hub |
| 当前 1 | 含 1 | 可连接 |
| 当前 1 | 下限高于 1 | 先升级桌面 |

### Schema v6：三层角色、审计与共享中心

必须先升级 Hub，再升级桌面端。首次启动自动备份为 `hub.db.pre-v6-*.bak`，失败自动回滚。
- 最早创建的已启用管理员自动成为超级管理员，并通知全部管理员。人选不对时，用移交或 `owner set` 更换。没有已启用管理员时留空，由 `owner set` 指定。
- 管理员不能再任免、停用、注销其他管理员，也不能关闭团队；未用完的管理员邀请码在升级时作废。
- 旧桌面端可继续使用，但「转让管理员」会提示升级桌面端。新桌面端连接旧 Hub 时，共享中心提示先升级 Hub，其余功能照旧。
- 新增 `owner_transfers`、`audit_logs`、`store_items`、`store_versions`、`store_blobs`。共享中心条目与审计只随 `hub.db` 备份，不进入全员加密副本；超级管理员会进入副本。
- 反向代理需允许至少 8 MiB 的请求体，否则较大的技能无法上架。

迁移后旧版 Hub 会拒绝打开 v6 库，回退须恢复升级前的 `hub.db.pre-v6-*.bak`。

### Schema v7：共享中心安全扫描

先升级 Hub，再升级桌面端。首次启动自动备份为 `hub.db.pre-v7-*.bak`，失败自动回滚；迁移只给 `store_versions` 增加 `scan_json` 一列。旧版 Hub 会拒绝打开 v7 库，回退须恢复该备份。

- 上架、发新版本时由 Hub 重新扫描，不采信桌面端结论。密钥、本机用户路径和破坏系统的命令直接拒绝。公网或内网 IP、设备标识、提示词注入等提醒须确认，随版本保存。
- 升级前发布的版本没有历史扫描记录，恢复上架时仍会复扫。
- 扫描只匹配已知模式，不代表内容安全。

### Schema v5：胶囊类别

Hub 库版本由 v4 升至 v5：新增 `capsules.category`，首次启动时先自动备份，再按存量标题前缀回填类别，不改标题与更新时间。
先升级 Hub，再升级桌面端。桌面端先升级时仍可发胶囊和按标题前缀显示类别，但旧 Hub 不保存类别字段，飞书提单也不会自动归类；Hub 升级时会按标题前缀补齐。
迁移后旧版 Hub 会拒绝打开 v5 库，回退须恢复升级前的 `hub.db.pre-v5-*.bak`。

## 升级失败与恢复入口

1. 单实例停服，冷备整个数据卷（含隐藏文件、WAL、.hub-secret.key），保留旧镜像。保证有足够空间容纳整库副本。
2. 启动新版时，已有库跨 schema 版本会在首条迁移前通过 SQLite Backup API 写入同目录 `hub.db.pre-v版本-毫秒.bak`，包含已提交 WAL。备份失败停止启动。迁移报错自动恢复并退出。检查启动日志中的路径和回滚结果。已回滚可直接换回旧镜像。
3. 进程异常中断或自动恢复失败时，先停止所有实例并另存故障卷。选择本次升级前的备份，用 `sqlite3 "$BACKUP" 'PRAGMA integrity_check;'` 确认返回 ok。新建空数据卷，复制该文件为 hub.db，恢复配套的 .hub-secret.key（权限 0600）及其他配置并保持服务账号属主。不要混入故障库的 -wal、-shm。也可直接恢复完整冷备卷。
4. 挂载恢复卷并启动匹配的旧镜像。验证 /api/health 的 team_id、管理员登录、项目和飞书配置，再开放写入。恢复会丢弃备份之后的写入。备份含敏感数据，限制访问，验收后按保留策略清理。

## 7. 团队全员完整加密副本与一键重建 Hub（Schema v4 · R0–R3）

自 Schema `v4` 起，Hub 内置全员完整加密快照、三级信封分级解密（L1 公开授权数据 / L2 盲化私有项目与双人私密胶囊 / L3 `SealedHubVault` 飞书密钥与 Hub 权威延续根）、签名事件因果哈希链与空白 Hub 一键灾备重建能力（详见 [docs/plan-team-replica-recovery.md](plan-team-replica-recovery.md)）。

### 7.1 Hub 迁移与部署顺序（强制先升级 Hub、再升级桌面端）

1. **停服冷备原数据卷**：升级前停止旧 `devpulse-hub` 实例，完整备份 `/data` 目录（同时含 `hub.db`、`-wal`、`-shm` 与 `.hub-secret.key`）。
2. **先部署新版 Hub（Schema v3 → v4 自动备份迁移）**：
   - 启动新版 `devpulse-hub` 时，`upgrade.rs` 检测到 `PRAGMA user_version < 4` 会先通过 SQLite Backup API 在同目录生成 `hub.db.pre-v4-<ms>.bak`（Unix `0600`），再幂等追加 `replica_*` 全部新表（零改动既有业务表与飞书配置）；若任一迁移步骤报错将自动回滚至备份并退出。
   - 验证 `GET /api/health` 返回 `ok: true`、`initialized: true` 且 `team_id` 与升级前一致。
3. **再分批升级桌面端与初始化灾备根**：
   - 未升级旧客户端继续兼容原有协议读写；新版客户端登录后自动通过 `POST /api/replica/devices/register` 上报本机 `(Ed25519, X25519)` 设备公钥（私钥锁入 OS Keychain）。
   - 首位管理员在本地内存生成灾备根、分发 `M-of-N` Shamir 托管分片（<=5 人默认 `2-of-3`，>=6 人默认 `3-of-5`）并离线存档 256-bit 恢复主口令救援卡（`dp-recovery-v1:...`，强制 `Argon2id >= 256 MiB`），随后密封 L3 `SealedHubVault`（`POST /api/replica/vault`）并触发首次全量快照构建（`POST /api/replica/snapshot/build`）。
   - 全体成员客户端随后经 `GET /api/replica/snapshot`、`POST /api/replica/handshake` 与 SSE `replica.stream_updated` 静默维护本机零明文加密副本（`<data_dir>/team-replicas/<team_id>/`，默认 1 GiB 软配额 / 85% 水位修剪 180 天前已淘汰中间修订）。

### 7.2 整机损毁一键满血重建顺序

1. 在全新空数据卷启动空白 `devpulse-hub` 容器，确认 `GET /api/recovery/status` 返回 `recovery_open: true`。
2. 任意幸存成员（普通成员亦可）导出本机完整加密快照并完成四层完整性签名预检；经法定人数 `M-of-N` 分片或 256-bit 恢复主口令解封 L3 `SealedHubVault` 并验证管理员内层签名。
3. 依次调用 `POST /api/recovery/init`（恢复 `.hub-secret.key` 与飞书配置、签发 `TeamEpochCertificate(epoch+1)` 并退役旧 Hub 签名子钥）→ `POST /api/recovery/import-blobs` → `POST /api/recovery/import-events` → `POST /api/recovery/finalize`（永久锁定恢复入口、自动重连飞书长连接并签发 `dp-rebind://...`）。
4. 其余成员凭 `dp-rebind://...` 验签接入并通过 `/api/auth/device-{challenge,verify}` 免密归队、自动补推离线签名事件并合并 DAG；若原旧服务器意外复活，向其推送 `POST /api/replica/fencing-check` 使其立即进入 `fenced_readonly` 自锁防脑裂。

### 7.3 两类离职运维动作

- **普通成员离职**：调用 `POST /api/replica/offboard/rotate`（`was_admin_or_custodian: false`），推进 `team_epoch + 1` 并向在线端下发签名吊销回执执行本地钥匙串清空与副本密码学粉碎，无需改动飞书后台。
- **管理员或持片骨干离职**（目标为管理员时须由超级管理员操作，超级管理员须先移交）：调用 `POST /api/replica/offboard/rotate`（`was_admin_or_custodian: true`），推进 `team_epoch + 1` 与 `recovery_gen + 1` 并退役旧 Hub 签名子钥，随后按返回的核销清单前往飞书开放平台重置 `App Secret` 与 `Encrypt Key` 并重封新版 `SealedHubVault`。
