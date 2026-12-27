#!/usr/bin/env bash
# 30-php: PHP 8.3 with common extensions from the Ubuntu archive (plan D7) and Composer as a pinned,
# checksummed phar.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"
export DEBIAN_FRONTEND=noninteractive

mapfile -t packages < <(version php.packages)
apt_update
apt_install "${packages[@]}"
apt_clean

cv="$(version tools.composer.version)"
fetch "https://getcomposer.org/download/${cv}/composer.phar" "$(tool_sha256 composer)" /usr/local/bin/composer
chmod 0755 /usr/local/bin/composer

series="$(version php.series)"
[ "$(php -r 'echo PHP_MAJOR_VERSION, ".", PHP_MINOR_VERSION;')" = "$series" ] || die "php is not $series"
# Read the module list once: `php -m | grep -q` under pipefail fails at random when grep exits
# early and php gets SIGPIPE (seen in the threads VM build, AG2 G6).
modules="$(php -m)"
for ext in curl mbstring xml zip intl sqlite3 pgsql mysqli bcmath gd; do
  grep -qix "$ext" <<<"$modules" || die "php extension $ext is missing"
done
COMPOSER_ALLOW_SUPERUSER=1 composer --version --no-interaction

# shellcheck disable=SC2016  # jq variables, not shell
image_fragment 30-php '{tools: {php: $php, composer: $composer}}' \
  --arg php "$(php -r 'echo PHP_VERSION;' | sed 's/-.*//')" \
  --arg composer "$(COMPOSER_ALLOW_SUPERUSER=1 composer --version --no-ansi | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -1)"
log finished
