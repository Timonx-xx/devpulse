---
category: decision
search_only: true
tags: ["团队灾备", "完整加密快照", "信封分级解密", "签名事件日志", "哈希链", "内容寻址", "一键重建Hub", "密钥分片", "离职失效边界", "多设备同步二期"]
covers:
  - "crates/devpulse-core/src/sync.rs"
  - "crates/devpulse-core/src/sync/merge.rs"
  - "crates/devpulse-core/src/protocol.rs"
  - "crates/devpulse-core/src/store/migrations.rs"
  - "crates/devpulse-runner/src/feishu/secrets.rs"
  - "crates/devpulse-runner/src/sync.rs"
  - "crates/devpulse-hub/src/main.rs"
  - "crates/devpulse-hub/src/kb.rs"
  - "crates/devpulse-hub/src/projects.rs"
  - "crates/devpulse-hub/src/requirements.rs"
  - "crates/devpulse-hub/src/feishu.rs"
  - "crates/devpulse-hub/src/patch_store.rs"
  - "crates/devpulse-hub/src/stream.rs"
  - "crates/devpulse-hub/src/upgrade.rs"
  - "apps/desktop/src-tauri/src/hub.rs"
  - "apps/desktop/src-tauri/src/hub/outbox.rs"
  - "apps/desktop/src-tauri/src/hub_credentials.rs"
  - "apps/desktop/src-tauri/src/kb_cache.rs"
  - "docs/github-sync.md"
  - "docs/hub-deploy.md"
---
# devpulse：团队全员完整加密副本、分级信封解密、签名哈希链与一键重建 Hub 灾备方案

> **方案基线**：`v2-rust@b466911b`（2026-12-24）｜**方案署名**：Antigravity（Gemini Carbon）
> **边界声明**：本稿已纳入「完整加密快照 + 信封分级解密」追问结论，仅作架构定稿与分期规划，**本回合不修改任何业务源码、不执行编译**；Frontmatter 设 `search_only: true` 防止常规派活时误将本长方案注入首轮上下文。

---

## 0. 一页纸决策摘要（正面结论与代价定调）

### 0.1 核心痛点与三大拍板结论

当前 DevPulse v2 团队模式高度依赖单实例 `devpulse-hub`（`/data/hub.db` + `/data/.hub-secret.key`）。一旦服务器损毁或云主机误释放且无有效异地冷备，团队共享知识库、协作胶囊（`#H-xx`）、需求批次、名册与飞书连接配置将全盘丢失。围绕**「每成员设备默认存一份团队数据随时恢复」**、**「是否用区块链架构」**以及**「备份不完整意义不大，能否做全员完整加密备份」**三项核心命题，定调如下：

1. **区块链裁决——“借三件密码学零件，坚决不上真链”**：
   借用区块链最核心的 **Ed25519 数字签名事件 + 因果哈希链（Merkle-DAG）+ SHA-256 内容寻址（CAS）**，实现脱离原服务器仍可离线数学验真、防篡改与多源无损合并；坚决**不采用** BFT/PoS/联盟链在线多数派投票共识与员工设备 P2P 穿透组网，规避笔记本合盖休眠常态下的法定人数停摆、企业 NAT 阻断与飞书卡片毫秒级交互延迟。
2. **备份完整性裁决——正面采纳「完整加密快照分发全员 + 三级信封分级解密」**：
   “只备一半业务数据、重建后还要四处翻找飞书密钥或因私有项目唯一成员休假而丢数据”在实际救灾中确实体验割裂。**完全可以实现全员存完整加密备份，但按信封加密（Envelope Encryption）严格分级控制谁能解开哪一层**：
   - **数据层（成员本就有权看的部分）**：共享知识库、公开项目胶囊/需求、名册、签名事件日志，用成员所持有的团队/项目密钥加密，**成员设备日常直接可解**（支撑本地秒搜、离线查阅与派活）；
   - **隔离数据层（成员无权看的其他 `private` 私有项目与双人私密胶囊）**：密文同样随完整快照分发全员抗灾（消除单人休假/损毁死角），但对称密钥仅对授权成员 + 恢复根封装，**无权成员本地仅盲存 AEAD 密文块，日常 `0` 明文可见**；
   - **中心密钥层（`SealedHubVault`：飞书应用密钥组 / Hub 权威签名延续密钥 / `.hub-secret.key`）**：独立 Sign-then-Encrypt 强加密后随完整快照分发全员保底，**普通成员设备永远不可解，仅“管理员法定人数 `M-of-N` 分片”或“256-bit 恢复主口令（Argon2id）”在重建 Hub 时可解**，解锁即 100% 连同飞书长连接一并满血复活，零手工补填！
   - *唯一刻意不入包的纯瞬态/反模式项*：员工个人密码哈希 `users.password_hash`（防离线撞库员工密码；老设备凭本机设备签名私钥免密挑战归队，无需密码哈希即可恢复登录）、临时 `dph_*` 会话令牌及 ≤24h 未推送代码补丁 `capsule_patch_attachments`——不存它们**完全不影响 Hub 100% 业务与外部连接恢复**。
3. **「完整备份但分级解密」的收益与四项刚性代价（账算在明处）**：

| 收益（为什么值得做完整加密快照） | 必须承担的四项工程代价与刚性安全前提 |
| --- | --- |
| **真·任意 1 台幸存设备 100% 满血重建**：哪怕服务器、管理员电脑、私有项目唯一成员电脑同时宕机/离线，随便抓现场任意 1 名普通成员的电脑 + 管理员法定人数授权（或恢复主口令），3 分钟内连飞书机器人在内完整复原，零外部后台翻找配置。 | **① 离线爆破攻击面转移**：`SealedHubVault` 密文落入全员磁盘，攻破任意 1 台成员电脑即可拷走密文离线穷举 → **刚性红线：密钥层严禁用人类弱密码单层加密**，必须强制 `M-of-N` 256-bit 随机分片或系统生成的 `256-bit 恢复主口令 + Argon2id(256MiB)`。<br>**② 知情人离职的上游凭据联动**：普通成员离职只需软件内轮换 `TEK/PEK`；**管理员或知晓恢复口令/持片骨干离职**时，其离线拷走的旧快照无法被远程追回 → **刚性红线：必须同步在飞书开放平台重置 `App Secret / Encrypt Key` 并推进 `epoch + 1` 作废旧 Hub 签名密钥**。<br>**③ 单机磁盘与带宽温和上浮**：普通成员替未加入的 `private` 项目多托管了盲化密文块（25 人团队单机首年从 `~70 MB` 升至 `~165 MB`），现代百 GB 磁盘完全无感。<br>**④ 私有项目体积侧信道**：全员收密文可观察块计数 → 须以 `HMAC` 盲化流 ID + 固定档位块大小填充（Padding）抑制。 |

---

## 1. 区块链架构论证：为什么“借三件密码学零件、坚决不上真链”

把**“密码学可验证账本结构（签名 + 哈希链 + 内容寻址）”**与**“区块链分布式共识网络（BFT/PoS + P2P 广播）”**解耦评估，结论清晰：

### 1.1 三种路线全维度对比表

| 评估维度 | 路线 A：传统中心单点 Hub（现状） | 路线 B：完整区块链 / BFT 联盟链（如 Raft 成员集群 / Tendermint / Fabric） | 路线 C：签名哈希链 DAG + CAS + 全员分级信封加密快照 + 轻量中继 Hub（**本方案**） |
| --- | --- | --- | --- |
| **Hub 整机带卷损毁恢复** | 无异地冷备即**永久全丢** | 法定人数在线时可恢复，少于门限时卡死 | **任意 1 台成员设备**持有完整加密快照；多成员重连自动拼出离线增量超集（`RPO = 0`） |
| **低在线率日常可用性** | 仅需 Hub 在线，1 人加班可用 | **致命活锁**：BFT 需 $>2/3$（Raft 需 $>1/2$）节点同时在线投票出块；深夜/周末仅 1~2 人开机时**全网停写** | Hub 在线时 1 人即可 `< 50 ms` 协同；Hub 宕机时单机离线照常查全库、派活、签草稿，零活锁 |
| **权限隔离与分级保密** | 服务端 SQL `403` 拦截 | 全网同构明文/同密账本，难以兼顾私有项目隔离（`H4`）与飞书密钥托管 | **三级信封加密**：同存一份完整密文树，成员密钥解授权数据层，法定人数/恢复口令解中心密钥层 |
| **企业内网 / NAT 兼容性** | 标准 HTTPS + SSE 出站，100% 通达 | P2P Gossip 需 UDP 打洞或端口监听，企业防火墙与校园网频繁阻断并触发内网安全告警 | **100% 标准 HTTPS + SSE 出站连中继 Hub**，员工设备之间零直连、零端口监听 |
| **离职清理与容量修剪** | 服务端撤令牌即可 | 链上数据永久不可删改，膨胀无上限 | 支持纪元密钥轮换、离职端联网钥匙串密码学粉碎（Crypto-Shredding）及 180 天旧中间修订修剪 |

### 1.2 精准借用的三件“区块链核心零件”

1. **Ed25519 数字签名事件信封（Signed Event Envelope）**：每条团队变更均由操作者设备私钥（或受当前纪元证书约束的 Hub 飞书桥接子密钥）签名。恢复时新服务器逐条数学验签，彻底杜绝“趁恢复之机夹带私货伪造历史或篡改权限”。
2. **因果哈希链与有向无环图（Hash-Linked Merkle-DAG）**：每条事件绑定前置事件哈希 `prev_hashes`。日常经 Hub 串行定序为单父哈希链；Hub 失联多成员各自离线写入时自然分叉为多分支 DAG，恢复后经确定性拓扑排序与 `merge` 事件无损合流（与 Git Commit DAG 同构）。
3. **SHA-256 双哈希内容寻址存储（Encrypted CAS Blob Store）**：知识库正文、历史修订、胶囊 `context_json` 与需求明细全部按 `plain_sha256` / `cipher_sha256` 内容寻址去重（无缝衔接现行 `crates/devpulse-hub/src/kb.rs` 的 `hub_kb_blobs`），增量同步只传缺失哈希，并可生成全局 Merkle Root 签名清单校验完整度。

---

## 2. 数据分层与三级信封分级解密架构（完整备份 · 按权可解）

### 2.1 基于 `v2-rust` 全量 Hub 表的「分发范围 × 解密层级」精确映射

所有应持久化资产**100% 纳入全员完整加密快照**，通过不同的对称数据加密密钥（DEK）与非对称密钥封装（KEK Wrap）实现“同存一份完整备份，严格按权分级解密”：

| 分层 | 全员副本是否存密文 | 加密密钥（DEK） | 谁持有解封信封（谁能解密） | 覆盖的 `v2-rust` 现行表与新增结构 |
| --- | --- | --- | --- | --- |
| **L1. 公开与已授权业务数据层** | **是（全员完整分发）** | 团队全局流：`TEK[team_epoch]`<br>公开/已入项目流：`PEK[proj_id, proj_epoch]` | **成员本机设备密钥直接可解**（本就有权查看，同时附一份对 `TeamRecoveryWrapPubKey` 的灾备信封） | `team_meta`、`team_closure`、`users`（公开身份投影：**不含 `password_hash`**）、`disabled_users`、`feishu_member_bindings`（`user_id <-> open_id` 映射投影）、`hub_projects`、`hub_project_members`、`replica_key_directory`；以及本人有权访问项目的 `hub_project_env_branches`、`hub_kb_entries`、`hub_kb_revisions`、`hub_kb_blobs`、`capsules`、`capsule_events`、`capsule_receipts`、`hub_requirement_batches`、`hub_requirement_items` |
| **L2. 他人私有项目与双人私密胶囊层** | **是（全员盲存密文互备）** | 私有项目：`PEK[priv_proj, proj_epoch]`<br>双人定向胶囊：随机 `CEK[capsule_id]` | **仅该项目显式成员（或胶囊收发双方）设备密钥 + 恢复根可解**；未入项成员（含未入项 `admin`，守住 `H4`）本地仅做盲密文托管，**`0` 明文可见** | 本人未加入的 `visibility='private'` 项目全部知识库/胶囊/需求事件与加密 Blob（流标识用 `HMAC(salt, project_id)` 盲化 + Blob 按桶填充防大小侧信道）；他人之间的 `to_user IS NOT NULL` 私密定向胶囊正文 |
| **L3. 中心密钥与外部连接层（`SealedHubVault`）** | **是（全员存独立强加密保险箱）** | 每次更新随机生成 256-bit `VEK`（Vault Encryption Key） | **任何单台普通成员/单管理员日常均不可解**；**仅限**：<br>① 管理员/骨干法定人数 `M-of-N` 分片合成 `TeamRecoveryWrapKey`；**或**<br>② 256-bit 高熵恢复主口令（经 Argon2id 派生）可解 | ① **飞书应用完整密钥组**：`feishu_config`（`app_id`、`app_secret`、`verification_token`、`encrypt_key`、`ws_enabled`、`brand`）；<br>② **Hub 延续密钥材料**：`.hub-secret.key`（库内字段加密主密钥）+ **Hub 权威延续种子 / 当前纪元 `hub_signing_key` 材料**（恢复解锁后自动签发 `epoch + 1` 并轮换新实例运行态签名子密钥，详见 2.3 节） |
| **L0. 纯瞬态运行态与反模式排除项（不入快照）** | **否（0 字节下发）** | 留驻原实例内存/本机，随重建安全重置 | 不适用（重建无需此层即可 100% 恢复全部团队业务与飞书连接） | ① `users.password_hash`（防成员离线撞库同事密码；老设备凭设备私钥挑战-响应免密自动恢复会话）；<br>② 短期登录 `tokens(dph_*)`、未使用邀请码明文 `invites`、`login_failures`、一次性飞书 `oauth_states` / `bind_codes` / 卡片回调口令；<br>③ `capsule_patch_attachments`（≤24h 未推送本机代码补丁）及成员本机代码仓/会话全文/个人连接器令牌 |

### 2.2 三级信封加密拓扑图（Envelope Encryption Architecture）

```mermaid
flowchart TB
    subgraph FullBundle["全员每台成员设备默认同步的【完整加密快照包】(team-replicas/<team_id>/)"]
        direction LR
        L1Box["L1 已授权数据层密文<br>(名册 / 公共库 / 已入项目知识库·胶囊·需求)"]
        L2Box["L2 无权私有层盲密文<br>(HMAC 盲化流 ID · 他人 private 项目 & 私密胶囊)"]
        L3Box["L3 中心密钥层 SealedHubVault.enc<br>(飞书 AppSecret·EncryptKey / Hub 密钥材料)<br>内含 Admin 签名 + 外层 AAD 绑定"]
    end

    subgraph KeyEnvelopes["分级密钥信封 (Key Wrapping Envelopes)"]
        MemberK["普通成员本机设备私钥<br>device_kex_sk (锁于 OS Keychain)"]
        PeerK["私有项目成员设备私钥<br>peer_device_kex_sk"]
        QuorumK["灾备根解锁通道 (二选一或双因子)<br>① M-of-N 管理员/骨干分片 (GF(2^8) Shamir)<br>② 256-bit 随机恢复主口令 (Argon2id 256MiB)"]
    end

    MemberK ===>|"日常自动解封 TEK / 本人项目 PEK"| L1Box
    MemberK -.->|"无信封 · 0 明文 (仅替团队盲存抗灾)"| L2Box
    MemberK -.->|"无信封 · 严禁解密"| L3Box

    PeerK ===>|"授权成员各自解封"| L2Box
    QuorumK ===>|"一键重建 Hub 时解封 SealedHubVault<br>自动恢复飞书连接 & 签发新纪元"| L3Box
    QuorumK -.->|"极端全员设备损毁时兜底解封全量 TEK/PEK/CEK"| L2Box
```

### 2.3 关于「Hub 签名密钥」纳入 `SealedHubVault` 的安全延续机制

将 Hub 签名密钥材料纳入 `SealedHubVault` 的核心价值是：**当所有管理员设备也与 Hub 一同损毁、仅剩普通成员电脑 + 纸质恢复主口令时，仍能证明新 Hub 是原团队的正统延续并无缝验签飞书桥接状态**。但必须规避“新旧两台 Hub 共用同一把运行态私钥同时签出同纪元合法回执”的克隆隐患，故采用**「主延续根入箱 + 实例运行子钥按纪元派生即焚」**设计：

- `SealedHubVault` 内加密托管 **`team_authority_recovery_sk`（团队权威延续私钥）** 与 `.hub-secret.key`（用于无缝解密既有飞书加密字段），**同时记录上一任 Hub 实例的公钥指纹**；
- 当灾备重建通过法定人数/恢复口令解开 `SealedHubVault` 时，新 Hub 在内存中用 `team_authority_recovery_sk` **立即签发 `TeamEpochCertificate(new_epoch = old_epoch + 1)`**，为新机器全新随机生成的运行态签名密钥 `hub_instance_signing_sk[new_epoch]` 授信，随即 `zeroize` 内存中的延续根私钥并重新密封进新一代 `SealedHubVault`；
- **效果**：既实现了凭一份完整快照 + 恢复口令/分片 **100% 闭环自举重建**，又保证了上一纪元的旧 `hub_instance_signing_sk[old_epoch]` 在 `new_epoch` 自动冻结退役——即便旧服务器后来通网复活，也无法签出任何一枚被客户端接受的 `new_epoch` 回执。

---

## 3. 安全深度剖析：设备攻破暴露面、离职旧副本失效边界与恢复签名校验

### 3.1 成员设备被攻破（Device Compromise）的暴露面与纵深缓解

假设攻击者完全控制了某名普通成员 `Dev_X` 的电脑（获取磁盘上完整的 `team-replicas/<team_id>/` 目录，并读取了 `Dev_X` 当前已解锁 OS Keychain 中的本机密钥）：

| 资产层级 | 在 `Dev_X` 被攻破时的真实暴露状态 | 风险定级与硬性防御措施 |
| --- | --- | --- |
| **L1 `Dev_X` 有权访问的数据层** | **明文暴露**：可解出团队名册、`scope='team'` 公共知识库及 `Dev_X` 所在项目的知识库、胶囊与需求 | **授权终端固有边界**（等同于 `Dev_X` 已 `git clone` 在本地的代码仓被木马读取）；发现沦陷后管理员一键吊销 `Dev_X` 设备并推进 `epoch + 1` 阻断后续增量 |
| **L2 `Dev_X` 无权访问的 `private` 项目与私密胶囊** | **正文零暴露（不可解密）**：`Dev_X` 钥匙串内无对应 `PEK[priv]` 与 `CEK`，256-bit XChaCha20-Poly1305 密文不可破译；<br>**潜在元数据侧信道**：默认可能观察到盲存流的数量、密文总字节数与更新时刻 | **侧信道压制**：<br>① 私有流目录名统一采用 `HMAC-SHA256(team_salt, "stream:" || project_id)` 盲化，不出现私有项目名或 `slug`；<br>② 加密 CAS Blob 落盘前按幂次桶（`4 KiB / 16 KiB / 64 KiB / 256 KiB / 512 KiB`）补齐长度（AEAD 内帧记录真实字节长），消除单篇文档精确字数指纹 |
| **L3 `SealedHubVault`（飞书密钥 / Hub 密钥层）** | **在线零暴露，但暴露“离线穷举攻击面”**：攻击者可拷走 `SealedHubVault.enc` 在外部 GPU 集群无限次尝试离线破解外层封装密钥 | **生死红线（绝对禁止弱口令直封）**：<br>① **模式 A（推荐默认）**：仅用 `M-of-N` Shamir 分片保护 256-bit 真随机 `TeamRecoveryWrapKey`，单台成员设备信息论泄露 `0 bit`，**离线爆破成功率严格为 0**；<br>② **模式 B（恢复主口令模式）**：严禁用户手敲低熵密码（如 `Team@2026`），强制由客户端 CSPRNG 生成 **256-bit 恢复主口令**（`24 词助记码` 或 `8×5 Base32 救援码`），且密钥派生强制跑高内存硬化 **`Argon2id(memory = 256 MiB, iterations = 4, parallelism = 4, salt = 32B)`**；若管理员坚持增设自定义助记短语，只能作为叠加在随机分片之上的**第二因子**，绝不可单独封装 `SealedHubVault` |
| **其他成员账号密码与本机代码** | **绝对零暴露**：完整快照从源头不含 `password_hash`、`dph_*` 令牌与代码仓/未推送补丁 | 结构性免疫撞库与代码拖库 |

### 3.2 成员（及管理员）离职轮换后，旧完整副本的精确失效边界

当某人离职并在离职前夕断网拷走了一份当时的“完整加密快照”，软件密钥轮换到底能废掉什么、不能废掉什么，必须按**离职者角色**划清硬边界：

| 离职者身份 | 旧副本中【L1 曾授权历史数据】 | 旧副本中【离职后新数据（`epoch+1`）】 | 旧副本中【L2 他人私有项目密文】 | 旧副本中【L3 `SealedHubVault`（飞书密钥 / Hub 密钥）】 | 离职SOP强制联动动作 |
| --- | --- | --- | --- | --- | --- |
| **① 普通成员离职**<br>（无分片、不知恢复口令） | **若联网**：收到管理员签名吊销回执，立即擦除 Keychain 密钥环并粉碎本地密文目录，**旧副本即刻报废**；<br>**若永久拔网线提前拷走**：其已持有的历史 `TEK_k/PEK_k` 仍可解离职前本就看过的旧文档（物理定律边界，同 Git 历史克隆） | **100% 失效**<br>（新 `TEK_{k+1}` / `PEK_{p+1}` 仅对留任成员公钥封装，密码学不可解） | **100% 不可解**<br>（从未持有对应 `PEK` 信封） | **100% 不可解**<br>（256-bit 封装密钥未知，拿走也是乱码） | 管理员在通讯录点「注销/停用」即可，**全自动完成** `TEK/PEK` 纪元轮换与在线端粉碎，无需动飞书后台 |
| **② 持片骨干离职**<br>（持有 1 份 Shamir 分片，`< M`） | 同上 | **100% 失效** | **100% 不可解** | **单人 100% 不可解**（1 份分片 `< M` 门限，信息论 0 泄露）；但存在未来与其余旧分片串通的残余风险 | 通讯录注销时系统强提示一键执行**「重生成恢复分片（`recovery_gen + 1`）」**；若确认未凑齐 $M$ 片泄露，飞书密钥按需选做轮换 |
| **③ 管理员或恢复主口令知情人离职**<br>（曾掌握恢复口令或 $\ge M$ 分片） | 同上 | **100% 失效**（软件层重生成新恢复根与新 `TEK/PEK`） | **风险点**：若旧副本内含对旧 `TeamRecoveryWrapKey` 的兜底信封，知晓旧恢复口令者可离线解开离职前历史快照！ | **核心边界警告**：软件内换新恢复口令只能保护新快照，**无法让离职管理员手头已拷走的旧 `SealedHubVault` 密文失效**！旧包解开后其中的**旧飞书 `App Secret` 若未在飞书后台重置，仍可直连飞书 API**！ | **系统弹出高优强制核销清单（缺一不可）**：<br>1. 推进 `team_epoch + 1` 签发新纪元证书（**在协议层彻底废止旧快照内的旧 Hub 签名密钥**）；<br>2. 轮换 `recovery_gen + 1` 新恢复主口令/分片；<br>3. **前往飞书开放平台重置 `App Secret` 与 `Encrypt Key` 并填入 Hub 生成新 `SealedHubVault`**（使旧快照内的飞书密钥彻底沦为废串！） |

### 3.3 恢复时的四层完整性与真实性签名校验（防篡改 · 防嫁接 · 防回滚）

由于完整加密快照分布在每一台成员设备上，重建新 Hub 时绝不能“谁上传什么密文就盲信什么”，新 Hub 与后续接入的所有客户端必须执行**四层密码学验真流水线（任一层不过立即 Fail-Closed 中止恢复）**：

1. **第一层：快照总清单双签校验（`SnapshotBundleManifest` Signature）**
   - 每次生成完整快照检查点时，产出顶层清单 `SnapshotBundleManifest`：
     `{ v, team_id, team_genesis_pubkey, team_epoch, recovery_gen, vault_seq, sealed_vault_sha256, stream_tips: Map<StreamId, (hub_seq, tip_event_hash, state_merkle_root)>, issued_at_ms }`
   - 必须携带带域分离前缀 `"devpulse-snapshot-manifest-v1\0"` 的有效管理员设备签名（或当前纪元授信 `hub_instance_sig`）。任何修改流列表、替换 `sealed_vault_sha256` 或混入跨团队文件的行为在入口第 1 毫秒即被拦截。
2. **第二层：`SealedHubVault` 内部管理员签名 + 外层 AEAD 域绑定（Sign-then-Encrypt with AAD）**
   - 飞书密钥与 Hub 密钥层在写入 `SealedHubVault` 时，**先对明文载荷附上配置该密钥的管理员 `Ed25519` 签名**（绑定 `team_id, vault_seq, team_epoch, updated_by, updated_at_ms`），**再用 XChaCha20-Poly1305 加密**，且 AEAD 的 `AAD` 绑定 `team_id || team_genesis_pubkey || recovery_gen || vault_seq`。
   - **防御效果**：① 没解锁密钥前，外层 `sealed_vault_sha256` 受总清单签名保护；② 输入恢复口令/分片解封时，Poly1305 Tag 校验密文未遭比特级篡改且未被跨团队/跨代数嫁接；③ 解封后**再次验证内层管理员 Ed25519 签名**，确认这份飞书配置确系本团队合法管理员亲手写入（哪怕有人意外获知恢复口令，无管理员设备私钥也伪造不出合法的钓鱼飞书配置包！）。
3. **第三层：创世信任链 + 签名事件 DAG + 双哈希 CAS 逐对象验真**
   - 从 `team_genesis_pubkey` 逐级验证 `Epoch 1 -> Epoch 2 -> ... -> Current Epoch` 的 `TeamEpochCertificate` 证书链；
   - 按拓扑序重放 `SignedReplicaEvent`：校验 `prev_hashes` 因果连续、`event_hash` JCS 重算一致、签名者 `device_id` 在事件所属纪元未被吊销且具有该项目写权限；
   - 对所有加密 CAS Blob 校验 `SHA-256(ciphertext) == cipher_sha256`，对当前重建端可解的流进一步核验 `SHA-256(plaintext) == plain_sha256`。
4. **第四层：客户端棘轮防旧快照回滚攻击（Anti-Rollback Ratchet）**
   - 若恶意人员故意拿 2 个月前的合法旧完整快照（当时 `team_epoch = 2, vault_seq = 1`，被开除员工尚在名册内）重建了一个看似自洽的 Hub：
   - 团队内**任何一台**曾同步过 `team_epoch = 3` 的正常成员设备在重连握手时，对比本地不可逆棘轮 `min_accepted_epoch (3) > hub_epoch (2)`，**立即阻断连接并弹出红色高危告警**：`检测到目标中心使用了过期的历史快照（纪元 2 < 本机已确认纪元 3），可能遗漏近期权限吊销或存在回滚攻击！请使用本机更新副本向上补齐纪元后再开放团队接入`。同时该成员客户端可一键把 `Epoch 3` 的吊销证书与后续增量事件前推灌入新 Hub，将状态自动棘轮推进到最新纪元 `Epoch 4`。

---

## 4. 签名事件日志 + 哈希链 DAG + 内容寻址（CAS）协议规范

### 4.1 跨平台纯 Rust 密码学选型（保障 Windows NSIS 交叉编译零回归）

严格兼容 `docs/build-and-release.md` 的 macOS → Windows 交叉编译链路，**零 `openssl-sys` / C 原生密码库依赖**：

- **AEAD 认证加密**：复用工作区已有的 `chacha20poly1305 = "0.10"`（启用 `XChaCha20Poly1305` 192-bit 随机 Nonce，彻底消除多设备离线并发写事件时的 Nonce 碰撞风险）、`subtle = "2.6"`、`zeroize = "1.9"`；
- **非对称签名与密钥协商**：纯 Rust `ed25519-dalek = "2"` + `x25519-dalek = "2"`；
- **密钥派生与口令硬化**：已有 `argon2 = "0.5"`（从 `devpulse-hub` 提至 `devpulse-core` 供恢复主口令硬化复用）、`sha2 = "0.10"`，增补纯 Rust `hkdf = "0.12"`、`hmac = "0.12"`；
- **确定性规范序列化**：内置 **RFC 8785（JCS）** 纯 Rust 序列化器（键字典序、无空白、时间戳统一 `i64` 毫秒整数、契约禁浮点数），保证三大操作系统哈希重算 100% 一致。

### 4.2 签名事件信封 `SignedReplicaEvent` 与 `hub_receipt` 外置设计

```json
{
  "v": 1,
  "team_id": "0193f8a0-7c10-7000-8000-112233445566",
  "stream_id": "hmac_stream_8f1c2e9a...",
  "team_epoch": 3,
  "proj_epoch": 2,
  "event_id": "0193f9c4-5520-7123-9abc-def012345678",
  "signer": {
    "kind": "member_device",
    "user_id": "0193f8a1-0001-7000-8000-000000000001",
    "device_id": "0193f8a1-d001-7000-8000-000000000099"
  },
  "lamport_ts": 1482,
  "wall_time_ms": 1798124400123,
  "prev_hashes": [
    "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
  ],
  "entity_kind": "capsule",
  "entity_id": "0193f9c4-5500-7000-8000-66778899aabb",
  "op": "upsert",
  "base_rev": 1,
  "new_rev": 2,
  "blob_refs": [
    {
      "role": "capsule_context",
      "plain_sha256": "4b227777d4dd1fc61c6f884f48641d02b4d121d3fd328cb08b5531fcacdabf8a",
      "cipher_sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
      "padded_cipher_len": 4096,
      "enc_tier": "pek"
    }
  ],
  "payload_ciphertext": "base64(24B_XChaCha_Nonce || PaddedCiphertext || 16B_Poly1305_Tag)",
  "event_hash": "hex(SHA-256('devpulse-replica-event-v1\\0' || JCS(unsigned_core)))",
  "author_sig": "base64(Ed25519_Sign(signer_sk, event_hash))",
  "hub_receipt": {
    "hub_instance_id": "0193f8a0-hub1-7000-8000-fedcba987654",
    "hub_epoch": 3,
    "hub_seq": 1049,
    "assigned_capsule_no": 128,
    "accepted_at_ms": 1798124400210,
    "hub_sig": "base64(Ed25519_Sign(hub_instance_sk, JCS(receipt_core || event_hash)))"
  }
}
```

- **飞书免绑定入站桥接签名（`signer.kind = "hub_bridge"`）**：未注册 DevPulse 账号的 PM/QA 在飞书群 `@机器人` 提单或点按钮时，由当前纪元在线 Hub 的 `hub_instance_signing_sk` 代签，**但协议层硬限制 `hub_bridge` 仅允许签署 `feishu_intake`、`feishu_card_transition`、`bitable_sync` 三类业务事件**，严禁签署任何名册权限、密钥轮换、`SealedHubVault` 更新或纪元证书。
- **`hub_receipt` 剥离于 `event_hash` 之外**：客户端离线连续签出的事件子链 $E_1 \to E_2 \to E_3$ 在重连补推至新 Hub 时，新 Hub 仅在信封外层附加新 `hub_receipt`，内层 `event_hash`、`prev_hashes` 与成员签名 0 字节改动。

---

## 5. 成员端完整加密副本本地存储与增量同步

### 5.1 本机目录布局与钥匙串隔离

```text
<data_dir>/
├── devpulse.db                              # 本机个人空间与任务执行库
└── team-replicas/
    └── <team_id>/
        ├── replica.db                       # SQLite WAL：各盲化流游标、公钥名册、签名事件链与快照索引（零业务明文）
        ├── vault/
        │   └── sealed-hub-vault-v<seq>.enc  # L3 中心机密保险箱密文（飞书密钥 + Hub 延续密钥，普通成员无密钥不可解）
        ├── blobs/
        │   └── <cipher_sha256前2位>/
        │       └── <cipher_sha256>.enc      # L1/L2 按幂次桶填充的 XChaCha20-Poly1305 密文对象（Unix 0600）
        └── manifests/
            └── epoch-<e>-seq-<n>.manifest.json
```

- **磁盘零明文落盘**：成员自己的 `device_signing_sk`、`device_kex_sk` 及已解封的 L1 对称密钥链（`TEK` / 本人项目 `PEK`）统一锁在操作系统凭据库（复用 `apps/desktop/src-tauri/src/hub_credentials.rs` 的 `keyring`：macOS Keychain / Windows Credential Manager / Linux Secret Service）；`KbCache` 在内存中按需解密已授权知识库供给检索与问答，彻底取消磁盘常驻明文 `hub-kb/` 副本。

### 5.2 后台默认无感增量同步流水线

1. **SSE 实时唤醒（注意区别于业务通知）**：为达成“全员完整加密快照互备”，Hub 新增独立的**盲化副本同步通告通道** `replica.stream_updated { blind_stream_id, hub_seq, head_hash }`（仅含盲化哈希与序号，0 业务字段），配合桌面端启动握手与 5 分钟兜底对账 `POST /api/replica/handshake`。
2. **增量拉取与验签落盘**：
   - 若 `vault_seq` 有更新，拉取最新 `SealedHubVault.enc` 并校验外层管理员签名与 `sealed_vault_sha256` 后原子替换本地 `vault/` 备份；
   - 按 `blind_stream_id` 分页拉取 `after_seq` 之后的 `SignedReplicaEvent`（单页 `<= 200` 条），逐条校验哈希链与 Ed25519 签名；
   - 提取缺失 `cipher_sha256` 差集，调用 `POST /api/replica/blobs/fetch`（单批 `<= 50` 个哈希 / `<= 4 MiB`）流式下载校验 `cipher_sha256` 后落入 `blobs/`；
   - 对本人持有 `TEK/PEK` 的 L1 流，同步在内存校验 AEAD Tag 与 `plain_sha256` 并刷新 UI 视图；对本人无权查看的 L2 盲存流与 L3 `SealedHubVault`，验完外层签名与密文 SHA-256 后静默归档入盘，零打扰、零明文。
3. **`StateManifest` 跳跃追平**：新入职成员或长假归来落后 `> 2,000` 条事件的设备，先拉最新签名 `SnapshotBundleManifest` + 全链轻量事件头（保哈希链从创世可验）+ 当前活跃 `cipher_sha256` 密文块（跳过早已淘汰的历史中间修订 Blob），数秒内即具备完整灾备恢复能力。

---

## 6. Hub 降级中继、失联降级与恢复合并冲突裁决

### 6.1 Hub 降级协调中继与防脑裂

`devpulse-hub` 保持单二进制 + SQLite WAL 轻量形态，降级为**在线总序定序器（CAS 防抢单与 `#H-<no>` 发号）+ 异步密文存储转发器 + 飞书长连接网关**。
为防止原服务器断网数小时后“诈尸复活”造成双中心脑裂：客户端一旦验签接受新纪元证书 `TeamEpochCertificate(epoch = E)`，持久化 `min_accepted_epoch = E`，硬拒绝一切 `epoch < E` 的旧实例连接；新 Hub 接管飞书长连接并在多维表元数据写入新 `epoch` 哨兵后，复活的旧 Hub 检测到线上更高合法签名纪元即自动进入 `fenced_readonly` 自锁并断开飞书连接。

### 6.2 失联降级模式与多源 DAG 恢复冲突裁决

- **失联优雅降级（`Degraded` 态）**：Hub 不可达时顶栏平滑切换琥珀色提示「中心离线 · 本地加密副本保护中」；L1 已授权知识库、演进记录、历史胶囊与本机 Agent 派活 **100% 照常可用**；新建胶囊（暂赋临时号 `#H-pending-<前6位>`）、胶囊排查回复、手动知识库编辑均在本地签名为离线事件存入 `pending_signed_outbox`；待认领池支持黄条提示下的 `optimistic_claim` 乐观预认领；成员增删与密钥轮换在离线态只读冻结。
- **恢复后多成员异构进度汇合与确定性三方裁决**：
  1. **事件并集与因果拓扑全序**：无论是发起重建的成员 A（停在 `seq = 80`）还是稍后归队的成员 B（持有崩溃前最后几秒的 `seq = 81..95` 及离线草稿），所有合法签名事件做集合并集，按确定性全序键 `(has_valid_old_hub_receipt DESC, old_hub_seq ASC, causal_depth ASC, lamport_ts ASC, wall_time_ms ASC, signer_id ASC, event_hash ASC)` 排序并生成多父 `merge` 锚点闭合 DAG——**已获原 Hub 正式回执的事件永远排在离线草稿之前，全团队 0 事件丢失**。
  2. **按实体语义无损合并（复用 `devpulse-core::sync::merge`）**：
     - **只追加实体**（`capsule_events` 回复、`hub_kb_revisions`）：按拓扑全序并集保留；
     - **知识库文档**：`repo_sync` 类由有仓节点按 Git 分支 `HEAD` CAS 刷齐；`manual` 手动文档以 DAG 最近公共祖先（LCA）Blob 为基线执行 `merge_lines_3way` 整行三方合并，同行冲突保留双版本修订提示人工点选，一字不吞；
     - **胶囊并发乐观认领**：已定序 `hub_receipt` 优先于离线乐观认领；双离线抢同一池单时拓扑序首位者当选负责人，**落败方离线排查笔记自动转为该胶囊下的 `merge_note` 协作评论楼层**；临时号 `#H-pending-*` 顺延分配正式 `#H-<no>` 并保留永久跳转别名；
     - **安全撤权优先**：分叉中凡已被合法管理员纪元证书吊销的设备，其无早先 `hub_receipt` 背书的离线事件一律拒绝合入主链并转入隔离审计表。

---

## 7. 任意成员一键重建 Hub 全流程与恢复密钥分片

### 7.1 恢复密钥双通道设计（`M-of-N` 门限分片 + 256-bit 恢复主口令）

团队初始化（或开启完整加密快照）时，在首位管理员客户端本地内存生成 32 字节真随机 `RecoveryMasterSeed`（派生 `TeamRecoverySigningKey` 与 `TeamRecoveryWrapKey`，**全程零触碰 Hub，用毕即 `zeroize`**），并提供两种等价高熵解锁载体保护 `SealedHubVault` 与灾备根：

1. **通道一（推荐团队主力）：GF($2^8$) Shamir `M-of-N` 门限分片**（5 人及以下默认 `2-of-3`，6 人及以上默认 `3-of-5`）。支持一键用指定 $N$ 位管理员/核心骨干各自的设备公钥 `X25519` 端到端加密后，锁入各自客户端的系统凭据库。重建时 $M$ 位骨干在各自电脑点一次「核对新中心指纹并批准灾备解锁」，分片经端到端加密通道汇入重建发起端内存自动合成，免肉眼抄写！
2. **通道二（独立离线兜底）：256-bit 随机恢复主口令救援卡**（格式如 `dp-recovery-v1:tm_7c10:g1:XXXX-XXXX-...` 共 52 位带校验 Base32 码，经 `Argon2id(256 MiB, t=4, p=4)` 派生解封密钥），供团队创始人在离线密码管理器（1Password / Bitwarden / 保险柜打印卡）存档，彻底兜底“所有骨干电脑同时重装丢失钥匙串”的极端万一。

### 7.2 六步一键满血重建时序图（连飞书长连接 100% 自动复原）

```mermaid
sequenceDiagram
    autonumber
    actor Op as 任意幸存成员 (普通成员亦可发起)
    participant ClientA as 幸存成员桌面端 (含完整加密快照 + SealedHubVault.enc)
    actor Quorum as 管理员法定人数 (M-of-N 批准) 或输入 256-bit 恢复主口令
    participant NewHub as 全新空白 Hub 容器 (docker compose up -d)
    participant Feishu as 飞书开放平台 (WebSocket 长连接 / 多维表)
    participant ClientB as 其余成员桌面端

    Op->>NewHub: 启动新机器空白 devpulse-hub 容器 (7878 端口)
    Op->>ClientA: 团队 -> 中心故障恢复 -> 「从本机完整加密快照一键重建」
    ClientA->>ClientA: 执行四层本地预检：总清单签名 -> 证书链 -> 事件哈希链 -> 全部 L1/L2/L3 密文 SHA256 (PASS)
    Quorum->>ClientA: 协同汇入 M 份分片 (或输入 256-bit 恢复主口令) -> 内存解封并验签 SealedHubVault 内层管理员签名
    ClientA->>NewHub: POST /api/recovery/init (TLS/端到端加密灌入解封后的飞书密钥组、.hub-secret.key 及签名 TeamEpochCert[epoch+1])
    NewHub->>NewHub: 派生新实例签名子密钥 hub_instance_sk[epoch+1]，锁死 team_id 与 min_epoch
    loop 流式灌入全量快照 (含 L1 + L2 盲存私有项目密文块)
        ClientA->>NewHub: POST /api/recovery/import-blobs & /api/recovery/import-events
        NewHub->>NewHub: 逐条验签、验双哈希、重建物化 SQLite 索引（L2 私有项目密文原封归位供其成员直取）
    end
    ClientA->>NewHub: POST /api/recovery/finalize -> 锁定恢复入口，作废旧会话令牌与旧邀请码
    NewHub->>Feishu: 自动凭已恢复飞书密钥重连飞书 WebSocket 长连接并增量补扫断网期多维表漏单 (零手工粘贴！)
    Op->>ClientB: 原域名切至新机，或群发带签名重绑口令 dp-rebind://...
    ClientB->>NewHub: 验签 TeamEpochCert (防钓鱼 & 防回滚) -> 设备私钥挑战-响应免密恢复登录 -> 自动补推差量离线事件
```

---

## 8. 存储与带宽开销精确测算（全员完整加密快照口径）

与“仅同步本人项目”相比，“全员完整加密快照（含 L2 盲存私有项目按桶 Padding 密文 + L3 `SealedHubVault`）”让每位成员多承担了团队内未加入私有项目的纯文本元数据/Markdown 密文体积，但由于**严守不存代码仓本体、不存会话全文、胶囊瘦身 v2（`<= 2 KiB`）与 CAS 全局去重**，实算开销依然极其轻量：

| 团队规模画像 | 全团队年新增资产总量 | 单成员本地磁盘占用（1 年 · **全员完整快照 + 桶填充**） | 单成员本地磁盘占用（3 年 · 开启 180 天旧中间修订修剪） | 单成员日均后台同步流量 | 新设备凭 `SnapshotBundleManifest` 冷启动追平体积与耗时 |
| --- | --- | --- | --- | --- | --- |
| **小型团队（8 人 / 5 项目）** | 300 篇文档 + 2,500 次修订 + 1,500 胶囊 + `SealedHubVault` (`< 8 KB`) | **~32 ~ 48 MB** | **~80 ~ 115 MB** | **< 160 KB / 天**<br>（月均 `< 4.8 MB`） | **~10 ~ 15 MB**<br>（常规宽带 `< 2 秒`） |
| **中型团队（25 人 / 15 项目）** | 1,200 篇文档 + 12,000 次修订 + 6,000 胶囊 + 35,000 事件 | **~150 ~ 210 MB** | **~350 ~ 480 MB** | **~0.6 ~ 1.1 MB / 天**<br>（Hub 25 人总出站 `< 28 MB/天`） | **~32 ~ 50 MB**<br>（常规宽带 `3 ~ 6 秒`） |
| **重度团队（50 人 / 30 项目）** | 3,000 篇文档 + 40,000 次修订 + 20,000 胶囊 + 120,000 事件 | **~420 ~ 580 MB** | **~820 MB ~ 1.2 GB** | **~2.0 ~ 3.5 MB / 天**<br>（1 核轻量云主机轻松承载） | **~75 ~ 110 MB**<br>（常规宽带 `8 ~ 15 秒`） |

**容量水位护栏**：
- 默认单团队空间本地软配额 **`1 GB`**（可在 `256 MB ~ 4 GB` 调整）；触达 `85%` 水位时自动修剪 **180 天以前已被新版本覆盖的知识库中间修订 Blob**，而 `SnapshotBundleManifest` 指向的**当前全量活跃数据块、`SealedHubVault.enc` 与自创世起的完整轻量签名事件头链 100% 永久保留**，确保随时可完整恢复最新状态并从头验签。
- *超大型组织（如 `> 50 人`）可选弹性档*：团队设置保留「全员完整快照（默认推荐）」与「按权分片 + 指定 3~5 台全量盲托管哨兵机」两档开关，中小团队开箱即享 100% 全员互备。

---

## 9. 与“多设备同步二期”共用底层机制（一套内核 · 两类空间）

现行多设备同步一期（`docs/github-sync.md`）借 GitHub 私有仓传明文白名单 JSONL，不敢默认同步敏感标题与个人草稿胶囊，且与团队同步栈割裂。本方案抽离统一的 `devpulse-core::replica` 内核，**85% 以上代码与密码学审计面由团队灾备副本与个人多设备同步二期直接共用**：

1. **共用密码学与钥匙串层（`devpulse-core::crypto`）**：统一的设备 `(Ed25519, X25519)` 密钥对、XChaCha20-Poly1305 信封加密与 Argon2id / Shamir 恢复机制（团队用 `TEK/PEK/VEK`，个人多设备二期用本人 `PersonalSyncKey`——GitHub 远端全程零明文）；
2. **共用签名事件哈希链（`SignedReplicaEvent` + JCS）**：个人空间（`stream_id = personal:<id>`）与团队空间共用同一套因果 DAG 格式与防篡改验签器；
3. **共用加密 CAS 对象池与检查点修剪**：二期安全解锁跨本人多台电脑同步**加密任务标题、个人本机快照胶囊、跨机提示词/规则片段与已完成任务结论摘要**（仍恪守执行驻留原机、不搬代码仓红线）；
4. **共用 DAG 最近公共祖先（LCA）三方合并器（`sync::merge` 升级版）**：统一收敛多成员离线改文档与个人多电脑离线改任务状态/笔记；
5. **共用可插拔传输层（`ReplicaTransport`）**：同一加密事件与 CAS 流既可跑在 **`HubHttpSseTransport`**（团队完整副本默认通道；**且已连团队 Hub 的个人多设备二期用户可直接勾选“借团队 Hub 盲中继同步个人空间”**——因用本人 `PersonalSyncKey` 加密，Hub 服务器与团队管理员均 `0` 明文可见，免去手工建 GitHub 私有仓门槛！），也可跑在 **`GitRepoTransport`**（无服务器个人加密同步仓，或团队额外挂载的异地 Git 加密冷备镜像仓）。

---

## 10. 分期实施计划与验收标准（含「Hub 整机销毁实战演练」）

### 10.1 四阶段渐进实施路线（`R0` → `R3`）

| 阶段 | 改动模块 | 核心交付内容 | 兼容与回滚策略 |
| --- | --- | --- | --- |
| **`R0` 共用密码学、分级信封与分片底座** | `crates/devpulse-core/src/{crypto, replica}/`、`apps/desktop/src-tauri/src/hub_credentials.rs` | ① 纯 Rust `ed25519-dalek` / `x25519-dalek` / `hkdf` / `hmac` + `argon2` 提入 `core`，验证 macOS 单测与 Windows NSIS 交叉编译零警告；<br>② 落地 JCS、`SignedReplicaEvent`、按桶填充双哈希 CAS、`SealedHubVault`（Sign-then-Encrypt + AAD）；<br>③ 落地 Keychain 设备密钥管理、GF($2^8$) Shamir `M-of-N` 分片与 256-bit 恢复主口令救援卡。 | 纯底层新增，不触碰现行线上接口与 SQLite 业务表，零回归。 |
| **`R1` 完整加密快照全员增量同步** | `crates/devpulse-hub/src/{main.rs, kb.rs, projects.rs, requirements.rs, feishu.rs, replica.rs}`、`apps/desktop/src-tauri/src/{hub.rs, kb_cache.rs}` | ① Hub 开启签名事件链、盲化流 ID、加密 CAS 与 `SealedHubVault` 自动打包（飞书配置变更同事务由管理员端重签入箱；未升协议 v1 旧端写操作由 Hub 过渡代签）；<br>② 桌面端默认后台增量同步全员完整加密快照至 `team-replicas/<team_id>/`；<br>③ `KbCache` 改为内存按需解密 L1 授权流，严格验证 L2 他人私有项目与 L3 `SealedHubVault` 在普通成员端 `0` 明文可见。 | 复用 `upgrade.rs` 迁移前自动物理备份；协议 v1/v2 协商并存平滑升级。 |
| **`R2` 失联降级、一键满血重建、离职轮换清单与多设备二期** | `crates/devpulse-hub/src/recovery.rs`、`apps/desktop/src-tauri/src/hub/{outbox.rs, recovery.rs}`、`apps/desktop/src/pages/{TeamPage.tsx, SettingsPage.tsx}`、`crates/devpulse-runner/src/sync.rs` | ① 客户端 `Online/Degraded/Rebinding` 三态与离线签名 Outbox；<br>② 空白 Hub 一键流式导入完整快照 + 解封 `SealedHubVault` **自动恢复飞书长连接** + 四层完整性签名校验 + `min_accepted_epoch` 防回滚/防脑裂围栏 + 老设备免密挑战归队 + 多成员离线 DAG 三方合并；<br>③ 普通成员离职自动轮换 `TEK/PEK` + 联网钥匙串粉碎；**管理员/持片人离职强制弹出飞书密钥重置与 `recovery_gen+1` 核销向导**；<br>④ 个人多设备同步二期复用同一加密 CAS（Git 密文仓 + 可选 Hub 盲中继）。 | 恢复接口仅在 `initialized == false` 空实例开放，`finalize` 后永久锁定；兼容导入一期 `SYNC_FORMAT=1`。 |
| **`R3` 容量水位修剪、可选异地归档与混沌演练门禁** | `crates/devpulse-core/src/replica/gc.rs`、端到端混沌演练测试、`docs/{hub-deploy.md, github-sync.md, overview.md}` | ① 1 GB 软配额与 180 天已淘汰中间修订 Blob 修剪器；<br>② 可选向私有 Git/S3 自动镜像完整加密快照包；<br>③ 固化自动化「Hub 整机销毁实战演练」门禁并同步更新活文档。 | 修剪器永不动最新 `SnapshotBundleManifest` 活跃块、`SealedHubVault` 与事件头链。 |

### 10.2 「Hub 整机销毁实战演练（Total Destruction GameDay）」剧本与量化验收清单

#### 标准演练五幕剧本
1. **建制与多级资产注入**：启动 `Hub-A`（独立卷 `vol_a`），建 `Admin`、`Dev1`、`Dev2`、`PM1` 四人团队；配置飞书自建应用凭证（封入 `SealedHubVault`），生成 `2-of-3` 恢复分片（`Admin`、`Dev1`、`PM1` 钥匙串托管）及 256-bit 恢复主口令卡；创建公开项目 `proj-open` 与私有项目 `proj-priv`（仅 `Dev2` 1 人在项内！`Admin`、`Dev1`、`PM1` 均不在项内）；写入 50 篇多分支知识库、20 个胶囊（含池单、`Dev2` 私有项目胶囊、双人定向私密胶囊、飞书免绑提单）及 3 批需求。
2. **极端双杀（服务器带卷销毁 + 管理员与私有项目唯一成员同时离线）**：先将 `Admin` 断网停在 `seq = 80`，`Dev2` 在 `proj-priv` 写入至 `seq = 95` 后让 `Dev2` 关机休假；确认普通成员 `PM1` 已后台同步完 `seq = 95` 完整盲密文快照后，**直接强制销毁 `Hub-A` 容器、物理删除整个 `vol_a` 数据卷与 `.hub-secret.key`，且全程禁止 `Admin` 与 `Dev2` 设备上线**！
3. **失联期并发分叉与篡改投毒对抗**：失联期间 `PM1` 与 `Dev1` 各自离线新建胶囊、同时离线乐观认领 `#H-18` 并编辑同一篇手动文档；同时构造 3 个恶意测试包：① 篡改了 1 字节的 `SealedHubVault.enc`、② 无管理员内层签名的钓鱼飞书配置包、③ 回滚到 `epoch = 1` 的历史旧快照。
4. **仅凭无权限普通成员 `PM1` 本机完整快照一键满血重建**：在全新空目录启动 `Hub-B`，由既非管理员、又未加入 `proj-priv` 的 `PM1` 发起一键重建，与 `Dev1` 凑齐 `2-of-3` 分片（并在第二轮复测中单独验证仅用 256-bit 恢复主口令）解封 `SealedHubVault` 完成灌库；随后让 `Dev2` 休假归来连入 `Hub-B`。
5. **成员与管理员两类离职轮换对抗**：先注销普通成员 `Dev1` 验证联网粉碎与新纪元隔离；再模拟原 `Admin` 离职移交权限，验证系统强制引导重置飞书密钥、`recovery_gen + 1` 与 `epoch` 棘轮废止旧快照内 Hub 签名密钥。

#### 验收通过硬指标（Acceptance Criteria）
- [ ] **AC-1（真·完整备份 100% 满血恢复，`RPO = 0`、`RTO < 3 分钟`）**：仅用普通成员 `PM1` 电脑上的完整加密快照重建 `Hub-B`（程序导入 `< 15 秒`），不仅公开资产与成员飞书 `open_id` 映射 100% 还原，**飞书应用配置与长连接亦零手工粘贴自动恢复就绪**；待 `proj-priv` 唯一成员 `Dev2` 归队登录后，其 `seq = 95` 的私有项目知识库与私密胶囊**一字不差完整可读**！
- [ ] **AC-2（分级信封零越权与侧信道防护）**：在重建前对 `PM1` 全盘文件与内存做取证扫描，确认 `PM1` 虽完整存有 `proj-priv` 密文与 `SealedHubVault.enc`，但**0 字节可解出 `proj-priv` 正文、私有项目名、他人私密胶囊正文或飞书 `App Secret`**，且磁盘无任何 `password_hash` 与明文知识库文件。
- [ ] **AC-3（密钥层抗离线爆破强制门禁）**：尝试用低熵自定义口令单独配置 `SealedHubVault` 被前端与核心层双重拒绝；验证 256-bit 恢复主口令走 `Argon2id(>=256 MiB)` 派生，且 `< M` 份 Shamir 分片无法解出任何密钥比特。
- [ ] **AC-4（四层完整性签名校验 100% 拦截篡改与回滚）**：演练第三幕构造的 3 类恶意包（1 字节篡改 Vault、无管理员内层签名伪造飞书包、`epoch` 回滚旧快照）在恢复预检或客户端握手中 **`100%` 被精确拦截并报出对应错误码**；复活旧 `Hub-A` 残影被客户端 `min_accepted_epoch` 硬拒。
- [ ] **AC-5（离线 DAG 并发无损合流）**：`PM1` 与 `Dev1` 失联期双乐观认领 `#H-18` 收敛出唯一处理人且另一方排查记录自动转为 `merge_note` 楼层；同篇手动文档跨节自动合并、同行冲突双版本零丢失。
- [ ] **AC-6（两类离职失效边界严格闭环）**：`Dev1` 离职联网后本地钥匙串清空、副本粉碎，离线拿旧密钥解新纪元密文 `100%` 失败；原 `Admin` 离职完成引导清单（`epoch + 1` + `recovery_gen + 1` + 飞书重置新密入新 Vault）后，原 `Admin` 离线解开旧快照所得的旧 Hub 签名密钥被全体客户端拒收、旧飞书密钥调飞书接口失效。
- [ ] **AC-7（跨平台纯 Rust 构建与多设备二期复用）**：`cargo test --workspace` 全绿零警告，macOS → Windows NSIS 交叉编译通过；个人多设备同步二期复用同一加密 CAS 内核在 Git 私有密文仓与 Hub 盲中继双通道验收全绿。
