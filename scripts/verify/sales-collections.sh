#!/usr/bin/env bash
# Sales Report Coin/Voucher split and Cash Collection (spec #34) against a fresh
# Admin; run via
# `scripts/verify/openpiso-run.sh run -- scripts/verify/sales-collections.sh [section...]`.
#
# Setup (all today, all through the real API except one row):
#   coin ₱1 on pc-01, coin ₱5 on pc-02, single-mint sold voucher ₱20 (no PC),
#   batch-sold ₱5 card redeemed on pc-02 by a signed-up account, and a ₱1
#   Rejection Credit on pc-01. The credit needs a `coin_batch_rejected` audit
#   row, which only the coin pipeline writes, so that one row is inserted by hand.
#   Expected: Coin Sales 100+500+100 = 700, Voucher Sales 2000+500 = 2500,
#   Cash Revenue 3200.
#
# Sections: no arguments runs all, in the order below; names run the setup plus
# only those sections. An unknown name prints the valid names and exits 2 before
# any HTTP call. Each section reads only the setup's data and its own responses,
# so any subset passes.
#   split      for day, week and month summaries, every bucket and the total
#              have coin + voucher == cash revenue, the totals are 700/2500/3200,
#              and the week label is this week's Monday.
#   dashboard  /web-admin/dashboard today and /web-admin/today equal the report's
#              Today figure (day summary for the business date): 700/2500/3200.
#   range      inclusive From-To ranges of /web-admin/reports/summary, the week
#              bucket of a multi-day range, and refusals of reversed and
#              malformed dates (400 with a message).
#   pc-sales   /web-admin/reports/pc-sales rows for a range: pc-01 200/0,
#              pc-02 500/500, unassigned 0/2000; they sum to the range's 3200; a
#              range without today is all zeros; a reversed range is 400.
#   screens    headless-browser screenshots (reports.png, dashboard.png) and text
#              (reports.txt, dashboard.txt) of the Reports page and the Dashboard;
#              Coin 700, Voucher 2500, Cash Revenue 3200, the per-PC rows, Cash on
#              hand 700/2500 never collected. Read only, so collect still starts
#              from uncollected cash.
#   collect    Cash on hand, Collect per kind (server amount only), refused at
#              ₱0, concurrent Collects record once, revenue unchanged, audit.
#
# Every response is saved under $OPENPISO_RUN_DIR/out as <step>.json and
# <step>.status. Exits non-zero on any non-2xx step or failed check.
set -euo pipefail

sections=(split dashboard range pc-sales screens collect)
selected=("$@")
((${#selected[@]})) || selected=("${sections[@]}")
for s in "${selected[@]}"; do
  if [[ -z $s || " ${sections[*]} " != *" $s "* ]]; then
    echo "unknown section: '$s'; valid sections: ${sections[*]}" >&2
    exit 2
  fi
done

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$here/lib.sh"

coin() {
  call "coin-$1-$2" -H 'Content-Type: application/json' \
    -d "{\"device_id\":\"dev-simulator\",\"pc_id\":\"$1\",\"amount_cents\":$2,\"pulse_count\":$(( $2 / 100 ))}" \
    "$api/api/coin-events"
}
# expect_text <label> <file> <text>: a counted check that the body contains <text>.
expect_text() {
  if grep -q "$3" "$2"; then echo "ok   $1"; else echo "FAIL $1" >&2; failures=$((failures + 1)); fi
}
# expect_line <label> <text file> <exact line>: a counted check that the page text has that line.
expect_line() {
  if grep -Fxq -- "$3" "$2"; then echo "ok   $1"; else echo "FAIL $1: no line '$3' in $2" >&2; failures=$((failures + 1)); fi
}

# ---------- setup
owner_setup
owner_mutation register-pc-01 -d '{"id":"pc-01","name":"PC 01"}' "$owner/web-admin/pcs"
owner_mutation register-pc-02 -d '{"id":"pc-02","name":"PC 02"}' "$owner/web-admin/pcs"
coin pc-01 100
coin pc-02 500
owner_mutation sold-voucher \
  -d '{"seconds_value":600,"points_value_centi":0,"sold_amount_cents":2000}' "$owner/web-admin/vouchers"
owner_mutation batch \
  -d '{"prefix":"SOLD","count":1,"seconds_value":600,"points_value_centi":0,"cash_amount_cents":500}' \
  "$owner/web-admin/voucher-batches"
owner_get batch-get "$owner/web-admin/voucher-batches/$(jq -r .id "$out/batch.json")"
code=$(jq -r '[.. | objects | select(has("code")) | .code][0]' "$out/batch-get.json")
call signup -H 'Content-Type: application/json' \
  -d "{\"username\":\"sales_user\",\"password\":\"$pw\",\"pc_id\":\"pc-02\"}" "$api/api/accounts/signup"
call redeem-batch-card -H 'Content-Type: application/json' \
  -H "Authorization: Bearer $(jq -r .token "$out/signup.json")" \
  -d "{\"code\":\"$code\"}" "$api/api/vouchers/redeem"
# Hand-inserted: the coin pipeline is the only writer of coin_batch_rejected.
sqlite3 "$db" "INSERT INTO audit_log (id, event_type, outcome, actor, pc_id, summary, metadata_json)
  VALUES ('rej-sales-1','coin_batch_rejected','failure','system','pc-01','rejected','{\"pulse_count\":10}')"
owner_mutation rejection-credit \
  -d '{"rejection_audit_id":"rej-sales-1","denomination_cents":100,"coins":1}' "$owner/web-admin/rejection-credits"

# Business dates the sections share.
today=$(sqlite3 -readonly "$db" "SELECT date('now','localtime')")
monday=$(sqlite3 -readonly "$db" "SELECT date('now','localtime','weekday 0','-6 days')")
d3_ago=$(sqlite3 -readonly "$db" "SELECT date('now','localtime','-3 days')")
d1_ago=$(sqlite3 -readonly "$db" "SELECT date('now','localtime','-1 days')")
d1_ahead=$(sqlite3 -readonly "$db" "SELECT date('now','localtime','+1 days')")
d4_ahead=$(sqlite3 -readonly "$db" "SELECT date('now','localtime','+4 days')")
echo "business today $today, week Monday $monday"

# ---------- split
section_split() {
  local period f
  for period in day week month; do
    owner_mutation "summary-$period" \
      -d "{\"period\":\"$period\",\"from_date\":\"2000-01-01\",\"to_date\":\"2099-12-31\"}" \
      "$owner/web-admin/reports/summary"
    f="$out/summary-$period.json"
    check "$period totals 700 + 2500 = 3200" "$f" \
      '.coin_sales_cents == 700 and .voucher_sales_cents == 2500 and .cash_revenue_cents == 3200'
    check "$period every bucket sums" "$f" \
      'all(.buckets[]; .coin_sales_cents + .voucher_sales_cents == .cash_revenue_cents)'
  done
  check "day bucket labelled $today" "$out/summary-day.json" '[.buckets[].period_label] == [$d]' --arg d "$today"
  check "week bucket labelled Monday $monday" "$out/summary-week.json" '[.buckets[].period_label] == [$d]' --arg d "$monday"
  check "month bucket labelled ${today:0:7}" "$out/summary-month.json" '[.buckets[].period_label] == [$d]' --arg d "${today:0:7}"
}

# ---------- dashboard
section_dashboard() {
  owner_get dashboard "$owner/web-admin/dashboard"
  owner_get today "$owner/web-admin/today"
  owner_mutation summary-today -d "{\"period\":\"day\",\"from_date\":\"$today\",\"to_date\":\"$today\"}" \
    "$owner/web-admin/reports/summary"
  check "dashboard today is 700 + 2500 = 3200" "$out/dashboard.json" \
    '.today == {coin_sales_cents: 700, voucher_sales_cents: 2500, cash_revenue_cents: 3200}'
  check "/today equals dashboard today" "$out/today.json" --slurpfile d "$out/dashboard.json" '. == $d[0].today'
  check "dashboard today equals report Today" "$out/summary-today.json" --slurpfile d "$out/dashboard.json" \
    '.coin_sales_cents == $d[0].today.coin_sales_cents and .voucher_sales_cents == $d[0].today.voucher_sales_cents and .cash_revenue_cents == $d[0].today.cash_revenue_cents'
}

# ---------- range (reads only, adds no rows)
# Multi-day inclusive ranges around the business today. The last-UTC-second-before-
# local-midnight edge is covered by the Rust API test
# `report_summary_range_is_inclusive_by_local_date_and_validated`.
section_range() {
  range_summary() { # range_summary <name> <period> <from> <to>
    owner_mutation "$1" -d "{\"period\":\"$2\",\"from_date\":\"$3\",\"to_date\":\"$4\"}" \
      "$owner/web-admin/reports/summary"
  }
  range_refusal() { # range_refusal <name> <from> <to>: must be HTTP 400
    owner_status "$1" -d "{\"period\":\"day\",\"from_date\":\"$2\",\"to_date\":\"$3\"}" "$owner/web-admin/reports/summary"
    expect_status "$1 refused" "$out/$1.status" 400
  }
  range_summary range-includes day "$d3_ago" "$d1_ahead"
  check "range [today-3, today+1] includes today: 700 + 2500 = 3200" "$out/range-includes.json" \
    '.coin_sales_cents == 700 and .voucher_sales_cents == 2500 and .cash_revenue_cents == 3200
     and .from_date == $f and .to_date == $t and ([.buckets[].period_label] == [$today])' \
    --arg f "$d3_ago" --arg t "$d1_ahead" --arg today "$today"
  range_summary range-today-only day "$today" "$today"
  check "range [today, today] is inclusive at both ends: 3200" "$out/range-today-only.json" '.cash_revenue_cents == 3200'
  range_summary range-excludes-past day "$d3_ago" "$d1_ago"
  check "range [today-3, today-1] excludes today: 0 and no buckets" "$out/range-excludes-past.json" \
    '.cash_revenue_cents == 0 and .coin_sales_cents == 0 and .voucher_sales_cents == 0 and .buckets == []'
  range_summary range-excludes-future day "$d1_ahead" "$d4_ahead"
  check "range [today+1, today+4] excludes today: 0 and no buckets" "$out/range-excludes-future.json" \
    '.cash_revenue_cents == 0 and .buckets == []'
  range_summary range-week week "$d3_ago" "$d1_ahead"
  check "weekly bucket of a multi-day range is labelled Monday $monday" "$out/range-week.json" \
    '[.buckets[].period_label] == [$m] and .cash_revenue_cents == 3200' --arg m "$monday"
  range_refusal range-reversed "$d1_ahead" "$d3_ago"
  expect_text "reversed range explains itself" "$out/range-reversed.json" 'from_date must not be after to_date'
  range_refusal range-malformed "2026-1-5" "$today"
  expect_text "malformed date explains itself" "$out/range-malformed.json" 'date must be YYYY-MM-DD'
}

# ---------- pc-sales (reads only, adds no rows)
# Expected for today: pc-01 coin 200 (₱1 coin + ₱1 Rejection Credit) voucher 0;
# pc-02 coin 500 voucher 500 (batch card redeemed there); unassigned voucher
# 2000 (single-mint sold voucher). Rows sum to the range's Cash Revenue 3200.
section_pc_sales() {
  pc_sales() { # pc_sales <name> <from> <to>
    owner_mutation "$1" -d "{\"from_date\":\"$2\",\"to_date\":\"$3\"}" "$owner/web-admin/reports/pc-sales"
  }
  pc_sales pcsales-today "$today" "$today"
  check "per-PC rows split Coin/Voucher Sales" "$out/pcsales-today.json" \
    '[.pcs[] | {id, coin_sales_cents, voucher_sales_cents}] == [
       {id: "pc-01", coin_sales_cents: 200, voucher_sales_cents: 0},
       {id: "pc-02", coin_sales_cents: 500, voucher_sales_cents: 500}]'
  check "unassigned row holds the single-mint sold voucher 2000" "$out/pcsales-today.json" \
    '.unassigned == {coin_sales_cents: 0, voucher_sales_cents: 2000}'
  owner_mutation pcsales-summary-today -d "{\"period\":\"day\",\"from_date\":\"$today\",\"to_date\":\"$today\"}" \
    "$owner/web-admin/reports/summary"
  check "PC rows + unassigned == range Cash Revenue 3200" "$out/pcsales-today.json" \
    --slurpfile s "$out/pcsales-summary-today.json" \
    '([.pcs[] | .coin_sales_cents + .voucher_sales_cents] | add) + .unassigned.coin_sales_cents + .unassigned.voucher_sales_cents
       == $s[0].cash_revenue_cents and $s[0].cash_revenue_cents == 3200'
  pc_sales pcsales-multi-day "$d3_ago" "$d1_ahead"
  check "multi-day range around today gives the same rows" "$out/pcsales-multi-day.json" \
    --slurpfile t "$out/pcsales-today.json" '.pcs == $t[0].pcs and .unassigned == $t[0].unassigned'
  pc_sales pcsales-excludes "$d3_ago" "$d1_ago"
  check "range excluding today: every PC and unassigned are zero" "$out/pcsales-excludes.json" \
    '(.pcs | length) == 2 and all(.pcs[]; .coin_sales_cents == 0 and .voucher_sales_cents == 0)
     and .unassigned == {coin_sales_cents: 0, voucher_sales_cents: 0}'
  owner_status pcsales-reversed -d "{\"from_date\":\"$d1_ahead\",\"to_date\":\"$d3_ago\"}" "$owner/web-admin/reports/pc-sales"
  expect_status "per-PC reversed range refused" "$out/pcsales-reversed.status" 400
}

# ---------- screens (reads only: renders pages, changes no state)
section_screens() {
  local t=$'\t' r="$out/reports.txt" d="$out/dashboard.txt"
  bun "$here/shot.ts" "$jar" \
    goto /admin/reports wait "Unassigned" shot reports text reports \
    goto /admin/dashboard wait "PC 02" shot dashboard text dashboard
  expect_figure "$r" "Coin Sales" "₱7.00"
  expect_figure "$r" "Voucher Sales" "₱25.00"
  expect_figure "$r" "Cash Revenue" "₱32.00"
  expect_figure "$r" "Coin Box · Uncollected" "₱7.00"
  expect_figure "$r" "Voucher Cash · Uncollected" "₱25.00"
  expect_text "Cash on hand: both kinds never collected" "$r" 'Last collected: Never'
  expect_line "PC 01 row" "$r" "PC 01${t}₱2.00${t}₱0.00${t}₱2.00"
  expect_line "PC 02 row" "$r" "PC 02${t}₱5.00${t}₱5.00${t}₱10.00"
  expect_line "Unassigned row" "$r" "Unassigned${t}₱0.00${t}₱20.00${t}₱20.00"
  expect_figure "$d" "Today's Sales" "₱32.00"
  expect_figure "$d" "Coin Sales" "₱7.00"
  expect_figure "$d" "Voucher Sales" "₱25.00"
}

# ---------- collect (Collect calls write cash_collections and audit rows)
# Uses the setup above: coin box 700, voucher cash 2500. Collect never moves a
# revenue figure, so the report is read before and after.
section_collect() {
  local collect_url="$owner/web-admin/cash-collections" racers=6 r wins conflicts winner
  owner_mutation cc-summary-before -d '{"period":"day"}' "$owner/web-admin/reports/summary"
  owner_get cc-on-hand-before "$owner/web-admin/cash-on-hand"
  check "Cash on hand before: 700 coin box, 2500 voucher cash, never collected" "$out/cc-on-hand-before.json" \
    '. == {coin_box: {uncollected_cents: 700, last_collection: null}, voucher_cash: {uncollected_cents: 2500, last_collection: null}, resellers: {uncollected_cents: 0}}'

  # One Collect per kind, the kind alone (resellers.sh `collect` proves an amount is refused).
  owner_mutation cc-collect-coin-box -d '{"kind":"coin_box"}' "$collect_url"
  check "Coin Box Collection records the server amount 700" "$out/cc-collect-coin-box.json" \
    '.kind == "coin_box" and .amount_cents == 700 and (.collected_at | length > 0)'

  # Refused at ₱0.
  owner_status cc-collect-coin-box-again -d '{"kind":"coin_box"}' "$collect_url"
  expect_status "second Coin Box Collect at ₱0 refused" "$out/cc-collect-coin-box-again.status" 409

  # Concurrent Collect calls (two tabs) record the cash once.
  for r in $(seq $racers); do
    owner_status "cc-race-$r" -d '{"kind":"voucher_cash"}' "$collect_url" &
  done
  wait
  wins=$(cat "$out"/cc-race-*.status | grep -c '^200$' || true)
  conflicts=$(cat "$out"/cc-race-*.status | grep -c '^409$' || true)
  if [[ $wins == 1 && $conflicts == $(( racers - 1 )) ]]; then
    echo "ok   $racers concurrent Voucher Cash Collects: 1 recorded, $conflicts refused"
  else
    echo "FAIL concurrent Collect: $wins ok, $conflicts conflicts of $racers" >&2
    failures=$((failures + 1))
  fi
  winner=$(grep -l '^200$' "$out"/cc-race-*.status | head -1)
  check "the winning Voucher Cash Collection is 2500" "${winner%.status}.json" '.kind == "voucher_cash" and .amount_cents == 2500'

  owner_get cc-on-hand-after "$owner/web-admin/cash-on-hand"
  check "Cash on hand after: both kinds 0, last collections 700 and 2500" "$out/cc-on-hand-after.json" \
    '.coin_box.uncollected_cents == 0 and .coin_box.last_collection.amount_cents == 700
     and .voucher_cash.uncollected_cents == 0 and .voucher_cash.last_collection.amount_cents == 2500'
  sqlite3 -readonly "$db" "SELECT kind || ' ' || amount_cents FROM cash_collections ORDER BY kind" >"$out/cc-rows.txt"
  if [[ $(cat "$out/cc-rows.txt") == $'coin_box 700\nvoucher_cash 2500' ]]; then
    echo "ok   cash_collections holds exactly one row per kind"
  else
    echo "FAIL cash_collections rows: $(cat "$out/cc-rows.txt")" >&2
    failures=$((failures + 1))
  fi

  owner_mutation cc-summary-after -d '{"period":"day"}' "$owner/web-admin/reports/summary"
  check "revenue figures identical before and after Collect" "$out/cc-summary-after.json" \
    --slurpfile b "$out/cc-summary-before.json" '. == $b[0]'
  owner_mutation cc-audit -d '{"category":"custody"}' "$owner/web-admin/audit/search"
  check "Audit Log has 2 non-cash cash_collected events under custody" "$out/cc-audit.json" \
    '.total == 2 and all(.rows[]; .event_type == "cash_collected" and .cash_flag == false)'
}

# Canonical order, whatever order the names were given in.
for s in "${sections[@]}"; do
  if [[ " ${selected[*]} " == *" $s "* ]]; then "section_${s//-/_}"; fi
done

if (( failures > 0 )); then echo "FAIL: $failures check(s)" >&2; exit 1; fi
echo "PASS"
