#!/usr/bin/env bash
# Fresh Linux installation. Re-running repairs startup without replacing data or secrets.
set -euo pipefail
umask 077
die() { echo "$*" >&2; exit 1; }
domain=${1:-}
[[ $# == 1 && ${#domain} -le 253 && $domain =~ ^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$ ]] ||
  die '用法 bash install-hub.sh hub.example.com（仅小写域名，不带协议或端口）'
[[ $(uname -s) == Linux ]] || die '请在 Linux 服务器上执行'
case $(uname -m) in
  x86_64|aarch64) arch=$(uname -m);;
  *) die '仅支持 x86_64 / aarch64';;
esac
for cmd in curl docker sha256sum tar openssl flock; do
  command -v "$cmd" >/dev/null || die "缺少 $cmd"
done
docker compose version >/dev/null
docker info >/dev/null
unset COMPOSE_FILE COMPOSE_PROJECT_NAME
dir="$HOME/miaomo-hub"
mkdir -p "$dir"
cd "$dir"
exec 9>.install.lock
flock -n 9 || die '另一个安装进程正在运行'
if [[ ! -f compose.yaml ]]; then
  shopt -s dotglob nullglob
  for entry in *; do
    [[ $entry == .install.lock ]] || die "$dir 非空，拒绝覆盖"
  done
  shopt -u dotglob nullglob
  [[ -z $(docker ps -aq --filter label=com.docker.compose.project=miaomo-hub) ]] || die '已有同名服务'
  [[ -z $(docker volume ls -q --filter label=com.docker.compose.project=miaomo-hub) ]] || die '检测到旧数据卷，请先恢复原配置'
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  base=https://github.com/Timonx-xx/miaomo/releases/latest/download
  asset=miaomo-hub-linux-$arch-musl.tar.gz
  (
    cd "$tmp"
    for name in "$asset" miaomo-hub-SHA256SUMS.txt; do
      curl -fsSL --proto '=https' --retry 3 "$base/$name" -o "$name"
    done
    awk -v file="$asset" '$2 == file {print $1 "  " file}' miaomo-hub-SHA256SUMS.txt | sha256sum -c -
    tar -xzf "$asset" devpulse-hub
    chmod 755 devpulse-hub
  )
  token=$(openssl rand -hex 24)
  printf 'MIAOMO_HUB_SETUP_TOKEN=%s\n' "$token" >hub.env
  printf '%s {\n  reverse_proxy hub:7878\n}\n' "$domain" >Caddyfile
  mkdir server
  cp "$tmp/devpulse-hub" server/
  cat >server/Dockerfile <<'DOCKER'
FROM alpine:3.23
RUN mkdir /state && chown 10001:10001 /state
COPY --chmod=755 devpulse-hub /usr/local/bin/
USER 10001:10001
WORKDIR /state
ENTRYPOINT ["/usr/local/bin/devpulse-hub"]
DOCKER
  cat >compose.yaml <<'YAML'
services:
  hub:
    build: ./server
    restart: unless-stopped
    env_file: hub.env
    environment:
      MIAOMO_HUB_LISTEN: 0.0.0.0:7878
      MIAOMO_HUB_DATA: /state
    volumes:
      - state:/state
    healthcheck:
      test: ["CMD", "/usr/local/bin/devpulse-hub", "--healthcheck"]
      interval: 10s
      timeout: 5s
      retries: 6
  proxy:
    image: caddy:2-alpine
    restart: unless-stopped
    depends_on:
      hub:
        condition: service_healthy
    ports: ["80:80", "443:443"]
    volumes:
      - ./Caddyfile:/etc/caddy/Caddyfile:ro
      - certificates:/data
volumes:
  state:
  certificates:
YAML
fi
[[ -f hub.env && -f server/devpulse-hub && $(head -1 Caddyfile) == "$domain {" ]] ||
  die '目录已有其他部署或域名不一致，未修改'
compose() { docker compose -p miaomo-hub -f compose.yaml "$@"; }
compose up -d --build
url="https://$domain"
echo "等待 $url/api/health，首次签发证书可能需要几分钟"
for _ in {1..45}; do
  if health=$(curl -fsS --max-time 5 "$url/api/health" 2>/dev/null) &&
    [[ $health == *'"service":"devpulse-hub"'* && $health == *'"ok":true'* ]]; then
    echo "Hub 已就绪 $url （配置目录 $dir）"
    if [[ $health == *'"initialized":false'* && $health == *'"setup_token_required":true'* ]]; then
      echo '在 Miaomo「自己部署中心」创建管理员。请勿分享初始化口令'
      cut -d= -f2 hub.env
    elif [[ $health == *'"initialized":true'* ]]; then
      echo '已初始化，在已连接设备的「设备授权」生成配对码，或执行 docker compose exec hub devpulse-hub pair 用户名'
    else
      die '未确认初始化保护，请检查 hub.env'
    fi
    exit 0
  fi
  sleep 3
done
die "HTTPS 检查失败。请检查 DNS、80/443、防火墙及 cd $dir && docker compose logs，修复后重跑原命令"
