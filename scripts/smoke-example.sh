#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
EXAMPLE_DIR="$ROOT_DIR/examples/basic"
SERVER_LOG="${TMPDIR:-/tmp}/effql-example-smoke.log"
server_pid=""

cleanup() {
  if [[ -n "$server_pid" ]]; then
    kill "$server_pid" >/dev/null 2>&1 || true
    wait "$server_pid" 2>/dev/null || true
  fi

  cd "$EXAMPLE_DIR"
  docker compose down -v >/dev/null 2>&1 || true
}

trap cleanup EXIT

cd "$ROOT_DIR"

PNPM=(corepack pnpm)

if [[ "${EFFQL_SKIP_BUILD:-0}" != "1" ]]; then
  cargo build --release --locked
fi

# The committed generated module must match what the Rust binary produces.
"${PNPM[@]}" --dir "$EXAMPLE_DIR" run check

cd "$EXAMPLE_DIR"
node --experimental-strip-types ./src/server.ts >"$SERVER_LOG" 2>&1 &
server_pid="$!"

for _ in {1..30}; do
  if curl -sf http://127.0.0.1:3000/users >/dev/null; then
    break
  fi
  sleep 1
done

curl -sf http://127.0.0.1:3000/users >/dev/null
curl -sf http://127.0.0.1:3000/users/11111111-1111-1111-1111-111111111111 >/dev/null
curl -sf -X POST http://127.0.0.1:3000/users \
  -H 'content-type: application/json' \
  -d '{"email":"smoke@example.com"}' >/dev/null

# users.email is UNIQUE: the typed constraint error becomes a 409.
status="$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:3000/users \
  -H 'content-type: application/json' \
  -d '{"email":"smoke@example.com"}')"
if [[ "$status" != "409" ]]; then
  echo "expected 409 for a duplicate email, got $status" >&2
  exit 1
fi
