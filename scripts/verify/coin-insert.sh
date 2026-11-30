#!/usr/bin/env bash
# Real coin insert against a fresh Admin; run via `scripts/verify/openpiso-run.sh run -- scripts/verify/coin-insert.sh`.
# Owner setup -> register pc-01 -> read pc-01 -> 100-cent coin -> read pc-01 ->
# owner transactions -> direct read-only SQLite read of the coin row. Every
# response is saved under $OPENPISO_RUN_DIR/out.
# Fails on any non-2xx step, unless seconds_added equals the remaining_seconds
# increase, or unless the coin's id (with its amount and seconds) appears both
# in the owner transaction list and in coin_transactions in SQLite.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
call_peek=400
. "$here/lib.sh"

call shop-status "$api/api/shop-status"
owner_setup
owner_mutation register-pc -d '{"id":"pc-01","name":"PC 01"}' "$owner/web-admin/pcs"
call pc-before "$api/api/pcs/pc-01"
call coin -H 'Content-Type: application/json' \
  -d '{"device_id":"dev-simulator","pc_id":"pc-01","amount_cents":100,"pulse_count":1}' \
  "$api/api/coin-events"
call pc-after "$api/api/pcs/pc-01"
call transactions -b "$jar" "$owner/web-admin/transactions?limit=5"

before=$(jq -e .remaining_seconds "$out/pc-before.json")
after=$(jq -e .remaining_seconds "$out/pc-after.json")
added=$(jq -e .seconds_added "$out/coin.json")
id=$(jq -er .id "$out/coin.json")
echo "coin id $id, remaining_seconds $before -> $after, seconds_added $added"
if (( after - before != added )); then
  echo "FAIL: remaining_seconds increased by $((after - before)), coin says $added" >&2
  exit 1
fi
if ! jq -e --arg id "$id" --argjson s "$added" \
  'any(.[]; .id == $id and .pc_id == "pc-01" and .amount_cents == 100 and .seconds_added == $s)' \
  "$out/transactions.json" >/dev/null; then
  echo "FAIL: owner transactions lack id $id with amount_cents 100 and seconds_added $added" >&2
  exit 1
fi

# Direct read of the authority row while the Admin still holds the DB open.
[[ $id =~ ^[A-Za-z0-9-]+$ ]] || { echo "FAIL: unexpected coin id format: $id" >&2; exit 1; }
if ! sqlite3 -readonly -json "$db" \
  "SELECT id, pc_id, amount_cents, seconds_added, source, created_at FROM coin_transactions WHERE id = '$id'" \
  >"$out/sqlite-coin-transaction.txt" 2>"$out/sqlite-coin-transaction.err"; then
  echo "FAIL: live read-only sqlite3 read of $db failed: $(cat "$out/sqlite-coin-transaction.err")" >&2
  exit 1
fi
echo "sqlite: $(cat "$out/sqlite-coin-transaction.txt")"
if ! jq -e --argjson s "$added" \
  'length == 1 and .[0].amount_cents == 100 and .[0].seconds_added == $s' \
  "$out/sqlite-coin-transaction.txt" >/dev/null 2>&1; then
  echo "FAIL: coin_transactions row $id absent or disagrees (want amount_cents 100, seconds_added $added)" >&2
  exit 1
fi
echo "PASS"
