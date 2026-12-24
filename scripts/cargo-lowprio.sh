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
  DEVPULSE_CARGO_BIN      指定 cargo 可执行文件路径（默认 PATH 中的 cargo）
EOF
  exit 0
fi

CARGO_BIN="${DEVPULSE_CARGO_BIN:-cargo}"
NICE_LEVEL="${DEVPULSE_CARGO_NICE:-10}"
BG_MODE="${DEVPULSE_CARGO_BG:-0}"
LOW_MEM="${DEVPULSE_CARGO_LOW_MEM:-0}"
OS_NAME="$(uname -s)"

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
