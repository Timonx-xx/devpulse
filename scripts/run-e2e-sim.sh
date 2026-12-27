#!/usr/bin/env bash
# DevPulse 全链路模拟测试一键运行与自动清理脚本
#
# 覆盖：
#   1. 假飞书服务器（HTTP Open API + Protobuf WebSocket）+ 真实沙箱 devpulse-hub + 假 Agent
#   2. 全状态机一致性测试（e2e_lifecycle）+ 七大异常注入对抗测试（e2e_fault_injection）
#   3. 无论通过或失败，退出时通过 EXIT trap 自动清理：
#      - 残留沙箱 devpulse-hub 子进程
#      - 脚手架临时数据目录（hub-data / local-agent.db / .hub-secret.key）
#      - 仓库 target/（默认自动清理，可用 --keep-target 在 CI 缓存场景保留）
#
# 用法：
#   ./scripts/run-e2e-sim.sh                    # 本地完整跑通并自动清理 target/ 与全部临时数据
#   ./scripts/run-e2e-sim.sh --isolated-target  # 使用隔离临时 CARGO_TARGET_DIR，结束后整目录销毁
#   ./scripts/run-e2e-sim.sh --keep-target      # 清理脚手架临时数据，但保留 target/（供 CI 缓存复用）
#   ./scripts/run-e2e-sim.sh --verify-clean     # 若测后存在未回收的 dp-e2e-* 临时目录则判失败
#   ./scripts/run-e2e-sim.sh --help

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

CLEAN_TARGET=1
ISOLATED_TARGET=0
USE_LOW_PRIO=1
VERIFY_CLEAN=0
ALLOW_LOW_DISK=0
EXTRA_CARGO_ARGS=()
TEST_BIN_ARGS=()

usage() {
  cat <<'EOF'
用法: ./scripts/run-e2e-sim.sh [选项] [-- 额外传递给 cargo test 的参数]

选项：
  --clean-target       测试结束后自动清理 target/（默认启用）
  --keep-target        测试结束后保留 target/（仅清理脚手架临时数据，适用于 CI 缓存）
  --isolated-target    使用独立临时 CARGO_TARGET_DIR，退出时随临时目录一并销毁
  --no-low-prio        不使用 scripts/cargo-lowprio.sh 降优包装（适用于 CI）
  --verify-clean       严格校验脚手架 Drop 清理：若测后仍有残留 dp-e2e-* 临时目录则报错退出
  --allow-low-disk     忽略本机 < 15 GiB 磁盘警戒线（仅限受限容器/CI）
  -h, --help           显示此帮助
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --clean-target)
      CLEAN_TARGET=1
      shift
      ;;
    --keep-target)
      CLEAN_TARGET=0
      shift
      ;;
    --isolated-target)
      ISOLATED_TARGET=1
      shift
      ;;
    --no-low-prio)
      USE_LOW_PRIO=0
      shift
      ;;
    --verify-clean)
      VERIFY_CLEAN=1
      shift
      ;;
    --allow-low-disk)
      ALLOW_LOW_DISK=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      if [ "${1:-}" = "--" ]; then
        shift
      fi
      TEST_BIN_ARGS+=("$@")
      break
      ;;
    *)
      EXTRA_CARGO_ARGS+=("$1")
      shift
      ;;
  esac
done

# 1. 开工前磁盘余量检查（遵循 AGENTS.md 本机资源纪律）
DISK_BEFORE="$(df -h "$REPO_ROOT" | awk 'NR==2 {print $4 " avail / " $2 " total (" $5 " used)"}')"
AVAIL_KB="$(df -Pk "$REPO_ROOT" | awk 'NR==2 {print $4}')"
AVAIL_GIB=$(( AVAIL_KB / 1024 / 1024 ))
echo "============================================================"
echo "[e2e-sim] 仓库路径: ${REPO_ROOT}"
echo "[e2e-sim] 测前磁盘: ${DISK_BEFORE}"
echo "[e2e-sim] 清理策略: clean_target=${CLEAN_TARGET}, isolated_target=${ISOLATED_TARGET}, verify_clean=${VERIFY_CLEAN}"
echo "============================================================"

if [ "$ALLOW_LOW_DISK" = "0" ] && [ "$AVAIL_GIB" -lt 15 ]; then
  echo "[e2e-sim] 错误：当前可用磁盘仅 ${AVAIL_GIB} GiB（低于 15 GiB 红线），禁止本地编译。请先清理旧缓存或改走 ./scripts/sandbox-ci.sh。" >&2
  exit 28
fi

# 2. 隔离全部脚手架临时数据目录（同时确保路径短于 macOS sccache SUN_LEN 上限）
SIM_TMP_ROOT="$(mktemp -d /tmp/devpulse-e2e-sim.XXXXXX)"
export TMPDIR="$SIM_TMP_ROOT"

if [ "$ISOLATED_TARGET" = "1" ]; then
  export CARGO_TARGET_DIR="${SIM_TMP_ROOT}/cargo-target"
fi

CLEANUP_FAILED=0

cleanup() {
  local exit_code=$?
  set +e
  echo ""
  echo "------------------------------------------------------------"
  echo "[e2e-sim] 开始执行测后自动清理..."

  # C1. 清理可能残留的沙箱 devpulse-hub 子进程（仅精准匹配本次 SIM_TMP_ROOT 路径）
  if command -v pkill >/dev/null 2>&1; then
    if pkill -f "devpulse-hub.*${SIM_TMP_ROOT}" 2>/dev/null; then
      echo "[e2e-sim] 已终止残留沙箱 devpulse-hub 进程"
      sleep 0.2
    fi
  fi

  # C2. 检查并销毁脚手架临时数据目录（dp-e2e-hub-* / dp-e2e-agent-*）
  local leaked_count=0
  if [ -d "$SIM_TMP_ROOT" ]; then
    leaked_count="$(find "$SIM_TMP_ROOT" -maxdepth 1 -type d \( -name 'dp-e2e-hub-*' -o -name 'dp-e2e-agent-*' \) 2>/dev/null | wc -l | tr -d ' ')"
    if [ "$leaked_count" -gt 0 ]; then
      echo "[e2e-sim] 发现 ${leaked_count} 个未由 Drop 回收的沙箱临时目录，正在强制清理..."
      if [ "$VERIFY_CLEAN" = "1" ] && [ "$exit_code" -eq 0 ]; then
        CLEANUP_FAILED=1
      fi
    else
      echo "[e2e-sim] 脚手架 Drop 自清理校验通过：0 个残留临时沙箱目录"
    fi
    rm -rf "$SIM_TMP_ROOT"
    echo "[e2e-sim] 已删除隔离临时根目录: ${SIM_TMP_ROOT}"
  fi

  # C3. 按策略清理仓库 target/，杜绝 GB 级可再生构建产物占盘
  if [ "$CLEAN_TARGET" = "1" ] && [ "$ISOLATED_TARGET" = "0" ]; then
    if [ -d "${REPO_ROOT}/target" ]; then
      local target_sz
      target_sz="$(du -sh "${REPO_ROOT}/target" 2>/dev/null | awk '{print $1}')"
      rm -rf "${REPO_ROOT}/target"
      echo "[e2e-sim] 已清理仓库构建产物目录 target/（释放约 ${target_sz:-未知}）"
    else
      echo "[e2e-sim] 仓库 target/ 不存在，无需清理"
    fi
  elif [ "$ISOLATED_TARGET" = "1" ]; then
    echo "[e2e-sim] 隔离构建产物已随 ${SIM_TMP_ROOT} 一并销毁"
  else
    echo "[e2e-sim] 已按 --keep-target 保留 target/（脚手架临时数据已全部清空）"
  fi

  local disk_after
  disk_after="$(df -h "$REPO_ROOT" | awk 'NR==2 {print $4 " avail / " $2 " total (" $5 " used)"}')"
  echo "[e2e-sim] 测后磁盘: ${disk_after}"
  echo "------------------------------------------------------------"

  if [ "$exit_code" -eq 0 ] && [ "$CLEANUP_FAILED" -ne 0 ]; then
    echo "[e2e-sim] 错误：--verify-clean 检测到 Drop 残留目录，退出码置 1" >&2
    exit 1
  fi
  exit "$exit_code"
}

trap cleanup EXIT INT TERM

# 3. 执行全状态机 + 七大异常注入全链路模拟测试
cd "$REPO_ROOT" || exit 1
CARGO_CMD=(cargo)
if [ "$USE_LOW_PRIO" = "1" ] && [ -x "${REPO_ROOT}/scripts/cargo-lowprio.sh" ]; then
  CARGO_CMD=("${REPO_ROOT}/scripts/cargo-lowprio.sh")
fi

echo "[e2e-sim] 正在运行全链路模拟测试套件（e2e_lifecycle + e2e_fault_injection + e2e_full_matrix + e2e_open_items）..."
CMD_ARGS=(test --locked -p devpulse-hub --test e2e_lifecycle --test e2e_fault_injection --test e2e_full_matrix --test e2e_open_items)
if [ ${#EXTRA_CARGO_ARGS[@]} -gt 0 ]; then
  CMD_ARGS+=("${EXTRA_CARGO_ARGS[@]}")
fi
if [ ${#TEST_BIN_ARGS[@]} -gt 0 ]; then
  CMD_ARGS+=(-- "${TEST_BIN_ARGS[@]}")
fi
"${CARGO_CMD[@]}" "${CMD_ARGS[@]}"

echo "[e2e-sim] 全链路模拟测试全部通过！"
