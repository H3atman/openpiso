#!/usr/bin/env bash
# Client Update on the Admin's client/device API (ADR-0095); run via
# `scripts/verify/openpiso-run.sh run -- scripts/verify/client-update.sh`.
# The Admin's payload folder is $OPENPISO_CLIENT_PAYLOAD_DIR (set by the run
# helper); this script fills it with stand-in installers from
# fake-client-installer.ts and a stand-in signature (the Admin never verifies
# it; the Guard does). The Guard is a curl poll carrying X-OpenPiso-Mac.
# Fails unless:
# - with no payload the poll names no version and the installer is 404;
# - with an installer of the Admin's own version and a signature, an idle PC
#   is named that version and both files are served byte for byte;
# - an installer older than the Admin (a release that carries an earlier
#   Client unchanged) is named by its own version;
# - an installer newer than the Admin, unreadable bytes, or a missing
#   signature name no version;
# - guest time (a coin) and an account sign-in each withdraw the version;
# - a coin between the poll that named the version and the Guard's re-check
#   is credited, the re-check names nothing, and the session runs (#68).
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$here/lib.sh"
payload=${OPENPISO_CLIENT_PAYLOAD_DIR:?run via openpiso-run.sh}
installer=$payload/client-setup.exe
signature=$payload/client-setup.exe.sig

# poll <name> <mac>: one Guard poll; prints the named version or "absent".
poll() {
  call "$1" -H 'Content-Type: application/json' -H "X-OpenPiso-Mac: $2" \
    -d '{"client_connected":true}' "$api/api/guard/state" >/dev/null
  jq -r '.client_version // "absent"' "$out/$1.json"
}
expect() { # expect <label> <got> <want>
  if [[ $2 == "$3" ]]; then echo "ok   $1: $2"; else echo "FAIL $1: got '$2', want '$3'" >&2; failures=$((failures + 1)); fi
}
# fetch <name> <path>: GET a payload file; records status, headers and body.
fetch() {
  curl -sS -D "$out/$1.headers" -o "$out/$1.bin" -w '%{http_code}' "$api$2" >"$out/$1.status" || true
}
# content_length <name>: the Content-Length a fetch answered with, or "absent".
content_length() {
  grep -i '^content-length:' "$out/$1.headers" | tr -d '\r' | awk '{print $2}' | grep . || echo absent
}
fake_installer() { bun "$here/fake-client-installer.ts" "$1" "$installer"; }
# register <n> <mac>: heartbeat as a Client (an unknown MAC answers 404 and
# becomes a Pending PC), then approve the Pending PC; prints the PC id.
register() {
  curl -sS -o "$out/hb$1.json" -H 'Content-Type: application/json' -H "X-OpenPiso-Mac: $2" \
    -d '{"hostname":"H","client_version":"0.0.1"}' "$api/api/identity/heartbeat" || true
  owner_mutation "approve$1" -d "{\"mac\":\"$2\"}" "$owner/web-admin/pcs/pending/approve" >/dev/null
  jq -er .id "$out/approve$1.json"
}

call health "$api/api/health"
version=$(jq -er .version "$out/health.json")
echo "Admin version $version"
owner_setup
mac1=aa:bb:cc:dd:ee:01
mac2=aa:bb:cc:dd:ee:02
pc1=$(register 1 $mac1)
pc2=$(register 2 $mac2)
echo "PCs $pc1 ($mac1), $pc2 ($mac2)"

echo "== no payload"
mkdir -p "$payload"
[[ -z $(ls -A "$payload") ]] || { echo "FAIL: payload folder not empty at start" >&2; exit 1; }
expect "idle PC, no payload" "$(poll poll-none $mac1)" absent
fetch installer-none /api/client-update/installer
expect_status "installer, no payload" "$out/installer-none.status" 404

echo "== payload of the Admin's own version"
fake_installer "$version"
# Past one read chunk, so a streamed body is exercised end to end.
head -c 3145728 /dev/urandom >>"$installer"
head -c 404 /dev/urandom >"$signature"
expect "idle PC, own version" "$(poll poll-own $mac1)" "$version"
expect "second idle PC, own version" "$(poll poll-own-2 $mac2)" "$version"
fetch installer /api/client-update/installer
fetch signature /api/client-update/installer.sig
expect_status "installer served" "$out/installer.status" 200
expect_status "signature served" "$out/signature.status" 200
expect "installer bytes unchanged" "$(sha256sum <"$out/installer.bin")" "$(sha256sum <"$installer")"
# The Guard refuses a body without an exact Content-Length (no chunked replies).
expect "installer Content-Length" "$(content_length installer)" "$(stat -c %s "$installer")"
expect "signature bytes unchanged" "$(sha256sum <"$out/signature.bin")" "$(sha256sum <"$signature")"

echo "== payload older than the Admin"
fake_installer 0.0.1
expect "idle PC, older carried version" "$(poll poll-older $mac1)" 0.0.1

echo "== payload newer than the Admin"
fake_installer 99.0.0
expect "idle PC, newer version" "$(poll poll-newer $mac1)" absent

echo "== unreadable installer"
head -c 4096 /dev/urandom >"$installer"
expect "idle PC, random bytes" "$(poll poll-random $mac1)" absent

echo "== incomplete payload"
fake_installer "$version"
mv "$signature" "$signature.off"
expect "idle PC, no signature" "$(poll poll-nosig $mac1)" absent
mv "$signature.off" "$signature"
expect "idle PC, payload restored" "$(poll poll-restored $mac1)" "$version"

echo "== guest time on $pc1"
call coin -H 'Content-Type: application/json' \
  -d "{\"device_id\":\"dev-simulator\",\"pc_id\":\"$pc1\",\"amount_cents\":100,\"pulse_count\":1}" \
  "$api/api/coin-events"
check "coin added time" "$out/coin.json" '.seconds_added > 0'
expect "PC with guest time" "$(poll poll-guest $mac1)" absent

echo "== account signed in on $pc2"
call signup -H 'Content-Type: application/json' \
  -d "{\"username\":\"Cust_01\",\"password\":\"local-password-1\",\"pc_id\":\"$pc2\"}" \
  "$api/api/accounts/signup"
call pc2 "$api/api/pcs/$pc2"
check "account session bound to $pc2" "$out/pc2.json" '.active_session != null'
expect "PC with account signed in" "$(poll poll-account $mac2)" absent

echo "== named, then withdrawn by a coin before the Client is stopped (#68)"
# The Guard polls, is named the version, puts up the Update Cover, then asks
# once more before stopping the Client. A coin landing in between must make
# that second answer name nothing, be credited, and leave the session running.
mac3=aa:bb:cc:dd:ee:03
pc3=$(register 3 $mac3)
heartbeat3() {
  call "hb3-$1" -H 'Content-Type: application/json' -H "X-OpenPiso-Mac: $mac3" \
    -d '{"hostname":"H","client_version":"0.0.1"}' "$api/api/identity/heartbeat" >/dev/null
}
heartbeat3 a; heartbeat3 b
expect "idle PC, poll before the cover" "$(poll poll-race-named $mac3)" "$version"
call coin3 -H 'Content-Type: application/json' \
  -d "{\"device_id\":\"dev-simulator\",\"pc_id\":\"$pc3\",\"amount_cents\":100,\"pulse_count\":1}" \
  "$api/api/coin-events"
check "coin in the window credited" "$out/coin3.json" '.seconds_added > 0'
expect "Guard's re-check after the coin" "$(poll poll-race-recheck $mac3)" absent
call pc3-start "$api/api/pcs/$pc3"
check "guest time on $pc3" "$out/pc3-start.json" '.remaining_seconds > 0'
# The Client never stopped, so it keeps heartbeating and the session runs.
for i in 1 2 3; do sleep 1; heartbeat3 "run$i"; done
call pc3-run "$api/api/pcs/$pc3"
check "session runs: time counts down" "$out/pc3-run.json" \
  --argjson start "$(jq .remaining_seconds "$out/pc3-start.json")" \
  '.remaining_seconds > 0 and .remaining_seconds < $start'
check "session runs: PC in use" "$out/pc3-run.json" '.status == "in_use"'
expect "poll while the session runs" "$(poll poll-race-later $mac3)" absent

if (( failures > 0 )); then echo "FAILED: $failures check(s)" >&2; exit 1; fi
echo "PASS"
