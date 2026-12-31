#!/usr/bin/env bash
# 校验 macOS 应用包：整包签名、架构、动态库依赖、版本与启动冒烟。
# 用法：verify-macos-app.sh [--no-launch] <Miaomo.app> <arm64|x86_64> [版本号]
set -euo pipefail

SKIP_LAUNCH=0
if [ "${1:-}" = "--no-launch" ]; then
  SKIP_LAUNCH=1
  shift
fi

APP="$1"
ARCH="$2"
VERSION="${3:-}"
PLIST="$APP/Contents/Info.plist"
BIN="$APP/Contents/MacOS/$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$PLIST")"

# 只有链接器签名、没有整包封装时，下载后会被 Gatekeeper 判为「已损坏」且无法放行
codesign --verify --deep --strict --verbose=2 "$APP"

lipo -archs "$BIN" | tr ' ' '\n' | grep -qx "$ARCH" || {
  echo "架构不符：期望 $ARCH，实际 $(lipo -archs "$BIN")" >&2
  exit 1
}

# 禁止意外链接构建机 Homebrew / /usr/local 动态库，避免在用户机器启动即崩
if otool -L "$BIN" | grep -E '^[[:space:]]+/(opt/homebrew|usr/local)/'; then
  echo "二进制意外依赖非系统动态库，请检查构建环境" >&2
  exit 1
fi

if [ -n "$VERSION" ]; then
  ACTUAL="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$PLIST")"
  [ "$ACTUAL" = "$VERSION" ] || { echo "版本不符：期望 $VERSION，实际 $ACTUAL" >&2; exit 1; }
fi

if [ "$SKIP_LAUNCH" = "1" ]; then
  echo "[verify] $APP 签名、架构（${ARCH}）、动态库${VERSION:+、版本（${VERSION}）}均正常（跨架构模式跳过启动冒烟）"
  exit 0
fi

# 用独立主目录启动，不触碰已安装的 Miaomo / DevPulse；WebKit 存储只认 CFFIXED_USER_HOME
SANDBOX="$(mktemp -d)"
HOME="$SANDBOX" CFFIXED_USER_HOME="$SANDBOX" MIAOMO_DATA_DIR="$SANDBOX/data" "$BIN" >"$SANDBOX/app.log" 2>&1 &
PID=$!
cleanup() {
  kill "$PID" 2>/dev/null || true
  wait "$PID" 2>/dev/null || true
  rm -rf "$SANDBOX"
}
trap cleanup EXIT

for _ in $(seq 1 30); do
  kill -0 "$PID" 2>/dev/null || { echo "应用启动后退出：" >&2; cat "$SANDBOX/app.log" >&2; exit 1; }
  ([ -f "$SANDBOX/data/miaomo.db" ] || [ -f "$SANDBOX/data/devpulse.db" ]) && READY=1 && break
  sleep 1
done
[ "${READY:-}" = 1 ] || { echo "30 秒内未完成初始化" >&2; cat "$SANDBOX/app.log" >&2; exit 1; }
sleep 3
kill -0 "$PID" 2>/dev/null || { echo "应用初始化后崩溃：" >&2; cat "$SANDBOX/app.log" >&2; exit 1; }
echo "[verify] $APP 签名、架构（${ARCH}）、动态库${VERSION:+、版本（${VERSION}）}与启动均正常"
