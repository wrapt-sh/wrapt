#!/bin/sh
# Regenerates apps/desktop/src-tauri/icons/icon.icns and icon.ico from icon.png (512x512).
# macOS only: it uses the built-in sips and iconutil, and Python 3's standard library.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
icons="$root/apps/desktop/src-tauri/icons"
src="$icons/icon.png"
work=$(mktemp -d "${TMPDIR:-/tmp}/wrapt-icons.XXXXXX")
trap 'rm -rf "$work"' EXIT

set="$work/icon.iconset"
mkdir -p "$set"
for s in 16 32 128 256 512; do
  /usr/bin/sips -z "$s" "$s" "$src" --out "$set/icon_${s}x${s}.png" >/dev/null
  d=$((s * 2))
  if [ "$d" -le 512 ]; then
    /usr/bin/sips -z "$d" "$d" "$src" --out "$set/icon_${s}x${s}@2x.png" >/dev/null
  fi
done
# The 512@2x frame would be 1024 pixels; the source is 512, so it is left out.
/usr/bin/iconutil -c icns "$set" -o "$icons/icon.icns"

for s in 16 32 48 256; do
  /usr/bin/sips -z "$s" "$s" "$src" --out "$work/ico-$s.png" >/dev/null
done
python3 -I - "$work" "$icons/icon.ico" <<'PY'
import struct
import sys

work, out = sys.argv[1], sys.argv[2]
sizes = [16, 32, 48, 256]
frames = []
for s in sizes:
    with open(f"{work}/ico-{s}.png", "rb") as f:
        frames.append((s, f.read()))
header = struct.pack("<HHH", 0, 1, len(frames))
offset = 6 + 16 * len(frames)
entries = b""
body = b""
for s, data in frames:
    dim = 0 if s >= 256 else s
    entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(data), offset + len(body))
    body += data
with open(out, "wb") as f:
    f.write(header + entries + body)
PY
echo "wrote $icons/icon.icns and $icons/icon.ico"
