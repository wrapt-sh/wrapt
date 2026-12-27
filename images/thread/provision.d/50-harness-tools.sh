#!/usr/bin/env bash
# 50-harness-tools: the tools of the harness manifests named by WRAPT_HARNESS_MANIFESTS (Docker build
# argument of the same name; space-separated paths relative to layers/, empty by default) in /usr/local/bin,
# checked by sha256, and the image fragment 50-harness-tools. A manifest directory with an executable
# post-install.sh (a company layer) runs it afterwards. With no manifest the image holds no company tool.
set -euo pipefail
# shellcheck source=../lib/common.sh
source "$(dirname "$0")/../lib/common.sh"
# shellcheck source=../lib/harness-tools.sh
source "$(dirname "$0")/../lib/harness-tools.sh"

harness_tools_build
log finished
