#!/usr/bin/env bash
# DevPulse Hub 原生二进制一键更新脚本（轻量服务器免 Docker，systemd 托管）
#
# 功能：
#   1. 从 GitHub Release 下载 miaomo-hub-manifest.json、miaomo-hub-SHA256SUMS.txt（旧版本为 devpulse-hub-*）与目标架构静态二进制包；
#   2. 严格校验 manifest 与二进制压缩包的 SHA-256 哈希，并在替换前预检二进制可执行性；
#   3. 备份当前旧二进制（保留最近 KEEP_BACKUPS 份），通过同目录原子 rename 替换避免 ETXTBSY；
#   4. 重启 systemd 服务并轮询 /api/health，严格核对 ok=true 与 40 位完整 commit；
#   5. 任一重启或健康校验失败时自动恢复旧二进制、重启并复检健康；
#      若新版已升级数据库，先停服并留存故障库，再恢复升级前的配套备份（会丢弃升级后的写入，结果中会说明）。
#
# 用法：
#   devpulse-hub-update.sh [update] [选项]     一键检查、下载校验、备份替换、重启与健康校验（失败自动回滚）
#   devpulse-hub-update.sh check [选项]        只读检查远端 Release 与本机运行提交，不改动任何文件
#   devpulse-hub-update.sh rollback [选项]     手动回滚至上一次备份的旧二进制并校验健康（跨数据库版本加 --restore-db）
#
# 常用选项：
#   --tag <tag|latest>       指定发布标签（默认 latest）
#   --install                首次安装（目标二进制尚不存在时允许新建）
#   --no-restart             仅下载校验并安装二进制，不重启服务也不做 /api/health 校验（配合 --install 首次布署用）
#   --force                  即使运行提交已一致也强制重新下载并替换
#   --arch <x86_64|aarch64>  覆盖自动检测架构
#   --repo <owner/repo>      发布仓库（默认 Timonx-xx/miaomo）
#   --download-base <url>    GitHub 下载加速前缀（默认 https://github.com）
#   --release-base <url>     直接指向包含资产的目录 URL（内网镜像或离线测试用）
#   --bin <path>             二进制路径（默认 /usr/local/bin/devpulse-hub）
#   --backup-dir <dir>       旧二进制备份目录（默认 /var/lib/devpulse-hub/backups/bin）
#   --backup <file>          rollback 子命令指定备份文件（默认使用 backup-dir/devpulse-hub.prev）
#   --restore-db <file>      rollback 时一并恢复指定的 hub.db.pre-v*.bak（跨数据库版本回退时使用）
#   --service <name>         systemd 服务名（默认 devpulse-hub）
#   --health-url <url>       健康检查地址（默认 http://127.0.0.1:7878/api/health）
#   --json                   标准输出单行 JSON 摘要（日志仍输出到 stderr 与日志文件）
#   -h, --help               显示帮助
#
# 配置文件默认按序读取 MIAOMO_NATIVE_UPDATE_CONF / DEVPULSE_NATIVE_UPDATE_CONF、/etc/miaomo-hub/update.conf 或 /etc/devpulse-hub/update.conf。
set -euo pipefail

if [ -n "${MIAOMO_NATIVE_UPDATE_CONF:-}" ]; then
  CONF="$MIAOMO_NATIVE_UPDATE_CONF"
elif [ -n "${DEVPULSE_NATIVE_UPDATE_CONF:-}" ]; then
  CONF="$DEVPULSE_NATIVE_UPDATE_CONF"
elif [ -f /etc/miaomo-hub/update.conf ]; then
  CONF="/etc/miaomo-hub/update.conf"
else
  CONF="/etc/devpulse-hub/update.conf"
fi
REPO="Timonx-xx/miaomo"
TARGET_TAG="latest"
DOWNLOAD_BASE_URL="https://github.com"
RELEASE_BASE_URL=""
ARCH=""
BIN_PATH="/usr/local/bin/devpulse-hub"
BACKUP_DIR="/var/lib/devpulse-hub/backups/bin"
KEEP_BACKUPS=5
SERVICE_NAME="devpulse-hub"
RESTART_CMD="${MIAOMO_RESTART_CMD:-${DEVPULSE_RESTART_CMD:-}}"
STOP_CMD="${MIAOMO_STOP_CMD:-${DEVPULSE_STOP_CMD:-}}"
if [ -f /etc/miaomo-hub/hub.env ] && [ ! -f /etc/devpulse-hub/hub.env ]; then
  HUB_ENV_FILE="/etc/miaomo-hub/hub.env"
else
  HUB_ENV_FILE="/etc/devpulse-hub/hub.env"
fi
DATA_DIR=""
HEALTH_URL="http://127.0.0.1:7878/api/health"
HEALTH_TRIES=30
HEALTH_INTERVAL=1
DOWNLOAD_TIMEOUT=300
STATE_DIR="/var/lib/devpulse-hub-update"
LOG_FILE="/var/log/devpulse-hub-update.log"

SUBCMD="update"
ALLOW_INSTALL=0
NO_RESTART=0
FORCE=0
JSON_OUT=0
ROLLBACK_FILE_ARG=""
RESTORE_DB_ARG=""

# CLI 覆盖缓存（用于保证命令行参数优先于配置文件）
CLI_REPO=""
CLI_TARGET_TAG=""
CLI_DOWNLOAD_BASE_URL=""
CLI_RELEASE_BASE_URL=""
CLI_ARCH=""
CLI_BIN_PATH=""
CLI_BACKUP_DIR=""
CLI_SERVICE_NAME=""
CLI_HEALTH_URL=""

redact() {
  sed -E 's#(://)[^/@[:space:]]*@#\1***@#g'
}

log() {
  local line
  line="$(date '+%Y-%m-%d %H:%M:%S') [devpulse-hub-update] $(printf '%s' "$*" | redact)"
  if [ -n "$LOG_FILE" ]; then
    { mkdir -p "$(dirname "$LOG_FILE")" && printf '%s\n' "$line" >>"$LOG_FILE"; } 2>/dev/null || true
  fi
  printf '%s\n' "$line" >&2
}

json_str() {
  printf '%s' "$1" | redact | tr '\n\r\t' '   ' | tr -d '\000-\037' | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}

emit_result() {
  # status tag target_commit running_commit rolled_back message
  local status=$1 tag=$2 target_commit=$3 running_commit=$4 rolled_back=$5 msg=$6
  if [ "$JSON_OUT" -eq 1 ]; then
    printf '{"status":"%s","tag":"%s","target_commit":"%s","running_commit":"%s","rolled_back":%s,"message":"%s","timestamp":%s000}\n' \
      "$(json_str "$status")" \
      "$(json_str "$tag")" \
      "$(json_str "$target_commit")" \
      "$(json_str "$running_commit")" \
      "$rolled_back" \
      "$(json_str "$msg")" \
      "$(date +%s)"
  else
    printf '[%s] %s\n' "$status" "$msg"
  fi
}

usage() {
  sed -n '2,38p' "$0" | sed 's/^# \{0,1\}//'
}

# 只按 KEY=VALUE 解析配置文件，不执行 shell 语句。
load_conf() {
  [ -f "$CONF" ] || return 0
  local key value
  while IFS='=' read -r key value || [ -n "$key" ]; do
    key="$(printf '%s' "$key" | tr -d '[:space:]')"
    case "$key" in
      ""|\#*) continue ;;
    esac
    value="$(printf '%s' "$value" | sed -E 's/[[:space:]]+#.*$//; s/^[[:space:]"'\'']+//; s/[[:space:]"'\'']+$//')"
    [ -n "$value" ] || continue
    case "$key" in
      REPO) REPO="$value" ;;
      TARGET_TAG) TARGET_TAG="$value" ;;
      DOWNLOAD_BASE_URL) DOWNLOAD_BASE_URL="$value" ;;
      RELEASE_BASE_URL) RELEASE_BASE_URL="$value" ;;
      ARCH) ARCH="$value" ;;
      BIN_PATH) BIN_PATH="$value" ;;
      BACKUP_DIR) BACKUP_DIR="$value" ;;
      KEEP_BACKUPS) KEEP_BACKUPS="$value" ;;
      SERVICE_NAME) SERVICE_NAME="$value" ;;
      RESTART_CMD) RESTART_CMD="$value" ;;
      STOP_CMD) STOP_CMD="$value" ;;
      DATA_DIR) DATA_DIR="$value" ;;
      HEALTH_URL) HEALTH_URL="$value" ;;
      HEALTH_TRIES) HEALTH_TRIES="$value" ;;
      HEALTH_INTERVAL) HEALTH_INTERVAL="$value" ;;
      DOWNLOAD_TIMEOUT) DOWNLOAD_TIMEOUT="$value" ;;
      STATE_DIR) STATE_DIR="$value" ;;
      LOG_FILE) LOG_FILE="$value" ;;
    esac
  done <"$CONF"
}

parse_args() {
  if [ $# -gt 0 ]; then
    case "$1" in
      update|check|rollback)
        SUBCMD="$1"
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
    esac
  fi

  while [ $# -gt 0 ]; do
    case "$1" in
      --tag)
        [ $# -ge 2 ] || { echo "缺少 --tag 参数值" >&2; exit 2; }
        CLI_TARGET_TAG="$2"
        shift 2
        ;;
      --arch)
        [ $# -ge 2 ] || { echo "缺少 --arch 参数值" >&2; exit 2; }
        CLI_ARCH="$2"
        shift 2
        ;;
      --repo)
        [ $# -ge 2 ] || { echo "缺少 --repo 参数值" >&2; exit 2; }
        CLI_REPO="$2"
        shift 2
        ;;
      --download-base)
        [ $# -ge 2 ] || { echo "缺少 --download-base 参数值" >&2; exit 2; }
        CLI_DOWNLOAD_BASE_URL="$2"
        shift 2
        ;;
      --release-base)
        [ $# -ge 2 ] || { echo "缺少 --release-base 参数值" >&2; exit 2; }
        CLI_RELEASE_BASE_URL="$2"
        shift 2
        ;;
      --bin)
        [ $# -ge 2 ] || { echo "缺少 --bin 参数值" >&2; exit 2; }
        CLI_BIN_PATH="$2"
        shift 2
        ;;
      --backup-dir)
        [ $# -ge 2 ] || { echo "缺少 --backup-dir 参数值" >&2; exit 2; }
        CLI_BACKUP_DIR="$2"
        shift 2
        ;;
      --backup)
        [ $# -ge 2 ] || { echo "缺少 --backup 参数值" >&2; exit 2; }
        ROLLBACK_FILE_ARG="$2"
        shift 2
        ;;
      --restore-db)
        [ $# -ge 2 ] || { echo "缺少 --restore-db 参数值" >&2; exit 2; }
        RESTORE_DB_ARG="$2"
        shift 2
        ;;
      --service)
        [ $# -ge 2 ] || { echo "缺少 --service 参数值" >&2; exit 2; }
        CLI_SERVICE_NAME="$2"
        shift 2
        ;;
      --health-url)
        [ $# -ge 2 ] || { echo "缺少 --health-url 参数值" >&2; exit 2; }
        CLI_HEALTH_URL="$2"
        shift 2
        ;;
      --install)
        ALLOW_INSTALL=1
        shift
        ;;
      --no-restart)
        NO_RESTART=1
        shift
        ;;
      --force)
        FORCE=1
        shift
        ;;
      --json)
        JSON_OUT=1
        shift
        ;;
      -h|--help)
        usage
        exit 0
        ;;
      *)
        echo "未知参数：$1（用 --help 查看用法）" >&2
        exit 2
        ;;
    esac
  done
}

apply_cli_overrides() {
  if [ -n "$CLI_REPO" ]; then REPO="$CLI_REPO"; fi
  if [ -n "$CLI_TARGET_TAG" ]; then TARGET_TAG="$CLI_TARGET_TAG"; fi
  if [ -n "$CLI_DOWNLOAD_BASE_URL" ]; then DOWNLOAD_BASE_URL="$CLI_DOWNLOAD_BASE_URL"; fi
  if [ -n "$CLI_RELEASE_BASE_URL" ]; then RELEASE_BASE_URL="$CLI_RELEASE_BASE_URL"; fi
  if [ -n "$CLI_ARCH" ]; then ARCH="$CLI_ARCH"; fi
  if [ -n "$CLI_BIN_PATH" ]; then BIN_PATH="$CLI_BIN_PATH"; fi
  if [ -n "$CLI_BACKUP_DIR" ]; then BACKUP_DIR="$CLI_BACKUP_DIR"; fi
  if [ -n "$CLI_SERVICE_NAME" ]; then SERVICE_NAME="$CLI_SERVICE_NAME"; fi
  if [ -n "$CLI_HEALTH_URL" ]; then HEALTH_URL="$CLI_HEALTH_URL"; fi
}

validate_positive_int() {
  local name=$1 val=$2
  if ! [[ "$val" =~ ^[1-9][0-9]{0,5}$ ]]; then
    log "配置错误：${name} 必须为正整数（当前值：${val}）"
    emit_result "config_error" "" "" "" false "配置错误：${name} 必须为正整数（当前值：${val}）"
    exit 1
  fi
}

detect_arch() {
  local raw
  if [ -n "$ARCH" ]; then
    raw="$ARCH"
  else
    raw="$(uname -m)"
  fi
  case "$raw" in
    x86_64|amd64) ARCH="x86_64" ;;
    aarch64|arm64) ARCH="aarch64" ;;
    *)
      log "不支持的 CPU 架构：${raw}（仅支持 x86_64 与 aarch64）"
      emit_result "unsupported_arch" "" "" "" false "不支持的 CPU 架构：${raw}（仅支持 x86_64 与 aarch64）"
      exit 1
      ;;
  esac
}

sha256_of() {
  local file=$1
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file" | awk '{print tolower($1)}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$file" | awk '{print tolower($1)}'
  else
    log "缺少 sha256sum 或 shasum 命令，无法校验哈希"
    return 1
  fi
}

lookup_sha256sum() {
  local sums_file=$1 target_name=$2
  awk -v name="$target_name" '
    NF >= 2 {
      f = $2
      sub(/^\*/, "", f)
      if (f == name) {
        print tolower($1)
        exit
      }
    }
  ' "$sums_file"
}

resolve_release_base_url() {
  if [ -n "$RELEASE_BASE_URL" ]; then
    printf '%s' "${RELEASE_BASE_URL%/}"
    return 0
  fi
  local base="${DOWNLOAD_BASE_URL%/}"
  if [ "$TARGET_TAG" = "latest" ]; then
    printf '%s/%s/releases/latest/download' "$base" "$REPO"
  else
    printf '%s/%s/releases/download/%s' "$base" "$REPO" "$TARGET_TAG"
  fi
}

download_file() {
  local url=$1 dest=$2
  curl -fsSL \
    --retry 3 \
    --retry-delay 2 \
    --connect-timeout 15 \
    --max-time "$DOWNLOAD_TIMEOUT" \
    -o "$dest" \
    "$url"
}

# 解析发布清单（优先 jq，缺 jq 时退回纯 POSIX awk/sed，零额外依赖）
MANIFEST_TAG=""
MANIFEST_COMMIT=""
ASSET_FILE=""
ASSET_SHA256=""

parse_manifest() {
  local file=$1 arch_key="linux-${ARCH}-musl"
  MANIFEST_TAG=""
  MANIFEST_COMMIT=""
  ASSET_FILE=""
  ASSET_SHA256=""

  if command -v jq >/dev/null 2>&1; then
    MANIFEST_TAG="$(jq -r '.tag // empty' "$file" 2>/dev/null || true)"
    MANIFEST_COMMIT="$(jq -r '.commit // empty' "$file" 2>/dev/null || true)"
    ASSET_FILE="$(jq -r --arg k "$arch_key" '.assets[$k].file // empty' "$file" 2>/dev/null || true)"
    ASSET_SHA256="$(jq -r --arg k "$arch_key" '.assets[$k].sha256 // empty' "$file" 2>/dev/null | tr '[:upper:]' '[:lower:]' || true)"
  else
    local flat block
    flat="$(tr '\n\r\t' '   ' <"$file")"
    MANIFEST_TAG="$(printf '%s' "$flat" | sed -nE 's/.*"tag"[[:space:]]*:[[:space:]]*"([^"]+)".*/\1/p')"
    MANIFEST_COMMIT="$(printf '%s' "$flat" | sed -nE 's/.*"commit"[[:space:]]*:[[:space:]]*"([0-9a-fA-F]{40})".*/\1/p' | tr '[:upper:]' '[:lower:]')"
    block="$(printf '%s' "$flat" | grep -oE "\"${arch_key}\"[[:space:]]*:[[:space:]]*\{[^}]*\}" | head -n 1 || true)"
    if [ -n "$block" ]; then
      ASSET_FILE="$(printf '%s' "$block" | sed -nE 's/.*"file"[[:space:]]*:[[:space:]]*"([^"]+)".*/\1/p')"
      ASSET_SHA256="$(printf '%s' "$block" | sed -nE 's/.*"sha256"[[:space:]]*:[[:space:]]*"([0-9a-fA-F]{64})".*/\1/p' | tr '[:upper:]' '[:lower:]')"
    fi
  fi

  if [ -z "$MANIFEST_TAG" ] || ! [[ "$MANIFEST_COMMIT" =~ ^[0-9a-f]{40}$ ]]; then
    log "清单校验失败：发布清单 缺少有效 tag 或 40 位 commit"
    return 1
  fi
  if [ -z "$ASSET_FILE" ] || ! [[ "$ASSET_SHA256" =~ ^[0-9a-f]{64}$ ]]; then
    log "清单校验失败：发布清单 缺少架构 ${arch_key} 的有效 file 或 sha256"
    return 1
  fi
  if [[ "$ASSET_FILE" == */* ]] || [[ "$ASSET_FILE" == *..* ]]; then
    log "清单校验失败：非法资产文件名 ${ASSET_FILE}"
    return 1
  fi
  return 0
}

# 读取本机 /api/health 状态与当前提交号
HEALTH_COMMIT=""
HEALTH_SCHEMA=""
HEALTH_REASON=""

probe_health() {
  local body=""
  HEALTH_COMMIT=""
  HEALTH_SCHEMA=""
  HEALTH_REASON=""

  if ! body="$(curl -fsS --max-time 5 "$HEALTH_URL" 2>/dev/null)"; then
    HEALTH_REASON="无法连接健康检查接口 ${HEALTH_URL}"
    return 1
  fi
  if ! grep -Eq '"ok"[[:space:]]*:[[:space:]]*true' <<<"$body"; then
    HEALTH_REASON="健康检查响应未包含 ok=true"
    return 1
  fi
  HEALTH_COMMIT="$(printf '%s' "$body" | sed -nE 's/.*"commit"[[:space:]]*:[[:space:]]*"([0-9a-fA-F]{7,64})".*/\1/p' | tr '[:upper:]' '[:lower:]')"
  HEALTH_SCHEMA="$(printf '%s' "$body" | sed -nE 's/.*"schema"[[:space:]]*:[[:space:]]*([0-9]+).*/\1/p')"
  return 0
}

verify_health_strict() {
  local expected_commit=$1 require_commit=$2 tries=$3 interval=$4 i=0
  while [ "$i" -lt "$tries" ]; do
    i=$((i + 1))
    if [ -z "$RESTART_CMD" ] && [ -n "$SERVICE_NAME" ] && command -v systemctl >/dev/null 2>&1; then
      local state
      state="$(systemctl is-active "$SERVICE_NAME" 2>/dev/null || true)"
      if [ "$state" = "failed" ]; then
        HEALTH_REASON="systemd 服务 ${SERVICE_NAME} 进入 failed 状态"
        return 1
      fi
    fi

    if probe_health; then
      if [ "$require_commit" -eq 0 ] || [ -z "$expected_commit" ]; then
        return 0
      fi
      if [ "$HEALTH_COMMIT" = "$expected_commit" ]; then
        return 0
      fi
      HEALTH_REASON="健康检查提交号不匹配（运行中=${HEALTH_COMMIT:-空}，期望=${expected_commit}）"
    fi
    log "等待健康检查通过（${i}/${tries}）：${HEALTH_REASON}"
    if [ "$i" -lt "$tries" ]; then
      sleep "$interval"
    fi
  done
  return 1
}

restart_service() {
  if [ -n "$RESTART_CMD" ]; then
    log "执行自定义重启命令"
    if [ -x "$RESTART_CMD" ]; then
      "$RESTART_CMD"
    else
      bash -c "$RESTART_CMD"
    fi
    return $?
  fi
  if ! command -v systemctl >/dev/null 2>&1; then
    log "未找到 systemctl，且未配置 RESTART_CMD / DEVPULSE_RESTART_CMD"
    return 1
  fi
  log "重启 systemd 服务：${SERVICE_NAME}"
  # 新版反复崩溃会触发 systemd 启动次数限制，先清除，否则旧版也起不来
  systemctl reset-failed "$SERVICE_NAME" >/dev/null 2>&1 || true
  systemctl restart "$SERVICE_NAME"
}

stop_service() {
  if [ -n "$STOP_CMD" ]; then
    if [ -x "$STOP_CMD" ]; then "$STOP_CMD"; else bash -c "$STOP_CMD"; fi
    return $?
  fi
  if [ -n "$RESTART_CMD" ] || ! command -v systemctl >/dev/null 2>&1; then
    log "使用了自定义 RESTART_CMD，但没有配置 STOP_CMD，无法安全停服"
    return 1
  fi
  systemctl stop "$SERVICE_NAME"
}

# 数据目录：update.conf 的 DATA_DIR > hub.env 的 MIAOMO_HUB_DATA / DEVPULSE_HUB_DATA > 默认目录
resolve_data_dir() {
  if [ -z "$DATA_DIR" ] && [ -f "$HUB_ENV_FILE" ]; then
    DATA_DIR="$(sed -nE 's/^[[:space:]]*MIAOMO_HUB_DATA[[:space:]]*=[[:space:]]*"?([^"#]*[^"#[:space:]]).*$/\1/p' "$HUB_ENV_FILE" | tail -n 1)"
    if [ -z "$DATA_DIR" ]; then
      DATA_DIR="$(sed -nE 's/^[[:space:]]*DEVPULSE_HUB_DATA[[:space:]]*=[[:space:]]*"?([^"#]*[^"#[:space:]]).*$/\1/p' "$HUB_ENV_FILE" | tail -n 1)"
    fi
  fi
  [ -n "$DATA_DIR" ] || DATA_DIR="/var/lib/devpulse-hub"
}

list_db_backups() {
  find "$DATA_DIR" -maxdepth 1 -type f -name 'hub.db.pre-v*.bak' -print 2>/dev/null | sort
}

# 找出本次更新期间新产生的升级前备份；有则说明新版已经动过数据库结构。
# 新版反复重启可能留下多份，最早的一份才是升级前的数据。
find_new_db_backup() {
  local before=$1 f ms best="" best_ms=""
  while IFS= read -r f; do
    [ -n "$f" ] || continue
    if grep -Fxq -- "$f" <<<"$before"; then continue; fi
    ms="$(sed -nE 's/^.*-([0-9]+)\.bak$/\1/p' <<<"$f")"
    [ -n "$ms" ] || continue
    if [ -z "$best" ] || [ "$ms" -lt "$best_ms" ]; then best="$f"; best_ms="$ms"; fi
  done < <(list_db_backups)
  printf '%s' "$best"
}

# 停服 → 留存当前库 → 恢复备份。失败时把当前库放回原处。
FAILED_DB=""
RESTORE_REASON=""
restore_database() {
  local src=$1 db="${DATA_DIR}/hub.db" staged ext moved
  staged="${DATA_DIR}/.hub.db.restore.$$"
  FAILED_DB="${db}.failed-$(date '+%Y%m%d%H%M%S')"
  if [ ! -s "$src" ]; then RESTORE_REASON="备份不存在或为空：${src}"; return 1; fi
  if ! stop_service; then RESTORE_REASON="无法停止服务"; return 1; fi
  if ! cp -p "$src" "$staged"; then
    rm -f "$staged"
    RESTORE_REASON="复制备份失败（磁盘空间不足？）"
    return 1
  fi
  for ext in "" "-wal" "-shm"; do
    if [ -e "${db}${ext}" ] && ! mv "${db}${ext}" "${FAILED_DB}${ext}"; then
      for moved in "" "-wal" "-shm"; do
        if [ -e "${FAILED_DB}${moved}" ]; then mv "${FAILED_DB}${moved}" "${db}${moved}" || true; fi
      done
      rm -f "$staged"
      RESTORE_REASON="无法移走当前数据库"
      return 1
    fi
  done
  if ! mv "$staged" "$db"; then
    for ext in "" "-wal" "-shm"; do
      if [ -e "${FAILED_DB}${ext}" ]; then mv "${FAILED_DB}${ext}" "${db}${ext}" || true; fi
    done
    RESTORE_REASON="无法写入 ${db}"
    return 1
  fi
  log "已恢复数据库备份 ${src}；更新期间的数据库保存在 ${FAILED_DB}"
}

atomic_install_binary() {
  local src=$1 dst=$2 dir staged
  dir="$(dirname "$dst")"
  mkdir -p "$dir"
  staged="${dir}/.$(basename "$dst").new.$$"
  cp -f "$src" "$staged"
  chmod 0755 "$staged"
  mv -f "$staged" "$dst"
}

prune_backups() {
  [ -d "$BACKUP_DIR" ] || return 0
  local -a files=()
  local f count idx remove_count
  while IFS= read -r f; do
    [ -n "$f" ] && files+=("$f")
  done < <(find "$BACKUP_DIR" -maxdepth 1 -type f -name 'devpulse-hub.*.bak' -print | sort)

  count="${#files[@]}"
  if [ "$count" -le "$KEEP_BACKUPS" ]; then
    return 0
  fi
  remove_count=$((count - KEEP_BACKUPS))
  for ((idx = 0; idx < remove_count; idx++)); do
    rm -f "${files[$idx]}"
  done
}

TMP_DIR=""
cleanup_tmp() {
  if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR"
  fi
}

fetch_and_verify_manifest() {
  local base_url=$1 name="miaomo-hub" sums_file manifest_file expected_manifest_sha actual_manifest_sha sums_asset_sha

  log "拉取发布清单与校验文件：${base_url}"
  if ! download_file "${base_url}/${name}-SHA256SUMS.txt" "${TMP_DIR}/${name}-SHA256SUMS.txt"; then
    # v0.2.171 之前的版本只有旧文件名；仅在新文件名下载不到时改用，校验失败不会改用
    name="devpulse-hub"
    if ! download_file "${base_url}/${name}-SHA256SUMS.txt" "${TMP_DIR}/${name}-SHA256SUMS.txt"; then
      log "下载 miaomo-hub-SHA256SUMS.txt 与旧名 devpulse-hub-SHA256SUMS.txt 均失败（${base_url}）"
      return 1
    fi
  fi
  sums_file="${TMP_DIR}/${name}-SHA256SUMS.txt"
  manifest_file="${TMP_DIR}/${name}-manifest.json"
  if ! download_file "${base_url}/${name}-manifest.json" "$manifest_file"; then
    log "下载 ${name}-manifest.json 失败（${base_url}）"
    return 1
  fi

  expected_manifest_sha="$(lookup_sha256sum "$sums_file" "${name}-manifest.json")"
  if ! [[ "$expected_manifest_sha" =~ ^[0-9a-f]{64}$ ]]; then
    log "校验失败：${name}-SHA256SUMS.txt 缺少 ${name}-manifest.json 的有效 SHA-256"
    return 1
  fi
  actual_manifest_sha="$(sha256_of "$manifest_file")"
  if [ "$actual_manifest_sha" != "$expected_manifest_sha" ]; then
    log "校验失败：${name}-manifest.json 哈希不匹配（期望 ${expected_manifest_sha}，实际 ${actual_manifest_sha}）"
    return 1
  fi

  parse_manifest "$manifest_file" || return 1

  sums_asset_sha="$(lookup_sha256sum "$sums_file" "$ASSET_FILE")"
  if [ "$sums_asset_sha" != "$ASSET_SHA256" ]; then
    log "校验失败：${ASSET_FILE} 在 manifest（${ASSET_SHA256}）与 SHA256SUMS（${sums_asset_sha:-空}）中的哈希不一致"
    return 1
  fi
  return 0
}

acquire_lock() {
  mkdir -p "$STATE_DIR" 2>/dev/null || {
    log "无法创建状态目录 ${STATE_DIR}"
    emit_result "config_error" "" "" "" false "无法创建状态目录 ${STATE_DIR}"
    exit 1
  }
  if command -v flock >/dev/null 2>&1; then
    exec 9>"${STATE_DIR}/update.lock"
    if ! flock -n 9; then
      log "已有另一个更新进程正在执行，请勿并发触发"
      emit_result "locked" "" "" "" false "已有另一个更新进程正在执行，请勿并发触发"
      exit 1
    fi
  fi
}

cmd_check() {
  local base_url running_commit=""
  TMP_DIR="$(mktemp -d)"
  trap cleanup_tmp EXIT
  base_url="$(resolve_release_base_url)"

  if ! fetch_and_verify_manifest "$base_url"; then
    emit_result "check_failed" "" "" "" false "获取或校验发布清单失败，请查看 ${LOG_FILE}"
    exit 1
  fi

  if [ ! -x "$BIN_PATH" ]; then
    emit_result "not_installed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "" false "目标二进制 ${BIN_PATH} 尚未安装，远端最新为 ${MANIFEST_TAG}（${MANIFEST_COMMIT:0:8}）"
    return 0
  fi

  if probe_health; then
    running_commit="$HEALTH_COMMIT"
    if [ "$running_commit" = "$MANIFEST_COMMIT" ]; then
      emit_result "up_to_date" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "$running_commit" false "已是最新：${MANIFEST_TAG}（commit=${MANIFEST_COMMIT:0:8}，arch=${ARCH}）"
      return 0
    fi
    emit_result "update_available" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "$running_commit" false "发现新版本：${running_commit:0:8} -> ${MANIFEST_COMMIT:0:8}（${MANIFEST_TAG}，arch=${ARCH}）"
    return 0
  fi

  emit_result "update_available" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "" false "服务当前不可达（${HEALTH_REASON}），远端目标版本 ${MANIFEST_TAG}（${MANIFEST_COMMIT:0:8}）"
}

cmd_rollback() {
  acquire_lock
  local target_backup="$ROLLBACK_FILE_ARG"
  if [ -z "$target_backup" ]; then
    target_backup="${BACKUP_DIR}/devpulse-hub.prev"
  fi
  if [ ! -f "$target_backup" ]; then
    log "回滚失败：未找到备份二进制 ${target_backup}"
    emit_result "rollback_failed" "" "" "" false "未找到备份二进制 ${target_backup}"
    exit 1
  fi
  if [ -L "$target_backup" ]; then
    target_backup="$(readlink -f "$target_backup" 2>/dev/null || printf '%s' "$target_backup")"
  fi

  local db_note=""
  if [ -n "$RESTORE_DB_ARG" ]; then
    if ! restore_database "$RESTORE_DB_ARG"; then
      log "回滚失败：数据库没有恢复（${RESTORE_REASON}）"
      emit_result "rollback_failed" "" "" "" false "数据库没有恢复（${RESTORE_REASON}），二进制未改动；服务可能已停止，请检查"
      exit 1
    fi
    db_note="；数据库已恢复到 ${RESTORE_DB_ARG}，之后的写入保存在 ${FAILED_DB}"
  fi

  log "手动回滚：恢复备份 ${target_backup} -> ${BIN_PATH}"
  if ! atomic_install_binary "$target_backup" "$BIN_PATH"; then
    log "回滚失败：无法写入 ${BIN_PATH}"
    emit_result "rollback_failed" "" "" "" false "无法将备份写回 ${BIN_PATH}"
    exit 1
  fi

  if [ "$NO_RESTART" -eq 0 ]; then
    if ! restart_service; then
      log "回滚后重启服务失败"
      emit_result "rollback_failed" "" "" "" false "已恢复二进制但重启服务失败，请查看 journalctl -u ${SERVICE_NAME} -n 50"
      exit 1
    fi
    if ! verify_health_strict "" 0 "$HEALTH_TRIES" "$HEALTH_INTERVAL"; then
      log "回滚后健康检查未通过：${HEALTH_REASON}"
      emit_result "rollback_failed" "" "" "${HEALTH_COMMIT}" false "已恢复二进制但健康检查未通过：${HEALTH_REASON}；若旧版不支持当前数据库版本，请用 --restore-db 指定 ${DATA_DIR}/hub.db.pre-v*.bak"
      exit 1
    fi
  fi

  log "手动回滚完成（运行提交：${HEALTH_COMMIT:-未知}）"
  emit_result "rolled_back" "" "" "${HEALTH_COMMIT}" true "已回滚至备份 ${target_backup} 且服务健康（commit=${HEALTH_COMMIT:-未知}）${db_note}"
}

perform_auto_rollback() {
  local has_old=$1 backup_file=$2 old_commit=$3 fail_reason=$4 db_backups_before=$5 db_backup db_note=""
  if [ "$has_old" -eq 0 ]; then
    log "首次安装失败（${fail_reason}），清理已写入二进制 ${BIN_PATH}"
    rm -f "$BIN_PATH"
    emit_result "update_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "" false "首次安装失败：${fail_reason}"
    exit 1
  fi

  log "触发自动回滚：${fail_reason}；正在恢复旧二进制 ${backup_file}"
  if ! atomic_install_binary "$backup_file" "$BIN_PATH"; then
    log "自动回滚严重失败：无法恢复 ${backup_file} 到 ${BIN_PATH}"
    emit_result "rollback_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "" false "更新失败（${fail_reason}）且无法恢复旧二进制，请手工恢复 ${backup_file}"
    exit 1
  fi

  db_backup="$(find_new_db_backup "$db_backups_before")"
  if [ -n "$db_backup" ]; then
    log "新版已升级数据库，旧版无法直接使用，恢复升级前备份 ${db_backup}"
    if ! restore_database "$db_backup"; then
      log "自动回滚失败：数据库没有恢复（${RESTORE_REASON}）"
      emit_result "rollback_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "" false "更新失败（${fail_reason}），已恢复旧二进制，但数据库没有恢复（${RESTORE_REASON}）；请停服后手工用 ${db_backup} 替换 ${DATA_DIR}/hub.db"
      exit 1
    fi
    db_note="；数据库已恢复到升级前，更新期间的写入不再生效，保存在 ${FAILED_DB}"
  fi

  if ! restart_service; then
    log "自动回滚后重启旧服务失败，请执行 journalctl -u ${SERVICE_NAME} -n 50 排查"
    emit_result "rollback_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "" false "更新失败（${fail_reason}），已恢复旧二进制但重启失败${db_note}"
    exit 1
  fi

  local require_old_commit=0
  if [[ "$old_commit" =~ ^[0-9a-f]{40}$ ]]; then
    require_old_commit=1
  fi
  if ! verify_health_strict "$old_commit" "$require_old_commit" "$HEALTH_TRIES" "$HEALTH_INTERVAL"; then
    log "自动回滚后旧服务健康检查未通过：${HEALTH_REASON}"
    emit_result "rollback_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "${HEALTH_COMMIT}" false "更新失败（${fail_reason}），已恢复旧二进制但复检未通过（${HEALTH_REASON}）${db_note}"
    exit 1
  fi

  log "自动回滚成功：已恢复至旧版本（commit=${HEALTH_COMMIT:-未知}），服务恢复健康"
  emit_result "update_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "${HEALTH_COMMIT}" true "更新失败（${fail_reason}），已自动回滚至旧二进制并验证健康（commit=${HEALTH_COMMIT:-未知}）${db_note}"
  exit 1
}

cmd_update() {
  acquire_lock
  TMP_DIR="$(mktemp -d)"
  trap cleanup_tmp EXIT

  local has_old_bin=0 old_commit="" old_schema="" base_url tarball_path actual_sha extract_dir new_bin
  if [ -e "$BIN_PATH" ]; then
    has_old_bin=1
  elif [ "$ALLOW_INSTALL" -eq 0 ]; then
    log "未找到现有二进制 ${BIN_PATH}；如为首次安装请附加 --install 参数"
    emit_result "config_error" "" "" "" false "未找到现有二进制 ${BIN_PATH}；如为首次安装请附加 --install"
    exit 1
  fi

  base_url="$(resolve_release_base_url)"
  if ! fetch_and_verify_manifest "$base_url"; then
    emit_result "update_failed" "" "" "" false "获取或校验发布清单失败，未改动现有服务"
    exit 1
  fi

  if [ "$has_old_bin" -eq 1 ] && probe_health; then
    old_commit="$HEALTH_COMMIT"
    old_schema="$HEALTH_SCHEMA"
    if [ "$FORCE" -eq 0 ] && [ "$old_commit" = "$MANIFEST_COMMIT" ]; then
      log "已是最新：${MANIFEST_TAG}（commit=${MANIFEST_COMMIT:0:8}，schema=${old_schema:-未知}）"
      emit_result "up_to_date" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "$old_commit" false "已是最新：${MANIFEST_TAG}（commit=${MANIFEST_COMMIT:0:8}）"
      return 0
    fi
  fi

  tarball_path="${TMP_DIR}/${ASSET_FILE}"
  log "下载二进制包：${base_url}/${ASSET_FILE}"
  if ! download_file "${base_url}/${ASSET_FILE}" "$tarball_path"; then
    log "下载 ${ASSET_FILE} 失败，未改动现有服务"
    emit_result "update_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "$old_commit" false "下载 ${ASSET_FILE} 失败，未改动现有服务"
    exit 1
  fi

  actual_sha="$(sha256_of "$tarball_path")"
  if [ "$actual_sha" != "$ASSET_SHA256" ]; then
    log "哈希校验失败：${ASSET_FILE} 期望 ${ASSET_SHA256}，实际 ${actual_sha}；已中止且未改动现有服务"
    emit_result "update_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "$old_commit" false "SHA-256 校验失败（期望 ${ASSET_SHA256:0:12}，实际 ${actual_sha:0:12}），未改动现有服务"
    exit 1
  fi
  log "SHA-256 校验通过：${ASSET_FILE}（${actual_sha:0:16}...）"

  extract_dir="${TMP_DIR}/extract"
  mkdir -p "$extract_dir"
  if ! tar -xzf "$tarball_path" -C "$extract_dir" devpulse-hub; then
    log "解压 ${ASSET_FILE} 失败，未改动现有服务"
    emit_result "update_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "$old_commit" false "解压 ${ASSET_FILE} 失败，未改动现有服务"
    exit 1
  fi
  new_bin="${extract_dir}/devpulse-hub"
  chmod 0755 "$new_bin"

  if ! "$new_bin" --help >/dev/null 2>&1; then
    log "新二进制预检失败（--help 执行异常，可能架构不兼容或文件损坏），未改动现有服务"
    emit_result "update_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "$old_commit" false "新二进制预检失败（--help 退出非零），未改动现有服务"
    exit 1
  fi

  local backup_file=""
  if [ "$has_old_bin" -eq 1 ]; then
    mkdir -p "$BACKUP_DIR"
    local old_label="${old_commit:0:8}" ts prev_tmp
    [ -n "$old_label" ] || old_label="unknown"
    ts="$(date '+%Y%m%d%H%M%S')"
    backup_file="${BACKUP_DIR}/devpulse-hub.${ts}.${old_label}.bak"
    cp -p "$BIN_PATH" "$backup_file"
    prev_tmp="${BACKUP_DIR}/.devpulse-hub.prev.$$"
    ln -sfn "$backup_file" "$prev_tmp"
    mv -f "$prev_tmp" "${BACKUP_DIR}/devpulse-hub.prev"
    prune_backups
    log "已备份旧二进制：${backup_file}"
  fi

  log "原子替换二进制：${BIN_PATH}"
  if ! atomic_install_binary "$new_bin" "$BIN_PATH"; then
    log "替换二进制失败：${BIN_PATH}"
    emit_result "update_failed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "$old_commit" false "无法写入目标路径 ${BIN_PATH}"
    exit 1
  fi

  if [ "$NO_RESTART" -eq 1 ]; then
    log "已完成安装（--no-restart，跳过重启与健康校验）：${MANIFEST_TAG}（commit=${MANIFEST_COMMIT:0:8}）"
    emit_result "installed" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "" false "已安装 ${MANIFEST_TAG}（commit=${MANIFEST_COMMIT:0:8}，已跳过重启）"
    return 0
  fi

  local db_backups_before
  db_backups_before="$(list_db_backups)"
  if ! restart_service; then
    perform_auto_rollback "$has_old_bin" "$backup_file" "$old_commit" "重启服务 ${SERVICE_NAME} 失败" "$db_backups_before"
  fi

  if ! verify_health_strict "$MANIFEST_COMMIT" 1 "$HEALTH_TRIES" "$HEALTH_INTERVAL"; then
    perform_auto_rollback "$has_old_bin" "$backup_file" "$old_commit" "健康检查或提交号校验失败：${HEALTH_REASON}" "$db_backups_before"
  fi

  log "更新成功：${MANIFEST_TAG}（commit=${MANIFEST_COMMIT:0:8}，schema=${HEALTH_SCHEMA:-未知}，arch=${ARCH}）"
  emit_result "updated" "$MANIFEST_TAG" "$MANIFEST_COMMIT" "$HEALTH_COMMIT" false "更新成功：${MANIFEST_TAG}（commit=${MANIFEST_COMMIT:0:8}，arch=${ARCH}）"
}

parse_args "$@"
load_conf
apply_cli_overrides
validate_positive_int "KEEP_BACKUPS" "$KEEP_BACKUPS"
validate_positive_int "HEALTH_TRIES" "$HEALTH_TRIES"
validate_positive_int "HEALTH_INTERVAL" "$HEALTH_INTERVAL"
validate_positive_int "DOWNLOAD_TIMEOUT" "$DOWNLOAD_TIMEOUT"
detect_arch
resolve_data_dir

case "$SUBCMD" in
  check) cmd_check ;;
  update) cmd_update ;;
  rollback) cmd_rollback ;;
esac
