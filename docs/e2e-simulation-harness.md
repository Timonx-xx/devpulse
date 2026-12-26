# devpulse：全链路模拟测试脚手架与异常注入演练报告

面向推广前攻坚的**零外网、零真实凭据、真实协议与真实进程**全链路自动化模拟验证脚手架。通过「假飞书服务器 + 真实沙箱 Hub 进程 + 假 Agent + 四端一致性断言器」闭环验证飞书提单写表入池、认领分析执行回写、释放取消的全状态机与七大对抗异常场景，并已接入 GitHub Actions CI 与测后自动零残留清理。

---

## 1. 脚手架整体架构

```mermaid
flowchart LR
  FF["假飞书服务器 (fake_feishu.rs)<br/>HTTP Open API + Protobuf WebSocket<br/>状态化卡片/多维表 + 故障注入控制器"]
  SH["真实沙箱 Hub (sandbox_hub.rs)<br/>devpulse-hub 子进程 + 临时 SQLite WAL<br/>DEVPULSE_FEISHU_OPEN_BASE 覆写<br/>支持强杀与同数据目录重启"]
  FA["假 Agent (fake_agent.rs)<br/>真实 devpulse-core::Store 本地任务库<br/>HubDispatchBridge 完整轮询/认领/绑定/回报/取消 ACK"]
  AS["四端一致性断言器 (assertions.rs)<br/>多维表 × 群卡片 × Hub(API+DB) × 假Agent"]

  FF <-->|"pbbp2.Frame WS + Open API REST"| SH
  SH <-->|"HTTP /api/capsules & /api/feishu/dispatches/*"| FA
  AS -.->|"读取并校验状态一致"| FF
  AS -.->|"只读查 Outbox/Token + API"| SH
  AS -.->|"校验本地 TaskStatus"| FA
```

### 核心模块清单
| 模块 | 路径 | 职责 |
| :--- | :--- | :--- |
| Hub 沙箱覆写 | `crates/devpulse-hub/src/feishu.rs`、`feishu_bot.rs`、`feishu_sync.rs`、`main.rs` | 支持 `DEVPULSE_FEISHU_OPEN_BASE`（默认未设置严格沿用官方域名）及可选 Outbox 轮询/退避/租约节奏覆写，使真实 `devpulse-hub` 二进制可零改造直连本地假飞书服务器 |
| 假飞书服务器 | `crates/devpulse-hub/tests/e2e_harness/fake_feishu.rs` | 绑定 `127.0.0.1:0`，完整实现 `pbbp2.Frame` Protobuf 长连接（Ping/Pong、入站事件、卡片回调 ACK 同步刷卡）、IM/Bitable 有状态存储、卡片 JSON 2.0 按钮解析及运行时故障注入 |
| 沙箱 Hub 管理器 | `crates/devpulse-hub/tests/e2e_harness/sandbox_hub.rs` | 启动 `CARGO_BIN_EXE_devpulse-hub` 真实子进程与隔离 `TempDir/hub-data`，支持 `kill_process()` / `restart()` 及只读 SQLite 内部不变量核对，`Drop` 自动杀进程并删临时目录 |
| 假 Agent | `crates/devpulse-hub/tests/e2e_harness/fake_agent.rs` | 复用真实 `devpulse_core::store::Store`，完整模拟桌面端 `HubDispatchBridge` 派活协议与本地任务状态机（`Active` / `Done` / `Stopped` / `Attention`），支持中途暂停以精准制造重启与取消竞态 |
| 四端一致性断言 | `crates/devpulse-hub/tests/e2e_harness/assertions.rs` | 统一断言假飞书多维表、假飞书群卡片（颜色/按钮集/终态零按钮）、Hub（胶囊/卡片阶段/未消费旧令牌=0/Outbox 排空）与假 Agent 本地任务状态四端严格一致 |
| 全状态机套件 | `crates/devpulse-hub/tests/e2e_lifecycle.rs` | 3 组端到端长流程用例，覆盖 S1–S7c 全生命周期与反向同步 |
| 异常注入套件 | `crates/devpulse-hub/tests/e2e_fault_injection.rs` | 7 组对抗异常注入用例，覆盖断网/重启/权限收回/重复提单/并发认领/取消竞态/越权 |
| 一键运行与清理脚本 | `scripts/run-e2e-sim.sh` | 磁盘红线校验 + 隔离 `TMPDIR` + 运行两套全链路测试 + `EXIT` trap 自动回收子进程、临时数据与 `target/` |
| CI 门禁 | `.github/workflows/ci.yml` | 新增 `e2e-simulation` 独立 Job（`shellcheck` + `--verify-clean` 零残留门禁） |

---

## 2. 全状态机与异常注入覆盖矩阵

### 2.1 全状态机一致性（`e2e_lifecycle.rs`，3 项）
1. **`full_state_machine_pool_claim_analyze_execute_done_and_four_end_consistency`**：未绑定提单人带脏 HTML/裸 URL 群提单（含 1254064 受限单选降级重试）→ GLANCE 回应 → 写表入池（S1）→ 卡片「认领并分析」（S4）→ 假 Agent 认领绑定并回报分析结果（S5）→ 卡片「开始执行」（S6）→ 假 Agent 续接同 `task_id` 完成回报（S7a `done` / 绿卡零按钮 / 0 未消费令牌 / Outbox 排空 / 多维表「待验收」 / Agent `Done`）。
2. **`full_state_machine_directed_release_desktop_claim_supplement_and_reporter_cancel`**：群 `@机器人 @成员 #项目` 定向提单（S2）→ 被指派人退池（S1）→ 桌面端 API 认领（S3 反向原位刷卡 + 写表进行中）→ 未绑定原提单人引用卡片补充上下文写回多维表描述 → 卡片「开始只读分析」（S4）→ 未绑定原提单人凭 `open_id` 免绑取消 → 灰卡零按钮 + 下发 `cancel` 同步假 Agent 置 `Stopped` + 写表「已取消」。
3. **`desktop_release_and_cancel_reverse_sync_four_end_consistency`**：分析中桌面端「释放回待认领池」反向刷卡回 S1、中止假 Agent 任务并清空多维表状态 → 二次认领后管理员桌面端取消 → 反向灰卡零按钮 + 写表「已取消」+ `capsule.cancel` 审计留痕。

### 2.2 七大异常注入场景（`e2e_fault_injection.rs`，7 项）
| 编号 | 场景 | 测试函数 | 关键断言 |
| :--- | :--- | :--- | :--- |
| 1 | 断网与自愈 | `fault_1_network_disconnect_and_auto_recovery` | 断网后 WS 脱离 `connected`，桌面认领不卡死且写入 Outbox；恢复网络后 WS 自动重连（`reconnects >= 1`）、Outbox 自动补写收敛多维表「进行中」并清空队列 |
| 2 | Hub 强杀重启 | `fault_2_hub_restart_preserves_state_ws_and_outbox` | 强杀真实 `devpulse-hub` 进程并在同一 `--data` 目录重启：SQLite WAL 零丢数、WS 自动重连假飞书、重启前积压 Outbox 租约到期后自动续传、分析中任务顺利续接至 `done` 四端一致 |
| 3 | 权限收回 | `fault_3_permission_revocation_feishu_and_hub` | ① 多维表写权限收回（`99991672`）降级返回橙色收集表卡片、不建孤儿胶囊；回写遇 `230027` 留痕并在恢复后自动补写；② 移出私有项目立即 403、停用账号立即 401；③ 飞书凭据吊销（`99991660`/401）WS 进入 `unauthorized` 并停止无限重试 |
| 4 | 重复提单 | `fault_4_duplicate_intake_idempotency` | 同 `message_id` 换 `event_id` 静默跳过；60s 窗口内同人同内容新 `message_id` 返回轻量去重提示不重复建单；并发 3 帧同 `message_id` 严格只建 1 条多维表记录与 1 个胶囊 |
| 5 | 并发认领 | `fault_5_concurrent_claim_single_winner` | 飞书卡片同按钮双人并发抢单严格一赢一输、仅 1 条派活；桌面端 REST `POST /claim` 并发严格返回一 `200 OK`、一 `409 Conflict` |
| 6 | 取消竞态 | `fault_6_cancel_races_prevent_resurrection` | 分析中取消后假 Agent 迟到回报 `analysis_ready`/`completed` 均被忽略（`ignored="cancelled"`）防复活；S5「开始执行」与桌面取消并发无脑裂且最终四端收敛为 `cancelled`；双人并发取消无报错 |
| 7 | 越权拦截 | `fault_7_unauthorized_access_matrix_and_audit` | 私有项目非成员定向指派/查池/桌面认领/卡片认领全拦截；已认领胶囊被项目维护者（卡片+API）及未绑定陌生人尝试取消全拒绝并写入 `capsule.cancel_denied` 审计；跨成员派活回报 403 与 S5 代点执行拦截 |

### 2.3 脚手架首轮演练顺带发现并修复的真实缺陷
1. **S5→S6/S7a 卡片旧令牌残留**：`handle_hub_confirm_action` 推进到 `executing` 时未消费上一版 `feishu_capsule_card_tokens`（S5 的 `return_pool` 令牌），且 `report_result` 仅按当前 `card_revision` 消费，导致任务 `done` 后仍有 1 枚未消费旧令牌。已统一在 `feishu_bot.rs` 跃迁与终态时按 `capsule_id` 全量消费未消费令牌。
2. **群定向提单 `@机器人 @某人 #项目` 前导 `@提及` 解析漏识别**：`feishu_sync::parse_default_group_intake` 原未剥离 `ws.rs` 保留的前导 `@成员名`，导致多项目场景下 `@机器人 @爱丽丝 #pay ...` 无法识别 `#pay`。已新增 `strip_leading_at_mentions` 剥离前导 `@人名`（排除邮箱等含 `.` 词），两端语法均稳定命中目标项目。

---

## 3. 运行方式与 CI 集成

### 本地 / 沙箱一键运行（默认测完自动清理）
```bash
# 推荐：完整运行全部 10 项全链路模拟测试，测完自动清空临时沙箱数据与仓库 target/
./scripts/run-e2e-sim.sh --verify-clean

# 隔离 target/ 模式（不触碰仓库 target/，测试完随临时目录整体销毁）
./scripts/run-e2e-sim.sh --isolated-target --verify-clean

# 玩具机（ai-sandbox）全量验证并自动清远端 target/
./scripts/sandbox-ci.sh -p devpulse-hub --only-rust --clean-target
```

### GitHub Actions CI
`.github/workflows/ci.yml` 已新增独立门禁 Job `e2e-simulation`：
1. `shellcheck scripts/run-e2e-sim.sh` 静态检查脚本规范；
2. 复用 `devpulse-rust-crates` Cargo 缓存执行 `./scripts/run-e2e-sim.sh --no-low-prio --keep-target --verify-clean --allow-low-disk -- --nocapture`；
3. `--verify-clean` 强制校验所有 `dp-e2e-hub-*` / `dp-e2e-agent-*` 临时沙箱目录在测后为 0 残留。

---

## 4. 测后清理步骤与零占用保障

自动清理已写入脚手架 `Drop` 实现与 `scripts/run-e2e-sim.sh` 的 `EXIT/INT/TERM` trap，无论测试通过、失败还是中断，均按以下四步自动执行：

1. **终止残留子进程**：
   - Rust 侧 `SandboxHub::drop()` 立即 `kill` + `wait` 沙箱 `devpulse-hub` 子进程；
   - 脚本 `cleanup()` 通过 `pkill -f "devpulse-hub.*${SIM_TMP_ROOT}"` 兜底清理异常中断残留进程。
2. **回收脚手架临时数据**：
   - `SandboxHub`（`dp-e2e-hub-*`：`hub.db` / `-wal` / `-shm` / `.hub-secret.key`）与 `FakeAgent`（`dp-e2e-agent-*`：`local-agent.db`）均托管于 `tempfile::TempDir`，用例结束即自动删除；
   - 脚本将所有临时文件约束在 `/tmp/devpulse-e2e-sim.XXXXXX`，先校验残留目录数为 `0`（配合 `--verify-clean`），再 `rm -rf "$SIM_TMP_ROOT"` 彻底销毁。
3. **清理可再生构建产物 `target/`**：
   - 默认模式（`CLEAN_TARGET=1`）下脚本在退出前自动统计体积并执行 `rm -rf "${REPO_ROOT}/target"`；
   - `--isolated-target` 模式将 `CARGO_TARGET_DIR` 指向临时根目录内部，退出时整目录原子移除。
4. **磁盘回收核验**：
   - 脚本测前测后打印 `df -h` 对比；本次实测验证：
     - `ai-sandbox`：`cargo clippy --locked -p devpulse-hub --all-targets`（56s PASS）+ `cargo test --locked -p devpulse-hub` 全量单测与集成测试（146s PASS）+ 远端 `target/` 清理完成；
     - 本机 `./scripts/run-e2e-sim.sh --verify-clean`：`e2e_lifecycle`（3/3，1.22s）+ `e2e_fault_injection`（7/7，3.02s）全绿；`Drop` 自清理校验 `0` 残留沙箱目录，自动删除隔离临时根目录与仓库 `target/`（释放约 `862M`），`/tmp` 零残留、`target/` 已不存在。
   - 手动核验可执行：
     ```bash
     ls -la target 2>/dev/null || echo "target/ 已清理"
     find /tmp -maxdepth 1 \( -name 'devpulse-e2e-sim.*' -o -name 'dp-e2e-*' \) 2>/dev/null
     df -h /
     ```
