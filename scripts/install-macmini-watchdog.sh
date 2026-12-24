#!/usr/bin/env bash
# DevPulse MacMini 性能看门狗 launchd 安装/更新/卸载脚本（纯用户态，无需 sudo）
#
# 设计要点：
#   1. 将脚本复制到稳定的 ~/.local/lib/devpulse-watchdog/，绝不让 launchd 直接指向临时 worktree。
#   2. 同步更新 ~/.local/bin/devpulse-macmini-watchdog 与 ~/.local/bin/cargo-lowprio。
#   3. 首次安装生成 ~/.config/devpulse-watchdog/watchdog.env（写死 /opt/homebrew/bin/mo 全路径，
#      并拒绝任何含 purge 的 Mole 子命令）；已有配置则保留用户定制项。
#   4. 渲染并校验 ~/Library/LaunchAgents/local.devpulse.macmini-watchdog.plist，幂等 bootstrap 加载。
#   5. 绝不擅自修改 pmset / sshd 等需管理员权限的系统设置；可通过 `audit-pmset` 查看命令清单。
#
# 用法：
#   ./scripts/install-macmini-watchdog.sh install [--interval 180]
#   ./scripts/install-macmini-watchdog.sh uninstall
#   ./scripts/install-macmini-watchdog.sh status
#   ./scripts/install-macmini-watchdog.sh run-once [--dry-run]
#   ./scripts/install-macmini-watchdog.sh audit-pmset

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC_WATCHDOG="${SCRIPT_DIR}/macmini-watchdog.py"
SRC_CONF_EXAMPLE="${SCRIPT_DIR}/watchdog/watchdog.conf.example"
SRC_PLIST_TMPL="${SCRIPT_DIR}/watchdog/com.devpulse.macmini-watchdog.plist.template"
SRC_CARGO_LOWPRIO="${SCRIPT_DIR}/cargo-lowprio.sh"

LABEL="local.devpulse.macmini-watchdog"
INSTALL_LIB_DIR="${HOME}/.local/lib/devpulse-watchdog"
INSTALL_BIN_DIR="${HOME}/.local/bin"
CONFIG_DIR="${HOME}/.config/devpulse-watchdog"
STATE_DIR="${HOME}/.local/state/devpulse-watchdog"
LOG_DIR="${HOME}/Library/Logs/devpulse-watchdog"
LAUNCH_AGENTS_DIR="${HOME}/Library/LaunchAgents"

DST_WATCHDOG="${INSTALL_LIB_DIR}/macmini-watchdog.py"
DST_CLI="${INSTALL_BIN_DIR}/devpulse-macmini-watchdog"
DST_CARGO_LOWPRIO="${INSTALL_BIN_DIR}/cargo-lowprio"
DST_CONFIG="${CONFIG_DIR}/watchdog.env"
DST_PLIST="${LAUNCH_AGENTS_DIR}/${LABEL}.plist"

UID_NUM="$(id -u)"
START_INTERVAL="180"

usage() {
  cat <<'EOF'
用法: ./scripts/install-macmini-watchdog.sh <子命令> [选项]

子命令：
  install [--interval <秒>]   安装/更新脚本、默认配置与 launchd 定时任务（默认每 180 秒巡检）
  uninstall                   卸载 launchd 任务（默认保留日志与配置文件）
  status                      查看 launchd 状态与最新一次看门狗巡检摘要
  run-once [--dry-run]        立即同步执行一次看门狗巡检
  audit-pmset                 只读核查 pmset 设置并打印需管理员密码执行的命令清单
EOF
}

if [ $# -lt 1 ]; then
  usage
  exit 2
fi

ACTION="$1"
shift

case "$ACTION" in
  install)
    while [ $# -gt 0 ]; do
      case "$1" in
        --interval)
          [ $# -ge 2 ] || { echo "缺少 --interval 参数" >&2; exit 2; }
          START_INTERVAL="$2"
          shift 2
          ;;
        -h|--help)
          usage
          exit 0
          ;;
        *)
          echo "未知参数: $1" >&2
          exit 2
          ;;
      esac
    done

    if [ "$(uname -s)" != "Darwin" ]; then
      echo "[install-watchdog] 错误：该安装脚本仅适用于 macOS (launchd)。" >&2
      exit 1
    fi

    mkdir -p "$INSTALL_LIB_DIR" "$INSTALL_BIN_DIR" "$CONFIG_DIR" "$STATE_DIR" "$LOG_DIR" "$LAUNCH_AGENTS_DIR"

    cp "$SRC_WATCHDOG" "$DST_WATCHDOG"
    chmod 755 "$DST_WATCHDOG"

    cat >"$DST_CLI" <<EOF
#!/bin/sh
exec /usr/bin/python3 "${DST_WATCHDOG}" "\$@"
EOF
    chmod 755 "$DST_CLI"

    if [ -f "$SRC_CARGO_LOWPRIO" ]; then
      if [ -f "$DST_CARGO_LOWPRIO" ] && ! cmp -s "$SRC_CARGO_LOWPRIO" "$DST_CARGO_LOWPRIO"; then
        cp "$DST_CARGO_LOWPRIO" "${DST_CARGO_LOWPRIO}.bak-$(date +%Y%m%d%H%M%S)"
      fi
      cp "$SRC_CARGO_LOWPRIO" "$DST_CARGO_LOWPRIO"
      chmod 755 "$DST_CARGO_LOWPRIO"
    fi

    if [ ! -f "$DST_CONFIG" ]; then
      cp "$SRC_CONF_EXAMPLE" "$DST_CONFIG"
      chmod 600 "$DST_CONFIG"
      echo "[install-watchdog] 已生成默认配置: ${DST_CONFIG}"
    else
      echo "[install-watchdog] 保留已有配置: ${DST_CONFIG}"
    fi

    # 校验配置合法性（例如拦截误配 mo purge）
    /usr/bin/python3 - "$DST_WATCHDOG" "$DST_CONFIG" <<'PY'
import importlib.util, pathlib, sys
spec = importlib.util.spec_from_file_location("wd", sys.argv[1])
mod = importlib.util.module_from_spec(spec)
sys.modules["wd"] = mod
spec.loader.exec_module(mod)
cfg = mod.WatchdogConfig.load(pathlib.Path(sys.argv[2]))
print(f"[install-watchdog] 配置校验通过: mo_bin={cfg.mo_bin} subcommands={cfg.mo_subcommands} notify={cfg.notify_hermesh_to}")
PY

    # 渲染 launchd plist
    /usr/bin/python3 - "$SRC_PLIST_TMPL" "$DST_PLIST" "$DST_WATCHDOG" "$HOME" "$DST_CONFIG" "$LOG_DIR" "$START_INTERVAL" <<'PY'
import pathlib, sys
tmpl_path, dst_path, wd_script, home_dir, cfg_file, log_dir, interval = sys.argv[1:8]
text = pathlib.Path(tmpl_path).read_text(encoding="utf-8")
text = (
    text.replace("__WATCHDOG_SCRIPT__", wd_script)
    .replace("__HOME_DIR__", home_dir)
    .replace("__CONFIG_FILE__", cfg_file)
    .replace("__LOG_DIR__", log_dir)
    .replace("__START_INTERVAL__", interval)
)
pathlib.Path(dst_path).write_text(text, encoding="utf-8")
PY
    chmod 644 "$DST_PLIST"
    plutil -lint "$DST_PLIST" >/dev/null

    # 幂等重载 launchd 用户 Agent
    launchctl bootout "gui/${UID_NUM}/${LABEL}" >/dev/null 2>&1 || true
    launchctl bootstrap "gui/${UID_NUM}" "$DST_PLIST"
    launchctl enable "gui/${UID_NUM}/${LABEL}" >/dev/null 2>&1 || true

    echo "[install-watchdog] 已安装并加载 LaunchAgent: ${LABEL}（每 ${START_INTERVAL}s 巡检）"
    echo "[install-watchdog] plist: ${DST_PLIST}"
    echo "[install-watchdog] CLI:   ${DST_CLI} --status"
    echo "[install-watchdog] 提示：本脚本未修改任何系统电源设置，请运行 '${DST_CLI} --audit-pmset' 核查管理员命令清单。"
    ;;

  uninstall)
    launchctl bootout "gui/${UID_NUM}/${LABEL}" >/dev/null 2>&1 || true
    rm -f "$DST_PLIST"
    echo "[install-watchdog] 已卸载 LaunchAgent: ${LABEL}"
    echo "[install-watchdog] 配置（${DST_CONFIG}）与日志（${LOG_DIR}）已保留，可按需手动清理。"
    ;;

  status)
    echo "=== launchd 状态 ==="
    if launchctl print "gui/${UID_NUM}/${LABEL}" >/dev/null 2>&1; then
      launchctl print "gui/${UID_NUM}/${LABEL}" | grep -E "state =|runs =|last exit code =|path =" | sed 's/^/  /'
    else
      echo "  未加载（${LABEL}）"
    fi
    echo ""
    if [ -f "$DST_WATCHDOG" ]; then
      /usr/bin/python3 "$DST_WATCHDOG" --status
    else
      /usr/bin/python3 "$SRC_WATCHDOG" --status
    fi
    ;;

  run-once)
    TARGET_SCRIPT="$DST_WATCHDOG"
    [ -f "$TARGET_SCRIPT" ] || TARGET_SCRIPT="$SRC_WATCHDOG"
    exec /usr/bin/python3 "$TARGET_SCRIPT" --once "$@"
    ;;

  audit-pmset)
    TARGET_SCRIPT="$DST_WATCHDOG"
    [ -f "$TARGET_SCRIPT" ] || TARGET_SCRIPT="$SRC_WATCHDOG"
    exec /usr/bin/python3 "$TARGET_SCRIPT" --audit-pmset "$@"
    ;;

  -h|--help)
    usage
    ;;

  *)
    echo "未知子命令: ${ACTION}" >&2
    usage
    exit 2
    ;;
esac
