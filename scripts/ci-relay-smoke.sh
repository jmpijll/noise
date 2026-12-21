#!/usr/bin/env bash
set -euo pipefail

# Smoke-test a built scratch `relay` image under compose.yaml hardening.
# Prints structured status diagnostics only (never raw container/host logs).

if [[ $# -ne 1 || -z "$1" ]]; then
  echo "Usage: $0 <image-ref>" >&2
  exit 2
fi

img="$(docker image inspect -f '{{.Id}}' -- "$1")"
container=
vol=
phase="setup"

fail() {
  local status="unknown" exit_code="unknown"
  if [[ -n "$container" ]]; then
    status="$(docker inspect -f '{{.State.Status}}' "$container" 2>/dev/null || echo unknown)"
    exit_code="$(docker inspect -f '{{.State.ExitCode}}' "$container" 2>/dev/null || echo unknown)"
  fi
  echo "::error::Relay image smoke test failed during $phase for $img (container status=$status, exit_code=$exit_code): $1" >&2
  exit 1
}

cleanup() {
  # Only remove IDs Docker allocated to this run, even on a shared daemon.
  if [[ -n "$container" ]]; then docker rm -f "$container" >/dev/null; fi
  if [[ -n "$vol" ]]; then docker volume rm "$vol" >/dev/null; fi
}
trap cleanup EXIT

vol="$(docker volume create)"

hardened=(
  --read-only
  --cap-drop=ALL
  --security-opt=no-new-privileges:true
  --tmpfs /tmp:rw,noexec,nosuid,nodev,size=32m
  -v "$vol:/data"
)

phase="init"
docker run --rm "${hardened[@]}" "$img" init /data/identity >/dev/null 2>&1 \
  || fail "noise-server init failed inside hardened container"

phase="bootstrap"
docker run --rm "${hardened[@]}" "$img" bootstrap /data/identity >/dev/null 2>&1 \
  || fail "noise-server bootstrap failed inside hardened container"

phase="start"
container="$(docker run -d \
  "${hardened[@]}" \
  -p 127.0.0.1::8080 \
  -e NOISE_NATIVE_TRANSPORT=udp \
  -e NOISE_WEB_HTTP_ADDR=0.0.0.0:8080 \
  -e NOISE_WEB_ORIGINS=https://noise.example \
  -e NOISE_RTC_ADDR=0.0.0.0:47991 \
  -e NOISE_RTC_PUBLIC_ADDR=127.0.0.1:47991 \
  -e NOISE_VOICE_PREVIEW=1 \
  -e NOISE_STREAMING_V1=1 \
  "$img")"

web_addr="$(docker port "$container" 8080/tcp | head -n1)"
[[ -n "$web_addr" ]] || fail "could not resolve published web port"

phase="readiness"
ready=false
for _ in $(seq 1 30); do
  if [[ "$(docker inspect -f '{{.State.Running}}' "$container" 2>/dev/null || echo false)" != "true" ]]; then
    fail "container exited before becoming healthy"
  fi
  if docker exec "$container" /usr/local/bin/noise-server check /data/identity 127.0.0.1:47990 >/dev/null 2>&1 \
    && [[ "$(curl -fsS --connect-timeout 2 --max-time 5 "http://$web_addr/health" 2>/dev/null || true)" == '{"ok":true}' ]]; then
    ready=true
    break
  fi
  sleep 0.5
done
[[ "$ready" == "true" ]] || fail "native check and /health did not both succeed within 30 attempts"

phase="client-html"
client_html="$(curl -fsS --connect-timeout 2 --max-time 5 "http://$web_addr/client/")" \
  || fail "GET /client/ failed"
grep -qi '<!doctype html' <<<"$client_html" || fail "/client/ response missing HTML doctype"
grep -Fq '<meta name="noise-build" content="' <<<"$client_html" || fail "/client/ response missing noise-build metadata"

phase="shutdown"
docker stop --time 10 "$container" >/dev/null
exit_code="$(docker inspect -f '{{.State.ExitCode}}' "$container")"
[[ "$exit_code" -eq 0 ]] || fail "expected clean SIGTERM exit code 0, got $exit_code"

echo "PASS hardened scratch relay smoke test ($img)"
