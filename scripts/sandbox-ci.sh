#!/usr/bin/env bash
# DevPulse 玩具机（ai-sandbox）优先编译测试流水线
#
# 功能：
#   1. 将当前工作树（含未提交改动，自动排除 target/node_modules/密钥）通过 rsync 同步到 ai-sandbox
#   2. 在 ai-sandbox 上借助共享 sccache 跑 Rust clippy / cargo test 与桌面前端 pnpm test / build
#   3. 回传结构化中文结果摘要、逐阶段耗时、sccache 命中率与远端磁盘余量
#
# 用法：
#   ./scripts/sandbox-ci.sh                        # 跑全部纯 Rust crates + 前端测试/构建
#   ./scripts/sandbox-ci.sh -p devpulse-core       # 仅跑指定 crate（快速冒烟）
#   ./scripts/sandbox-ci.sh --only-rust            # 仅跑 Rust clippy + test
#   ./scripts/sandbox-ci.sh --only-frontend        # 仅跑 apps/desktop 前端 test + build
#   ./scripts/sandbox-ci.sh --clean-target         # 跑完后清理远端本次工作区 target/
#   ./scripts/sandbox-ci.sh --help

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SANDBOX_HOST="${DEVPULSE_SANDBOX_HOST:-ai-sandbox}"
REMOTE_BASE="${DEVPULSE_SANDBOX_BASE:-\$HOME/work/devpulse-ci}"
JOBS="${DEVPULSE_SANDBOX_JOBS:-2}"
RUN_CLIPPY=1
RUN_CARGO_TEST=1
RUN_FRONTEND=1
CLEAN_REMOTE_TARGET=0
LOCKED_FLAG="--locked"
SLOT=""
CRATES=()

usage() {
  cat <<'EOF'
用法: ./scripts/sandbox-ci.sh [选项]

选项：
  -p, --package <crate>   指定要编译测试的 Rust crate（可多次传入，默认跑全部 4 个核心 crate）
  --only-rust             仅运行 Rust clippy 与 cargo test
  --only-frontend         仅运行 apps/desktop 前端 pnpm test 与 pnpm build
  --skip-clippy           跳过 cargo clippy
  --skip-test             跳过 cargo test
  --skip-frontend         跳过前端测试与构建
  --clean-target          运行结束后清理远端工作区 target/（sccache 仍保留）
  --slot <name>           指定远端同步子目录名（默认按当前分支名派生）
  --host <ssh-host>       指定 SSH 主机名（默认 ai-sandbox，或 DEVPULSE_SANDBOX_HOST）
  -j, --jobs <N>          Rust 并行编译路数（默认 2，匹配 ai-sandbox 2C/8G）
  --no-locked             不传 --locked（例如本地刚改动 Cargo.toml 尚未刷新 Cargo.lock 时）
  -h, --help              显示此帮助
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    -p|--package)
      [ $# -ge 2 ] || { echo "缺少 -p/--package 参数" >&2; exit 2; }
      CRATES+=("$2")
      shift 2
      ;;
    --only-rust)
      RUN_FRONTEND=0
      shift
      ;;
    --only-frontend)
      RUN_CLIPPY=0
      RUN_CARGO_TEST=0
      RUN_FRONTEND=1
      shift
      ;;
    --skip-clippy)
      RUN_CLIPPY=0
      shift
      ;;
    --skip-test)
      RUN_CARGO_TEST=0
      shift
      ;;
    --skip-frontend)
      RUN_FRONTEND=0
      shift
      ;;
    --clean-target)
      CLEAN_REMOTE_TARGET=1
      shift
      ;;
    --slot)
      [ $# -ge 2 ] || { echo "缺少 --slot 参数" >&2; exit 2; }
      SLOT="$2"
      shift 2
      ;;
    --host)
      [ $# -ge 2 ] || { echo "缺少 --host 参数" >&2; exit 2; }
      SANDBOX_HOST="$2"
      shift 2
      ;;
    -j|--jobs)
      [ $# -ge 2 ] || { echo "缺少 -j/--jobs 参数" >&2; exit 2; }
      JOBS="$2"
      shift 2
      ;;
    --no-locked)
      LOCKED_FLAG=""
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "未知参数：$1（使用 --help 查看帮助）" >&2
      exit 2
      ;;
  esac
done

if [ ${#CRATES[@]} -eq 0 ]; then
  CRATES=(devpulse-core devpulse-feishu devpulse-hub devpulse-runner)
fi

BRANCH="$(git -C "$REPO_ROOT" rev-parse --abbrev-ref HEAD 2>/dev/null || echo detached)"
HEAD_SHA="$(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
DIRTY_COUNT="$(git -C "$REPO_ROOT" status --porcelain 2>/dev/null | wc -l | tr -d ' ')"

if [ -z "$SLOT" ]; then
  SLOT="$(printf '%s' "$BRANCH" | tr '/:@ ' '----' | tr -cd 'A-Za-z0-9._-' | cut -c1-48)"
  [ -n "$SLOT" ] || SLOT="default"
fi

REMOTE_DIR="work/devpulse-ci/${SLOT}"
TOTAL_START=$(date +%s)

echo "============================================================"
echo "[sandbox-ci] 目标主机: ${SANDBOX_HOST}"
echo "[sandbox-ci] 本地分支: ${BRANCH} (${HEAD_SHA}, 未提交变更 ${DIRTY_COUNT} 项)"
echo "[sandbox-ci] 远端目录: ~/${REMOTE_DIR}"
echo "[sandbox-ci] Rust Crates: ${CRATES[*]} (jobs=${JOBS})"
echo "============================================================"

# 1. 派活前先检查远端磁盘余量并准备目录
DISK_INFO="$(ssh -o ConnectTimeout=8 "$SANDBOX_HOST" "mkdir -p \"\$HOME/${REMOTE_DIR}\" && df -BG / | tail -n 1 | awk '{print \$4\"/\"\$2\" (\"\$5\")\"}'")"
echo "[sandbox-ci] ai-sandbox 根分区可用/总量: ${DISK_INFO}"

# 2. rsync 同步工作树（排除本机构建产物、依赖与本地敏感文件）
SYNC_START=$(date +%s)
rsync -az --delete \
  --exclude '.git/' \
  --exclude 'target/' \
  --exclude '**/target/' \
  --exclude 'node_modules/' \
  --exclude '**/node_modules/' \
  --exclude 'apps/desktop/dist/' \
  --exclude 'apps/desktop/dist-release/' \
  --exclude 'hub-data/' \
  --exclude '*.key' \
  --exclude '*.key.pub' \
  --exclude '*.pem' \
  --exclude '.env' \
  --exclude '.env.local' \
  --exclude '.DS_Store' \
  "${REPO_ROOT}/" "${SANDBOX_HOST}:${REMOTE_DIR}/"
SYNC_END=$(date +%s)
SYNC_SECS=$((SYNC_END - SYNC_START))
echo "[sandbox-ci] 代码同步完成（${SYNC_SECS}s）"

# 构造 Cargo -p 参数
PKG_ARGS=""
for c in "${CRATES[@]}"; do
  PKG_ARGS="${PKG_ARGS} -p ${c}"
done

# 3. 远端执行流水线并输出结构化摘要
set +e
ssh "$SANDBOX_HOST" \
  "REMOTE_DIR='$REMOTE_DIR' PKG_ARGS='$PKG_ARGS' JOBS='$JOBS' LOCKED_FLAG='$LOCKED_FLAG' RUN_CLIPPY='$RUN_CLIPPY' RUN_CARGO_TEST='$RUN_CARGO_TEST' RUN_FRONTEND='$RUN_FRONTEND' CLEAN_REMOTE_TARGET='$CLEAN_REMOTE_TARGET' bash -s" <<'REMOTE_EOF'
set -uo pipefail

export PATH="$HOME/.cargo/bin:$HOME/bin:$HOME/.local/bin:$PATH"
if [ -s "$HOME/.nvm/nvm.sh" ]; then
  export NVM_DIR="$HOME/.nvm"
  # shellcheck disable=SC1091
  . "$NVM_DIR/nvm.sh"
fi

WORKDIR="$HOME/$REMOTE_DIR"
cd "$WORKDIR"

LOG_DIR="$(mktemp -d /tmp/devpulse-sandbox-ci.XXXXXX)"
trap 'rm -rf "$LOG_DIR"' EXIT

OVERALL_RC=0
SUMMARY_LINES=()

run_stage() {
  local name="$1"
  shift
  local t0 t1 dt rc log_file
  log_file="$LOG_DIR/${name}.log"
  echo ""
  echo ">>> [阶段] ${name}"
  t0=$(date +%s)
  "$@" >"$log_file" 2>&1
  rc=$?
  t1=$(date +%s)
  dt=$((t1 - t0))
  if [ "$rc" -eq 0 ]; then
    echo "    [PASS] ${name} (${dt}s)"
    SUMMARY_LINES+=("  - ${name}: PASS (${dt}s)")
  else
    echo "    [FAIL] ${name} (${dt}s, exit=${rc})"
    echo "    --- 失败日志尾部（最后 40 行）---"
    tail -n 40 "$log_file" | sed 's/^/    | /'
    SUMMARY_LINES+=("  - ${name}: FAIL (${dt}s, exit=${rc})")
    OVERALL_RC=1
  fi
}

# Zero sccache stats? Keep cumulative stats and print snapshot before/after
if command -v sccache >/dev/null 2>&1; then
  sccache --start-server >/dev/null 2>&1 || true
fi

if [ "$RUN_CLIPPY" = "1" ]; then
  # shellcheck disable=SC2086
  run_stage "cargo-clippy" cargo clippy $LOCKED_FLAG -j "$JOBS" $PKG_ARGS --all-targets
fi

if [ "$RUN_CARGO_TEST" = "1" ]; then
  # shellcheck disable=SC2086
  run_stage "cargo-test" cargo test $LOCKED_FLAG -j "$JOBS" $PKG_ARGS
fi

if [ "$RUN_FRONTEND" = "1" ]; then
  run_stage "frontend-install" env -C "$WORKDIR/apps/desktop" pnpm install --frozen-lockfile
  run_stage "frontend-test" env -C "$WORKDIR/apps/desktop" pnpm test
  run_stage "frontend-build" env -C "$WORKDIR/apps/desktop" pnpm build
fi

if [ "$CLEAN_REMOTE_TARGET" = "1" ] && [ -d "$WORKDIR/target" ]; then
  rm -rf "$WORKDIR/target"
  SUMMARY_LINES+=("  - clean-remote-target: DONE")
fi

echo ""
echo "================ ai-sandbox 流水线结果摘要 ================"
for line in "${SUMMARY_LINES[@]}"; do
  echo "$line"
done

if command -v sccache >/dev/null 2>&1; then
  echo "--- sccache 统计 ---"
  sccache --show-stats 2>/dev/null | grep -E "Compile requests|Cache hits|Cache misses|Cache location|Max cache size" | sed 's/^/  /' || true
fi

echo "--- 远端磁盘余量 ---"
df -h / | tail -n 1 | awk '{print "  根分区: 可用 "$4" / 总量 "$2" (已用 "$5")"}'
echo "=========================================================="

exit "$OVERALL_RC"
REMOTE_EOF
REMOTE_RC=$?
set -e

TOTAL_END=$(date +%s)
TOTAL_SECS=$((TOTAL_END - TOTAL_START))
echo "[sandbox-ci] 总耗时: ${TOTAL_SECS}s（同步 ${SYNC_SECS}s）· 退出码: ${REMOTE_RC}"
exit "$REMOTE_RC"
