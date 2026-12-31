#!/usr/bin/env bash
# u-20-toolchains: every toolchain of ADR-0051's "Toolchains" row is installed at the version in
# versions.toml and recorded in image.json; the environment reaches every kind of process; the dev
# user can build and run hello-worlds and install more, all with the network disabled.
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

# --network none: nothing below may need the network.
c="$(u_start toolchains --network none)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"

want() { docker exec "$c" bash -c ". /usr/local/lib/wrapt/lib/common.sh; version $1"; }
img() { docker exec "$c" jq -r ".tools.$1" /etc/wrapt/image.json; }
as_dev() { docker exec -u dev -w /data/workspace "$c" "$@"; }
dev_sh() { as_dev bash -c "$1"; }
# check_ver <name> <versions.toml key> <image.json key> <command printing the version>
check_ver() {
  local name="$1" key="$2" jkey="$3" cmd="$4" w
  w="$(want "$key")"
  t_eq "$name $w (installed, as dev)" "$w" "$(dev_sh "$cmd" 2>&1 | tail -1)"
  t_eq "image.json records $name" "$w" "$(img "$jkey")"
}

# --- mise, Node, corepack ---------------------------------------------------------------------------
t_check "mise is on PATH for dev" as_dev sh -c 'command -v mise'
check_ver "mise" tools.mise.version mise 'mise --version | grep -oE "^[0-9.]+"'
check_ver "node (default 24)" mise.node_default node24 'mise exec node@$(. /usr/local/lib/wrapt/lib/common.sh; version mise.node_default) -- node --version | tr -d v'
t_eq "default node is 24" "$(want mise.node_default)" "$(as_dev node --version | tr -d v)"
t_eq "image.json default node" "$(want mise.node_default)" "$(img node)"
t_eq "node 22 is installed" "$(want mise.node_alt)" "$(as_dev mise exec node@"$(want mise.node_alt)" -- node --version | tr -d v)"
t_eq "image.json records node 22" "$(want mise.node_alt)" "$(img node22)"
t_check "node default major is 24" as_dev sh -c 'node --version | grep -q "^v24\."'
# npm 11 replaces the npm10 that ships inside Node 22 (GHSA-ghv9-86vm-4v8m: cross-spawn 7.0.6 bundled).
t_eq "npm under Node 22 is the pinned npm" "$(want tools.npm.version)" "$(as_dev mise exec node@"$(want mise.node_alt)" -- npm --version)"
t_check "npm under Node 22 is 11.x" as_dev sh -c 'mise exec node@$(. /usr/local/lib/wrapt/lib/common.sh; version mise.node_alt) -- npm --version | grep -q "^11\."'
t_eq "image.json records npm under Node 22" "$(want tools.npm.version)" "$(img npm22)"
t_check "npm of the default Node 24 is 11.x" as_dev sh -c 'npm --version | grep -q "^11\."'
t_eq "no cross-spawn below the Node 22 install" "" "$(docker exec "$c" find "/opt/mise/installs/node/$(want mise.node_alt)" -type d -name cross-spawn)"
t_eq "pnpm runs under Node 22" "$(want corepack.pnpm)" "$(dev_sh 'cd /tmp && mise exec node@$(. /usr/local/lib/wrapt/lib/common.sh; version mise.node_alt) -- pnpm --version' 2>&1 | tail -1)"
t_check "pnpm is 11.x" as_dev sh -c 'cd /tmp && pnpm --version | grep -q "^11\."'
check_ver "pnpm (corepack, offline)" corepack.pnpm pnpm 'cd /tmp && pnpm --version'
check_ver "yarn (corepack, offline)" corepack.yarn yarn 'cd /tmp && yarn --version'
# Bun and cargo-binstall come with the upstream layer; u-47 checks that they are absent without it.
upstream=0; image_has_tool cargo-binstall && upstream=1
if [ "$upstream" = 1 ]; then
  bun="$(docker exec "$c" bash -c 'VERSIONS_TOML=/usr/local/lib/wrapt/layers/upstream/versions.toml; . /usr/local/lib/wrapt/lib/common.sh; version mise.bun')"
  t_eq "bun $bun (installed, as dev)" "$bun" "$(dev_sh 'bun --version' 2>&1 | tail -1)"
  t_eq "image.json records bun" "$bun" "$(img bun)"
  t_check "bunx is installed" as_dev sh -c 'command -v bunx'
fi
check_ver "go" mise.go go 'go version | grep -oE "go[0-9]+\.[0-9]+(\.[0-9]+)?" | head -1 | sed s/^go//'
t_check "go is 1.26" as_dev sh -c 'go version | grep -q "go1\.26\."'
check_ver "python (default 3.13)" mise.python_default python313 'mise exec python@$(. /usr/local/lib/wrapt/lib/common.sh; version mise.python_default) -- python --version | cut -d" " -f2'
t_eq "default python3 is 3.13" "$(want mise.python_default)" "$(as_dev python3 --version | cut -d' ' -f2)"
t_eq "image.json default python" "$(want mise.python_default)" "$(img python)"
t_eq "python 3.12 is installed" "$(want mise.python_alt)" "$(as_dev mise exec python@"$(want mise.python_alt)" -- python --version | cut -d' ' -f2)"
t_eq "image.json records python 3.12" "$(want mise.python_alt)" "$(img python312)"
check_ver "uv" mise.uv uv 'uv --version | cut -d" " -f2'

# --- Rust ---------------------------------------------------------------------------------------------
check_ver "rustc" rust.toolchain rustc 'rustc --version | cut -d" " -f2'
check_ver "cargo" rust.toolchain cargo 'cargo --version | cut -d" " -f2'
# clippy is 0.1.<rustc minor>; rustfmt has its own version, so it is compared with image.json.
rust_minor="$(want rust.toolchain | cut -d. -f2)"
t_eq "clippy 0.1.$rust_minor (as dev)" "0.1.$rust_minor" "$(dev_sh 'cargo clippy --version | cut -d" " -f2' 2>&1 | tail -1)"
t_eq "image.json records clippy" "0.1.$rust_minor" "$(img clippy)"
t_check "rustfmt runs and image.json records its version" dev_sh "[ \"\$(rustfmt --version | cut -d' ' -f2 | sed 's/-.*//')\" = '$(img rustfmt)' ]"
check_ver "rustup" tools.rustup-init.version rustup 'rustup --version 2>/dev/null | cut -d" " -f2'
if [ "$upstream" = 1 ]; then
  binstall="$(layer_pin upstream cargo-binstall)"
  t_eq "cargo-binstall $binstall (installed, as dev)" "$binstall" "$(dev_sh 'cargo binstall -V' 2>&1 | tail -1)"
  t_eq "image.json records cargo-binstall" "$binstall" "$(img cargo_binstall)"
fi
check_ver "sqlx-cli" rust.sqlx_cli sqlx_cli 'sqlx --version | cut -d" " -f2'

# --- PHP ------------------------------------------------------------------------------------------------
t_eq "PHP series" "$(want php.series)" "$(as_dev php -r 'echo PHP_MAJOR_VERSION, ".", PHP_MINOR_VERSION;')"
t_eq "image.json records the full PHP version (series prefix)" "$(want php.series)" "$(img php | cut -d. -f1,2)"
t_eq "image.json PHP equals the running PHP" "$(as_dev php -r 'echo PHP_VERSION;' | sed 's/-.*//')" "$(img php)"
for ext in curl mbstring xml zip intl sqlite3 pgsql mysqli bcmath gd; do
  t_check "php extension $ext" as_dev sh -c "php -m | grep -qix $ext"
done
check_ver "composer" tools.composer.version composer 'composer --version --no-ansi | grep -oE "[0-9]+\.[0-9]+\.[0-9]+" | head -1'

# --- environment reaches every kind of process ------------------------------------------------------------
for var in MISE_DATA_DIR CARGO_HOME RUSTUP_HOME COREPACK_HOME PLAYWRIGHT_BROWSERS_PATH; do
  img_val="$(docker image inspect -f '{{range .Config.Env}}{{println .}}{{end}}' "$IMAGE" | sed -n "s/^$var=//p")"
  t_check "image ENV sets $var" test -n "$img_val"
  t_eq "$var is the same in /etc/environment" "$img_val" "$(docker exec "$c" sed -n "s/^$var=//p" /etc/environment | tr -d '"')"
  t_eq "$var is the same in /etc/wrapt/environment.base" "$img_val" "$(docker exec "$c" sed -n "s/^$var=//p" /etc/wrapt/environment.base | tr -d '"')"
  t_eq "$var is exported by a login shell" "$img_val" "$(docker exec -u dev "$c" env -i HOME=/data/home bash -lc "printf %s \"\$$var\"")"
done
t_eq "PLAYWRIGHT_BROWSERS_PATH value" "/opt/wrapt/ms-playwright" "$(as_dev printenv PLAYWRIGHT_BROWSERS_PATH)"
t_check "mise shims and cargo are on PATH in /etc/environment" docker exec "$c" sh -c 'grep "^PATH=" /etc/environment | grep -q "/opt/mise/shims" && grep "^PATH=" /etc/environment | grep -q "/opt/cargo/bin"'
t_check "base PATH survives in /etc/environment" docker exec "$c" sh -c 'grep "^PATH=" /etc/environment | grep -q "/usr/bin"'
t_check "the base keeps the toolchains after wrapt-apply-environment" docker exec "$c" sh -c '
  echo "{\"version\":1}" | /usr/local/sbin/wrapt-apply-environment - >/dev/null &&
  grep "^PATH=" /etc/environment | grep -q "/opt/mise/shims" && grep -q "^CARGO_HOME=/opt/cargo" /etc/environment'
t_check "login shell (bash -l, empty environment) finds node, cargo and python" docker exec -u dev "$c" env -i HOME=/data/home bash -lc 'node --version && cargo --version && python3 --version'
t_check "non-login, non-interactive shell (docker exec) finds node, cargo and python" as_dev sh -c 'node --version && cargo --version && python3 --version'
t_check "sudo -i (root login shell) finds node and cargo" as_dev sudo -n -i sh -c 'node --version && cargo --version'

# --- dev can extend the toolchains without sudo ---------------------------------------------------------------
t_check "dev owns /opt/mise, /opt/cargo, /opt/rustup, /opt/corepack" docker exec "$c" sh -c '[ "$(stat -c %U /opt/mise /opt/cargo /opt/rustup /opt/corepack | sort -u)" = dev ]'
t_check "dev can write to the mise data dir" as_dev sh -c 'touch /opt/mise/.w && rm /opt/mise/.w'
t_check "dev can write to CARGO_HOME and RUSTUP_HOME" as_dev sh -c 'touch /opt/cargo/.w /opt/rustup/.w && rm /opt/cargo/.w /opt/rustup/.w'
t_check "dev: mise ls works without sudo" as_dev mise ls
t_check "dev: mise use (project pin of an installed version) works offline" dev_sh \
  'mkdir -p /tmp/pin && cd /tmp/pin && mise use --pin node@$(. /usr/local/lib/wrapt/lib/common.sh; version mise.node_alt) >/dev/null && [ "$(node --version | cut -d. -f1)" = v22 ]'
t_check "dev: cargo creates a package and cargo install --list works" dev_sh 'cargo install --list | grep -q sqlx-cli'

# --- hello-worlds as dev, offline ----------------------------------------------------------------------------------
t_eq "Go hello-world" "hello from go" "$(dev_sh 'set -e; d=$(mktemp -d); cd $d; cat > main.go <<EOT
package main

import "fmt"

func main() { fmt.Println("hello from go") }
EOT
go mod init example.test/hello >/dev/null 2>&1; go build -o hello . && ./hello')"
t_eq "Rust hello-world (cargo new, build, run)" "hello from rust" "$(dev_sh 'set -e; d=$(mktemp -d); cd $d; cargo new --quiet --vcs none hello; cd hello; echo "fn main() { println!(\"hello from rust\"); }" > src/main.rs; cargo run --quiet --offline 2>&1')"
t_check "Rust: clippy and rustfmt run" dev_sh 'set -e; d=$(mktemp -d); cd $d; cargo new --quiet --vcs none lint; cd lint; cargo clippy --quiet --offline -- -D warnings; cargo fmt --check'
t_eq "TypeScript via Node (type stripping)" "hello from ts" "$(dev_sh 'set -e; d=$(mktemp -d); cd $d; cat > hello.ts <<EOT
const greeting: string = "hello from ts";
console.log(greeting);
EOT
node hello.ts')"
t_eq "TypeScript via Node 22 (mise)" "hello from ts" "$(dev_sh 'set -e; d=$(mktemp -d); cd $d; echo "const g: string = \"hello from ts\"; console.log(g);" > hello.ts; mise exec node@$(. /usr/local/lib/wrapt/lib/common.sh; version mise.node_alt) -- node --experimental-strip-types --no-warnings hello.ts')"
[ "$upstream" = 0 ] || t_eq "Bun runs TypeScript" "hello from bun" "$(dev_sh 'set -e; d=$(mktemp -d); cd $d; echo "const g: string = \"hello from bun\"; console.log(g);" > h.ts; bun h.ts')"
t_eq "uv run a script (no dependencies)" "hello from uv" "$(dev_sh 'set -e; d=$(mktemp -d); cd $d; cat > hello.py <<EOT
print("hello from uv")
EOT
uv run --offline --no-config hello.py')"
t_eq "uv run uses the system Python, not a download" "$(want mise.python_default)" "$(dev_sh 'set -e; d=$(mktemp -d); cd $d; echo "import platform; print(platform.python_version())" > v.py; uv run --offline --no-config --python-preference only-system --no-python-downloads v.py')"
t_eq "PHP hello-world" "hello from php" "$(dev_sh 'php -r "echo \"hello from php\";"')"
t_check "Composer init and validate offline" dev_sh 'set -e; d=$(mktemp -d); cd $d; composer init --no-interaction --name=example/hello >/dev/null; composer validate --no-check-publish --no-interaction >/dev/null'
t_check "pnpm and yarn run a project script offline" dev_sh 'set -e; d=$(mktemp -d); cd $d; echo "{\"name\":\"x\",\"version\":\"1.0.0\",\"scripts\":{\"hi\":\"echo hi\"}}" > package.json; touch yarn.lock; pnpm run hi 2>&1; yarn install 2>&1; yarn run hi 2>&1'

docker rm -f "$c" >/dev/null 2>&1 || true
t_done
