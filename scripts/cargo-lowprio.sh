#!/usr/bin/env bash
# DevPulse 本地低优先级 Cargo 包装脚本（MacMini / Linux 通用）
#
# 目的：
#   降低本地 cargo 编译/测试的 CPU 与 I/O 调度优先级，避免前台交互、IDE 与并发 Agent 卡顿。
#   - macOS：默认 `taskpolicy -c utility` + `nice -n 10`；设置 `DEVPULSE_CARGO_BG=1` 时升级为 `taskpolicy -b`（纯后台/能效核 QoS）
#   - Linux：默认 `nice -n 10` + `ionice -c 2 -n 7`（若系统存在 ionice）
#   - 低内存模式：设置 `DEVPULSE_CARGO_LOW_MEM=1` 时自动压低 jobs=1、codegen-units=1 并附带链接器省内存/限线程参数
#
# 用法：
#   ./scripts/cargo-lowprio.sh check -p devpulse-core
#   ./scripts/cargo-lowprio.sh test -p devpulse-hub
#   DEVPULSE_CARGO_BG=1 ./scripts/cargo-lowprio.sh build
#   DEVPULSE_CARGO_LOW_MEM=1 ./scripts/cargo-lowprio.sh test -p devpulse-runner
#   ./scripts/cargo-lowprio.sh --help-wrapper

set -euo pipefail

if [ "${1:-}" = "--help-wrapper" ]; then
  cat <<'EOF'
用法: ./scripts/cargo-lowprio.sh [cargo 参数...]

环境变量：
  DEVPULSE_CARGO_NICE     nice 增量（默认 10，范围 0..20）
  DEVPULSE_CARGO_BG       macOS 专用：设为 1 时改用 `taskpolicy -b`（PRIO_DARWIN_BG 纯后台/能效核）；
                          默认 0 使用 `taskpolicy -c utility`（温和降优，兼顾编译速度与前台流畅）
  DEVPULSE_CARGO_LOW_MEM  设为 1 时启用低内存保护：CARGO_BUILD_JOBS=1、
                          CARGO_PROFILE_DEV_CODEGEN_UNITS=1、CARGO_PROFILE_TEST_CODEGEN_UNITS=1，
                          并按本机链接器类型追加限线程/省内存参数
  DEVPULSE_CARGO_BIN          指定 cargo 可执行文件路径（默认 PATH 中的 cargo）
  DEVPULSE_WATCHDOG_STATE_DIR 看门狗状态目录（默认 ~/.local/state/devpulse-watchdog）
  DEVPULSE_CARGO_IGNORE_PAUSE 设为 1 时忽略看门狗暂停标志（仅紧急排障用）
  DEVPULSE_CARGO_PAUSE_WAIT   遇到看门狗暂停时的等待秒数（默认 0，立即以退出码 75 拒绝）
  DEVPULSE_CARGO_MAX_CONCURRENT 本地并发 cargo 提醒阈值（默认 2）
EOF
  exit 0
fi

CARGO_BIN="${DEVPULSE_CARGO_BIN:-cargo}"
NICE_LEVEL="${DEVPULSE_CARGO_NICE:-10}"
BG_MODE="${DEVPULSE_CARGO_BG:-0}"
LOW_MEM="${DEVPULSE_CARGO_LOW_MEM:-0}"
WATCHDOG_STATE_DIR="${DEVPULSE_WATCHDOG_STATE_DIR:-$HOME/.local/state/devpulse-watchdog}"
IGNORE_PAUSE="${DEVPULSE_CARGO_IGNORE_PAUSE:-0}"
PAUSE_WAIT="${DEVPULSE_CARGO_PAUSE_WAIT:-0}"
MAX_CONCURRENT="${DEVPULSE_CARGO_MAX_CONCURRENT:-2}"
OS_NAME="$(uname -s)"

PAUSE_FLAG="${WATCHDOG_STATE_DIR}/compile-pause.flag"
JOBS_OVERRIDE_FILE="${WATCHDOG_STATE_DIR}/compile-jobs.override"

# 读取暂停标志：返回 0 表示处于有效暂停期并输出原因，返回 1 表示无暂停或已过自动失效 TTL
read_active_pause_reason() {
  [ -f "$PAUSE_FLAG" ] || return 1
  if command -v python3 >/dev/null 2>&1; then
    python3 - "$PAUSE_FLAG" <<'PY'
import json, sys, time
path = sys.argv[1]
try:
    with open(path, "r", encoding="utf-8") as fh:
        data = json.load(fh)
except Exception:
    print("未知原因（pause flag 非 JSON）")
    sys.exit(0)
exp = int(data.get("expires_at_ts", 0) or 0)
now = int(time.time())
if exp > 0 and now >= exp:
    sys.exit(1)
reason = data.get("reason") or "sustained_overload"
exp_str = data.get("expires_at") or str(exp)
print(f"{reason}（自动失效兜底: {exp_str}）")
sys.exit(0)
PY
    return $?
  fi
  echo "看门狗暂停标志存在: $PAUSE_FLAG"
  return 0
}

if [ "$IGNORE_PAUSE" != "1" ]; then
  if PAUSE_REASON="$(read_active_pause_reason)"; then
    if [ "$PAUSE_WAIT" -gt 0 ] 2>/dev/null; then
      WAITED=0
      echo "[cargo-lowprio] 本机超载暂停新编译（${PAUSE_REASON}），最多等待 ${PAUSE_WAIT}s..." >&2
      while [ "$WAITED" -lt "$PAUSE_WAIT" ]; do
        sleep 5
        WAITED=$((WAITED + 5))
        if ! PAUSE_REASON="$(read_active_pause_reason)"; then
          echo "[cargo-lowprio] 看门狗已解除编译暂停，继续执行。" >&2
          break
        fi
      done
    fi
    if PAUSE_REASON="$(read_active_pause_reason)"; then
      echo "[cargo-lowprio] 已拒绝启动新编译：MacMini 看门狗已暂停本地新编译。" >&2
      echo "[cargo-lowprio] 原因：${PAUSE_REASON}" >&2
      echo "[cargo-lowprio] 建议：优先改用 ./scripts/sandbox-ci.sh；或稍后重试；紧急绕过请设 DEVPULSE_CARGO_IGNORE_PAUSE=1" >&2
      exit 75
    fi
  fi
fi

# 若看门狗已写入编译并行降级文件且调用方未显式覆写，则自动收紧 CARGO_BUILD_JOBS
if [ -z "${CARGO_BUILD_JOBS:-}" ] && [ -f "$JOBS_OVERRIDE_FILE" ]; then
  OVERRIDE_JOBS="$(tr -dc '0-9' < "$JOBS_OVERRIDE_FILE" | head -c 4)"
  if [ -n "$OVERRIDE_JOBS" ] && [ "$OVERRIDE_JOBS" -ge 1 ] 2>/dev/null; then
    export CARGO_BUILD_JOBS="$OVERRIDE_JOBS"
    echo "[cargo-lowprio] 检测到看门狗并行降级：CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}" >&2
  fi
fi

# 并发路数软提醒（不阻断，但提醒遵守 MacMini 2 路编译纪律）
if command -v pgrep >/dev/null 2>&1; then
  RUNNING_CARGO="$(pgrep -xc cargo 2>/dev/null || echo 0)"
  if [ "$RUNNING_CARGO" -ge "$MAX_CONCURRENT" ] 2>/dev/null; then
    echo "[cargo-lowprio] 提醒：当前本机已有 ${RUNNING_CARGO} 个 cargo 进程（建议 <= ${MAX_CONCURRENT} 路），优先考虑 ./scripts/sandbox-ci.sh" >&2
  fi
fi

append_rustflags() {
  local flag="$1"
  if [ -n "${RUSTFLAGS:-}" ]; then
    export RUSTFLAGS="${RUSTFLAGS} ${flag}"
  else
    export RUSTFLAGS="${flag}"
  fi
}

if [ "$LOW_MEM" = "1" ]; then
  export CARGO_BUILD_JOBS=1
  export CARGO_PROFILE_DEV_CODEGEN_UNITS=1
  export CARGO_PROFILE_TEST_CODEGEN_UNITS=1
  if [ "$OS_NAME" = "Linux" ]; then
    LD_BIN="$(command -v ld 2>/dev/null || true)"
    LD_VER=""
    if [ -n "$LD_BIN" ]; then
      LD_VER="$("$LD_BIN" --version 2>/dev/null | head -n 1 || true)"
    fi
    case "$LD_VER" in
      *LLD*|*lld*|*mold*)
        append_rustflags "-C link-arg=-Wl,--threads=1"
        ;;
      *gold*)
        append_rustflags "-C link-arg=-Wl,--no-threads"
        append_rustflags "-C link-arg=-Wl,--no-keep-memory"
        ;;
      *"GNU ld"*)
        append_rustflags "-C link-arg=-Wl,--no-keep-memory"
        append_rustflags "-C link-arg=-Wl,--reduce-memory-overheads"
        ;;
    esac
  fi
fi

CMD=("$CARGO_BIN" "$@")

if [ "$OS_NAME" = "Darwin" ]; then
  if command -v nice >/dev/null 2>&1; then
    CMD=(nice -n "$NICE_LEVEL" "${CMD[@]}")
  fi
  if command -v taskpolicy >/dev/null 2>&1; then
    if [ "$BG_MODE" = "1" ]; then
      CMD=(taskpolicy -b "${CMD[@]}")
    else
      CMD=(taskpolicy -c utility "${CMD[@]}")
    fi
  fi
else
  if command -v ionice >/dev/null 2>&1; then
    CMD=(ionice -c 2 -n 7 "${CMD[@]}")
  fi
  if command -v nice >/dev/null 2>&1; then
    CMD=(nice -n "$NICE_LEVEL" "${CMD[@]}")
  fi
fi

exec "${CMD[@]}"
