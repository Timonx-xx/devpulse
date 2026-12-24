# MacMini 性能与可用性看门狗（防失联运维手册）

本文档面向常驻开机、无人值守（尤其是出差期间）的 MacMini 开发机，说明 `launchd` 性能看门狗的部署方式、与 Mole 的清理分工、超载自动限流联动、`hermeshd`/SSH 健康自检自恢复、`pmset` 管理员命令清单，以及**出差前逐项检查清单**。

---

## 1. 架构与安装布局

为避免临时 Hermesh worktree 归档或清理导致定时任务失效，安装脚本会将看门狗复制到稳定用户目录（纯用户态，无需 `sudo`）：

| 角色 | 仓库源路径 | MacMini 运行路径 |
| :--- | :--- | :--- |
| 看门狗核心脚本（stdlib Python 3.9+） | `scripts/macmini-watchdog.py` | `~/.local/lib/devpulse-watchdog/macmini-watchdog.py` |
| 快捷命令行入口 | `scripts/install-macmini-watchdog.sh` 生成 | `~/.local/bin/devpulse-macmini-watchdog` |
| 低优先级 Cargo 包装（联动暂停/降并行） | `scripts/cargo-lowprio.sh` | `~/.local/bin/cargo-lowprio` |
| 配置文件（含硬编码二进制全路径） | `scripts/watchdog/watchdog.conf.example` | `~/.config/devpulse-watchdog/watchdog.env` |
| `launchd` 定时任务（每 180 秒巡检） | `scripts/watchdog/com.devpulse.macmini-watchdog.plist.template` | `~/Library/LaunchAgents/local.devpulse.macmini-watchdog.plist` |
| 运行状态 / 暂停标志 / 锁文件 | — | `~/.local/state/devpulse-watchdog/` |
| 巡检与告警日志（单文件满 10 MiB 自动轮转 3 份） | — | `~/Library/Logs/devpulse-watchdog/{watchdog.log,alerts.log}` |

### 常用运维命令

```bash
# 安装 / 更新并幂等加载 launchd（每 180 秒巡检）
./scripts/install-macmini-watchdog.sh install

# 查看 launchd 与最新一次巡检快照
devpulse-macmini-watchdog --status
# 或 ./scripts/install-macmini-watchdog.sh status

# 演练一轮（不删文件、不改配置、不重启服务、不外发告警）
devpulse-macmini-watchdog --once --dry-run

# 立即同步跑一轮真实巡检
devpulse-macmini-watchdog --once

# 只读核查 pmset 设置并打印需管理员密码执行的命令清单
devpulse-macmini-watchdog --audit-pmset

# 验证现有通知渠道（Hermesh -> Muse + macOS 通知）
devpulse-macmini-watchdog --test-notify

# 卸载 launchd 定时任务（保留配置与日志）
./scripts/install-macmini-watchdog.sh uninstall
```

---

## 2. 巡检维度、默认阈值与告警通知

每 3 分钟（`StartInterval = 180`）通过非阻塞文件锁 `watchdog.lock` 单实例巡检以下指标：

| 巡检维度 | 采集方式 | 默认阈值 | 触发动作 |
| :--- | :--- | :--- | :--- |
| 根分区 `/` 可用空间 | `os.statvfs("/")` | `< 30 GiB` 告警；`< 15 GiB` 危急 | `< 30 GiB` 触发双轨自动清理；`< 15 GiB` 立即暂停新编译并发 `CRITICAL` |
| 系统负载（1m / 5m / 15m） | `os.getloadavg()` / `hw.ncpu`（12 核） | 1m 比 `>= 1.00`（`12.0`）或 5m 比 `>= 0.85`（`10.2`） | 连续 2 轮（约 6 分钟）进入超载限流态 |
| 内存压力与 Swap | `kern.memorystatus_vm_pressure_level` + `memory_pressure` + `vm.swapusage` | `free <= 20%` 告警；`free <= 12%` 或 `level >= 2` 计入超载 | 持续超载触发降并行 + 暂停新编译 |
| worktree `target/` 总量 | 扫描 Hermesh `worktrees/*/target` 并只读对照 `sessions.db` | 总量 `>= 15 GiB` 告警；已归档 `target >= 5 GiB` 触发清理 | 仅清理已归档会话（`archived = 1`）的 `target/`，绝不触碰活跃会话 |
| Git checkpoint 引用 | `git for-each-ref refs/hermesh/checkpoints` | 可清理引用 `>= 30` 个或磁盘低于 30 GiB | `git update-ref -d` 清理已归档/超时旧引用 |
| 服务健康 | `hermeshd` / `SSH(22)` / `Tailscale` | 探活失败 | 限流保护下自动自恢复 + 告警 |

### 通知渠道与防刷屏策略
1. **主渠道（现有 Hermesh 通道）**：调用 `/Applications/Hermesh.app/Contents/Helpers/hermesh message send --to Muse`（经实测在 `launchd` 纯净无交互环境下直通可用）。
2. **故障补发队列**：若告警触发时恰好 `hermeshd` 离线导致推送失败，消息落盘至 `~/.local/state/devpulse-watchdog/pending-alerts.json`，待下次 `hermeshd` 恢复后自动补发。
3. **本机兜底与可选 Webhook**：同步写入 `~/Library/Logs/devpulse-watchdog/alerts.log` 并触发 macOS 通知中心；如需额外推送飞书群机器人/Bark，可在 `~/.config/devpulse-watchdog/watchdog.env` 自行填写 `WATCHDOG_WEBHOOK_URL`（切勿写入仓库）。
4. **冷却去重与恢复通知**：同类告警默认冷却 30 分钟（`WATCHDOG_ALERT_COOLDOWN_SEC=1800`）；告警消除时立即补发一条 `[INFO] 已恢复` 通知。

---

## 3. 磁盘清理与 Mole 分工契约

清理链路严格遵循**构建互斥 + 职责隔离 + 严禁 `mo purge`**：

1. **清理前构建互斥门禁（硬规则）**
   - 任何清理执行前必检 `pgrep -x xcodebuild`、`pgrep -x cargo`、`pgrep -x rustc`。
   - **只要检测到任一进程正在运行，立即跳过整轮清理**（包括 target、checkpoint 与 Mole），避免误删正在编译的产物或锁冲突。
2. **看门狗负责（Git / Hermesh 资产）**
   - **已归档会话 worktree `target/`**：只读查询 `sessions.db` 中 `archived = 1` 的会话，删除其 `target/`（及 `apps/desktop/src-tauri/target/`）；活跃会话（`archived = 0`）原样保留。
   - **旧 checkpoint 引用**：通过 `git update-ref -d` 清理三类旧引用：
     - 已归档会话（`archived = 1`）的全部 `refs/hermesh/checkpoints/<sid>/*`；
     - 不在 `sessions.db` 且超过 `7` 天（`WATCHDOG_CHECKPOINT_ORPHAN_DAYS`）的孤儿引用；
     - 活跃会话中超过 `14` 天且不属于该会话最新 `2` 个的旧引用。
3. **Mole 负责（系统缓存与用户日志）**
   - 非交互 SSH 与 `launchd` 的默认 `PATH` 不包含 Homebrew，因此配置与 plist 均**写死全路径** `WATCHDOG_MO_BIN="/opt/homebrew/bin/mo"`，且设置 `PATH="/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"`。
   - 仅当根分区可用低于 `WATCHDOG_DISK_WARN_GIB`（默认 `30 GiB`）或手动 `--force-clean` 时调用，且带 1 小时冷却（`WATCHDOG_MOLE_COOLDOWN_SEC=3600`）和 180 秒超时保护，避免干扰每日 Mole 定时任务。
   - **仅调用 `mo clean` 与 `mo optimize`**（以 `</dev/null` 非交互模式执行，自动跳过需 sudo 的系统级缓存而不阻塞）。
   - **绝对禁止 `mo purge`**：代码白名单仅允许 `{"clean", "optimize"}`，配置中出现 `purge` 会直接抛出异常拒绝执行，防止误扫项目目录。

---

## 4. 负载持续超载降并行与暂停新编译

当 CPU 负载或内存压力连续 `2` 轮超标（或根分区低于危急线 `15 GiB` 立即触发）时：

1. **自动降编译并行**：记录 `~/.cargo/config.toml` 当前 `[build] jobs` 原值（如 `4`）到 `overload-state.json`，原子更新为 `jobs = 1`，同时写入 `~/.local/state/devpulse-watchdog/compile-jobs.override`。
2. **温和降优在跑编译**：对已启动的 `cargo` / `rustc` / `xcodebuild` / `swift-frontend` / `ld` 执行 `renice +15` 与 `taskpolicy -b -p <pid>`（不强杀，避免破坏构建状态）。
3. **暂停新编译**：写入 `~/.local/state/devpulse-watchdog/compile-pause.flag`（内置默认 30 分钟自动失效 TTL，防看门狗停摆时死锁）。
   - 所有通过 `./scripts/cargo-lowprio.sh`（或 `~/.local/bin/cargo-lowprio`）启动的新编译会自动识别该标志并立即以退出码 `75` 拒绝启动，提示改走 `./scripts/sandbox-ci.sh`。
   - 紧急人工排障可临时传入 `DEVPULSE_CARGO_IGNORE_PAUSE=1`，或设置 `DEVPULSE_CARGO_PAUSE_WAIT=300` 自动等待解禁。
4. **滞回自动恢复**：当 1m 负载比 `<= 0.60`（`7.2`）、5m 负载比 `<= 0.70`（`8.4`）、内存 `free >= 25%` 且 `vm_pressure == normal` 连续保持 `2` 轮后，自动删除 `compile-pause.flag` 与 `compile-jobs.override`，将 `~/.cargo/config.toml` 还原为原 `jobs` 值，并发送恢复通知。

---

## 5. `hermeshd` 与 SSH 健康自检与自恢复

- **`hermeshd`**：同时校验 ① `launchctl print gui/<uid>/com.hermesh.app.daemon` 为 `state = running`；② `~/Library/Application Support/Hermesh/run/hermeshd.sock` 存在；③ `hermesh message contacts` 10 秒内返回成功。
  - 若异常且未触及重启限流（10 分钟内最多 2 次）：依次尝试 `launchctl kickstart -k gui/<uid>/com.hermesh.app.daemon` 与 `open -g -a /Applications/Hermesh.app` 并复探；恢复后立即推送事件给 Muse。
- **SSH（端口 22）**：macOS `com.openssh.sshd` 为按需套接字激活（socket-activated），无活动连接时 `launchctl print` 显示 `not running` 属正常；因此看门狗直接向 `127.0.0.1:22` 建立 TCP 连接并校验服务端返回 `SSH-2.0-` banner。
  - 若探活失败：先以非交互 `sudo -n launchctl kickstart -k system/com.openssh.sshd` 尝试自恢复（绝不卡死等密码）；若未配置单条免密 `sudoers` 或仍失败，立即推送 `CRITICAL` 告警并附管理员恢复命令。
- **Tailscale（辅助）**：若已安装 `/Applications/Tailscale.app/Contents/MacOS/Tailscale`，同步巡检 `Tailscale status`，离线时尝试用户态 `open -g -a /Applications/Tailscale.app` 并告警。

---

## 6. `pmset` 现状与需管理员密码的命令清单（不擅自修改系统设置）

看门狗严格只读执行 `pmset -g`，**绝不擅自修改系统电源或 SSH 系统配置**。

### 当前 MacMini 实测状态（2026-12-25 核验）

| 配置项 | 当前值 | 出差防失联建议值 | 状态 | 说明 |
| :--- | :---: | :---: | :---: | :--- |
| `autorestart` | `1` | `1` | 已达标 | 用户已开启，断电来电自动开机 |
| `womp` | `1` | `1` | 已达标 | 已开启网络唤醒 |
| `sleep` | `0` | `0` | 已达标（当前含进程 assertion） | 建议用下方 `sudo pmset -a sleep 0` 持久化，防冷重启后无 assertion 时入睡 |
| `disksleep` | `10` | `0` | **建议调整** | 避免磁盘 10 分钟停转导致长驻服务或远程接入卡顿 |
| `tcpkeepalive` | `1` | `1` | 已达标 | 维持 SSH / Tailscale / Hermesh 保活 |
| `standby` | `0` | `0` | 已达标 | 已关闭深度待机 |

### 需管理员密码手动执行的命令清单

请在本机交互终端（或 SSH 交互会话）按需复制执行：

```bash
# 1. 补齐当前唯一建议项：关闭磁盘空闲休眠
sudo pmset -a disksleep 0

# 2. （推荐）一次性固化完整出差防失联电源基线（幂等）
sudo pmset -a autorestart 1 womp 1 sleep 0 disksleep 0 tcpkeepalive 1 standby 0

# 3. 核验设置已生效（无需 sudo）
pmset -g

# 4. 确认远程登录（SSH）保持开启状态
sudo systemsetup -getremotelogin
# 若返回 Off，再执行：
sudo systemsetup -setremotelogin on

# 5. （应急用）当 SSH 端口 22 探活失败时的管理员重启命令
sudo launchctl kickstart -k system/com.openssh.sshd

# 6. （可选，按需决定）仅授权当前用户免密重启 sshd，使看门狗能自动拉起挂掉的 sshd
#    最小权限原则：只放行这一条精确命令，并用 visudo 校验语法
sudo sh -c 'umask 0227 && printf "%s ALL=(root) NOPASSWD: /bin/launchctl kickstart -k system/com.openssh.sshd\n" "$(id -un)" > /etc/sudoers.d/devpulse-watchdog-sshd && visudo -cf /etc/sudoers.d/devpulse-watchdog-sshd'
```

---

## 7. 出差前检查清单（出发前逐项打勾）

### A. 电源与防重启失联
- [ ] 运行 `devpulse-macmini-watchdog --audit-pmset`，确认 `autorestart=1`、`womp=1`、`sleep=0`、`tcpkeepalive=1`、`standby=0`，并按需执行 `sudo pmset -a disksleep 0`。
- [ ] 确认 MacMini 电源线与网线（优先有线以太网直连路由器/交换机）插紧；如接智能插座，确认断电后通电策略为「保持通电」。
- [ ] 检查系统设置 → **通用 → 登录项与扩展**：确认 `Hermesh`、`Tailscale`、`BetterDisplay`、远程桌面（`UU 远程`）均在登录后自动启动。
- [ ] 若开启了 FileVault 全盘加密，注意**断电重启后会停在开机解锁界面**（网络与 SSH 尚未启动）；若需冷重启后全自动进系统，请提前评估 FileVault 与自动登录策略（涉及物理安全，务必由机主自行权衡决定）。
- [ ] 关闭「系统设置 → 通用 → 软件更新 → 自动安装 macOS 更新」，防止出差期间无人值守自动重启升级卡住。

### B. 远程可达性（双通道互备）
- [ ] 用手机 5G（断开家里 Wi-Fi）测试 **Tailscale + SSH** 直连 MacMini（`ssh timonx@100.94.255.73` 或 `timonxmac-mini.taildbb10.ts.net`）。
- [ ] 用手机 5G 测试 **备用远控通道**（UU 远程 / 旁路由 `N5105-SingBox` 跳板 / `ai-sandbox` 连通性）。
- [ ] 确认 Tailscale 节点密钥未临近过期（管理后台确认 `Disable key expiry` 或剩余有效期覆盖出差全程）。
- [ ] 确认 Hermesh 在线：手机/飞书向 Muse 发一条指令，验证能正常下发到 `timonx-mac-mini`。

### C. 看门狗、Mole 与磁盘余量
- [ ] 执行 `devpulse-macmini-watchdog --status`，确认 `launchd` 为已加载状态且最近 3 分钟内有成功巡检记录。
- [ ] 执行 `devpulse-macmini-watchdog --test-notify`，确认 Muse 收到测试通知。
- [ ] 执行 `df -h /`，确认根分区可用空间充足（建议出发前 `>= 80 GiB`）；确认 `~/Library/Application Support/Hermesh/owner/profiles/*/machine/worktrees` 无遗留大体积历史 `target/`。
- [ ] 验证 Mole 全路径可用：`env -i HOME="$HOME" PATH="/usr/bin:/bin" /opt/homebrew/bin/mo --version`，且 `~/.config/devpulse-watchdog/watchdog.env` 中 `WATCHDOG_MOLE_SUBCOMMANDS="clean,optimize"`（绝无 `purge`）。
- [ ] 确认所有活跃编译已结束或收尾，且 `~/.local/state/devpulse-watchdog/compile-pause.flag` 不存在、`~/.cargo/config.toml` 的 `[build] jobs = 4`。

### D. 应急排障与回滚命令（存手机备忘录）
```bash
# 查看看门狗最新状态与告警日志
devpulse-macmini-watchdog --status
tail -n 50 ~/Library/Logs/devpulse-watchdog/alerts.log

# 若超载限流误卡住，手动解除暂停并还原 cargo jobs=4
rm -f ~/.local/state/devpulse-watchdog/compile-pause.flag ~/.local/state/devpulse-watchdog/compile-jobs.override
# （按需检查 ~/.cargo/config.toml 中 jobs = 4）

# 临时停用看门狗定时任务
launchctl bootout gui/$(id -u)/local.devpulse.macmini-watchdog
```
