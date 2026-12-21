#!/usr/bin/env bash
# Screen Monitoring (#53 thin slice, #55 switch and on-demand capture, #56
# Screens grid) against the real Admin; run via
# `scripts/verify/openpiso-run.sh run -- scripts/verify/screen-monitoring.sh`.
# Owner setup -> register pc-01 -> bind its MAC by heartbeat. On the fresh
# database the switch is off: heartbeat and event stream say off and both
# sockets are refused. Switch on -> a heartbeat-driven stand-in Client and a
# viewer (screen-monitoring-feed.ts): the Client opens its capture socket only
# while watched, frames reach the viewer byte-for-byte at about 2 fps, the
# Client closes when the viewer leaves, and turning the switch off while
# watched closes both sockets. Then the real Screens page in headless Chrome,
# the audit trail of the switch, and no database table mentions screens.
# Grid (#56): 50 visible PCs with a stand-in fleet (screen-monitoring-grid.ts):
# pc-02 connected but silent, pc-03 an older Client, pc-04 offline, the rest
# feeding frames. The real page shows 50 tiles; only PCs on screen are wanted
# at grid, scrolling moves that set, each no-picture reason shows, pc-02
# recovers when its frames resume, and at 360 px the grid is two per row with
# no horizontal scroll. Screenshots: screens-grid-desktop, screens-reasons,
# screens-scrolled, screens-recovered, screens-grid-phone.
# Enlarged (#57): pc-01..pc-03 stand-ins feeding every 100 ms (480 px JPEG at
# grid, 1280 px at enlarged) and a stand-in viewer (screen-monitoring-viewer.ts)
# watching pc-01 on its grid. The real page enlarges pc-01: pc-01 is wanted
# enlarged, the rest of the page's tiles off, and the one capture socket is
# told the new tier (never reopened); both viewers get pc-01's 1280 px frames
# at about 10 fps. Back to the grid, and the enlarging page leaving, both drop
# pc-01 to grid while the stand-in viewer still watches it. Screenshots:
# screens-enlarged-desktop, screens-enlarged-phone (full width at 360 px),
# screens-back-to-grid.
# Slow page (#58): the real Screens page made deliberately slow (200 ms busy
# per frame) with pc-01 enlarged, feeding 1280 px frames at 10 fps.
# Acknowledgement keeps the frame age when shown flat and well under a second
# instead of a growing backlog. Minimizing the window hides the tab: pc-01 goes
# off and no frames arrive; restoring it resumes the enlarged view.
# Guards (#59, screen-monitoring-guards.ts): an impostor posing as pc-01 is
# refused (409) while pc-01 keeps feeding; a squatter holding pc-04 gets the
# real pc-04 refused; 20 fps from pc-02 reaches the viewer at about the grid
# rate; a frame exactly at the 512 KB cap is relayed and one byte over closes
# pc-03's socket; frames an impostor sends for unwatched pc-05 never reach a
# viewer. The real page shows pc-01's picture and No picture for pc-03 and
# pc-04 (screens-guards). No frame bytes reach the database or data
# directory, and the section adds no rows beyond PC online/offline audits.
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
bun "$shot" "$jar" goto /admin/screens wait "PC 01" until "document.querySelector('[data-pc=\"pc-01\"] img')" \
  shot screens text screens
wait "$feeder"
if grep -q "PC 01" "$out/screens.txt"; then echo "ok   Screens page shows the pc-01 tile"; else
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

# --- Grid (#56): the whole shop on one page.
fleet="$out/fleet.json"
echo '[]' >"$fleet"
for n in $(seq -w 1 50); do
  pc="pc-$n"
  case $n in
    01) role=feed; pc_mac=$mac ;;
    02) role=silent ;; 03) role=old ;; 04) role=offline ;; *) role=feed ;;
  esac
  if [[ $n != 01 ]]; then
    pc_mac="02:00:00:00:56:$n"
    owner_mutation "register-$pc" -d "{\"id\":\"$pc\",\"name\":\"PC $n\"}" "$owner/web-admin/pcs" >/dev/null
    owner_mutation "bind-$pc" -X PUT -d "{\"name\":\"PC $n\",\"visible\":true,\"mac_address\":\"$pc_mac\"}" \
      "$owner/web-admin/pcs/$pc" >/dev/null
  fi
  jq --arg pc "$pc" --arg mac "$pc_mac" --arg role "$role" '. + [{pc_id: $pc, mac: $mac, role: $role}]' \
    "$fleet" >"$fleet.tmp" && mv "$fleet.tmp" "$fleet"
done
bun "$here/screen-monitoring-grid.ts" "$out" "$frame" "$fleet" >"$out/grid-fleet.log" 2>&1 &
grid_fleet=$!

# await_wanted <filter>: wait up to 10 s for the fleet's wanted.json to match a jq filter.
await_wanted() {
  for _ in $(seq 100); do
    jq -e "$1" "$out/wanted.json" >/dev/null 2>&1 && { echo "  wanted: $1"; return 0; }
    sleep 0.1
  done
  echo "  wanted.json never matched: $1 (last: $(cat "$out/wanted.json" 2>/dev/null))" >&2
  return 1
}
export -f await_wanted
export out
tile_img() { echo "document.querySelector('[data-pc=\"$1\"] img')"; }
no_text() { echo "!document.body.innerText.includes('$1')"; }
grid_count='[.[] | select(. == "grid")] | length'
if bun "$shot" "$jar" goto /admin/screens wait "PC 50" \
  until "document.querySelectorAll('[data-pc]').length === 50" \
  until "$(tile_img pc-01)" wait "Client needs update" wait "Offline" wait "No picture" \
  run "await_wanted '.\"pc-01\" == \"grid\" and .\"pc-50\" == \"off\" and ($grid_count) < 50'" \
  run "jq '$grid_count' \$out/wanted.json >\$out/grid-count-top.txt" \
  shot screens-grid-desktop text screens-grid-desktop shot screens-reasons \
  scroll '[data-pc="pc-50"]' until "$(tile_img pc-50)" \
  run "await_wanted '.\"pc-50\" == \"grid\" and .\"pc-01\" == \"off\"'" shot screens-scrolled \
  scroll '[data-pc="pc-01"]' run "await_wanted '.\"pc-01\" == \"grid\" and .\"pc-50\" == \"off\"'" \
  until "$(tile_img pc-01)" run "touch \$out/pc-02.resume" until "$(tile_img pc-02)" until "$(no_text 'No picture')" \
  shot screens-recovered text screens-recovered \
  viewport 360x780 until "document.documentElement.scrollWidth <= window.innerWidth" \
  until "(() => { const t = [...document.querySelectorAll('[data-pc]')].slice(0, 3).map((e) => e.getBoundingClientRect().top);
    return t[0] === t[1] && t[2] > t[1]; })()" shot screens-grid-phone \
  >"$out/grid-shot.log" 2>&1; then
  echo "ok   real Screens page: 50 tiles, visibility-driven wanted state, reasons, recovery, phone grid"
else
  echo "FAIL Screens grid page run ($out/grid-shot.log)" >&2; cat "$out/grid-shot.log" >&2; failures=$((failures + 1))
fi
touch "$out/fleet.stop"
wait "$grid_fleet"
g="$out/grid-fleet.json"
check "grid: on-screen PCs were wanted, off-screen ones not (wanted count at top < 50)" "$out/grid-count-top.txt" '. > 0 and . < 50'
check "grid: pc-50 went live only after scrolling, pc-01 left and came back" "$g" \
  '.["pc-50"].transitions[0] == "grid" and (.["pc-01"].transitions | index("off")) != null'
check "grid: the older Client and the offline PC never captured" "$g" \
  '.["pc-03"].capture_opens == 0 and .["pc-04"].capture_opens == 0 and .["pc-04"].transitions == []'
check "grid: the silent PC sent frames only after resuming" "$g" '.["pc-02"].frames_sent > 0'
for reason in "Client needs update" "Offline"; do
  if grep -q "$reason" "$out/screens-grid-desktop.txt"; then echo "ok   grid shows $reason"; else
    echo "FAIL grid lacks $reason" >&2; failures=$((failures + 1)); fi
done

# --- Enlarged (#57): one capture at the highest tier, fanned out to every viewer.
big="$out/enlarged"
mkdir -p "$big"
enlarged_frame="$big/frame-1280.jpg"
magick -size 1280x720 gradient:darkgreen-gold -gravity center -pointsize 72 -fill white \
  -annotate 0 "PC 01 enlarged, 1280 px" -quality 70 "$enlarged_frame"
jq -n --arg mac "$mac" '[{pc_id: "pc-01", mac: $mac, role: "feed"},
  {pc_id: "pc-02", mac: "02:00:00:00:56:02", role: "feed"}, {pc_id: "pc-03", mac: "02:00:00:00:56:03", role: "feed"}]' \
  >"$big/fleet.json"
bun "$here/screen-monitoring-grid.ts" "$big" "$frame" "$big/fleet.json" 100 "$enlarged_frame" >"$big/fleet.log" 2>&1 &
big_fleet=$!
bun "$here/screen-monitoring-viewer.ts" "$big" "$cookie" pc-01 >"$big/viewer.log" 2>&1 &
big_viewer=$!
big_wanted() { echo "out=\$out/enlarged await_wanted '$1'"; }
enlarged_img="document.querySelector('[data-enlarged=\"pc-01\"] img')"
if bun "$shot" "$jar" goto /admin/screens wait "PC 03" until "$(tile_img pc-01)" \
  run "$(big_wanted '."pc-01" == "grid" and ."pc-02" == "grid"')" \
  click '[data-pc="pc-01"] button' until "$enlarged_img?.naturalWidth === 1280" \
  run "$(big_wanted '."pc-01" == "enlarged" and ."pc-02" == "off"')" run "sleep 3" \
  shot screens-enlarged-desktop text screens-enlarged-desktop \
  viewport 360x780 until "document.documentElement.scrollWidth <= window.innerWidth
    && document.querySelector('[data-enlarged] img').getBoundingClientRect().width >= window.innerWidth - 48" \
  shot screens-enlarged-phone viewport 1280x1500 \
  click '[data-enlarged] button' until "!document.querySelector('[data-enlarged]') && $(tile_img pc-01)" \
  run "$(big_wanted '."pc-01" == "grid" and ."pc-02" == "grid"')" shot screens-back-to-grid \
  click '[data-pc="pc-01"] button' until "$enlarged_img" run "$(big_wanted '."pc-01" == "enlarged"')" \
  goto /admin/dashboard until "location.pathname === '/admin/dashboard'" run "$(big_wanted '."pc-01" == "grid" and ."pc-02" == "off"')" run "sleep 1" \
  >"$big/shot.log" 2>&1; then
  echo "ok   real Screens page: enlarged pc-01 at 1280 px, phone width, back to grid, page left"
else
  echo "FAIL enlarged Screens page run ($big/shot.log)" >&2; cat "$big/shot.log" >&2; failures=$((failures + 1))
fi
touch "$big/fleet.stop" "$big/viewer.stop"
wait "$big_fleet" "$big_viewer"
enlarged_bytes=$(( $(stat -c %s "$enlarged_frame") ))
jq --argjson big "$enlarged_bytes" '[.frames[] | select(.pc_id == "pc-01")] as $f
  | ($f | map(select(.bytes == $big))) as $e
  | [range(1; $e | length) | $e[.].at - $e[. - 1].at | select(. < 1000)] as $gaps
  | {closed_early, pc_01_frames: ($f | length), enlarged_frames: ($e | length),
     grid_frames: ($f | map(select(.bytes != $big)) | length),
     enlarged_median_gap_ms: ($gaps | sort | .[length / 2 | floor])}' "$big/viewer.json" >"$big/viewer-summary.json"
cat "$big/viewer-summary.json"
# Teardown may add a final "off" once the stand-in viewer leaves.
check "enlarged: one capture socket for pc-01, told each tier change on it" "$big/grid-fleet.json" \
  '.["pc-01"].capture_opens == 1 and .["pc-01"].socket_told[:5] == ["grid", "enlarged", "grid", "enlarged", "grid"]'
check "enlarged: pc-01 wanted grid, enlarged, grid, enlarged, grid; pc-02 off while enlarged" "$big/grid-fleet.json" \
  '.["pc-01"].transitions == ["grid", "enlarged", "grid", "enlarged", "grid"] and (.["pc-02"].transitions | index("off")) != null'
check "enlarged: the grid viewer got pc-01's 1280 px frames at about 10 fps, and grid frames around them" \
  "$big/viewer-summary.json" \
  '.closed_early == false and .enlarged_frames >= 25 and .enlarged_median_gap_ms >= 80 and .enlarged_median_gap_ms <= 130 and .grid_frames >= 2'
if grep -q "Back to grid" "$out/screens-enlarged-desktop.txt"; then echo "ok   enlarged view offers Back to grid"; else
  echo "FAIL enlarged view lacks Back to grid" >&2; failures=$((failures + 1)); fi

# --- Slow page (#58): newest frame wins, by acknowledgement, at the enlarged rate.
slow="$out/slow"
mkdir -p "$slow"
echo "[{\"pc_id\":\"pc-01\",\"mac\":\"$mac\",\"role\":\"feed\"}]" >"$slow/fleet.json"
bun "$here/screen-monitoring-grid.ts" "$slow" "$frame" "$slow/fleet.json" 100 "$enlarged_frame" >"$slow/fleet.log" 2>&1 &
slow_fleet=$!
# Wraps the page's socket: 200 ms busy per frame, and window.__evidence keeps
# each frame's age (stand-in send time to the page's acknowledgement) and the
# frames that arrive while hidden (after a 1 s grace) or after being shown.
slow_js='(() => {
  const evidence = (window.__evidence = { ages: [], hiddenAt: 0, framesWhileHidden: 0, framesAfterShown: 0 });
  const decoder = new TextDecoder();
  const sentAt = {};
  const nativeSend = WebSocket.prototype.send;
  WebSocket.prototype.send = function (data) {
    if (typeof data === "string" && data.startsWith("{\"ack\"")) {
      const at = sentAt[JSON.parse(data).ack];
      if (at) evidence.ages.push(Date.now() - at);
    }
    return nativeSend.call(this, data);
  };
  document.addEventListener("visibilitychange", () => { if (document.hidden) evidence.hiddenAt = Date.now(); });
  const onmessage = Object.getOwnPropertyDescriptor(WebSocket.prototype, "onmessage");
  Object.defineProperty(WebSocket.prototype, "onmessage", {
    get() { return onmessage.get.call(this); },
    set(handler) {
      onmessage.set.call(this, (event) => {
        const bytes = new Uint8Array(event.data);
        sentAt[decoder.decode(bytes.subarray(1, 1 + bytes[0]))] = Number(decoder.decode(bytes.subarray(bytes.length - 13)));
        if (document.hidden) { if (Date.now() - evidence.hiddenAt > 1000) evidence.framesWhileHidden += 1; }
        else if (evidence.hiddenAt) evidence.framesAfterShown += 1;
        const start = performance.now();
        while (performance.now() - start < 200);
        return handler.call(this, event);
      });
    },
  });
})();'
slow_wanted() { echo "out=\$out/slow await_wanted '.\"pc-01\" == \"$1\"'"; }
if bun "$shot" "$jar" preload "$slow_js" goto /admin/screens until "$(tile_img pc-01)" \
  click '[data-pc="pc-01"] button' run "$(slow_wanted enlarged)" until "window.__evidence.ages = []; true" \
  until "window.__evidence.ages.length >= 40" json slow-page shot screens-slow-page \
  window minimized run "$(slow_wanted off)" run "sleep 2" \
  window normal run "$(slow_wanted enlarged)" until "window.__evidence.framesAfterShown >= 5" json slow-page-end \
  >"$slow/shot.log" 2>&1; then
  echo "ok   real Screens page, deliberately slow: watched, hidden, shown again"
else
  echo "FAIL slow Screens page run ($slow/shot.log)" >&2; cat "$slow/shot.log" >&2; failures=$((failures + 1))
fi
touch "$slow/fleet.stop"
wait "$slow_fleet"
jq '{shown: (.ages | length), median_ms: (.ages | sort | .[length / 2 | floor]),
  first_10_median_ms: (.ages[5:15] | sort | .[5]), last_10_median_ms: (.ages[-10:] | sort | .[5]),
  max_ms: (.ages | max)}' "$out/slow-page.json" >"$out/slow-page-ages.json" || true
cat "$out/slow-page-ages.json"
check "slow page: frame age when shown stays under 500 ms (median)" "$out/slow-page-ages.json" '.median_ms < 500'
check "slow page: frame age does not grow over the run" "$out/slow-page-ages.json" \
  '.last_10_median_ms < .first_10_median_ms + 150'
check "hidden tab: no frames after a 1 s grace; shown again: frames resume" "$out/slow-page-end.json" \
  '.framesWhileHidden == 0 and .framesAfterShown >= 5'
check "slow page: frames shown were enlarged-tier, 1280 px" "$slow/grid-fleet.json" \
  '.["pc-01"].socket_told[1] == "enlarged"'
check "hidden tab: pc-01 went off and came back enlarged" "$slow/grid-fleet.json" \
  '.["pc-01"].transitions == ["grid", "enlarged", "off", "enlarged"]'

# --- Guards (#59): one capture socket per PC, size cap, unasked and fast frames.
guards="$out/guards"
mkdir -p "$guards"
marker="SM59-FRAME-MARKER"
# row_counts <file>: every table's row count, as {table: count}.
row_counts() {
  sqlite3 -readonly "$db" "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'" |
    while read -r table; do echo "{\"$table\": $(sqlite3 -readonly "$db" "SELECT count(*) FROM \"$table\"")}"; done |
    jq -s 'add' >"$1"
}
row_counts "$guards/rows-before.json"
audit_before=$(sqlite3 -readonly "$db" "SELECT coalesce(max(rowid), 0) FROM audit_log")
bun "$here/screen-monitoring-guards.ts" "$guards" "$frame" "$cookie" $((512 * 1024)) "$marker" \
  "$mac" 02:00:00:00:56:02 02:00:00:00:56:03 02:00:00:00:56:04 02:00:00:00:56:05 >"$guards/guards.log" 2>&1 &
guard_stands=$!
for _ in $(seq 600); do [[ -s $guards/guards.json ]] && break; kill -0 "$guard_stands" 2>/dev/null || break; sleep 0.1; done
cat "$guards/guards.log"
if bun "$shot" "$jar" goto /admin/screens wait "PC 04" until "$(tile_img pc-01)" \
  until "document.querySelector('[data-pc=\"pc-03\"]').innerText.includes('No picture')" \
  until "document.querySelector('[data-pc=\"pc-04\"]').innerText.includes('No picture')" \
  shot screens-guards text screens-guards >"$guards/shot.log" 2>&1; then
  echo "ok   real Screens page: pc-01 picture, No picture for closed pc-03 and refused pc-04"
else
  echo "FAIL guards Screens page run ($guards/shot.log)" >&2; cat "$guards/shot.log" >&2; failures=$((failures + 1))
fi
touch "$guards/guards.stop"
wait "$guard_stands"
gj="$guards/guards.json"
check "guards: impostor posing as pc-01 refused, pc-01 kept feeding" "$gj" \
  '.impostor_01_status == 409 and .pc_01_frames_after_impostor >= 2'
check "guards: squatter holds pc-04, the real pc-04 refused" "$gj" '.real_04_status == 409 and .squatter_04_told == ["grid"]'
check "guards: 20 fps thinned to about the grid rate" "$gj" \
  '.fast_02_sent >= 70 and .fast_02_received_fps >= 1.5 and .fast_02_received_fps <= 3'
check "guards: a frame at the cap relayed whole" "$gj" '.at_cap_relayed_bytes == [524288]'
check "guards: one byte over the cap closed pc-03, nothing relayed" "$gj" \
  '.over_cap_03_close_code != null and .pc_03_frames_after_over_cap == 0'
check "guards: unwatched pc-05 impostor told off; its frames never reached the viewer" "$gj" \
  '.impostor_05_told == ["off"] and .impostor_05_closed and .unasked_05_received == 0'
row_counts "$guards/rows-after.json"
jq -n --slurpfile a "$guards/rows-before.json" --slurpfile b "$guards/rows-after.json" \
  '[$b[0] | to_entries[] | select(.value != $a[0][.key]) | {table: .key, before: $a[0][.key], after: .value}]' \
  >"$guards/rows-changed.json"
sqlite3 -readonly -json "$db" "SELECT event_type, count(*) AS n FROM audit_log WHERE rowid > $audit_before GROUP BY event_type" \
  >"$guards/new-audit.json"
cat "$guards/rows-changed.json" "$guards/new-audit.json"
check "guards: only the audit log grew" "$guards/rows-changed.json" 'all(.[]; .table == "audit_log")'
check "guards: new audit rows are only PCs coming online or going offline" "$guards/new-audit.json" \
  'all(.[]; .event_type == "pc_came_online" or .event_type == "pc_went_offline")'
if grep -rlaF "$marker" "$OPENPISO_RUN_DIR/data" >"$guards/marker-files.txt"; then
  echo "FAIL frame bytes found on disk: $(cat "$guards/marker-files.txt")" >&2; failures=$((failures + 1))
else echo "ok   guards: no frame bytes in the database or data directory"; fi

(( failures == 0 )) && echo PASS || { echo "FAIL ($failures)"; exit 1; }
