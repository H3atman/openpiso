#!/usr/bin/env bash
# Screen Monitoring thin slice (#53) against the real Admin; run via
# `scripts/verify/openpiso-run.sh run -- scripts/verify/screen-monitoring.sh`.
# Needs the `scripts/verify/` helpers that `main` carries.
# Owner setup -> register pc-01 -> bind its MAC by heartbeat -> stand-in Client
# on :3210 and viewer on :8080 (screen-monitoring-feed.ts) -> the real Screens
# page in headless Chrome. Fails unless the Client is told off, then grid while
# watched, then off again; the viewer gets pc-01's frames byte-for-byte at about
# 2 fps; a same-host other-port Origin is refused; the page shows the frame; and
# no database table mentions screens.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
shot="$here/shot.ts"
. "$here/lib.sh"

mac="02:00:00:00:53:01"
owner_setup
owner_mutation register-pc -d '{"id":"pc-01","name":"PC 01","registered_ip":"127.0.0.1"}' "$owner/web-admin/pcs"
call heartbeat -H 'Content-Type: application/json' -H "X-OpenPiso-Mac: $mac" \
  -d '{"hostname":"stand-in","client_version":"0.0.0"}' "$api/api/identity/heartbeat"

# A real 480x270 JPEG as the Screen Frame.
frame="$out/frame.jpg"
magick -size 480x270 gradient:navy-orange -gravity center -pointsize 36 -fill white \
  -annotate 0 "PC 01 stand-in" -quality 70 "$frame"

cookie="op_owner=$(awk '$6 == "op_owner" { print $7 }' "$jar")"
bun "$here/screen-monitoring-feed.ts" "$out" "$mac" "$cookie" "$frame" | tee "$out/feed.log"

check "client told off, then grid while watched, then off" "$out/screen-feed.json" \
  '.wanted == ["off", "grid", "off"]'
check "same host, other port Origin refused" "$out/screen-feed.json" '.foreign_origin_opened == false'
check "viewer received pc-01 frames byte-for-byte" "$out/screen-feed.json" \
  '.frames_received >= 4 and .frame_pc_ids == ["pc-01"] and .frame_bytes_match'
check "about 2 fps" "$out/screen-feed.json" '.fps > 1.5 and .fps < 2.5'

# The real Screens page with the stand-in Client feeding.
bun "$here/screen-monitoring-feed.ts" "$out" "$mac" "$cookie" "$frame" 25 >"$out/feed-page.log" &
feeder=$!
sleep 1
bun "$shot" "$jar" goto /admin/screens wait "pc-01" shot screens text screens
wait "$feeder"
if grep -q "pc-01" "$out/screens.txt"; then echo "ok   Screens page shows the pc-01 tile"; else
  echo "FAIL Screens page lacks the pc-01 tile" >&2; failures=$((failures + 1)); fi

# Frames live in memory only: no table names screens or frames.
sqlite3 -readonly "$db" "SELECT name FROM sqlite_master WHERE type = 'table'" >"$out/tables.txt"
if grep -qiE 'screen|frame' "$out/tables.txt"; then
  echo "FAIL a table mentions screens or frames" >&2; failures=$((failures + 1))
else echo "ok   no screen or frame table"; fi

(( failures == 0 )) && echo PASS || { echo "FAIL ($failures)"; exit 1; }
