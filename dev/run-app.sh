#!/usr/bin/env bash
# Native run: core stack in Docker, server and worker on the Mac (docs/dev-setup.md).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

if [ ! -f .env ]; then
  echo "error: .env is missing. Run: cp .env.example .env, then replace the placeholders." >&2
  exit 1
fi

docker compose --profile core up -d --wait
cargo run -p wrapt-server -- migrate
echo "In another terminal run: pnpm --filter web dev   then open http://localhost:5173"
exec cargo run -p wrapt-server -- serve --with-worker
