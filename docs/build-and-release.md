# 构建与发布

桌面发版前在构建环境设置 `DEVPULSE_RELEASE_TAG` 为完整 Release 标签（例如 `v0.2.28-v2-rust.d1d1827`）。关于页显示完整标签，更新检查使用去掉前导 v 的版本。未指定时读取 HEAD 精确匹配的标签，无有效版本时使用桌面 Cargo 包版本。

## Windows 安装包（在 macOS 上交叉编译）
一次性准备：
```bash
brew install nsis llvm lld
rustup target add x86_64-pc-windows-msvc
cargo install --locked cargo-xwin
```
构建：
```bash
cd apps/desktop
pnpm install
PATH="/opt/homebrew/opt/llvm/bin:$PATH" pnpm tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --bundles nsis
```
产物：`target/x86_64-pc-windows-msvc/release/bundle/nsis/DevPulse_<版本>_x64-setup.exe`

说明：
- 安装包**未签名**：首次运行 Windows SmartScreen 会提示“已保护你的电脑”，点“更多信息 → 仍要运行”。
- 安装模式为当前用户（无需管理员）；缺 WebView2 时安装器会自动下载引导程序（需联网）。
- 依赖：目标机需已安装 Git 与 codex（`npm i -g @openai/codex` 后执行 `codex login`）。

## macOS
```bash
cd apps/desktop && pnpm tauri build --bundles app,dmg
```

## 团队中心
Docker Compose 部署（推荐，完整教程见 [hub-deploy.md](hub-deploy.md)）：
```bash
docker compose up -d --build
```
裸机单二进制运行：
```bash
cargo build -p devpulse-hub --release
./target/release/devpulse-hub --listen 0.0.0.0:7878 --data ./hub-data
```
首次在桌面端「团队 → 初始化中心」创建管理员，再在「团队 → 邀请码」生成邀请码给同事，或在「通讯录」管理成员。
