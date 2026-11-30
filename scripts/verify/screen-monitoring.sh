#!/usr/bin/env bash
# Screen Monitoring (#53 thin slice, #55 switch and on-demand capture) against
# the real Admin; run via
# `scripts/verify/openpiso-run.sh run -- scripts/verify/screen-monitoring.sh`.
# Owner setup -> register pc-01 -> bind its MAC by heartbeat. On the fresh
# database the switch is off: heartbeat and event stream say off and both
# sockets are refused. Switch on -> a heartbeat-driven stand-in Client and a
# viewer (screen-monitoring-feed.ts): the Client opens its capture socket only
# while watched, frames reach the viewer byte-for-byte at about 2 fps, the
# Client closes when the viewer leaves, and turning the switch off while
# watched closes both sockets. Then the real Screens page in headless Chrome,
# the audit trail of the switch, and no database table mentions screens.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
shot="$here/shot.ts"
. "$here/lib.sh"

mac="02:00:00:00:53:01"
owner_setup
owner_mutation register-pc -d '{"id":"pc-01","name":"PC 01","registered_ip":"127.0.0.1"}' "$owner/web-admin/pcs"
heartbeat() {
  call "$1" -H 'Content-Type: application/json' -H "X-OpenPiso-Mac: $mac" \
    -d '{"hostname":"stand-in","client_version":"0.0.0"}' "$api/api/identity/heartbeat"
}
heartbeat heartbeat
# upgrade_status <name> <url> [curl args...]: the HTTP status of a WebSocket upgrade.
upgrade_status() {
  local name=$1 url=$2; shift 2
  curl -sS -o /dev/null -w '%{http_code}' --max-time 2 -H 'Connection: Upgrade' -H 'Upgrade: websocket' \
    -H 'Sec-WebSocket-Version: 13' -H 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==' "$@" "$url" \
    >"$out/$name.status" || true
}

# Fresh database: off everywhere.
owner_get switch-fresh "$owner/web-admin/screen-monitoring"
check "switch off on a fresh database" "$out/switch-fresh.json" '.enabled == false'
check "heartbeat says off" "$out/heartbeat.json" '.screen_capture == "off"'
curl -sS -N --max-time 1 -H "X-OpenPiso-Mac: $mac" "$api/api/identity/events" >"$out/events-fresh.txt" 2>/dev/null || true
sed -n 's/^data: //p' "$out/events-fresh.txt" | head -1 >"$out/events-fresh.json"
check "event stream says off" "$out/events-fresh.json" '.screen_capture == "off"'
cookie="op_owner=$(awk '$6 == "op_owner" { print $7 }' "$jar")"
upgrade_status capture-fresh "$api/api/screen/capture" -H "X-OpenPiso-Mac: $mac"
upgrade_status viewer-fresh "$owner/web-admin/screens/feed" -H "Cookie: $cookie" -H "Origin: $owner"
expect_status "capture socket refused while off" "$out/capture-fresh.status" 403
expect_status "viewer socket refused while off" "$out/viewer-fresh.status" 403

# A real 480x270 JPEG as the Screen Frame.
frame="$out/frame.jpg"
magick -size 480x270 gradient:navy-orange -gravity center -pointsize 36 -fill white \
  -annotate 0 "PC 01 stand-in" -quality 70 "$frame"

owner_mutation switch-on -X PUT -d '{"enabled":true}' "$owner/web-admin/screen-monitoring"
bun "$here/screen-monitoring-feed.ts" "$out" "$mac" "$cookie" "$csrf" "$frame" | tee "$out/feed.log"
f="$out/screen-feed.json"
check "switch on, nobody watching: heartbeat off, no capture socket" "$f" \
  '.idle_heartbeat == "off" and .idle_capture_opens == 0'
check "same host, other port Origin refused" "$f" '.foreign_origin_opened == false'
check "capture socket told grid then off per watch, opened and closed each time" "$f" \
  '.socket_told == ["grid", "off", "grid", "off"] and .capture_opens == 2 and .capture_closes == 2'
check "viewer received pc-01 frames byte-for-byte" "$f" \
  '.frames_received >= 4 and .frame_pc_ids == ["pc-01"] and .frame_bytes_match'
check "about 2 fps" "$f" '.first_watch_fps > 1.5 and .first_watch_fps < 2.5'
check "no frames after the viewer left" "$f" '.frames_after_viewer_left == 0'
check "switch off while watched closed the viewer and capture sockets" "$f" \
  '.switch_off_status == 200 and .viewer_closed_by_switch_off and .viewer_refused_after_off and .final_heartbeat == "off"'

# The real Screens page with the stand-in Client following the heartbeat.
owner_mutation switch-on-again -X PUT -d '{"enabled":true}' "$owner/web-admin/screen-monitoring"
bun "$here/screen-monitoring-feed.ts" "$out" "$mac" "$cookie" "$csrf" "$frame" 25 >"$out/feed-page.log" &
feeder=$!
sleep 1
bun "$shot" "$jar" goto /admin/screens wait "pc-01" shot screens text screens
wait "$feeder"
if grep -q "pc-01" "$out/screens.txt"; then echo "ok   Screens page shows the pc-01 tile"; else
  echo "FAIL Screens page lacks the pc-01 tile" >&2; failures=$((failures + 1)); fi

# The switch is audited; watching is not.
sqlite3 -readonly -json "$db" "SELECT event_type, json_extract(metadata_json, '$.enabled') AS enabled
  FROM audit_log WHERE event_type LIKE '%screen%' ORDER BY created_at, rowid" >"$out/screen-audit.json"
check "three audited switch changes and nothing else about screens" "$out/screen-audit.json" \
  'map(.event_type) == ["screen_monitoring_settings_updated", "screen_monitoring_settings_updated", "screen_monitoring_settings_updated"] and map(.enabled) == [1, 0, 1]'

# Frames live in memory only: no table names screens or frames.
sqlite3 -readonly "$db" "SELECT name FROM sqlite_master WHERE type = 'table'" >"$out/tables.txt"
if grep -qiE 'screen|frame' "$out/tables.txt"; then
  echo "FAIL a table mentions screens or frames" >&2; failures=$((failures + 1))
else echo "ok   no screen or frame table"; fi

(( failures == 0 )) && echo PASS || { echo "FAIL ($failures)"; exit 1; }
