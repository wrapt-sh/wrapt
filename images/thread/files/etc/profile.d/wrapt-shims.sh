#!/bin/sh
# Root-owned image shims guard managed agent sessions in interactive login shells.
# Toolchain profile sorts after this file. Load it now so its later, idempotent pass
# keeps the guard first even when /etc/profile has reset the login PATH.
if [ -r /etc/profile.d/wrapt-toolchains.sh ]; then
    # shellcheck source=/dev/null
    . /etc/profile.d/wrapt-toolchains.sh
fi
PATH="/usr/local/lib/wrapt/shims:$PATH"
export PATH
