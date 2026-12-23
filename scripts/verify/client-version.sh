#!/usr/bin/env bash
# Client version in the PC list (#73, ADR-0095) against a fresh Admin; run via
# `scripts/verify/openpiso-run.sh run -- scripts/verify/client-version.sh`.
# Two Clients knock with real heartbeats and are approved: pc "same" reports
# the Admin's own version, pc "old" reports 0.0.1. A third PC is registered and
# never reports. The Owner dashboard (and the PC JSON) must carry each PC's
# last reported version and the Admin's verdict on whether it differs; an
# Admin-side keepalive must not overwrite it; the differing PC still takes a
# coin; reporting the Admin's version clears the mark. Then the Admin carries
# an older Client 0.0.1 (a release that changed nothing in the Client): a PC
# reporting 0.0.1 is unmarked and one on the Admin's own version is marked,
# without the mark claiming the Client should match the Admin. Screens via shot.ts.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
call_peek=400
. "$here/lib.sh"

mac_same=02:00:00:00:73:01
mac_old=02:00:00:00:73:02

# heartbeat <name> <mac> <source ip> <client version>: records any status.
heartbeat() {
  curl -sS -o "$out/$1.json" -w '%{http_code}\n' --interface "$3" \
    -H "X-OpenPiso-Mac: $2" -H 'Content-Type: application/json' \
    -d "{\"hostname\":\"$1\",\"client_version\":\"$4\"}" \
    "$api/api/identity/heartbeat" >"$out/$1.status" || true
  echo "$1: HTTP $(cat "$out/$1.status") $(head -c 200 "$out/$1.json")"
}

call health "$api/api/health"
admin_version=$(jq -er .version "$out/health.json")
echo "Admin version $admin_version"
owner_setup

# Each unknown Client knocks once, the Owner approves it, and it reports again.
heartbeat knock-same "$mac_same" 127.0.0.2 "$admin_version"
heartbeat knock-old "$mac_old" 127.0.0.3 0.0.1
owner_mutation approve-same -d "{\"mac\":\"$mac_same\"}" "$owner/web-admin/pcs/pending/approve"
owner_mutation approve-old -d "{\"mac\":\"$mac_old\"}" "$owner/web-admin/pcs/pending/approve"
same=$(jq -er .id "$out/approve-same.json")
old=$(jq -er .id "$out/approve-old.json")
heartbeat hb-same "$mac_same" 127.0.0.2 "$admin_version"
heartbeat hb-old "$mac_old" 127.0.0.3 0.0.1
expect_status "registered heartbeat (same)" "$out/hb-same.status" 200
expect_status "registered heartbeat (old)" "$out/hb-old.status" 200
owner_mutation register-silent -d '{"id":"pc-silent","name":"PC Silent"}' "$owner/web-admin/pcs"

# An Admin-side keepalive (the Client's event stream) carries no version.
curl -sS --max-time 2 --interface 127.0.0.3 -H "X-OpenPiso-Mac: $mac_old" \
  "$api/api/identity/events" >"$out/events-old.txt" 2>/dev/null || true

owner_get dashboard "$owner/web-admin/dashboard"
pc_is() { # pc_is <label> <file> <id> <jq condition on the pc>
  check "$1" "$2" --arg id "$3" "any(.pcs[]; .id == \$id and ($4))"
}
pc_is "same PC shows the Admin's version, unmarked" "$out/dashboard.json" "$same" \
  ".client_version == \"$admin_version\" and .client_version_differs == false"
pc_is "old PC shows 0.0.1 after a keepalive, marked as differing" "$out/dashboard.json" "$old" \
  '.client_version == "0.0.1" and .client_version_differs == true'
pc_is "silent PC shows no version, unmarked" "$out/dashboard.json" pc-silent \
  '.client_version == null and .client_version_differs == false'
call pc-old "$api/api/pcs/$old"
check "client API PC JSON carries the same facts" "$out/pc-old.json" \
  '.client_version == "0.0.1" and .client_version_differs == true'

# A differing Client stays rentable: a coin is credited.
call coin -H 'Content-Type: application/json' \
  -d "{\"device_id\":\"dev-simulator\",\"pc_id\":\"$old\",\"amount_cents\":100,\"pulse_count\":1}" \
  "$api/api/coin-events"
call pc-old-after-coin "$api/api/pcs/$old"
check "coin credited to the differing PC" "$out/pc-old-after-coin.json" \
  --argjson s "$(jq -e .seconds_added "$out/coin.json")" '.remaining_seconds == $s and $s > 0'

bun "$here/shot.ts" "$jar" goto /admin/dashboard wait "PC Silent" shot dashboard-marked text dashboard-marked
if grep -qF "0.0.1" "$out/dashboard-marked.txt" && grep -qF "$admin_version" "$out/dashboard-marked.txt"; then
  echo "ok   dashboard text shows both versions"
else
  echo "FAIL dashboard text lacks a version ($out/dashboard-marked.txt)" >&2; failures=$((failures + 1))
fi

# Reaching the Admin's version clears the mark.
heartbeat hb-old-updated "$mac_old" 127.0.0.3 "$admin_version"
owner_get dashboard-cleared "$owner/web-admin/dashboard"
pc_is "old PC on the Admin's version is no longer marked" "$out/dashboard-cleared.json" "$old" \
  ".client_version == \"$admin_version\" and .client_version_differs == false"

# The Admin carries an older Client: PCs are expected to run 0.0.1. The
# payload folder is read on every call under OPENPISO_CLIENT_PAYLOAD_DIR.
payload=${OPENPISO_CLIENT_PAYLOAD_DIR:?run via openpiso-run.sh}
mkdir -p "$payload"
bun "$here/fake-client-installer.ts" 0.0.1 "$payload/client-setup.exe"
head -c 404 /dev/urandom >"$payload/client-setup.exe.sig"
heartbeat hb-old-carried "$mac_old" 127.0.0.3 0.0.1
owner_get dashboard-carried "$owner/web-admin/dashboard"
pc_is "PC on the carried older Client is not marked" "$out/dashboard-carried.json" "$old" \
  '.client_version == "0.0.1" and .client_version_differs == false'
pc_is "PC on the Admin's own version is marked against the carried Client" "$out/dashboard-carried.json" "$same" \
  ".client_version == \"$admin_version\" and .client_version_differs == true"
bun "$here/shot.ts" "$jar" goto /admin/dashboard wait "PC Silent" shot dashboard-carried text dashboard-carried
if grep -qF "Client not on the expected version" "$out/dashboard-carried.txt" && ! grep -qiF "differs from Admin" "$out/dashboard-carried.txt"; then
  echo "ok   dashboard mark names the expected version, not the Admin's"
else
  echo "FAIL dashboard mark text ($out/dashboard-carried.txt)" >&2; failures=$((failures + 1))
fi

sqlite3 -readonly -json "$db" "SELECT id, client_version FROM pcs ORDER BY id" >"$out/sqlite-pcs.json"
echo "sqlite: $(cat "$out/sqlite-pcs.json")"

(( failures == 0 )) || { echo "FAIL: $failures check(s) failed" >&2; exit 1; }
echo "PASS"
