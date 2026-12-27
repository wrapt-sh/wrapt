#!/usr/bin/env bash
# Native TUI launch, deliberately sharing the driver's stores, endpoints and runtime credentials.
set -euo pipefail
set -a
# shellcheck source=/dev/null
. /etc/wrapt/agent.env
set +a
cd /data/workspace
case "$1" in
  claude) exec claude --resume "$2" --model claude-sonnet-5-5 ;;
  codex) exec codex resume "$2" --no-daemon -c check_for_update_on_startup=false ;;
  *) echo "unknown agent: $1" >&2; exit 2 ;;
esac
