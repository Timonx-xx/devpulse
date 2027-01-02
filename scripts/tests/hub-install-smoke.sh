#!/usr/bin/env bash
# Run only on an isolated Linux CI runner with Docker and free ports 80/443.
set -euo pipefail
export HOME
HOME=$(mktemp -d)
dir="$HOME/miaomo-hub"
compose() { docker compose -p miaomo-hub -f "$dir/compose.yaml" "$@"; }
cleanup() {
  if [[ -f "$dir/compose.yaml" ]]; then
    compose logs --tail 20 proxy || true
    compose down -v
  fi
  rm -rf "$HOME"
}
trap cleanup EXIT
if scripts/install-hub.sh 'host.example;id'; then exit 1; fi
# Caddy issues localhost certificates with its own local CA. Trust only in this test.
export CURL_CA_BUNDLE="$HOME/ca.pem"
cp /etc/ssl/certs/ca-certificates.crt "$CURL_CA_BUNDLE"
(
  for _ in {1..120}; do
    if compose cp proxy:/data/caddy/pki/authorities/local/root.crt "$HOME/root.crt" 2>/dev/null; then
      cat "$HOME/root.crt" >>"$CURL_CA_BUNDLE"
      exit 0
    fi
    sleep 1
  done
  exit 1
) &
ca_pid=$!
scripts/install-hub.sh hub.localhost >"$HOME/first"
wait "$ca_pid"
grep -Eq '^[a-f0-9]{48}$' "$HOME/first"
[[ $(stat -c %a "$dir/hub.env") == 600 ]]
curl -fsS https://hub.localhost/api/health | jq -e '.ok and .setup_token_required and (.initialized | not)'
[[ -z $(compose port hub 7878 2>/dev/null || true) ]]
compose exec -T hub touch /state/keep
compose down
scripts/install-hub.sh hub.localhost >"$HOME/again"
cmp <(tail -1 "$HOME/first") <(tail -1 "$HOME/again")
compose exec -T hub test -f /state/keep
if scripts/install-hub.sh other.localhost; then exit 1; fi
