#!/usr/bin/env bash
# DevPulse 远端 Linux 构建机优先编译测试流水线
#
# 功能：
#   1. 将当前工作树（含未提交改动，自动排除 target/node_modules/密钥）通过 rsync 同步到远端构建机（DEVPULSE_SANDBOX_HOST / --host）
#   2. 远端通过 flock 串行排队，保证同一时刻仅运行 1 个构建，防止并发打爆 2 核 8GB
#   3. 全程以 nice + ionice 降优先级执行，并在可用内存低于阈值时自动收紧 jobs=1、codegen-units=1 与链接器内存/并行参数
#   4. 借助共享 sccache 与 dev line-tables-only 跑 Rust clippy / cargo test 与桌面前端 pnpm test / build
#   5. 回传结构化中文结果摘要、排锁等待耗时、低内存保护状态、逐阶段耗时、sccache 命中率与远端磁盘/内存余量
#
# 用法：
#   ./scripts/sandbox-ci.sh                        # 跑全部纯 Rust crates + 前端测试/构建
#   ./scripts/sandbox-ci.sh -p devpulse-core       # 仅跑指定 crate（快速冒烟）
#   ./scripts/sandbox-ci.sh --only-rust            # 仅跑 Rust clippy + test
#   ./scripts/sandbox-ci.sh --only-frontend        # 仅跑 apps/desktop 前端 test + build
#   ./scripts/sandbox-ci.sh --low-mem              # 强制启用低内存限流（jobs=1、codegen-units=1、链接器降内存）
#   ./scripts/sandbox-ci.sh --clean-target         # 跑完后清理远端本次工作区 target/
#   ./scripts/sandbox-ci.sh --help

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

SANDBOX_HOST="${DEVPULSE_SANDBOX_HOST:-}"
JOBS="${DEVPULSE_SANDBOX_JOBS:-2}"
NICE_LEVEL="${DEVPULSE_SANDBOX_NICE:-10}"
LOCK_TIMEOUT="${DEVPULSE_SANDBOX_LOCK_TIMEOUT:-1800}"
NO_WAIT=0
LOW_MEM_FORCE="${DEVPULSE_SANDBOX_LOW_MEM:-0}"
LOW_MEM_THRESHOLD_MB="${DEVPULSE_SANDBOX_LOW_MEM_MB:-3072}"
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
  -p, --package <crate>     指定要编译测试的 Rust crate（可多次传入，默认跑全部 4 个核心 crate）
  --only-rust               仅运行 Rust clippy 与 cargo test
  --only-frontend           仅运行 apps/desktop 前端 pnpm test 与 pnpm build
  --skip-clippy             跳过 cargo clippy
  --skip-test               跳过 cargo test
  --skip-frontend           跳过前端测试与构建
  --clean-target            运行结束后清理远端工作区 target/（sccache 仍保留）
  --slot <name>             指定远端同步子目录名（默认按当前分支名派生）
  --host <ssh-host>         指定远端 SSH 主机名（必填，或设置环境变量 DEVPULSE_SANDBOX_HOST）
  -j, --jobs <N>            Rust 并行编译路数（默认 2，适配低配 2C/8G 构建机；低内存触发时自动降为 1）
  --nice <N>                远端编译/测试进程的 nice 优先级增量（默认 10，同时启用 ionice -c 2 -n 7）
  --lock-timeout <sec>      串行构建排锁等待超时秒数（默认 1800；设 0 为不等待）
  --no-wait                 已有构建占用远端构建机时立即失败退出（等价 --lock-timeout 0）
  --low-mem                 强制启用低内存模式（jobs=1、codegen-units=1、链接器省内存/单线程参数）
  --low-mem-mb <MiB>        自动触发低内存保护的 MemAvailable 阈值（默认 3072 MiB）
  --no-locked               不传 --locked（例如本地刚改动 Cargo.toml 尚未刷新 Cargo.lock 时）
  -h, --help                显示此帮助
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
    --nice)
      [ $# -ge 2 ] || { echo "缺少 --nice 参数" >&2; exit 2; }
      NICE_LEVEL="$2"
      shift 2
      ;;
    --lock-timeout)
      [ $# -ge 2 ] || { echo "缺少 --lock-timeout 参数" >&2; exit 2; }
      LOCK_TIMEOUT="$2"
      shift 2
      ;;
    --no-wait)
      NO_WAIT=1
      LOCK_TIMEOUT=0
      shift
      ;;
    --low-mem)
      LOW_MEM_FORCE=1
      shift
      ;;
    --low-mem-mb)
      [ $# -ge 2 ] || { echo "缺少 --low-mem-mb 参数" >&2; exit 2; }
      LOW_MEM_THRESHOLD_MB="$2"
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
  CRATES=(devpulse-core devpulse-feishu devpulse-hub devpulse-runner devpulse-bot miaomo-plugin-sdk miaomo-telemetry)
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
echo "[sandbox-ci] Rust Crates: ${CRATES[*]} (jobs=${JOBS}, nice=${NICE_LEVEL}, low_mem_mb=${LOW_MEM_THRESHOLD_MB})"
echo "============================================================"

# 1. 派活前先检查远端磁盘余量并准备目录
DISK_INFO="$(ssh -o ConnectTimeout=8 "$SANDBOX_HOST" "mkdir -p \"\$HOME/${REMOTE_DIR}\" \"\$HOME/.cache\" && df -BG / | tail -n 1 | awk '{print \$4\"/\"\$2\" (\"\$5\")\"}'")"
echo "[sandbox-ci] remote-sandbox 根分区可用/总量: ${DISK_INFO}"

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

# 3. 远端串行排锁 + 降优先级 + 低内存自适应保护执行流水线
set +e
ssh "$SANDBOX_HOST" \
  "REMOTE_DIR='$REMOTE_DIR' SLOT='$SLOT' BRANCH='$BRANCH' HEAD_SHA='$HEAD_SHA' PKG_ARGS='$PKG_ARGS' JOBS='$JOBS' NICE_LEVEL='$NICE_LEVEL' LOCK_TIMEOUT='$LOCK_TIMEOUT' NO_WAIT='$NO_WAIT' LOW_MEM_FORCE='$LOW_MEM_FORCE' LOW_MEM_THRESHOLD_MB='$LOW_MEM_THRESHOLD_MB' LOCKED_FLAG='$LOCKED_FLAG' RUN_CLIPPY='$RUN_CLIPPY' RUN_CARGO_TEST='$RUN_CARGO_TEST' RUN_FRONTEND='$RUN_FRONTEND' CLEAN_REMOTE_TARGET='$CLEAN_REMOTE_TARGET' bash -s" <<'REMOTE_EOF'
set -uo pipefail

export PATH="$HOME/.cargo/bin:$HOME/bin:$HOME/.local/bin:$PATH"
if [ -s "$HOME/.nvm/nvm.sh" ]; then
  export NVM_DIR="$HOME/.nvm"
  # shellcheck disable=SC1091
  . "$NVM_DIR/nvm.sh"
fi

# 3.1 串行排队锁：保证 remote-sandbox 同一时刻仅执行 1 个构建，防止并发打爆 2C/8G
LOCK_FILE="$HOME/.cache/devpulse-sandbox-ci.lock"
OWNER_FILE="${LOCK_FILE}.owner"
mkdir -p "$(dirname "$LOCK_FILE")"
LOCK_WAIT_SECS=0

if command -v flock >/dev/null 2>&1; then
  exec 9>"$LOCK_FILE"
  if ! flock -n 9; then
    CUR_OWNER="$(cat "$OWNER_FILE" 2>/dev/null || echo '未知任务')"
    if [ "$NO_WAIT" = "1" ] || [ "$LOCK_TIMEOUT" = "0" ]; then
      echo "[sandbox-ci] 远端构建机正忙（当前持有者: ${CUR_OWNER}），--no-wait 已启用，立即退出。" >&2
      exit 75
    fi
    echo "[sandbox-ci] 远端构建机正忙（当前持有者: ${CUR_OWNER}），进入串行排队（超时 ${LOCK_TIMEOUT}s）..."
    LOCK_T0=$(date +%s)
    if ! flock -w "$LOCK_TIMEOUT" 9; then
      echo "[sandbox-ci] 等待串行构建锁超时（${LOCK_TIMEOUT}s），退出。" >&2
      exit 124
    fi
    LOCK_T1=$(date +%s)
    LOCK_WAIT_SECS=$((LOCK_T1 - LOCK_T0))
    echo "[sandbox-ci] 已获得串行构建锁（排队等待 ${LOCK_WAIT_SECS}s）"
  fi
  printf 'pid=%s slot=%s branch=%s sha=%s started=%s\n' "$$" "$SLOT" "$BRANCH" "$HEAD_SHA" "$(date -u +%Y-%m-%dT%H:%M:%SZ)" >"$OWNER_FILE"
else
  echo "[sandbox-ci] 警告: 远端未找到 flock，无法启用串行排队锁" >&2
fi

WORKDIR="$HOME/$REMOTE_DIR"
cd "$WORKDIR"

LOG_DIR="$(mktemp -d /tmp/devpulse-sandbox-ci.XXXXXX)"
cleanup_remote() {
  rm -rf "$LOG_DIR"
  if [ -f "$OWNER_FILE" ] && grep -q "^pid=$$ " "$OWNER_FILE" 2>/dev/null; then
    rm -f "$OWNER_FILE"
  fi
}
trap cleanup_remote EXIT

# 3.2 优先级前缀：nice + ionice（best-effort 最低 I/O 优先级）
PRIO_PREFIX=()
if command -v nice >/dev/null 2>&1; then
  PRIO_PREFIX+=(nice -n "$NICE_LEVEL")
fi
if command -v ionice >/dev/null 2>&1; then
  PRIO_PREFIX+=(ionice -c 2 -n 7)
fi
PRIO_DESC="${PRIO_PREFIX[*]:-normal}"

# 3.3 低内存保护：检查 /proc/meminfo MemAvailable，不足时压低 jobs、codegen-units 与链接器内存/线程
MEM_AVAIL_MB="$(awk '/^MemAvailable:/ {printf "%d", $2/1024}' /proc/meminfo 2>/dev/null || echo 0)"
EFFECTIVE_JOBS="$JOBS"
LOW_MEM_ACTIVE=0
LOW_MEM_REASON="normal (${MEM_AVAIL_MB} MiB avail >= ${LOW_MEM_THRESHOLD_MB} MiB)"

if [ "$LOW_MEM_FORCE" = "1" ]; then
  LOW_MEM_ACTIVE=1
  LOW_MEM_REASON="forced (--low-mem / DEVPULSE_SANDBOX_LOW_MEM=1, avail=${MEM_AVAIL_MB} MiB)"
elif [ "$MEM_AVAIL_MB" -gt 0 ] && [ "$MEM_AVAIL_MB" -lt "$LOW_MEM_THRESHOLD_MB" ]; then
  LOW_MEM_ACTIVE=1
  LOW_MEM_REASON="auto (${MEM_AVAIL_MB} MiB avail < ${LOW_MEM_THRESHOLD_MB} MiB)"
fi

# 兜底确保 dev/test 使用 line-tables-only（与 Cargo.toml 及 ~/.cargo/config.toml 一致）
export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-line-tables-only}"

LINKER_MEM_NOTE="default"
if [ "$LOW_MEM_ACTIVE" = "1" ]; then
  if [ "$EFFECTIVE_JOBS" -gt 1 ]; then
    EFFECTIVE_JOBS=1
  fi
  export CARGO_BUILD_JOBS="$EFFECTIVE_JOBS"
  export CARGO_PROFILE_DEV_CODEGEN_UNITS=1
  export CARGO_PROFILE_TEST_CODEGEN_UNITS=1

  # 按实际链接器追加单线程/省内存参数，避免不兼容参数导致构建报错
  LD_BIN="$(command -v ld 2>/dev/null || true)"
  LD_VER=""
  if [ -n "$LD_BIN" ]; then
    LD_VER="$("$LD_BIN" --version 2>/dev/null | head -n 1 || true)"
  fi
  EXTRA_LINK_FLAGS=""
  case "$LD_VER" in
    *LLD*|*lld*|*mold*)
      EXTRA_LINK_FLAGS="-C link-arg=-Wl,--threads=1"
      LINKER_MEM_NOTE="lld/mold --threads=1"
      ;;
    *gold*)
      EXTRA_LINK_FLAGS="-C link-arg=-Wl,--no-threads -C link-arg=-Wl,--no-keep-memory"
      LINKER_MEM_NOTE="gold --no-threads --no-keep-memory"
      ;;
    *"GNU ld"*)
      EXTRA_LINK_FLAGS="-C link-arg=-Wl,--no-keep-memory -C link-arg=-Wl,--reduce-memory-overheads"
      LINKER_MEM_NOTE="gnu-ld --no-keep-memory --reduce-memory-overheads"
      ;;
    *)
      LINKER_MEM_NOTE="unknown-ld (skipped link-arg)"
      ;;
  esac
  if [ -n "$EXTRA_LINK_FLAGS" ]; then
    export RUSTFLAGS="${RUSTFLAGS:+${RUSTFLAGS} }${EXTRA_LINK_FLAGS}"
  fi
  echo "[sandbox-ci] 已触发低内存保护: ${LOW_MEM_REASON} -> jobs=${EFFECTIVE_JOBS}, codegen-units=1, linker=(${LINKER_MEM_NOTE})"
else
  export CARGO_BUILD_JOBS="$EFFECTIVE_JOBS"
  echo "[sandbox-ci] 内存健康: ${LOW_MEM_REASON} · 调度策略: ${PRIO_DESC} · jobs=${EFFECTIVE_JOBS}"
fi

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
  "${PRIO_PREFIX[@]}" "$@" >"$log_file" 2>&1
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

# 启动 sccache 守护进程并保留累计命中统计
if command -v sccache >/dev/null 2>&1; then
  sccache --start-server >/dev/null 2>&1 || true
fi

if [ "$RUN_CLIPPY" = "1" ]; then
  # shellcheck disable=SC2086
  run_stage "cargo-clippy" cargo clippy $LOCKED_FLAG -j "$EFFECTIVE_JOBS" $PKG_ARGS --all-targets
fi

if [ "$RUN_CARGO_TEST" = "1" ]; then
  # shellcheck disable=SC2086
  run_stage "cargo-test" cargo test $LOCKED_FLAG -j "$EFFECTIVE_JOBS" $PKG_ARGS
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
echo "================ remote-sandbox 流水线结果摘要 ================"
echo "  - 串行排锁等待: ${LOCK_WAIT_SECS}s | 调度策略: ${PRIO_DESC}"
echo "  - 低内存保护: $([ "$LOW_MEM_ACTIVE" = "1" ] && echo "ON (jobs=${EFFECTIVE_JOBS}, codegen-units=1, ${LINKER_MEM_NOTE})" || echo "OFF (jobs=${EFFECTIVE_JOBS})")"
for line in "${SUMMARY_LINES[@]}"; do
  echo "$line"
done

if command -v sccache >/dev/null 2>&1; then
  echo "--- sccache 统计 ---"
  sccache --show-stats 2>/dev/null | grep -E "Compile requests|Cache hits|Cache misses|Cache location|Max cache size" | sed 's/^/  /' || true
fi

echo "--- 远端资源余量 ---"
df -h / | tail -n 1 | awk '{print "  磁盘根分区: 可用 "$4" / 总量 "$2" (已用 "$5")"}'
free -h | awk '/^Mem:/ {print "  内存: 可用 "$7" / 总量 "$2" (已用 "$3")"}'
echo "=========================================================="

exit "$OVERALL_RC"
REMOTE_EOF
REMOTE_RC=$?
set -e

TOTAL_END=$(date +%s)
TOTAL_SECS=$((TOTAL_END - TOTAL_START))
echo "[sandbox-ci] 总耗时: ${TOTAL_SECS}s（同步 ${SYNC_SECS}s）· 退出码: ${REMOTE_RC}"
exit "$REMOTE_RC"
