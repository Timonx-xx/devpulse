# 构建与发布

桌面端已接入 **Tauri v2 Updater（`tauri-plugin-updater`）**：客户端检查 GitHub Release 上的 `latest.json`（主端点 `Timonx-xx/miaomo`、备用端点 `Timonx-xx/devpulse`，配合 GitHub 301 重定向保证旧版 DevPulse 与新版 Miaomo 均可无缝升级），校验更新包 Ed25519 数字签名后一键下载、静默安装并自动重启；**整个过程仅替换应用程序本身，不改动本地数据目录（`miaomo.db` / 旧版 `devpulse.db`、隔离工作区、附件与加密凭据库均原样保留）**。检查、验签或安装失败时，会给出可读中文提示并回退到 GitHub Release 手动下载链接。

发版前在构建环境设置 `MIAOMO_RELEASE_TAG`（兼容旧 `DEVPULSE_RELEASE_TAG`）为完整 Release 标签（例如 `v0.2.144`）。关于页显示完整标签，更新检查与 `latest.json` 使用去掉前导 `v` 的 SemVer 版本。未指定时读取 HEAD 精确匹配的标签，无有效版本时回退桌面 Cargo/Tauri 配置版本。

---

## 更新包签名密钥（免费 · 自生成 · 切勿入库）

Tauri Updater 使用免费的 **Ed25519（minisign）** 非对称密钥对校验应用内更新包的完整性与来源，**与付费的 Windows Authenticode 代码签名证书完全无关**（Windows 首次手动安装仍可能出现 SmartScreen 提示，但已安装客户端的应用内自动更新会严格校验该签名）。

- **私钥默认存放位置（不进 Git 仓库）**：`~/.tauri/miaomo-updater.key`（自动回退兼容旧路径 `~/.tauri/devpulse-updater.key`，建议权限 `chmod 600`）
- **对应公钥文件**：`~/.tauri/devpulse-updater.key.pub`（公钥已内置在 `apps/desktop/src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`，可公开入库）
- **务必离线备份私钥**：一旦私钥丢失，旧版本客户端将无法校验新私钥签出的更新包，用户需要手动下载安装一次新包才能恢复自动更新。`.gitignore` 已屏蔽 `*.key` / `*.key.pub` / `*.pem`，严禁将私钥提交到仓库或公开日志。

### 如需在新机器恢复或重新生成密钥
- **恢复已有私钥（推荐）**：把备份的私钥放到 `~/.tauri/devpulse-updater.key` 并执行 `chmod 600 ~/.tauri/devpulse-updater.key`。
- **重新生成新密钥对（仅在更换密钥时执行）**：
  ```bash
  cd apps/desktop
  pnpm tauri signer generate -w ~/.tauri/devpulse-updater.key
  chmod 600 ~/.tauri/devpulse-updater.key
  ```
  生成后将 `~/.tauri/devpulse-updater.key.pub` 中的公钥字符串更新到 `apps/desktop/src-tauri/tauri.conf.json` 的 `plugins.updater.pubkey`（若设置私钥口令，打包时同时传入 `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`）。

---

## 更新说明从哪里来

应用内更新弹窗展示的内容，优先取 GitHub Release 正文，取不到时用 `latest.json` 的 `notes`。两者默认都来自根目录 `CHANGELOG.md` 中 `### [v<版本>](…)` 那一节，因此**打标签前先写好这一节**，写给使用者看。预览：

```bash
cd apps/desktop && node scripts/generate-latest-json.mjs --tag v0.2.136 --print-notes
```

发布后补充到 Release 正文的「macOS 首次打开」「下载哪个文件」等段落不会出现在弹窗里。该版本缺少变更记录时，Release 正文改用 GitHub 自动生成的说明。

---

## 推荐方式一：GitHub Actions 自动构建发布（Windows / macOS 桌面 + Hub Linux 静态二进制，优先）

仓库已提供 `.github/workflows/release.yml`（每提交 CI 见 `.github/workflows/ci.yml`，完整基建与本机限流规范见 [ci-and-dev-infra.md](ci-and-dev-infra.md)）：
- **发布分支与标签规范（严格 SemVer 2.0.0）**：标签一律打在已推送且 CI 通过的 `main` 提交上。**推荐使用纯三段版本号（如 `v0.2.76`）**；若需附带短提交号后缀，请为短 SHA 加 `g` 前缀（如 `v0.2.76-v2-rust.g03623308`），**切勿将裸短 SHA 直接作为预发布段**——当短 SHA 恰好为带前导 `0` 的纯数字（如 `03623308`）时会违反 SemVer 2.0.0 §9，导致 Tauri CLI 与 `tauri-plugin-updater` 拒绝解析。
- **触发条件**：推送严格 SemVer 2.0.0 标签（如 `git tag v0.2.76 && git push origin v0.2.76`），或在 GitHub Actions 页面手动触发 `workflow_dispatch`（可选 `targets`: `all` / `hub` / `windows` / `macos`）。`prepare` 阶段与 `scripts/generate-latest-json.mjs` 均会前置拦截非法 SemVer 标签。
- **执行环境与产出资产（同一次 Release 原子发布）**：
  1. **Windows 桌面端（`windows-latest`）**：原生 MSVC 构建 NSIS 安装包（跳过 `cargo-xwin`，不占用 本机 macOS 开发机 磁盘与算力），产出 `.exe`、`.sig`、`miaomo-bot-windows-x86_64.exe`（附 `devpulse-bot` 兼容别名）、`miaomo-plugin-windows-x86_64.exe` 与合并后的 `latest.json`；
  2. **macOS 桌面端（`macos-26-intel` 矩阵并行构建 Apple Silicon `aarch64-apple-darwin` 与 Intel `x86_64-apple-darwin`）**：统一使用 macOS 26 SDK（保持 Tahoe 窗口圆角与红绿灯尺寸一致），并行产出两套独立架构包，既避开 GitHub 标准 macOS arm64 池容量拥堵，又避免 Universal 包翻倍下载体积与单任务超时。分别产出 `Miaomo_<版本>_aarch64.dmg` / `Miaomo_<版本>_x64.dmg`（`.app/Contents/MacOS/Miaomo`）、应用内更新用的 `Miaomo_<版本>_aarch64.app.tar.gz` / `Miaomo_<版本>_x64.app.tar.gz` 与 `.sig`，以及两套架构的 `miaomo-bot-macos-*` / `devpulse-bot-macos-*` / `miaomo-plugin-macos-*`。打包后各自重新挂载 dmg，校验 `Applications` 软链、整包 ad-hoc 签名、目标架构、版本号、非系统动态库依赖及更新包签名一致性（其中 `x86_64` 在 `macos-26-intel` 原生执行完整启动冒烟，`aarch64` 走 `--no-launch` 静态校验）。在 Windows 与 Hub 发布之后统一追加到同一个 Release，并把 `darwin-aarch64` 与 `darwin-x86_64` 条目一并合并进 `latest.json`，不改动 `windows-x86_64` 条目；
  3. **Hub Linux 静态二进制（`ubuntu-24.04` + `ubuntu-24.04-arm`）**：分别构建 `x86_64-unknown-linux-musl` 与 `aarch64-unknown-linux-musl` 纯静态二进制（注入完整 40 位 `MIAOMO_BUILD_COMMIT` 与发布标签 `MIAOMO_RELEASE_TAG`），在各自原生 Runner 上执行静态链接核验、实跑 `/api/health` 版本号与提交号校验及 `--healthcheck` / `SIGTERM` 冒烟，打包为 `devpulse-hub-linux-x86_64-musl.tar.gz`、`devpulse-hub-linux-aarch64-musl.tar.gz`（包内含 `devpulse-hub` 与 `miaomo-hub` 软链），并同步发布 `miaomo-bot-linux-*-musl`、`devpulse-bot-linux-*-musl`、`miaomo-plugin-linux-*-musl`（均附 `.sha256`）与 `devpulse-hub-manifest.json`、`devpulse-hub-SHA256SUMS.txt`。
  4. **全平台 `Latest` 门禁与产物上传重试（防 macOS 缺条目）**：全平台正式发版（`targets=all`）时，`publish-release` 先以 `--latest=false` 上传 Windows 与 Hub 产物，待 `publish-macos` 将 `darwin-aarch64` 与 `darwin-x86_64` 全部合并进 `latest.json`、校验三端桌面条目（`windows-x86_64`、`darwin-aarch64`、`darwin-x86_64`）齐全并上传全部资产后，再由 `generate-latest-json.mjs --check-latest`（`shouldPromoteTarget`）核对 SemVer 并原子提升为 `Latest`——杜绝构建时间窗或任一架构偶发失败导致线上 `Latest` 残缺，同时不倒退覆盖更高正式版；各构建 job 的 `actions/upload-artifact@v4` 与 `gh release upload` 均内置 3 次重试以抗 GitHub Twirp 瞬时超时。
- **签名私钥配置（Secrets 占位，绝不入库也不经手 Agent）**：
  由仓库管理员在 GitHub 仓库 **Settings → Secrets and variables → Actions** 手动新增：
  | Secret 名称 | 是否必填 | 填写内容 |
  | :--- | :---: | :--- |
  | `TAURI_SIGNING_PRIVATE_KEY` | 必填 | 本机 `~/.tauri/devpulse-updater.key` 的完整原文 |
  | `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | 可选 | 私钥口令（无口令私钥留空即可） |
  > 若未配置 `TAURI_SIGNING_PRIVATE_KEY`，流水线会在打包前立即报错中止，防止误发未签名包。全平台发版时，Windows 与 Hub 产物仍会先上传到对应 Release 供手动下载，但 GitHub `Latest` 标记会等 macOS 双架构产物与 `darwin-aarch64` / `darwin-x86_64` 合并进 `latest.json` 后再切换，保证自动更新端点始终包含完整全平台条目；若 macOS 偶发失败，修复或重跑 `workflow_dispatch`（`targets=macos`）补发同一标签后会自动合并并提升 `Latest`。

---

## 推荐方式二：本地一键打包命令（macOS 本地构建或离线兜底）

`apps/desktop/scripts/release-build.mjs` 会自动完成：
1. 读取 `DEVPULSE_RELEASE_TAG`（或 HEAD 精确标签）并通过 `--config '{"version":"..."}'` 注入一致版本号，确保 `.sig` 签名内嵌版本与 `latest.json` 严格一致；
2. 读取私钥（优先级：`TAURI_SIGNING_PRIVATE_KEY` → `TAURI_SIGNING_PRIVATE_KEY_PATH` → `~/.tauri/devpulse-updater.key`），缺失时直接报错，防止误发未签名包；
3. 自动收集本次构建的 updater 产物、`.sig` 签名与常规安装包到 `apps/desktop/dist-release/<tag>/`，并生成或**合并**统一的 `latest.json`（同一标签依次打包 Windows 与 macOS 时，双平台条目会自动合并进同一个 `latest.json`）。

### Windows 安装包（在 macOS 上交叉编译）
一次性准备：
```bash
brew install nsis llvm lld
rustup target add x86_64-pc-windows-msvc
cargo install --locked cargo-xwin
```
打包（自动补齐 Homebrew LLVM PATH、生成 NSIS 安装包 + `.sig` + `latest.json`）：
```bash
cd apps/desktop
pnpm install
DEVPULSE_RELEASE_TAG=v0.2.29-v2-rust.<short_sha> pnpm release:win
```
产出目录：`apps/desktop/dist-release/<tag>/`
- `Miaomo_<版本>_x64-setup.exe`（Windows 首次安装器，同时也是 Tauri v2 静默更新包）
- `Miaomo_<版本>_x64-setup.exe.sig`（更新签名）
- `latest.json`（含 `windows-x86_64` 条目）

### macOS 安装包（Apple Silicon / Intel）
```bash
cd apps/desktop
pnpm install
DEVPULSE_RELEASE_TAG=v0.2.29-v2-rust.<short_sha> pnpm release:mac                  # 本机架构
DEVPULSE_RELEASE_TAG=v0.2.29-v2-rust.<short_sha> pnpm release:mac --arch x86_64    # 或 aarch64 / universal，需先 rustup target add
```
产出目录：`apps/desktop/dist-release/<tag>/`
- `Miaomo_<版本>_<arch>.app.tar.gz` 与 `.sig`（Tauri v2 应用内更新包与签名）
- `Miaomo_<版本>_<arch>.dmg`（首次安装镜像）
- `latest.json`（自动合并 `darwin-aarch64` / `darwin-x86_64` 条目）

GitHub 的 macOS 机器容量不足时，任务排队约 15 分钟后会被自动取消（提示 `not acquired by Runner`），此时先重跑或用 `targets=macos` 补发，仍不行再在本机打包上传。公开上传前必须重映射源码路径，否则二进制里会带上本机用户名：
```bash
RUSTFLAGS="--remap-path-prefix=$HOME=/build" CFLAGS="-ffile-prefix-map=$HOME=/build" CXXFLAGS="-ffile-prefix-map=$HOME=/build" \
  DEVPULSE_RELEASE_TAG=<tag> pnpm release:mac --arch aarch64
```
上传前用 `scripts/merge-latest-json.mjs` 以线上 `latest.json` 为底合并，先传安装包，最后替换 `latest.json`。

#### 签名现状与 Gatekeeper
- 没有 Apple Developer ID，安装包未公证。`tauri.conf.json` 的 `signingIdentity: "-"` 会对整个 `.app` 做 ad-hoc 签名，**不能去掉**：只剩链接器自带签名时，资源没有封装，下载后会被判为「已损坏」，用户在系统设置里也无法放行。
- 用户放行步骤见[首装引导](getting-started.md#macos-首次打开放行)。购买开发者证书后，配置 `APPLE_CERTIFICATE`、`APPLE_SIGNING_IDENTITY` 与公证凭据即可去掉这一步。
- 应用内更新包由应用自己下载，不带隔离属性，更新后不需要再次放行。ad-hoc 签名每版都会变化，系统可能重新询问钥匙串授权。

#### 双架构独立发包策略（Apple Silicon + Intel）
- 自 `v0.2.150` 起，`release.yml` 在 `macos-26-intel` 上通过矩阵并行构建 `aarch64-apple-darwin`（交叉编译）与 `x86_64-apple-darwin`（原生编译 + 真实启动冒烟），分别产出 `_aarch64.dmg` / `_x64.dmg` 及对应 `.app.tar.gz` + `.sig`，并在 `latest.json` 中同时登记 `darwin-aarch64` 与 `darwin-x86_64`。
- 不采用 `universal` 单包：Universal 需在单台 Runner 上串行编译两遍（易触发 60 分钟超时），且会把 Apple Silicon 用户的首次安装包与每次应用内热更新下载体积拉大近一倍；拆分两套独立架构包既能让矩阵并行保持 ~35–40 分钟总耗时，也让两端下载体积均维持在单架构大小。

### 发布到 GitHub Release
将 `apps/desktop/dist-release/<tag>/` 下全部文件（含 `latest.json`、更新包、`.sig` 与 `.dmg`）上传至对应 Release：
```bash
gh release create "$MIAOMO_RELEASE_TAG" apps/desktop/dist-release/"$MIAOMO_RELEASE_TAG"/* \
  --repo Timonx-xx/miaomo \
  --title "Miaomo $MIAOMO_RELEASE_TAG"
```
> 客户端更新源固定为 `Timonx-xx/miaomo`（保留 `Timonx-xx/devpulse` 备用端点兼容旧版重定向）且默认仅检查正式版 Release（去掉 `--prerelease` 即可被默认自动检查到）；若需发布预发布测试包可附加 `--prerelease`，用户需在「设置 → 关于」手动开启「接收预发布版本」后才会接收。

### 手动调用底层命令（备选）
若不通过 `pnpm release:win` / `pnpm release:mac`，直接调用 `pnpm tauri build` 时必须传入私钥与版本号，并在构建后单独生成清单：
```bash
cd apps/desktop
export DEVPULSE_RELEASE_TAG=v0.2.29-v2-rust.<short_sha>
export TAURI_SIGNING_PRIVATE_KEY="$(cat ~/.tauri/devpulse-updater.key)"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD=""   # 若私钥无口令
VER="${DEVPULSE_RELEASE_TAG#v}"

# Windows 交叉编译
PATH="/opt/homebrew/opt/llvm/bin:$PATH" pnpm tauri build \
  --runner cargo-xwin --target x86_64-pc-windows-msvc --bundles nsis \
  --config "{\"version\":\"$VER\"}"

# macOS 本地编译
pnpm tauri build --bundles app,dmg --config "{\"version\":\"$VER\"}"

# 汇总产物并生成 latest.json
pnpm release:manifest -- --tag "$DEVPULSE_RELEASE_TAG"
```

说明：
- Windows 安装包未购买 Authenticode 证书：首次手动运行 SmartScreen 会提示“已保护你的电脑”，点“更多信息 → 仍要运行”。应用内更新阶段由 Tauri Updater 校验自生成 Ed25519 签名后以 `quiet` 模式静默安装并自动重启。
- 安装模式为当前用户（`currentUser`，无需管理员）；缺 WebView2 时安装器会自动下载引导程序（需联网）。
- 依赖：目标机需已安装 Git 与 codex（`npm i -g @openai/codex` 后执行 `codex login`）。

---

## 团队中心
- **轻量服务器免 Docker 原生部署（推荐 1 核 2G VPS）**：随 GitHub Release 发布 `x86_64` / `aarch64` musl 纯静态二进制与 `devpulse-hub-SHA256SUMS.txt`，配套 `systemd` 单元、Caddy 自动 HTTPS 示例与一键更新自动回滚脚本 `deploy/hub/native/devpulse-hub-update.sh`，详见 [hub-deploy.md](hub-deploy.md#2-轻量服务器原生二进制部署免-docker推荐-1-核-2g-vps)。
- **Docker / GHCR 预构建镜像部署**：完整教程见 [hub-deploy.md](hub-deploy.md#1-docker-compose-快速部署推荐)。
- **本地开发单二进制运行**：
  ```bash
  DEVPULSE_BUILD_COMMIT=$(git rev-parse HEAD) cargo build -p devpulse-hub --release
  ./target/release/devpulse-hub --listen 0.0.0.0:7878 --data ./hub-data
  ```
首次在桌面端「团队 → 初始化中心」创建管理员，再在「团队 → 邀请码」生成邀请码给同事，或在「通讯录」管理成员。
