---
category: guide
tags: ["安装", "首装", "SmartScreen", "Agent", "团队中心", "飞书", "反馈", "诊断"]
covers: ["README.md", "apps/desktop/src/pilot.ts", "apps/desktop/src/components/PilotChecklist.tsx", "apps/desktop/src/components/FeedbackDialog.tsx", "apps/desktop/src/pages/NewTaskPage.tsx", "apps/desktop/src/pages/TeamPage.tsx", "apps/desktop/src/pages/FeishuBotSection.tsx", "apps/desktop/src/components/FeishuBindGuide.tsx"]
---

# 首装引导

> 带真实界面截图的零门槛版见 **[DevPulse 新手图文入门手册（在线版）](https://timonx-xx.github.io/devpulse/)**。

按顺序做完即可开始派活。首次打开应用时，新任务页顶部会自动显示 **4 步「首装就绪检查」**（Git 环境 → 执行 Agent → 项目/工作区 → 首次成功派活），卡在哪一步会直接给出中文排查建议与一键操作。个人使用不必部署团队中心；飞书绑定放在最后。

## 1. 下载并安装

先装好 **Git**，并确认终端里能运行 `git --version`。Windows 上 DevPulse 首次启动和环境检测会自动为未配置的 Git 开启长路径支持（`git config --global core.longpaths true`）；若本机曾显式关闭或 `.gitconfig` 权限受限，首装检查与「环境自检中心」也会提供一键开启按钮。

从 [GitHub Releases](https://github.com/Timonx-xx/devpulse/releases) 下载 Windows x64 安装包 `DevPulse_<版本>_x64-setup.exe`。双击后按提示安装到当前用户。缺少 WebView2 时安装器会引导联网安装。装好后到「设置 → 关于」检查更新。macOS 暂未发布预编译安装包，参考[从源码运行](../README.md#从源码运行)。

## 2. Windows SmartScreen 放行

安装包尚未代码签名。第一次双击 `.exe` 时，若出现蓝色窗口「Windows 已保护你的电脑」：

1. 点 **更多信息**。
2. 点 **仍要运行**。
3. 按安装向导下一步，直到完成。

只放行这一次安装包。不要关闭系统里的 SmartScreen。公司策略若连「仍要运行」都不给，把安装包发给 IT 放行，不要改注册表。

## 3. 首次启动，选一个已登录的 Agent

打开 DevPulse。新任务页会自动检查 **Git 环境** 与本机已安装的 **执行 Agent**。在执行 Agent 下拉里选本机已经登录的一个即可，**Codex（ChatGPT）、Claude Code、Gemini、Grok、OpenCode 都可以**，不必改成某一种。

选之前先在终端装好并登录对应命令（装哪一个用哪一个）：

| 想用 | 安装并登录 |
| --- | --- |
| ChatGPT（Codex） | `npm i -g @openai/codex`，然后 `codex login`。登录的是 ChatGPT 账号，应用里会显示 Codex / ChatGPT。 |
| Claude Code | `npm i -g @anthropic-ai/claude-code`（或官方安装脚本），然后 `claude login`。 |
| Gemini | `npm i -g @google/gemini-cli`，然后按终端提示完成 `gemini` 登录。 |
| Grok | 安装官方 Grok CLI（Mac 可用 `brew install grok`），然后 `grok login`。 |
| WorkBuddy Code | 在「设置 → Agent」找到 CodeBuddy。默认命令为 `codebuddy --acp`，请先确认已登录且本机 CLI 支持该参数。此项尚未做真机派活验收。 |
| OpenCode | `npm i -g opencode-ai`（Mac 也可用 `brew install anomalyco/tap/opencode`），然后 `opencode auth login`。 |

DevPulse 只调用本机这些命令，不读取、不保存你的模型密钥。

装完若下拉里没有它：在首装检查卡点 **重新检测**，或打开 **设置 → Agent** 点扫描并开启对应开关。Windows 刚装完 CLI 仍扫不到时，请确认该命令在新开的终端里能直接运行（已写入用户 PATH），然后重启一次 DevPulse。

> 想快速验证首条任务但手头暂无仓库时，可先勾选输入框下方的 **临时会话**，发一句测试消息即可完成首装闭环。

## 4. 连接团队中心（有邀请码时）

自己用可以停在个人空间，跳过本节。

1. 向管理员要两项：**团队中心地址**（以 `http://` 或 `https://` 开头，例如 `http://192.168.1.10:7878`）和 **邀请码**。
2. 点左上角空间切换器 → **加入或部署团队**。
3. 选 **加入已有团队** → **用邀请码加入**。
4. 粘贴地址和邀请码，填用户名、显示名和密码（至少 6 位），提交。

提交成功即完成注册，并带上该邀请码预授权的项目。已经有账号时，同一页改选 **已有账号登录**。

中心只保存账号、邀请码、协作胶囊和任务摘要。代码、对话和模型凭据留在你这台电脑上。

### 找到已有任务或共享内容

按 Ctrl+K（macOS 用 ⌘K），输入项目、分支或条目名称。结果按任务、胶囊、飞书待处理、知识库和共享中心分组。找不到时检查项目、时间与归档筛选，以及当前团队权限。

在「团队 → 共享中心」打开一个版本，选择产品并核对写入位置、规则差异、技能脚本或 MCP 命令。确认后安装，密钥只在本机填写。安装、钉住和卸载见[共享中心指南](store-install.md)。

### 首次检查团队备份

请运维[先升级 Hub](hub-deploy.md#7-多端备份上线与回滚)，再更新桌面。在「团队 → 备份」查看状态。若接口不可用，先核对登录和部署。只有明确显示未初始化时，管理员才需要设置口令并保存恢复文件。分开保管二者，再运行只读演练。请另一名已登录成员同步到本机，刷新卡片确认出现两名持有人。单人团队会显示仅一人持有。

## 5. 绑定飞书（扫码）并发布可用范围

个人派活：

1. 打开 **设置 → 飞书**。
2. 点 **扫码创建并绑定**。
3. 用手机飞书扫页面上的二维码，确认创建应用。

团队派活由管理员操作：**团队 → 飞书** → **扫码创建并绑定团队应用**。普通成员不用重复建应用。

扫码成功后页面会出现「下一步清单」。**扫码创建的企业自建应用，可用范围默认只有创建者本人。** 不改的话，机器人拉不进群，群里也搜不到。请按页面顺序做完：

1. 点直达链接，进入飞书开放平台 **版本管理与发布 → 创建版本**。把可用范围改成 **全部成员** 或 **指定部门/成员**，提交并 **发布版本**。团队应用这一步要管理员做。
2. 版本生效后，在目标群里打开 **群设置 → 群机器人 → 添加机器人**，搜索并添加该机器人。
3. 在群里发送 `@机器人 /help`。收到卡片即绑定可用。

## 6. 常见问题

**安装包一点就没反应，或仍提示已保护你的电脑。**

回到第 2 节，确认点过「更多信息 → 仍要运行」。从浏览器下载的文件若被标记拦截，在文件属性里勾选「解除锁定」后再双击。

**打开应用后没有可派活的 Agent。**

终端里先单独跑通上表中的登录命令，再回 **设置 → Agent** 扫描。ChatGPT 对应的命令名是 `codex`，不是单独一个 `chatgpt` 程序。

**邀请码提示无效、已用完或已过期。**

向管理员要一枚新的。已作废的码不能再用；你已经加入过的账号不受影响，改用「已有账号登录」。

**飞书扫码成功，但群里加不了机器人或发消息失败。**

几乎都是可用范围仍只有创建者，或新版本还没发布生效。回到绑定页的直达链接，改可用范围并发布后再拉群。

**必须先连团队中心才能写代码吗？**

不用。个人空间即可派活，数据在本机。团队中心和飞书都是可选项。

**新建的空仓库派活时提示无法创建隔离工作区（`invalid reference: HEAD`）。**

刚 `git init` 还没有任何提交的仓库无法切出隔离 worktree。点击报错提示里的 **改用「直接改项目目录」** 即可继续，或在仓库里先做一次初始提交（`git commit --allow-empty -m "chore: init"`）。

**Windows 提示 `Filename too long` 或 Git 长路径未开启。**

DevPulse 启动时会在未显式配置的情况下自动执行 `git config --global core.longpaths true`，并在调用 Git 与 Agent 子进程时额外注入 `core.longpaths=true`。若本机全局 `.gitconfig` 曾显式设为 `false` 或权限受限，可在首装引导或「环境自检中心」点击 **一键开启 core.longpaths**，或在终端手动执行 `git config --global core.longpaths true`。

**Mac 上提示未检测到 Git 或命令行开发者工具未安装。**

在终端运行 `xcode-select --install` 并点击安装完成协议确认，随后回到 DevPulse 点 **重新检测**。

## 7. 遇到卡点如何反馈（自动脱敏诊断）

应用内任意位置都可快速反馈问题：

- 点击左侧栏底部的空间名，选择 **反馈与诊断…**，或在 **设置 → 关于 → 反馈与诊断** 中操作；首装检查或任务失败卡片里也自带直达按钮。
- **一键复制诊断信息**：自动汇总 DevPulse 版本、系统与架构、Git 版本、Agent 探测状态与首装漏斗进度，粘贴发给群里即可排查。
- **打开 GitHub Issue**：自动在浏览器打开预填了版本与环境信息的 Issue 页面。
- **隐私脱敏保证**：诊断文本会自动隐藏本机路径用户名、项目名、代码内容、对话记录、API Key / Token 及内网地址。
- 如果误收起了首装检查，可在 **设置 → 关于** 点击 **重新检查首装环境** 随时重新展开。
