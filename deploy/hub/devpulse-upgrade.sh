#!/usr/bin/env bash
# DevPulse Hub 更新脚本（部署模板）：供更新面板或管理员在服务器上调用。
#
#   devpulse-upgrade.sh check     只检查，不改动任何代码；标准输出为一行 JSON
#   devpulse-upgrade.sh upgrade   拉取目标分支、重建容器并等待健康检查
#
# status 取值：
#   up_to_date         远端版本已取到，且与本地一致、上次升级已完成
#   update_available   远端有新版本
#   upgrade_incomplete 代码已更新，但正在运行的程序不是用它构建的，或上次重建、健康检查没有成功
#   check_failed       没有取到远端或本地版本，reason 写明原因（退出码 1），不得当作最新
#   upgrade_failed     升级没有完成，reason 写明原因（退出码 1）
#
# 配置见 upgrade.conf.example，默认读取 /etc/devpulse-upgrade.conf。
set -uo pipefail

CONF="${DEVPULSE_UPGRADE_CONF:-/etc/devpulse-upgrade.conf}"
DEPLOY_DIR=/opt/DevPulse
REMOTE=origin
BRANCH=main
LOG_FILE=/var/log/devpulse-upgrade.log
STATE_DIR=/var/lib/devpulse-upgrade
HEALTH_URL=http://127.0.0.1:7878/api/health
HEALTH_TRIES=60
GIT_TIMEOUT=30
BUILD_TIMEOUT=1800
IMAGE_REPO=
PULL_TIMEOUT=300
SWITCH_TIMEOUT=120
HEARTBEAT=20
ROLLBACK_HINT="可能已迁移数据库，不自动回滚。请查看 docker compose logs，保留故障卷，按 docs/hub-deploy.md 恢复冷备和旧镜像"

# 已删除的旧分支：配置里写着它们时自动改为 main。
LEGACY_BRANCHES="v2-rust"

export GIT_TERMINAL_PROMPT=0
export GIT_SSH_COMMAND="${GIT_SSH_COMMAND:-ssh -o BatchMode=yes -o ConnectTimeout=10}"

# 去掉地址里的账号信息，日志与 JSON 都经过这里。
redact() { sed -E 's#(://)[^/@[:space:]]*@#\1***@#g'; }

log() {
  local line
  line="$(date '+%Y-%m-%d %H:%M:%S') $(printf '%s' "$*" | redact)"
  { mkdir -p "$(dirname "$LOG_FILE")" && printf '%s\n' "$line" >>"$LOG_FILE"; } 2>/dev/null
  printf '%s\n' "$line" >&2
}

# 只按 KEY=VALUE 读取，不执行配置文件。
load_conf() {
  [ -f "$CONF" ] || return 0
  local key value
  while IFS='=' read -r key value || [ -n "$key" ]; do
    key="$(printf '%s' "$key" | tr -d '[:space:]')"
    value="$(printf '%s' "$value" | sed -E 's/[[:space:]]+#.*$//; s/^[[:space:]"'\'']+//; s/[[:space:]"'\'']+$//')"
    [ -n "$value" ] || continue
    case "$key" in
      DEPLOY_DIR) DEPLOY_DIR="$value" ;;
      REMOTE) REMOTE="$value" ;;
      BRANCH) BRANCH="$value" ;;
      LOG_FILE) LOG_FILE="$value" ;;
      STATE_DIR) STATE_DIR="$value" ;;
      HEALTH_URL) HEALTH_URL="$value" ;;
      HEALTH_TRIES) HEALTH_TRIES="$value" ;;
      IMAGE_REPO|PULL_TIMEOUT|GIT_TIMEOUT|BUILD_TIMEOUT|SWITCH_TIMEOUT|HEARTBEAT|CARGO_HTTP_TIMEOUT|CARGO_NET_RETRY|CARGO_NET_OFFLINE)
        export "$key=$value" ;;
    esac
  done <"$CONF"
}

migrate_branch() {
  local old name legacy backup tmp
  old="$BRANCH"
  name="${old#refs/heads/}"
  name="${name#"$REMOTE"/}"
  BRANCH="$name"
  for legacy in $LEGACY_BRANCHES; do
    [ "$name" = "$legacy" ] || continue
    BRANCH=main
    backup="$CONF.bak-$(date +%Y%m%d%H%M%S)"
    tmp="$CONF.tmp.$$"
    # 先写临时文件再覆盖内容，保留原文件的属主与权限。
    if cp -p "$CONF" "$backup" 2>/dev/null &&
      sed -E 's/^([[:space:]]*BRANCH[[:space:]]*=).*/\1main/' "$CONF" 2>/dev/null >"$tmp" &&
      cat "$tmp" 2>/dev/null >"$CONF"; then
      log "旧分支 $old 已删除，配置已改为跟踪 main（原配置备份：${backup}）"
    else
      log "旧分支 $old 已删除，本次改用 main；配置文件无法写入，请手动把 $CONF 里的 BRANCH 改为 main"
    fi
    rm -f "$tmp" 2>/dev/null
  done
}

git_in() { git -C "$DEPLOY_DIR" "$@"; }

# 有 timeout 命令时限时，避免网络不通时一直挂着。
git_net() {
  if command -v timeout >/dev/null 2>&1; then
    timeout -k 10 "$GIT_TIMEOUT" git -C "$DEPLOY_DIR" "$@"
  else
    git_in "$@"
  fi
}

json_str() { printf '%s' "$1" | redact | tr '\n\r\t' '   ' | tr -d '\000-\037' | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'; }

report() { # status reason
  printf '{"status":"%s","branch":"%s","local":"%s","remote":"%s","reason":"%s","checked_at":%s000}\n' \
    "$1" "$(json_str "$BRANCH")" "$LOCAL_REV" "$REMOTE_REV" "$(json_str "$2")" "$(date +%s)"
}

LOCAL_REV=""
REMOTE_REV=""
REASON=""

# 取本地与远端版本；任何一个取不到都返回失败，并把原因写进 REASON。
read_versions() {
  local out code errfile
  if ! out="$(git_in rev-parse --verify HEAD 2>&1)"; then
    REASON="读取本地版本失败（${DEPLOY_DIR}）：$out"
    return 1
  fi
  LOCAL_REV="$out"
  errfile="$(mktemp)" || { REASON="无法创建临时文件"; return 1; }
  out="$(git_net ls-remote "$REMOTE" "refs/heads/$BRANCH" 2>"$errfile")"
  code=$?
  if [ "$code" -ne 0 ]; then
    REASON="连接远端仓库失败：$(tail -n 3 "$errfile")"
    [ "$code" -ne 124 ] || REASON="连接远端仓库超时（${GIT_TIMEOUT} 秒）"
    rm -f "$errfile"
    return 1
  fi
  rm -f "$errfile"
  REMOTE_REV="$(printf '%s\n' "$out" | awk -v ref="refs/heads/$BRANCH" '$2 == ref { print $1; exit }')"
  if ! printf '%s' "$REMOTE_REV" | grep -Eq '^([0-9a-f]{40}|[0-9a-f]{64})$'; then
    REMOTE_REV=""
    REASON="远端没有返回分支 $BRANCH 的版本，请确认分支名和仓库地址"
    return 1
  fi
}

# 源码已是最新时，核对容器是否真的用它构建；healthy 只说明有程序在运行，不说明是哪一版。
running_matches() {
  local body rev
  if ! body="$(curl -fsS --max-time 5 "$HEALTH_URL" 2>/dev/null)"; then
    REASON="代码已是 ${LOCAL_REV:0:8}，但连不上正在运行的服务（${HEALTH_URL}）"
    return 1
  fi
  if ! grep -Eq '"ok"[[:space:]]*:[[:space:]]*true' <<<"$body"; then
    REASON="健康检查未通过"
    return 1
  fi
  case "$body" in
    *'"commit"'*) ;;
    *)
      REASON="代码已是 ${LOCAL_REV:0:8}，但正在运行的仍是旧程序（没有上报构建提交），请执行升级以重建容器"
      return 1
      ;;
  esac
  rev="$(printf '%s' "$body" | sed -nE 's/.*"commit"[[:space:]]*:[[:space:]]*"([0-9a-f]{7,64})".*/\1/p')"
  # 自行构建时没有传入提交，无从核对，不拦截。
  if [ -z "$rev" ]; then
    if [ "${1:-}" != strict ] && grep -Eq '"commit"[[:space:]]*:[[:space:]]*null' <<<"$body"; then
      return 0
    fi
    REASON="无法确认运行中的构建提交"
    return 1
  fi
  if [ "${1:-}" = strict ] && [ "$LOCAL_REV" != "$rev" ]; then
    REASON="运行中的提交 $rev 与目标完整提交 $LOCAL_REV 不一致"
    return 1
  fi
  case "$LOCAL_REV" in
    "$rev"*) return 0 ;;
  esac
  REASON="代码已是 ${LOCAL_REV:0:8}，但正在运行的程序由 ${rev:0:8} 构建，请执行升级以重建容器"
  return 1
}

cmd_check() {
  if ! read_versions; then
    log "检查失败：$REASON"
    report check_failed "$REASON"
    return 1
  fi
  if [ -f "$STATE_DIR/lock" ] && command -v flock >/dev/null && ! flock -n "$STATE_DIR/lock" true; then
    report upgrade_incomplete "升级进行中，请勿重复点击，查看 $LOG_FILE"
  elif [ "$LOCAL_REV" != "$REMOTE_REV" ]; then
    log "发现新版本：${LOCAL_REV:0:8} → ${REMOTE_REV:0:8}（${BRANCH}）"
    report update_available ""
  elif [ -f "$STATE_DIR/incomplete" ]; then
    report upgrade_incomplete "代码已是 ${LOCAL_REV:0:8}，但上次重建或健康检查没有成功，请重新执行升级"
  elif ! running_matches; then
    log "$REASON"
    report upgrade_incomplete "$REASON"
  else
    report up_to_date ""
  fi
}

fail() {
  log "升级失败：$1"
  report upgrade_failed "$1"
  exit 1
}

# 用 FIFO 实时消费 Compose 输出。timeout 单独管理命令进程组，TERM 也会转发给子进程。
run_stage() {
  local stage=$1 limit=$2 hint=$3 dir pid="" line rc cancelled=0 start=$SECONDS next=$HEARTBEAT
  shift 3
  dir=$(mktemp -d) || fail "无法创建日志目录"
  mkfifo "$dir/output" || { rmdir "$dir"; fail "无法创建日志管道"; }
  log "$stage 开始，升级 PID=$$，限时 ${limit}s，请勿重复点击"
  trap 'cancelled=1; if [ -n "${pid:-}" ]; then kill -TERM "$pid" 2>/dev/null || :; fi' TERM INT HUP
  timeout -k 10 "$limit" "$@" >"$dir/output" 2>&1 &
  exec 8<"$dir/output"
  pid=$!
  if (( cancelled )); then kill -TERM "$pid" 2>/dev/null || :; fi
  while :; do
    local remaining=$((next - (SECONDS - start)))
    if (( remaining < 1 )); then remaining=1; fi
    IFS= read -r -t "$remaining" line
    rc=$?
    if [ -n "$line" ]; then log "$line"; fi
    if (( rc > 0 && rc <= 128 )); then break; fi
    if (( SECONDS - start >= next )); then
      log "$stage 心跳，升级 PID=$$，已用 $((SECONDS-start))/${limit}s"
      next=$((SECONDS-start+HEARTBEAT))
    fi
  done <&8
  exec 8<&-
  wait "$pid"
  rc=$?
  trap - TERM INT HUP
  rm -f "$dir/output"
  rmdir "$dir"
  if (( cancelled )); then fail "$stage 已取消。$hint"; fi
  case "$rc" in
    0) log "$stage 完成" ;;
    124|137) fail "$stage 超时（${limit}s）。$hint" ;;
    *) fail "$stage 失败（退出码 $rc），详见 $LOG_FILE。$hint" ;;
  esac
}

cmd_upgrade() {
  local n
  for n in "$PULL_TIMEOUT" "$GIT_TIMEOUT" "$BUILD_TIMEOUT" "$SWITCH_TIMEOUT" "$HEARTBEAT" "$HEALTH_TRIES"; do
    [[ "$n" =~ ^[1-9][0-9]{0,5}$ ]] || fail "超时、心跳和健康检查次数须为正整数（最多六位）"
  done
  if ! command -v timeout >/dev/null || ! command -v flock >/dev/null; then
    fail "升级需要 GNU timeout 和 flock"
  fi
  mkdir -p "$STATE_DIR" 2>/dev/null || fail "无法写入状态目录 $STATE_DIR"
  exec 9>"$STATE_DIR/lock" || fail "无法创建锁文件"
  flock -n 9 || fail "已有升级正在进行，请勿重复点击"
  if ! read_versions; then fail "$REASON"; fi
  if [ "$LOCAL_REV" = "$REMOTE_REV" ] && [ ! -f "$STATE_DIR/incomplete" ] && running_matches; then
    log "已是最新：${LOCAL_REV:0:8}（${BRANCH}）"
    report up_to_date ""
    return 0
  fi

  local dirty out ref tries=0
  dirty="$(git_in -c core.quotePath=false status --porcelain --untracked-files=no 2>&1)" || fail "读取工作区状态失败：$dirty"
  [ -z "$dirty" ] || fail "部署目录有本地改动，未做任何修改：${dirty}。请把自定义项移到 docker-compose.override.yml 或 .env 后重试"

  # 写明 refspec：旧的单分支克隆只会拉已删除的旧分支。
  out="$(git_net fetch --no-tags "$REMOTE" "+refs/heads/$BRANCH:refs/remotes/$REMOTE/$BRANCH" 2>&1)" || fail "拉取代码失败：$out"
  REMOTE_REV="$(git_in rev-parse --verify "refs/remotes/$REMOTE/$BRANCH" 2>/dev/null)" || fail "拉取后没有找到分支 $BRANCH"

  printf '%s\n' "$REMOTE_REV" >"$STATE_DIR/incomplete" || fail "无法写入状态目录 $STATE_DIR"
  ref="refs/devpulse-upgrade/$(date +%Y%m%d%H%M%S)"
  git_in update-ref "$ref" "$LOCAL_REV" || fail "无法保留升级前版本"
  if git_in show-ref --verify --quiet "refs/heads/$BRANCH"; then
    git_in update-ref "$ref-$BRANCH" "refs/heads/$BRANCH" || fail "无法保留本地 $BRANCH 分支"
  fi
  out="$(git_in checkout -B "$BRANCH" "refs/remotes/$REMOTE/$BRANCH" 2>&1)" || fail "切换到 $BRANCH 失败：$out"
  log "代码已更新：${LOCAL_REV:0:8} → ${REMOTE_REV:0:8}（升级前版本保留在 ${ref}）"
  LOCAL_REV="$REMOTE_REV"

  cd "$DEPLOY_DIR" || fail "无法进入部署目录"
  export DEVPULSE_BUILD_COMMIT="$LOCAL_REV" BUILDKIT_PROGRESS=plain
  if [ -n "$IMAGE_REPO" ]; then
    [[ "$IMAGE_REPO" =~ ^ghcr\.io/[a-z0-9._-]+/[a-z0-9._-]+$ ]] || fail "IMAGE_REPO 请填小写 ghcr.io/组织/镜像名，不含标签或凭据"
    export DEVPULSE_HUB_IMAGE="$IMAGE_REPO:sha-$LOCAL_REV"
    out=$(timeout -k 10 "$SWITCH_TIMEOUT" docker compose config --images devpulse-hub) || fail "无法解析 Compose 镜像，未切换容器"
    [ "$out" = "$DEVPULSE_HUB_IMAGE" ] || fail "Compose 未采用目标镜像，请检查模板和 override，未切换容器"
    run_stage 拉取镜像 "$PULL_TIMEOUT" "未切换容器，无需回滚。请检查 Actions 构建、平台和 GHCR 读取权限" \
      docker pull "$DEVPULSE_HUB_IMAGE"
    out=$(timeout -k 10 "$SWITCH_TIMEOUT" docker image inspect -f '{{index .Config.Labels "org.opencontainers.image.revision"}}' "$DEVPULSE_HUB_IMAGE") || fail "无法读取镜像标签，未切换容器"
    [ "$out" = "$LOCAL_REV" ] || fail "镜像 revision 与目标提交不符，未切换容器"
  else
    # 防止 .env 遗留的远端标签被本地构建覆盖。
    export DEVPULSE_HUB_IMAGE=""
    run_stage 构建 "$BUILD_TIMEOUT" "未切换容器，旧服务保持原状，无需回滚。请检查 crates.io 网络或离线缓存后重试" \
      docker compose build devpulse-hub
  fi
  run_stage 切换 "$SWITCH_TIMEOUT" "$ROLLBACK_HINT" \
    docker compose up -d --no-build --pull never devpulse-hub
  until running_matches strict; do
    tries=$((tries + 1))
    log "等待健康检查与提交匹配（$tries/$HEALTH_TRIES）：$REASON"
    [ "$tries" -lt "$HEALTH_TRIES" ] || fail "健康检查超时：$REASON。$ROLLBACK_HINT"
    sleep 2
  done
  rm -f "$STATE_DIR/incomplete" || fail "无法清除升级标记"
  log "升级完成：${LOCAL_REV:0:8}（${BRANCH}）"
  report up_to_date ""
}

load_conf
case "${1:-}" in
  check) migrate_branch; cmd_check ;;
  upgrade) migrate_branch; cmd_upgrade ;;
  *) echo "用法：$(basename "$0") check | upgrade" >&2; exit 2 ;;
esac
