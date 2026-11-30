#!/usr/bin/env bash
# "Last Client Update failed" in the PC list (#69, ADR-0094) against a fresh
# Admin; run via `scripts/verify/openpiso-run.sh run -- scripts/verify/client-update-failed.sh`.
# One approved PC reports Client 0.0.1. Its Guard's poll says its last attempt
# at the Admin's version failed (`client_update_failed_version`); the PC JSON
# must then carry `client_update_failed`, and only while the reported Client
# version still differs and the failed version is the Admin's own. A poll
# without the field clears it, and the Client reaching the Admin's version
# hides it. A poll from an unknown MAC carrying the field changes nothing.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
call_peek=400
. "$here/lib.sh"

mac=02:00:00:00:69:01
ip=127.0.0.2

# heartbeat <name> <client version>: records any status.
heartbeat() {
  curl -sS -o "$out/$1.json" -w '%{http_code}\n' --interface "$ip" \
    -H "X-OpenPiso-Mac: $mac" -H 'Content-Type: application/json' \
    -d "{\"hostname\":\"pc-69\",\"client_version\":\"$2\"}" \
    "$api/api/identity/heartbeat" >"$out/$1.status" || true
  echo "$1: HTTP $(cat "$out/$1.status") $(head -c 200 "$out/$1.json")"
}
# guard_poll <name> <mac> <extra json fields>: the Guard's poll, as the Guard sends it.
guard_poll() {
  call "$1" -H "X-OpenPiso-Mac: $2" -H 'Content-Type: application/json' \
    -d "{\"client_connected\":true,\"disarmed\":false,\"relaunch_attempts\":0$3}" \
    "$api/api/guard/state"
}
pc_failed() { # pc_failed <label> <name> <expected client_update_failed>
  call "$2" "$api/api/pcs/$pc"
  check "$1" "$out/$2.json" --argjson want "$3" '.client_update_failed == $want'
}

call health "$api/api/health"
admin_version=$(jq -er .version "$out/health.json")
echo "Admin version $admin_version"
owner_setup

heartbeat knock 0.0.1
owner_mutation approve -d "{\"mac\":\"$mac\"}" "$owner/web-admin/pcs/pending/approve"
pc=$(jq -er .id "$out/approve.json")
heartbeat hb-old 0.0.1
expect_status "registered heartbeat" "$out/hb-old.status" 200

pc_failed "no failure reported yet: not marked" pc-initial false

guard_poll poll-failed "$mac" ",\"client_update_failed_version\":\"$admin_version\""
pc_failed "Guard reports its last attempt at the Admin's version failed: marked" pc-failed true
check "the mark rides next to client_version_differs" "$out/pc-failed.json" \
  '.client_version == "0.0.1" and .client_version_differs == true'

owner_get dashboard "$owner/web-admin/dashboard"
check "the dashboard PC JSON carries the mark" "$out/dashboard.json" --arg id "$pc" \
  'any(.pcs[]; .id == $id and .client_update_failed == true)'
bun "$here/shot.ts" "$jar" goto /admin/dashboard wait "Client 0.0.1" shot dashboard-failed text dashboard-failed
if grep -qiF "update failed" "$out/dashboard-failed.txt"; then
  echo "ok   dashboard text shows the failed mark"
else
  echo "FAIL dashboard text lacks the failed mark ($out/dashboard-failed.txt)" >&2; failures=$((failures + 1))
fi

guard_poll poll-other "$mac" ',"client_update_failed_version":"0.0.2"'
pc_failed "a failure at a version that is not the Admin's: not marked" pc-other false

guard_poll poll-cleared "$mac" ""
pc_failed "a poll without the field clears the mark" pc-cleared false

guard_poll poll-failed-again "$mac" ",\"client_update_failed_version\":\"$admin_version\""
pc_failed "failed again: marked" pc-failed-again true
heartbeat hb-updated "$admin_version"
pc_failed "the Client reaching the Admin's version hides the mark" pc-updated false

guard_poll poll-unknown 02:00:00:00:69:99 ",\"client_update_failed_version\":\"$admin_version\""
check "an unknown PC's poll is answered as before" "$out/poll-unknown.json" '.power_off == false'

sqlite3 -readonly -json "$db" "SELECT id, client_version, client_update_failed_version FROM pcs ORDER BY id" >"$out/sqlite-pcs.json"
echo "sqlite: $(cat "$out/sqlite-pcs.json")"

(( failures == 0 )) || { echo "FAIL: $failures check(s) failed" >&2; exit 1; }
echo "PASS"
