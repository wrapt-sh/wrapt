# shellcheck shell=bash
# Sourced by dev/e2e.sh: the server and the command line tool the journeys run.

# Sets SERVER_BIN and CLI_BIN from WRAPT_SERVER_BIN and WRAPT_CLI_BIN and builds only what is not
# named: a build of both would replace a server without plugins in target/debug by the default one.
# Needs $root.
e2e_binaries() {
  local target="${CARGO_TARGET_DIR:-$root/target}" packages=()
  SERVER_BIN="${WRAPT_SERVER_BIN:-}"
  CLI_BIN="${WRAPT_CLI_BIN:-}"
  if [ -z "$SERVER_BIN" ]; then
    if [ "${WRAPT_E2E_CORE:-}" = "1" ]; then
      echo "FAIL: WRAPT_E2E_CORE=1 needs WRAPT_SERVER_BIN, a server without plugins" >&2
      return 1
    fi
    packages+=(-p wrapt-server)
    SERVER_BIN="$target/debug/wrapt-server"
  fi
  if [ -z "$CLI_BIN" ]; then
    packages+=(-p wrapt-cli)
    CLI_BIN="$target/debug/wrapt"
  fi
  if [ "${#packages[@]}" -gt 0 ]; then
    echo "== building ${packages[*]}"
    cargo build --locked "${packages[@]}"
  fi
}
