# DevPulse Hub 部署与管理教程

DevPulse Hub 使用 Rust 和 SQLite WAL，提供账号与权限、项目、提单、协作胶囊、共享知识库、共享中心和备份接口。Hub 存储主动分享的内容（包括技能脚本）、团队元数据、加密快照和校验回执。Agent 在成员机器执行，不通过 Hub 代理模型订阅。

已有部署直接看[面板或 Compose 更新与回滚](#7-多端备份上线与回滚)。首次创建管理员使用的初始化口令和团队备份的恢复口令用途不同。

---

## 1. Docker Compose 快速部署（推荐）

前置要求：服务器已安装 Docker Engine 24+ 与 Docker Compose v2（`docker compose version`）。

### 1.1 拉取代码并启动

首次启动前可通过宿主机环境或部署平台设置 `DEVPULSE_HUB_SETUP_TOKEN`。设置非空值后，首位管理员须在团队页填写初始化口令，API 对应 `POST /api/setup` 的 `setup_token` 字段。未设置时保留首次注册流程。请通过 HTTPS 传输口令与登录凭据。登录限流使用连接来源 IP 和用户名，反向代理后的用户可能共享来源 IP。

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
| 多端备份状态和初始化 | `replica_backup` |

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

面板或 Compose 请按[多端备份上线与回滚](#7-多端备份上线与回滚)先核实原卷并冷备。团队管理员只需使用桌面「团队 → 备份」。

### 用更新脚本检查与升级

`deploy/hub/devpulse-upgrade.sh` 供更新面板或管理员调用，默认跟踪 `main`。

```bash
sudo install -m 755 deploy/hub/devpulse-upgrade.sh /usr/local/bin/devpulse-upgrade.sh
sudo install -m 644 deploy/hub/upgrade.conf.example /etc/devpulse-upgrade.conf   # 已有配置时不要覆盖
sudo devpulse-upgrade.sh check      # 只检查，输出一行 JSON
sudo devpulse-upgrade.sh upgrade    # 拉代码、重建容器、等健康检查
```

使用实际部署目录的属主账号运行；换账号时 git 会以目录属主不符为由拒绝，脚本会把原因放进 `reason`。升级前先按上文备份数据。

| `status` | 含义 | 面板应显示 |
| --- | --- | --- |
| `up_to_date` | 取到了远端版本，与本地一致，且上次升级已完成 | 已是最新 |
| `update_available` | 远端有新版本 | 有新版本 |
| `upgrade_incomplete` | 代码已更新，但上次重建或健康检查没成功 | 显示 reason，进行中时禁用升级按钮 |
| `check_failed` | 没取到远端或本地版本，退出码 1 | 检查失败，并显示 `reason` |
| `upgrade_failed` | 升级没完成，退出码 1 | 升级失败，并显示 `reason` |

面板只有拿到 `up_to_date` 才能显示「已是最新」；输出为空、不是 JSON 或出现其他取值时，一律按检查失败处理。

- 部署目录有本地改动时拒绝升级。自定义端口、挂载请写进 `.env` 或 `docker-compose.override.yml`。
- 面板调用的是服务器上安装的脚本。仓库更新后，待当前任务退出再重新执行上面的第一条 `install`，保留原配置。若面板内嵌了旧命令，改为调用已安装的脚本。使用 Linux、GNU `timeout`、`flock`、Docker Compose v2 和 BuildKit。所有入口须共用同一个 `STATE_DIR`。
- 日志默认在 `/var/log/devpulse-upgrade.log`，进度同时写到 stderr，stdout 只供解析最终 JSON。面板应持续读取 stderr，后台执行升级，避免 HTTP 请求超时中断任务。升级前的源码保留在 `refs/devpulse-upgrade/<时间>`，不能代替旧镜像与数据冷备。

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

### 可选的 GHCR 预构建（Linux amd64）

适合服务器编译慢、能访问 GitHub 和 GHCR 的部署。仍需拉取 Git 提交以更新 Compose 配置。ARM64 服务器暂用源码构建。

1. 在目标仓库的 Actions 手动运行 main 上的 **Hub image**，或设置仓库变量 `PUBLISH_HUB_IMAGE=true` 为每次 main 推送构建。需允许工作流写入 Packages。工作流启动临时容器验证 health 和完整提交后才推送 `ghcr.io/<小写组织>/<小写仓库名>-hub:sha-<完整提交>`。旧提交不会自动补发。
2. 确认目标提交已发布且部署账号可以拉取。私有包用部署账号单独执行 `docker login ghcr.io`，只授予读取权限，凭据不要写入升级配置。仅使用可信仓库，revision 标签用于版本核对，不能证明发布者身份。
3. 在升级配置加入 `IMAGE_REPO=ghcr.io/timonx-xx/devpulse-hub`（按实际仓库替换），可调 `PULL_TIMEOUT=300`。脚本核对 Compose 解析结果和镜像 revision 后才切换，启动后再核对 health。发布尚未完成、权限不足或提交不符时停止，不会自动编译。要恢复本地构建，删除该配置行。手动重建时也要显式传入同一完整 `DEVPULSE_HUB_IMAGE` 并使用 `--no-build --pull never`，避免误用本地镜像。

## 6. 常见问题

| 现象 | 排查与处理 |
| --- | --- |
| 容器启动报 `Permission denied` 无法写入 `/data` | 使用宿主机目录挂载时，执行 `sudo chown -R 10001:10001 ./hub-data`（容器以 UID `10001` 运行） |
| 桌面端提示「无法连接团队中心」 | 确认服务器防火墙已放行 `7878` 端口，并在宿主机 `curl http://127.0.0.1:7878/api/health` 验证 |
| 登录连续失败后提示 429 | 同一用户名 60 秒固定窗口内最多允许失败 5 次，等待窗口结束即可重试 |
| 成员被误停用 | 管理员在 **团队 → 通讯录** 点击该成员行的 **启用**，成员重新登录即可 |
| 共享中心提示程序缺少能力，但更新面板显示已是最新 | 代码更新了但容器没有重建。按第 7 节重建，再按 1.2 核对能力 |
| 全部管理员忘记密码 | 联系运维保全整卷并核实账号恢复方案，禁止清空数据库 |

## 桌面与 Hub 升级顺序

先升级 Hub，再分批升级桌面。协议号独立于安装包版本。桌面登录和恢复连接前读取匿名 GET /api/health，成功结果按地址缓存 60 秒。业务请求和 SSE 携带 X-DevPulse-Protocol，Hub 对越界请求返回 426。

遇到 HTTP 426 时，核对桌面发送的协议号是否在 Hub 声明的 `protocol_min` 和 `protocol_max` 之间。先更新协议范围落后的一端。

### 权限、上架与备份边界

- 超级管理员可移交所有权。普通管理员不能任免、停用或注销其他管理员，也不能关闭团队。
- 反向代理需允许至少 8 MiB 的请求体。上架或发布新版本时，Hub 对内容独立复扫，详见[共享中心指南](store-install.md)。恢复上架也会复扫。
- 当前数据库为 Schema v7。副本相关附表在启动时幂等建立。同一 Schema 更新不一定触发自动数据库备份，运维需先冷备。
- 共享中心条目与审计保存在 `hub.db`，不在成员加密快照中。请保留原卷的独立备份，覆盖这些数据以及最新的集成配置。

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
- 卡片只统计最新快照最近 24 小时内有效账号的客户端自报回执，同一账号同一安装去重。多台设备可属于同一成员。零回执也可能是客户端离线、未升级或回执过期。快照超过 24 小时会提示过期。管理员手动「生成新快照」后重新统计，自动拉取不等于定时生成。该操作沿用初始化时的密钥库，不会重新封存后来更改的飞书凭据。保留定期整卷备份。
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
