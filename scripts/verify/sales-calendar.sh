#!/usr/bin/env bash
# Sales across a New Year boundary against a fresh Admin whose clock the script
# moves; run via `scripts/verify/openpiso-run.sh run --clock '2025-12-31 23:40:00' -- scripts/verify/sales-calendar.sh`.
# clock: 2025-12-31 23:40:00
#
# Three ₱ coins on pc-01 through the real API, each at a clock the script sets:
#   2025-12-31 23:50 (Wed) 100, 2026-01-01 00:10 (Thu) 200, 2026-01-05 10:00 (Mon) 300.
# Checks:
#   - audit_log.created_at, read back in local time, is each coin's clock time
#   - /web-admin/reports/summary day buckets are 12-31/01-01/01-05 with 100/200/300
#   - week buckets are labelled by Monday: 2025-12-29 holds 300 (the two coins of
#     that week), 2026-01-05 holds 300
#   - /web-admin/reports/pc-sales over 2026-01-01..2026-01-31 cuts the 12-31 coin:
#     pc-01 coin 500, and over the whole span 600
#
# Every response is saved under $OPENPISO_RUN_DIR/out as <step>.json and
# <step>.status. Exits non-zero on any non-2xx step or failed check.
set -euo pipefail

run_dir="${OPENPISO_RUN_DIR:?run via openpiso-run.sh}"
clock="$run_dir/clock"
if [[ ! -f $clock ]]; then
  echo "FAIL: no clock file; run via: openpiso-run.sh run --clock 'YYYY-MM-DD HH:MM:SS' -- scripts/verify/${0##*/}" >&2
  exit 1
fi
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$here/lib.sh"

# set_clock <time>: the Admin sees it on its next call (temp file, then mv).
set_clock() {
  echo "$1" >"$clock.tmp" && mv "$clock.tmp" "$clock"
  echo "clock -> $1"
}
# coin <clock time> <amount>: one coin on pc-01 at that time.
coin() {
  set_clock "$1"
  call "coin-$2" -H 'Content-Type: application/json' \
    -d "{\"device_id\":\"dev-simulator\",\"pc_id\":\"pc-01\",\"amount_cents\":$2,\"pulse_count\":$(( $2 / 100 ))}" \
    "$api/api/coin-events"
}

set_clock "2025-12-31 23:40:00"
owner_setup
owner_mutation register-pc-01 -d '{"id":"pc-01","name":"PC 01"}' "$owner/web-admin/pcs"
coin "2025-12-31 23:50:00" 100
coin "2026-01-01 00:10:00" 200
coin "2026-01-05 10:00:00" 300

# audit_log.created_at is UTC; local time is what the Admin's clock said.
sqlite3 -readonly "$db" \
  "SELECT datetime(created_at,'localtime') FROM audit_log WHERE event_type = 'coin_accepted' ORDER BY created_at" \
  >"$out/audit-local.txt"
if [[ $(cat "$out/audit-local.txt") == $'2025-12-31 23:50:00\n2026-01-01 00:10:00\n2026-01-05 10:00:00' ]]; then
  echo "ok   audit_log.created_at matches the three clock times"
else
  echo "FAIL audit_log local times: $(tr '\n' ' ' <"$out/audit-local.txt")" >&2
  failures=$((failures + 1))
fi

for period in day week; do
  owner_mutation "summary-$period" \
    -d "{\"period\":\"$period\",\"from_date\":\"2025-12-01\",\"to_date\":\"2026-01-31\"}" \
    "$owner/web-admin/reports/summary"
done
check "day buckets 12-31, 01-01, 01-05 hold 100, 200, 300" "$out/summary-day.json" \
  '[.buckets[] | [.period_label, .coin_sales_cents]] == [["2025-12-31",100],["2026-01-01",200],["2026-01-05",300]]'
check "week buckets are labelled by Monday: 2025-12-29 holds 300, 2026-01-05 holds 300" "$out/summary-week.json" \
  '[.buckets[] | [.period_label, .coin_sales_cents]] == [["2025-12-29",300],["2026-01-05",300]]'

owner_mutation pcsales-cut -d '{"from_date":"2026-01-01","to_date":"2026-01-31"}' "$owner/web-admin/reports/pc-sales"
check "per-PC range 01-01..01-31 cuts the 12-31 coin: pc-01 coin 500" "$out/pcsales-cut.json" \
  '[.pcs[] | {id, coin_sales_cents}] == [{id: "pc-01", coin_sales_cents: 500}]'
owner_mutation pcsales-all -d '{"from_date":"2025-12-31","to_date":"2026-01-05"}' "$owner/web-admin/reports/pc-sales"
check "per-PC range 12-31..01-05 holds all three coins: pc-01 coin 600" "$out/pcsales-all.json" \
  '[.pcs[] | {id, coin_sales_cents}] == [{id: "pc-01", coin_sales_cents: 600}]'

if (( failures > 0 )); then echo "FAIL: $failures check(s)" >&2; exit 1; fi
echo "PASS"
