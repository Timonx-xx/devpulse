#!/bin/sh
# 安装 miaomo-bot：从 GitHub 最新正式版下载，校验 SHA-256 后放入 ~/.local/bin，不需要管理员权限。
set -eu
REPO="Timonx-xx/miaomo"
VERSION="${MIAOMO_BOT_VERSION:-latest}"
DEST="${MIAOMO_BOT_INSTALL_DIR:-$HOME/.local/bin}"
fail() { echo "miaomo-bot 安装失败：$1" >&2; exit 1; }

case "$(uname -m)" in
  x86_64|amd64) arch=x86_64 ;;
  arm64|aarch64) arch=aarch64 ;;
  *) fail "不支持的处理器 $(uname -m)" ;;
esac
case "$(uname -s)" in
  Darwin) asset="miaomo-bot-macos-$arch" ;;
  Linux) asset="miaomo-bot-linux-$arch-musl" ;;
  *) fail "请在 Windows 上使用 install-bot.ps1" ;;
esac
if [ "$VERSION" = latest ]; then base="https://github.com/$REPO/releases/latest/download"
else base="https://github.com/$REPO/releases/download/$VERSION"; fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
get() { curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$2" "$1"; }
get "$base/$asset" "$tmp/$asset" || fail "下载失败，请检查网络"
get "$base/$asset.sha256" "$tmp/$asset.sha256" || fail "缺少校验文件"
want="$(awk '{print $1; exit}' "$tmp/$asset.sha256")"
if command -v sha256sum >/dev/null 2>&1; then got="$(sha256sum "$tmp/$asset" | awk '{print $1}')"
else got="$(shasum -a 256 "$tmp/$asset" | awk '{print $1}')"; fi
[ -n "$want" ] && [ "$want" = "$got" ] || fail "SHA-256 校验不一致"

mkdir -p "$DEST"
chmod 755 "$tmp/$asset"
mv -f "$tmp/$asset" "$DEST/.miaomo-bot.new"
mv -f "$DEST/.miaomo-bot.new" "$DEST/miaomo-bot"
echo "已安装 $DEST/miaomo-bot"
case ":$PATH:" in
  *":$DEST:"*) ;;
  *) echo "请把 $DEST 加入 PATH，或直接使用完整路径" ;;
esac
