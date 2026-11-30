#!/usr/bin/env bash
# Resellers (spec #46, ADR-0093) against a fresh Admin; run via
# `scripts/verify/openpiso-run.sh run --clock '2026-11-30 10:00:00' -- scripts/verify/resellers.sh [section...]`.
# clock: 2026-11-30 10:00:00
#
# Setup (all through the real API): owner; before any reseller batch exists, a
# ₱10 counter Voucher sold, its Voucher Cash Collected, then a ₱5 one sold (so
# ₱15 of Voucher Sales, ₱5 Voucher Cash Uncollected, read back as
# pre-on-hand.json); two Resellers ("Aling Nena" with a note, "Mang Tonyo"
# without), a third, "Old Supplier", archived, and one unredeemed batch (prefix
# SHOW) for Aling Nena at ₱15 on a ₱25 Face Value.
#
# Sections: no arguments runs all, in the order below; names run the setup plus
# only those sections. An unknown name prints the valid names and exits 2 before
# any HTTP call. Each section reads only the setup's data and its own responses.
#   records  create, edit name and note, archive over HTTP; refusals for a blank
#            or 61-character name, a case-insensitive duplicate, an archived
#            Reseller archived again, an unknown id; no delete route; no Owner
#            Session or no CSRF refused; one admin Audit Log event per mutation.
#   screens  headless-browser screenshots and text of the Resellers page with
#            archived hidden (resellers.png) and shown (resellers-archived.png):
#            names, notes, ₱0.00 owed; the batch form's Reseller fields
#            (batch-form.png): the Face Value label, the Reseller picker
#            offering active Resellers only, the Reseller Price field; the
#            setup's reseller batch in the list and detail, each with its
#            Reseller line (batch-detail.png).
#   mint     a batch naming Aling Nena at a ₱15 Reseller Price on a ₱25 Face
#            Value; refusals for a price without a Reseller, a Reseller without
#            a price, a zero price, a price above the Face Value, a promo batch
#            with either, an unknown and an archived Reseller; an ordinary batch
#            unchanged; detail, list and every card (the CSV and print source)
#            keep the Face Value; no batch route assigns a Reseller after mint;
#            the mint Audit Log event carries the Reseller and its price.
#   sales    a reseller card (₱25 Face Value, ₱15 Reseller Price) redeemed on
#            PC 01 and an ordinary ₱20 batch card on PC 02: nothing at mint, then
#            Voucher Sales and Cash Revenue 5000 today (the setup's 1500 counter
#            sales plus 1500 + 2000), per-PC 1500 / 2000 and 1500 unassigned, PC
#            and Account reports 1500 / 2000, points follow the batch, and the
#            redemption event carries the Reseller.
#   split    with no reseller batch yet, Voucher Cash Uncollected was all-time
#            Voucher Sales minus its collection (the setup's reads). Then two
#            Mang Tonyo cards (₱30 Face Value, ₱20 Reseller Price) and one ₱15
#            counter batch card redeemed: Mang Tonyo's sales and Reseller
#            Uncollected 4000, Voucher Cash Uncollected +1500 only, Resellers owe
#            +4000, counter + every Reseller's sales = all-time Voucher Sales.
#            Collect on Voucher Cash and on the coin box take everything as
#            before and leave the Reseller figures unchanged. Screens of the
#            Resellers page (split-resellers.png) and Cash on hand
#            (split-reports.png): figures, "Resellers owe" linking to the
#            Resellers page with no Collect, counter-cash copy, no reseller tile.
#   void-expiry  a Kuya Vic batch (₱20 Face Value, ₱12 Reseller Price) with one
#            card redeemed, then voided: its other cards refused, Reseller
#            Uncollected stays 1200. Under `run --clock` only: a second batch
#            expiring an hour after the frozen time, one card redeemed, the clock
#            moved two hours on, the next card refused as expired, Reseller
#            Uncollected stays 2400. Without a clock the expiry half prints SKIP.
#   collect  Ka Pedring owes three ₱20 Reseller Price cards (6000): a 2500
#            Reseller Collection with a trimmed note; refusals (zero, negative,
#            above what is owed, unknown Reseller, missing amount or Reseller,
#            201-character note, and an amount, Reseller or note on the coin box
#            or voucher cash kinds); two 2000 payments at once on 3500 owed record
#            one; the Record payment dialog pre-fills the 1500 remainder, confirms
#            it with what remains and that it cannot be undone, and records it
#            (collect-dialog.png, collect-confirm.png), then the per-Reseller
#            history lists all three (collect-history.png); the history route
#            newest first; Voucher Sales, Cash Revenue and Voucher Cash unmoved;
#            no edit or delete route; one custody Audit Log event per payment,
#            carrying the kind, the Reseller and the note.
#   archive  a Reseller with one card redeemed is archived: refused on a new
#            batch, its next card still redeems and its Reseller Uncollected
#            grows to 2000; a 500 payment is still recorded for it (owes 1500);
#            the Resellers page shows it without the toggle while the archived
#            Old Supplier (owing 0) stays hidden (archive.png).
#
# Every response is saved under $OPENPISO_RUN_DIR/out as <step>.json and
# <step>.status. Exits non-zero on any non-2xx step or failed check.
set -euo pipefail

sections=(records screens mint sales split void-expiry collect archive)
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

expect_text() { # expect_text <label> <file> <text>
  if grep -Fq -- "$3" "$2"; then echo "ok   $1"; else echo "FAIL $1: no '$3' in $2" >&2; failures=$((failures + 1)); fi
}
expect_no_text() { # expect_no_text <label> <file> <text>
  if grep -Fq -- "$3" "$2"; then echo "FAIL $1: '$3' found in $2" >&2; failures=$((failures + 1)); else echo "ok   $1"; fi
}

# ---------- setup
owner_setup
# A database with voucher cash already collected and no reseller batch (split reads these).
owner_mutation counter-sold-1 -d '{"seconds_value":600,"points_value_centi":0,"sold_amount_cents":1000}' "$owner/web-admin/vouchers"
owner_get pre-on-hand-1 "$owner/web-admin/cash-on-hand"
owner_mutation pre-collect -d '{"kind":"voucher_cash"}' "$owner/web-admin/cash-collections"
owner_mutation counter-sold-2 -d '{"seconds_value":600,"points_value_centi":0,"sold_amount_cents":500}' "$owner/web-admin/vouchers"
owner_get pre-on-hand "$owner/web-admin/cash-on-hand"
owner_mutation create-nena -d '{"name":"  Aling Nena  ","note":"  Sari-sari store, Purok 3  "}' "$owner/web-admin/resellers"
owner_mutation create-tonyo -d '{"name":"Mang Tonyo"}' "$owner/web-admin/resellers"
owner_mutation create-old -d '{"name":"Old Supplier","note":"   "}' "$owner/web-admin/resellers"
nena=$(jq -r .id "$out/create-nena.json")
tonyo=$(jq -r .id "$out/create-tonyo.json")
old=$(jq -r .id "$out/create-old.json")
owner_mutation archive-old -d '{}' "$owner/web-admin/resellers/$old/archive"
owner_mutation mint-show -d "{\"prefix\":\"SHOW\",\"count\":1,\"seconds_value\":600,\"points_value_centi\":2500,
  \"cash_amount_cents\":2500,\"reseller_id\":\"$nena\",\"reseller_price_cents\":1500}" "$owner/web-admin/voucher-batches"

# ---------- records
section_records() {
  local r="$owner/web-admin/resellers"
  check "create trims name and note, starts active and owing 0" "$out/create-nena.json" \
    '.name == "Aling Nena" and .note == "Sari-sari store, Purok 3" and .archived_at == null
     and .uncollected_cents == 0 and (.created_at | length > 0) and (.id | length > 0)'
  check "create without a note stores null" "$out/create-tonyo.json" '.note == null'
  check "a blank note stores null" "$out/create-old.json" '.note == null'
  check "archive sets archived_at" "$out/archive-old.json" '.id == $id and (.archived_at | length > 0)' --arg id "$old"

  # Edits go to a Reseller of this section's own, so the setup's stay as made.
  owner_mutation create-ben -d '{"name":"Kuya Ben","note":"Market stall"}' "$r"
  ben=$(jq -r .id "$out/create-ben.json")
  owner_mutation edit-ben -X PUT -d '{"name":"Kuya Benny","note":"Tricycle terminal"}' "$r/$ben"
  check "edit changes name and note" "$out/edit-ben.json" \
    '.id == $id and .name == "Kuya Benny" and .note == "Tricycle terminal" and .archived_at == null' --arg id "$ben"
  owner_mutation edit-ben-clear -X PUT -d '{"name":"Kuya Benny","note":""}' "$r/$ben"
  check "edit with an empty note clears it" "$out/edit-ben-clear.json" '.note == null'
  owner_mutation edit-ben-case -X PUT -d '{"name":"KUYA BENNY","note":null}' "$r/$ben"
  check "a Reseller may change the case of its own name" "$out/edit-ben-case.json" '.name == "KUYA BENNY"'

  owner_get list "$r"
  check "list holds all four, archived included, each owing 0" "$out/list.json" \
    '([.[].name] | sort) == ["Aling Nena", "KUYA BENNY", "Mang Tonyo", "Old Supplier"] and all(.[]; .uncollected_cents == 0)'
  check "list marks only Old Supplier archived" "$out/list.json" \
    '[.[] | select(.archived_at != null) | .id] == [$id]' --arg id "$old"

  # Refusals.
  local long; long=$(printf 'x%.0s' $(seq 61))
  owner_status refuse-blank -d '{"name":"   "}' "$r"
  expect_status "blank name refused" "$out/refuse-blank.status" 400
  owner_status refuse-long -d "{\"name\":\"$long\"}" "$r"
  expect_status "61-character name refused" "$out/refuse-long.status" 400
  owner_status accept-60 -d "{\"name\":\"${long:1}\"}" "$r"
  expect_status "60-character name accepted" "$out/accept-60.status" 200
  owner_status refuse-dup -d '{"name":"aling nena"}' "$r"
  expect_status "case-insensitive duplicate name refused" "$out/refuse-dup.status" 409
  owner_status refuse-dup-archived -d '{"name":" OLD SUPPLIER "}' "$r"
  expect_status "an archived Reseller's name stays taken" "$out/refuse-dup-archived.status" 409
  owner_status refuse-edit-dup -X PUT -d '{"name":"Aling NENA"}' "$r/$ben"
  expect_status "edit to another Reseller's name refused" "$out/refuse-edit-dup.status" 409
  owner_status refuse-edit-blank -X PUT -d '{"name":""}' "$r/$ben"
  expect_status "edit to a blank name refused" "$out/refuse-edit-blank.status" 400
  owner_status refuse-long-note -d "{\"name\":\"Long Note\",\"note\":\"$(printf 'n%.0s' $(seq 201))\"}" "$r"
  expect_status "201-character note refused" "$out/refuse-long-note.status" 400
  owner_status refuse-rearchive -d '{}' "$r/$old/archive"
  expect_status "archiving an archived Reseller refused" "$out/refuse-rearchive.status" 409
  owner_status refuse-unknown-edit -X PUT -d '{"name":"Ghost"}' "$r/no-such-reseller"
  expect_status "edit of an unknown Reseller refused" "$out/refuse-unknown-edit.status" 404
  owner_status refuse-unknown-archive -d '{}' "$r/no-such-reseller/archive"
  expect_status "archive of an unknown Reseller refused" "$out/refuse-unknown-archive.status" 404
  owner_status refuse-delete -X DELETE "$r/$nena"
  expect_status "no delete route for a Reseller" "$out/refuse-delete.status" 405
  curl -sS -o "$out/refuse-no-session.json" -w '%{http_code}\n' "$r" >"$out/refuse-no-session.status" || true
  expect_status "list without an Owner Session refused" "$out/refuse-no-session.status" 401
  curl -sS -o "$out/refuse-no-csrf.json" -w '%{http_code}\n' -b "$jar" -H "Origin: $owner" \
    -H 'Content-Type: application/json' -d '{"name":"No Csrf"}' "$r" >"$out/refuse-no-csrf.status" || true
  expect_status "create without CSRF refused" "$out/refuse-no-csrf.status" 403

  owner_get list-after "$r"
  check "refusals changed nothing: Nena intact, 5 Resellers" "$out/list-after.json" \
    'length == 5 and any(.[]; .id == $id and .name == "Aling Nena" and .archived_at == null)' --arg id "$nena"

  # Setup: 3 creates + 1 archive; this section: 2 creates (Ben, 60 characters) + 3 edits.
  owner_mutation audit -d '{"category":"admin"}' "$owner/web-admin/audit/search"
  check "Audit Log: 5 reseller_created, 3 reseller_updated, 1 reseller_archived" "$out/audit.json" \
    '[.rows[] | .event_type | select(startswith("reseller_"))] | group_by(.) | map({(.[0]): length}) | add
       == {reseller_archived: 1, reseller_created: 5, reseller_updated: 3}'
  check "reseller audit events are non-cash admin events" "$out/audit.json" \
    'all(.rows[] | select(.event_type | startswith("reseller_")); .cash_flag == false and .actor == "admin")'
}

# batch_body <prefix> <count> <cash cents> [extra json fields]: a batch request.
batch_body() {
  printf '{"prefix":"%s","count":%s,"seconds_value":600,"points_value_centi":2500,"cash_amount_cents":%s%s}' \
    "$1" "$2" "$3" "${4:+,$4}"
}
# sql <query>: one read of the live database.
sql() { sqlite3 -readonly -cmd ".timeout 5000" "$db" "$1"; }
# The Admin's business date: the frozen clock's under `run --clock`, else the host's.
clock_file="$OPENPISO_RUN_DIR/clock"
admin_today() { if [[ -f $clock_file ]]; then date -d "$(cat "$clock_file")" +%F; else date +%F; fi; }
# peso <cents>: the owner screens' money format, e.g. 123456 -> ₱1,234.56.
peso() { printf '₱%s.%02d' "$(sed ':a;s/\B[0-9]\{3\}\>/,&/;ta' <<<$(( $1 / 100 )))" $(( $1 % 100 )); }
# expect_same <label> <a> <b>: two values computed independently agree.
expect_same() {
  if [[ $2 == "$3" ]]; then echo "ok   $1 ($2)"; else echo "FAIL $1: $2 != $3" >&2; failures=$((failures + 1)); fi
}
all_time='{"period":"day","from_date":"2000-01-01","to_date":"2099-12-31"}'
# signup_on <name> <username> <pc id>: a new Account at that PC; prints its token.
signup_on() {
  call "$1" -H 'Content-Type: application/json' \
    -d "{\"username\":\"$2\",\"password\":\"$pw\",\"pc_id\":\"$3\"}" "$api/api/accounts/signup" >&2
  jq -r .token "$out/$1.json"
}
# redeem <name> <token> <code>: records the status of a redemption, whatever it is.
redeem() {
  curl -sS -o "$out/$1.json" -w '%{http_code}\n' -H 'Content-Type: application/json' \
    -H "Authorization: Bearer $2" -d "{\"code\":\"$3\"}" "$api/api/vouchers/redeem" >"$out/$1.status" || true
  echo "$1: HTTP $(cat "$out/$1.status") $(head -c 200 "$out/$1.json")"
}
# codes_of <detail json>: the batch's card codes, in order.
codes_of() { jq -r '.vouchers[].code' "$1"; }
# reseller_field <list json> <id> <field>
reseller_field() { jq -r --arg id "$2" ".[] | select(.id == \$id) | .$3" "$1"; }

# ---------- mint
section_mint() {
  local b="$owner/web-admin/voucher-batches" ok_id plain_id
  owner_mutation mint-reseller -d "$(batch_body NENA 3 2500 "\"reseller_id\":\"$nena\",\"reseller_price_cents\":1500")" "$b"
  ok_id=$(jq -r .id "$out/mint-reseller.json")
  check "reseller batch: sold at Face Value 2500, Reseller Aling Nena at 1500" "$out/mint-reseller.json" \
    '.kind == "sold" and .cash_amount_cents == 2500 and .reseller_id == $r
     and .reseller_name == "Aling Nena" and .reseller_price_cents == 1500' --arg r "$nena"
  owner_mutation mint-plain -d "$(batch_body PLAIN 2 2000)" "$b"
  plain_id=$(jq -r .id "$out/mint-plain.json")
  check "ordinary batch: no Reseller, no Reseller Price" "$out/mint-plain.json" \
    '.kind == "sold" and .cash_amount_cents == 2000 and .reseller_id == null
     and .reseller_name == null and .reseller_price_cents == null'

  refuse() { # refuse <name> <want status> <label> <body>
    owner_status "$1" -d "$4" "$b"
    expect_status "$3" "$out/$1.status" "$2"
  }
  refuse mint-refuse-no-reseller 400 "a Reseller Price without a Reseller refused" \
    "$(batch_body BAD 1 2500 '"reseller_price_cents":1500')"
  refuse mint-refuse-no-price 400 "a Reseller without a Reseller Price refused" \
    "$(batch_body BAD 1 2500 "\"reseller_id\":\"$nena\"")"
  refuse mint-refuse-zero 400 "a zero Reseller Price refused" \
    "$(batch_body BAD 1 2500 "\"reseller_id\":\"$nena\",\"reseller_price_cents\":0")"
  refuse mint-refuse-negative 400 "a negative Reseller Price refused" \
    "$(batch_body BAD 1 2500 "\"reseller_id\":\"$nena\",\"reseller_price_cents\":-100")"
  refuse mint-refuse-above 400 "a Reseller Price above the Face Value refused" \
    "$(batch_body BAD 1 2500 "\"reseller_id\":\"$nena\",\"reseller_price_cents\":2501")"
  refuse mint-refuse-promo 400 "a promo batch with a Reseller and price refused" \
    "$(batch_body BAD 1 0 "\"reseller_id\":\"$nena\",\"reseller_price_cents\":1500")"
  refuse mint-refuse-promo-reseller 400 "a promo batch with only a Reseller refused" \
    "$(batch_body BAD 1 0 "\"reseller_id\":\"$nena\"")"
  refuse mint-refuse-unknown 404 "an unknown Reseller refused" \
    "$(batch_body BAD 1 2500 '"reseller_id":"no-such-reseller","reseller_price_cents":1500')"
  refuse mint-refuse-archived 409 "an archived Reseller refused" \
    "$(batch_body BAD 1 2500 "\"reseller_id\":\"$old\",\"reseller_price_cents\":1500")"
  owner_mutation mint-equal -d "$(batch_body EQUAL 1 2500 "\"reseller_id\":\"$nena\",\"reseller_price_cents\":2500")" "$b"
  check "a Reseller Price equal to the Face Value accepted" "$out/mint-equal.json" '.reseller_price_cents == 2500'

  owner_get mint-detail "$b/$ok_id"
  check "detail carries the Reseller and price beside the Face Value" "$out/mint-detail.json" \
    '.cash_amount_cents == 2500 and .reseller_name == "Aling Nena" and .reseller_price_cents == 1500'
  check "every card keeps the Face Value (CSV and print source): 3 cards at 2500" "$out/mint-detail.json" \
    '(.vouchers | length) == 3 and all(.vouchers[]; .sold_amount_cents == 2500 and .kind == "sold" and .status == "active")'
  owner_get mint-list "$b?limit=100"
  check "list shows the Reseller on its batch only" "$out/mint-list.json" \
    'any(.[]; .id == $ok and .reseller_name == "Aling Nena" and .reseller_price_cents == 1500)
     and any(.[]; .id == $plain and .reseller_name == null and .reseller_price_cents == null)
     and ([.[] | select(.prefix == "BAD")] | length) == 0' --arg ok "$ok_id" --arg plain "$plain_id"

  # Fixed at mint: no route writes a Reseller onto an existing batch.
  owner_status mint-no-put -X PUT -d "{\"reseller_id\":\"$nena\",\"reseller_price_cents\":1000}" "$b/$plain_id"
  owner_status mint-no-patch -X PATCH -d "{\"reseller_id\":\"$nena\",\"reseller_price_cents\":1000}" "$b/$plain_id"
  expect_status "no PUT on a batch" "$out/mint-no-put.status" 405
  expect_status "no PATCH on a batch" "$out/mint-no-patch.status" 405
  owner_get mint-plain-after "$b/$plain_id"
  check "the ordinary batch still has no Reseller" "$out/mint-plain-after.json" '.reseller_id == null and .reseller_price_cents == null'

  sql "SELECT json_object('reseller_id', json_extract(metadata_json, '\$.reseller_id'),
         'reseller_price_cents', json_extract(metadata_json, '\$.reseller_price_cents'),
         'cash_amount_cents', json_extract(metadata_json, '\$.cash_amount_cents'), 'cash_flag', cash_flag)
       FROM audit_log WHERE event_type = 'voucher_batch_minted'
         AND json_extract(metadata_json, '\$.batch_id') = '$ok_id'" >"$out/mint-audit.json"
  check "mint Audit Log event carries the Reseller and price, no cash" "$out/mint-audit.json" \
    '. == {reseller_id: $r, reseller_price_cents: 1500, cash_amount_cents: 2500, cash_flag: 0}' --arg r "$nena"
}

# ---------- sales
section_sales() {
  local b="$owner/web-admin/voucher-batches" rb pb rcode pcode today buyer1 buyer2
  owner_mutation sales-pc-01 -d '{"id":"pc-01","name":"PC 01"}' "$owner/web-admin/pcs"
  owner_mutation sales-pc-02 -d '{"id":"pc-02","name":"PC 02"}' "$owner/web-admin/pcs"
  owner_mutation sales-mint-reseller -d "$(batch_body SALER 2 2500 "\"reseller_id\":\"$nena\",\"reseller_price_cents\":1500")" "$b"
  owner_mutation sales-mint-plain -d "$(batch_body SALEP 1 2000)" "$b"
  rb=$(jq -r .id "$out/sales-mint-reseller.json")
  pb=$(jq -r .id "$out/sales-mint-plain.json")
  owner_get sales-reseller-detail "$b/$rb"
  owner_get sales-plain-detail "$b/$pb"
  rcode=$(jq -r '.vouchers[0].code' "$out/sales-reseller-detail.json")
  pcode=$(jq -r '.vouchers[0].code' "$out/sales-plain-detail.json")
  today=$(admin_today)

  owner_mutation sales-after-mint -d "$all_time" "$owner/web-admin/reports/summary"
  check "nothing is added at mint: only the setup's 1500 counter sales" "$out/sales-after-mint.json" \
    '.voucher_sales_cents == 1500 and .cash_revenue_cents == 1500'

  call sales-signup-1 -H 'Content-Type: application/json' \
    -d "{\"username\":\"nena_buyer\",\"password\":\"$pw\",\"pc_id\":\"pc-01\"}" "$api/api/accounts/signup"
  call sales-signup-2 -H 'Content-Type: application/json' \
    -d "{\"username\":\"counter_buyer\",\"password\":\"$pw\",\"pc_id\":\"pc-02\"}" "$api/api/accounts/signup"
  buyer1=$(jq -r .account.id "$out/sales-signup-1.json")
  buyer2=$(jq -r .account.id "$out/sales-signup-2.json")
  call sales-redeem-reseller -H 'Content-Type: application/json' \
    -H "Authorization: Bearer $(jq -r .token "$out/sales-signup-1.json")" -d "{\"code\":\"$rcode\"}" "$api/api/vouchers/redeem"
  call sales-redeem-plain -H 'Content-Type: application/json' \
    -H "Authorization: Bearer $(jq -r .token "$out/sales-signup-2.json")" -d "{\"code\":\"$pcode\"}" "$api/api/vouchers/redeem"
  check "the reseller card credits the batch's time and Face-Value points" "$out/sales-redeem-reseller.json" \
    '[.. | objects | select(has("points_balance_centi")) | .points_balance_centi] | any(. == 2500)'

  owner_mutation sales-summary -d "$all_time" "$owner/web-admin/reports/summary"
  check "Voucher Sales 1500 counter + 1500 + 2000 = 5000, all Cash Revenue, on $today" "$out/sales-summary.json" \
    '.voucher_sales_cents == 5000 and .cash_revenue_cents == 5000 and .coin_sales_cents == 0
     and [.buckets[] | {period_label, voucher_sales_cents}] == [{period_label: $d, voucher_sales_cents: 5000}]' --arg d "$today"
  owner_get sales-today "$owner/web-admin/today"
  check "today's figures: Voucher Sales 5000" "$out/sales-today.json" '.voucher_sales_cents == 5000 and .cash_revenue_cents == 5000'
  owner_mutation sales-pc-sales -d "{\"from_date\":\"$today\",\"to_date\":\"$today\"}" "$owner/web-admin/reports/pc-sales"
  check "per-PC sales: PC 01 1500 (reseller card), PC 02 2000 (ordinary card)" "$out/sales-pc-sales.json" \
    '[.pcs[] | {id, voucher_sales_cents}] == [{id: "pc-01", voucher_sales_cents: 1500}, {id: "pc-02", voucher_sales_cents: 2000}]
     and .unassigned.voucher_sales_cents == 1500'
  owner_mutation sales-pc-01-report -d "{\"pc_id\":\"pc-01\",\"from_date\":\"$today\",\"to_date\":\"$today\"}" "$owner/web-admin/reports/pc"
  check "PC 01 report: Cash Revenue 1500" "$out/sales-pc-01-report.json" '.cash_revenue_cents == 1500'
  owner_mutation sales-account-1 -d "{\"account_id\":\"$buyer1\",\"from_date\":\"$today\",\"to_date\":\"$today\"}" "$owner/web-admin/reports/account"
  owner_mutation sales-account-2 -d "{\"account_id\":\"$buyer2\",\"from_date\":\"$today\",\"to_date\":\"$today\"}" "$owner/web-admin/reports/account"
  check "Account report of the reseller card's redeemer: 1500" "$out/sales-account-1.json" '.cash_revenue_cents == 1500'
  check "Account report of the ordinary card's redeemer: 2000" "$out/sales-account-2.json" '.cash_revenue_cents == 2000'

  owner_get sales-reseller-after "$b/$rb"
  check "the redeemed reseller card still stores its Face Value" "$out/sales-reseller-after.json" \
    'all(.vouchers[]; .sold_amount_cents == 2500) and .redeemed_count == 1'
  sql "SELECT json_group_array(json_object('code', json_extract(metadata_json, '\$.code'),
         'amount_cents', amount_cents, 'cash_flag', cash_flag, 'pc_id', pc_id,
         'reseller_id', json_extract(metadata_json, '\$.reseller_id')))
       FROM (SELECT * FROM audit_log WHERE event_type = 'sold_voucher_redeemed' ORDER BY created_at, rowid)" \
    >"$out/sales-audit.json"
  check "redemption events: reseller card 1500 with the Reseller, ordinary card 2000 without" "$out/sales-audit.json" \
    '(map({key: .code, value: del(.code)}) | from_entries) == {
       ($r): {amount_cents: 1500, cash_flag: 1, pc_id: "pc-01", reseller_id: $n},
       ($p): {amount_cents: 2000, cash_flag: 1, pc_id: "pc-02", reseller_id: null}}' \
    --arg r "$rcode" --arg p "$pcode" --arg n "$nena"
}

# ---------- screens (reads only)
section_screens() {
  local p="$out/resellers.txt" a="$out/resellers-archived.txt"
  bun "$here/shot.ts" "$jar" \
    goto /admin/resellers wait "Aling Nena" shot resellers text resellers \
    click '#show-archived-resellers' wait "Old Supplier" shot resellers-archived text resellers-archived
  expect_text "page title" "$p" "Resellers"
  expect_text "Aling Nena listed" "$p" "Aling Nena"
  expect_text "her note shown" "$p" "Sari-sari store, Purok 3"
  expect_text "Mang Tonyo listed" "$p" "Mang Tonyo"
  expect_text "owed column shows ₱0.00" "$p" "₱0.00"
  expect_no_text "archived Reseller hidden by default" "$p" "Old Supplier"
  expect_text "archived Reseller shown behind the toggle" "$a" "Old Supplier"
  expect_text "archived Reseller marked Archived" "$a" "Archived"

  # The batch form and the setup's reseller batch (the only batch so far).
  local f="$out/batch-form.txt" d="$out/batch-detail.txt"
  bun "$here/shot.ts" "$jar" \
    goto /admin/vouchers click '#vouchers-tab-batches' wait "Face Value per card" shot batch-form text batch-form \
    click 'section[aria-labelledby="batches-heading"] ul button' wait "Reseller Price" shot batch-detail text batch-detail
  expect_text "cash field labelled Face Value" "$f" "Face Value per card (₱)"
  expect_text "Reseller picker" "$f" "Reseller"
  expect_text "Reseller Price field" "$f" "Reseller Price per card (₱)"
  expect_text "picker offers Aling Nena" "$f" "Aling Nena"
  expect_text "picker offers Mang Tonyo" "$f" "Mang Tonyo"
  expect_no_text "picker hides the archived Reseller" "$f" "Old Supplier"
  expect_text "batch list shows the Reseller and price" "$f" "Aling Nena · ₱15.00"
  expect_text "detail shows the Face Value" "$d" "₱25.00"
  expect_text "detail shows the Reseller Price" "$d" "₱15.00"
  expect_text "detail names the Reseller" "$d" "Aling Nena"
}

# ---------- split (Mang Tonyo is this section's alone; figures are read as deltas)
section_split() {
  local b="$owner/web-admin/voucher-batches" tb cb tok coin_before coin_amount
  check "no reseller batch yet: Voucher Cash Uncollected = all Voucher Sales 1000 before any collection" \
    "$out/pre-on-hand-1.json" '.voucher_cash.uncollected_cents == 1000 and .resellers.uncollected_cents == 0'
  check "the pre-reseller Voucher Cash Collect took 1000" "$out/pre-collect.json" '.kind == "voucher_cash" and .amount_cents == 1000'
  check "no reseller batch yet, voucher cash already collected: Uncollected = 1500 sales − 1000 collected" \
    "$out/pre-on-hand.json" '.voucher_cash.uncollected_cents == 500 and .voucher_cash.last_collection.amount_cents == 1000
     and .resellers.uncollected_cents == 0'

  owner_mutation split-pc -d '{"id":"pc-split","name":"PC Split"}' "$owner/web-admin/pcs"
  owner_get split-on-hand-before "$owner/web-admin/cash-on-hand"
  owner_mutation split-summary-before -d "$all_time" "$owner/web-admin/reports/summary"
  owner_mutation split-mint-tonyo -d "$(batch_body TONYO 3 3000 "\"reseller_id\":\"$tonyo\",\"reseller_price_cents\":2000")" "$b"
  owner_mutation split-mint-counter -d "$(batch_body SPLITC 2 1500)" "$b"
  tb=$(jq -r .id "$out/split-mint-tonyo.json"); cb=$(jq -r .id "$out/split-mint-counter.json")
  owner_get split-tonyo-detail "$b/$tb"; owner_get split-counter-detail "$b/$cb"
  mapfile -t tcodes < <(codes_of "$out/split-tonyo-detail.json")
  mapfile -t ccodes < <(codes_of "$out/split-counter-detail.json")
  owner_get split-list-minted "$owner/web-admin/resellers"
  check "a minted, unredeemed reseller batch owes nothing" "$out/split-list-minted.json" \
    '.[] | select(.id == $id) | .sales_cents == 0 and .uncollected_cents == 0' --arg id "$tonyo"

  tok=$(signup_on split-signup split_buyer pc-split)
  redeem split-redeem-t1 "$tok" "${tcodes[0]}"; redeem split-redeem-t2 "$tok" "${tcodes[1]}"
  redeem split-redeem-c1 "$tok" "${ccodes[0]}"
  for r in t1 t2 c1; do expect_status "redeem $r" "$out/split-redeem-$r.status" 200; done

  owner_get split-list "$owner/web-admin/resellers"
  owner_get split-on-hand "$owner/web-admin/cash-on-hand"
  owner_mutation split-summary -d "$all_time" "$owner/web-admin/reports/summary"
  check "Mang Tonyo: sales 4000 (two cards at the 2000 Reseller Price), Reseller Uncollected 4000" "$out/split-list.json" \
    '.[] | select(.id == $id) | .sales_cents == 4000 and .uncollected_cents == 4000' --arg id "$tonyo"
  check "Voucher Sales grew by 5500 (4000 reseller + 1500 counter)" "$out/split-summary.json" \
    '.voucher_sales_cents - $b[0].voucher_sales_cents == 5500' --slurpfile b "$out/split-summary-before.json"
  check "Voucher Cash Uncollected grew by the counter card's 1500 only" "$out/split-on-hand.json" \
    '.voucher_cash.uncollected_cents - $b[0].voucher_cash.uncollected_cents == 1500' --slurpfile b "$out/split-on-hand-before.json"
  check "Resellers owe grew by Mang Tonyo's 4000" "$out/split-on-hand.json" \
    '.resellers.uncollected_cents - $b[0].resellers.uncollected_cents == 4000' --slurpfile b "$out/split-on-hand-before.json"
  check "Resellers owe = the sum of every Reseller Uncollected" "$out/split-on-hand.json" \
    '.resellers.uncollected_cents == ($l[0] | map(.uncollected_cents) | add)' --slurpfile l "$out/split-list.json"
  # Counter Voucher Sales (from the collection rows plus what is uncollected) + every Reseller's sales = all-time Voucher Sales.
  local collected resellers_sales counter all
  collected=$(sql "SELECT COALESCE(SUM(amount_cents), 0) FROM cash_collections WHERE kind = 'voucher_cash'")
  resellers_sales=$(jq '[.[].sales_cents] | add' "$out/split-list.json")
  counter=$(( $(jq .voucher_cash.uncollected_cents "$out/split-on-hand.json") + collected ))
  all=$(jq .voucher_sales_cents "$out/split-summary.json")
  expect_same "counter $counter + Resellers $resellers_sales = all-time Voucher Sales" "$(( counter + resellers_sales ))" "$all"

  # Collect on Voucher Cash takes all of the counter cash and leaves the Reseller figures alone.
  owner_mutation split-collect-voucher -d '{"kind":"voucher_cash"}' "$owner/web-admin/cash-collections"
  check "Voucher Cash Collect takes exactly the counter Uncollected" "$out/split-collect-voucher.json" \
    '.amount_cents == $h[0].voucher_cash.uncollected_cents' --slurpfile h "$out/split-on-hand.json"
  owner_status split-collect-voucher-again -d '{"kind":"voucher_cash"}' "$owner/web-admin/cash-collections"
  expect_status "a second Voucher Cash Collect at ₱0 refused, though Resellers owe" "$out/split-collect-voucher-again.status" 409
  # And the coin box, as before.
  coin_before=$(jq .coin_box.uncollected_cents "$out/split-on-hand.json")
  call split-coin -H 'Content-Type: application/json' \
    -d '{"device_id":"dev-simulator","pc_id":"pc-split","amount_cents":500,"pulse_count":5}' "$api/api/coin-events"
  owner_mutation split-collect-coin -d '{"kind":"coin_box"}' "$owner/web-admin/cash-collections"
  coin_amount=$(jq .amount_cents "$out/split-collect-coin.json")
  expect_same "Coin Box Collect takes everything: prior $coin_before + 500" "$coin_amount" "$(( coin_before + 500 ))"
  owner_get split-list-collected "$owner/web-admin/resellers"
  owner_get split-on-hand-collected "$owner/web-admin/cash-on-hand"
  check "after both Collects every Reseller figure is unchanged" "$out/split-list-collected.json" '. == $l[0]' \
    --slurpfile l "$out/split-list.json"
  check "after both Collects: coin box and Voucher Cash 0, Resellers owe unchanged" "$out/split-on-hand-collected.json" \
    '.coin_box.uncollected_cents == 0 and .voucher_cash.uncollected_cents == 0
     and .resellers == $h[0].resellers' --slurpfile h "$out/split-on-hand.json"

  # Screens: the Resellers page figures, and Cash on hand with its link through.
  local rp="$out/split-resellers.txt" rr="$out/split-reports.txt" t=$'\t' owe
  owe=$(peso "$(jq .resellers.uncollected_cents "$out/split-on-hand-collected.json")")
  bun "$here/shot.ts" "$jar" \
    goto /admin/resellers wait "Mang Tonyo" shot split-resellers text split-resellers \
    goto /admin/reports wait "Resellers owe" shot split-reports text split-reports \
    click 'section[aria-label="Resellers owe"] a[href="/admin/resellers"]' wait "Show archived" text split-reports-link
  expect_text "Resellers page has a Sales column" "$rp" "Sales"
  # The name cell is a block, so the row's figures are the line after the name.
  expect_same "Mang Tonyo row: sales ₱40.00, collected ₱0.00, owes ₱40.00" "$(grep -Fx -A1 "Mang Tonyo" "$rp" | tail -1)" \
    "${t}₱40.00${t}₱0.00${t}₱40.00${t}"
  expect_figure "$rr" "Resellers owe" "$owe"
  expect_figure "$rr" "Voucher Cash · Uncollected" "₱0.00"
  expect_figure "$rr" "Coin Box · Uncollected" "₱0.00"
  expect_text "Voucher Cash copy says counter cash" "$rr" "counter"
  local collects; collects=$(grep -cx 'Collect' "$rr" || true)
  expect_same "two Collect buttons only (none on Resellers owe)" "$collects" 2
  expect_text "Resellers owe links to the Resellers page" "$out/split-reports-link.txt" "People you sell Voucher Batches to in bulk."
  expect_no_text "no reseller tile on the Reports page figures" "$rr" "Reseller Sales"
}

# ---------- void-expiry (Kuya Vic is this section's alone)
section_void_expiry() {
  local b="$owner/web-admin/voucher-batches" vic vb eb tok expires
  owner_mutation ve-create -d '{"name":"Kuya Vic"}' "$owner/web-admin/resellers"
  vic=$(jq -r .id "$out/ve-create.json")
  owner_mutation ve-pc -d '{"id":"pc-ve","name":"PC VE"}' "$owner/web-admin/pcs"
  owner_mutation ve-mint-void -d "$(batch_body VOIDR 3 2000 "\"reseller_id\":\"$vic\",\"reseller_price_cents\":1200")" "$b"
  vb=$(jq -r .id "$out/ve-mint-void.json")
  owner_get ve-void-detail "$b/$vb"
  mapfile -t vcodes < <(codes_of "$out/ve-void-detail.json")
  tok=$(signup_on ve-signup ve_buyer pc-ve)
  redeem ve-redeem-1 "$tok" "${vcodes[0]}"
  expect_status "first card of the batch redeems" "$out/ve-redeem-1.status" 200
  owner_mutation ve-void -d '{}' "$b/$vb/void"
  owner_get ve-list-voided "$owner/web-admin/resellers"
  owner_get ve-on-hand-voided "$owner/web-admin/cash-on-hand"
  redeem ve-redeem-2 "$tok" "${vcodes[1]}"
  redeem ve-redeem-3 "$tok" "${vcodes[2]}"
  expect_status "voided batch: second card refused" "$out/ve-redeem-2.status" 409
  expect_status "voided batch: third card refused" "$out/ve-redeem-3.status" 409
  owner_get ve-list-after-void "$owner/web-admin/resellers"
  owner_get ve-on-hand-after-void "$owner/web-admin/cash-on-hand"
  check "after the void: Kuya Vic owes the one redeemed card, 1200" "$out/ve-list-after-void.json" \
    '.[] | select(.id == $id) | .sales_cents == 1200 and .uncollected_cents == 1200' --arg id "$vic"
  check "refused cards moved no Reseller figure" "$out/ve-list-after-void.json" '. == $l[0]' --slurpfile l "$out/ve-list-voided.json"
  check "refused cards moved no Cash on hand figure" "$out/ve-on-hand-after-void.json" '. == $h[0]' --slurpfile h "$out/ve-on-hand-voided.json"

  if [[ ! -f $clock_file ]]; then
    echo "SKIP void-expiry expiry half: needs scripts/verify/openpiso-run.sh run --clock"
    return
  fi
  expires=$(date -d "$(cat "$clock_file") 1 hour" --iso-8601=seconds)
  owner_mutation ve-mint-exp -d "$(batch_body EXPR 3 2000 "\"reseller_id\":\"$vic\",\"reseller_price_cents\":1200,\"expires_at\":\"$expires\"")" "$b"
  eb=$(jq -r .id "$out/ve-mint-exp.json")
  owner_get ve-exp-detail "$b/$eb"
  mapfile -t ecodes < <(codes_of "$out/ve-exp-detail.json")
  redeem ve-exp-redeem-1 "$tok" "${ecodes[0]}"
  expect_status "card redeems before it expires" "$out/ve-exp-redeem-1.status" 200
  printf '%s\n' "$(date -d "$(cat "$clock_file") 2 hours" '+%F %T')" >"$clock_file.tmp" && mv "$clock_file.tmp" "$clock_file"
  owner_get ve-list-expired "$owner/web-admin/resellers"
  owner_get ve-on-hand-expired "$owner/web-admin/cash-on-hand"
  redeem ve-exp-redeem-2 "$tok" "${ecodes[1]}"
  expect_status "after expiry the next card is refused" "$out/ve-exp-redeem-2.status" 409
  expect_text "refusal says expired" "$out/ve-exp-redeem-2.json" "voucher is expired"
  owner_get ve-list-after-exp "$owner/web-admin/resellers"
  owner_get ve-on-hand-after-exp "$owner/web-admin/cash-on-hand"
  check "after expiry: Kuya Vic owes the two redeemed cards, 2400" "$out/ve-list-after-exp.json" \
    '.[] | select(.id == $id) | .sales_cents == 2400 and .uncollected_cents == 2400' --arg id "$vic"
  check "the expired card moved no Reseller figure" "$out/ve-list-after-exp.json" '. == $l[0]' --slurpfile l "$out/ve-list-expired.json"
  check "the expired card moved no Cash on hand figure" "$out/ve-on-hand-after-exp.json" '. == $h[0]' --slurpfile h "$out/ve-on-hand-expired.json"
}

# ---------- collect (Ka Pedring is this section's alone)
section_collect() {
  local b="$owner/web-admin/voucher-batches" c="$owner/web-admin/cash-collections" pe pb tok winners
  owner_mutation co-create -d '{"name":"Ka Pedring"}' "$owner/web-admin/resellers"
  pe=$(jq -r .id "$out/co-create.json")
  owner_mutation co-pc -d '{"id":"pc-co","name":"PC CO"}' "$owner/web-admin/pcs"
  owner_mutation co-mint -d "$(batch_body PEDR 3 3000 "\"reseller_id\":\"$pe\",\"reseller_price_cents\":2000")" "$b"
  pb=$(jq -r .id "$out/co-mint.json")
  owner_get co-detail "$b/$pb"
  mapfile -t pcodes < <(codes_of "$out/co-detail.json")
  tok=$(signup_on co-signup co_buyer pc-co)
  for i in 0 1 2; do redeem "co-redeem-$i" "$tok" "${pcodes[$i]}"; expect_status "redeem card $i" "$out/co-redeem-$i.status" 200; done
  owner_get co-list-before "$owner/web-admin/resellers"
  owner_get co-on-hand-before "$owner/web-admin/cash-on-hand"
  owner_mutation co-summary-before -d "$all_time" "$owner/web-admin/reports/summary"
  check "Ka Pedring owes his three cards at the Reseller Price: 6000, nothing collected" "$out/co-list-before.json" \
    '.[] | select(.id == $id) | .sales_cents == 6000 and .collected_cents == 0 and .uncollected_cents == 6000' --arg id "$pe"

  # A partial payment with a note.
  owner_mutation co-pay-1 -d "{\"kind\":\"reseller\",\"reseller_id\":\"$pe\",\"amount_cents\":2500,\"note\":\"  1st payment  \"}" "$c"
  check "partial Reseller Collection: 2500, note trimmed" "$out/co-pay-1.json" \
    '.kind == "reseller" and .reseller_id == $id and .amount_cents == 2500 and .note == "1st payment"
     and (.collected_at | length > 0)' --arg id "$pe"
  owner_get co-list-paid "$owner/web-admin/resellers"
  check "after it: sales 6000, collected 2500, owes 3500" "$out/co-list-paid.json" \
    '.[] | select(.id == $id) | .sales_cents == 6000 and .collected_cents == 2500 and .uncollected_cents == 3500' --arg id "$pe"
  owner_get co-on-hand-paid "$owner/web-admin/cash-on-hand"
  check "Resellers owe fell by 2500; coin box and Voucher Cash unmoved" "$out/co-on-hand-paid.json" \
    '.resellers.uncollected_cents == $h[0].resellers.uncollected_cents - 2500
     and .coin_box == $h[0].coin_box and .voucher_cash == $h[0].voucher_cash' --slurpfile h "$out/co-on-hand-before.json"

  # Refusals.
  local long_note; long_note=$(printf 'n%.0s' $(seq 201))
  refuse() { # refuse <name> <want status> <label> <body>
    owner_status "$1" -d "$4" "$c"
    expect_status "$3" "$out/$1.status" "$2"
  }
  refuse co-refuse-zero 409 "an amount of zero refused" "{\"kind\":\"reseller\",\"reseller_id\":\"$pe\",\"amount_cents\":0}"
  refuse co-refuse-negative 409 "a negative amount refused" "{\"kind\":\"reseller\",\"reseller_id\":\"$pe\",\"amount_cents\":-100}"
  refuse co-refuse-above 409 "an amount above what is owed (3501 > 3500) refused" \
    "{\"kind\":\"reseller\",\"reseller_id\":\"$pe\",\"amount_cents\":3501}"
  refuse co-refuse-unknown 404 "an unknown Reseller refused" '{"kind":"reseller","reseller_id":"no-such-reseller","amount_cents":100}'
  refuse co-refuse-no-amount 400 "a Reseller Collection without an amount refused" "{\"kind\":\"reseller\",\"reseller_id\":\"$pe\"}"
  refuse co-refuse-no-reseller 400 "a Reseller Collection without a Reseller refused" '{"kind":"reseller","amount_cents":100}'
  refuse co-refuse-long-note 400 "a 201-character note refused" \
    "{\"kind\":\"reseller\",\"reseller_id\":\"$pe\",\"amount_cents\":100,\"note\":\"$long_note\"}"
  refuse co-refuse-coin-amount 400 "coin box with an amount refused" '{"kind":"coin_box","amount_cents":100}'
  refuse co-refuse-voucher-amount 400 "voucher cash with an amount refused" '{"kind":"voucher_cash","amount_cents":100}'
  refuse co-refuse-voucher-reseller 400 "voucher cash with a Reseller refused" "{\"kind\":\"voucher_cash\",\"reseller_id\":\"$pe\"}"
  refuse co-refuse-coin-note 400 "coin box with a note refused" '{"kind":"coin_box","note":"emptied"}'
  owner_get co-list-refused "$owner/web-admin/resellers"
  check "refusals changed nothing: still owes 3500" "$out/co-list-refused.json" '. == $l[0]' --slurpfile l "$out/co-list-paid.json"

  # Two payments at once that together exceed what is owed: 2000 + 2000 > 3500.
  owner_status co-race-a -d "{\"kind\":\"reseller\",\"reseller_id\":\"$pe\",\"amount_cents\":2000,\"note\":\"race a\"}" "$c" &
  owner_status co-race-b -d "{\"kind\":\"reseller\",\"reseller_id\":\"$pe\",\"amount_cents\":2000,\"note\":\"race b\"}" "$c" &
  wait
  winners=$(cat "$out/co-race-a.status" "$out/co-race-b.status" | sort | tr '\n' ' ')
  local race_note; race_note=$(if [[ $(cat "$out/co-race-a.status") == 200 ]]; then echo "race a"; else echo "race b"; fi)
  expect_same "two simultaneous 2000 payments on 3500 owed: one recorded, one refused" "$winners" "200 409 "
  owner_get co-list-race "$owner/web-admin/resellers"
  check "after the race: collected 4500, owes 1500" "$out/co-list-race.json" \
    '.[] | select(.id == $id) | .collected_cents == 4500 and .uncollected_cents == 1500' --arg id "$pe"

  # Screens: Record payment pre-fills the whole remainder and confirms before recording it.
  local d="$out/collect-dialog.txt" k="$out/collect-confirm.txt" h="$out/collect-history.txt"
  bun "$here/shot.ts" "$jar" \
    goto /admin/resellers wait "Ka Pedring" \
    click 'button[aria-label="Record payment from Ka Pedring"]' wait "Record payment" shot collect-dialog text collect-dialog \
    click '#record-payment-continue' wait "cannot be undone" shot collect-confirm text collect-confirm \
    click '#record-payment-confirm' wait "Recorded" \
    click 'button[aria-label="Collections from Ka Pedring"]' wait "1st payment" shot collect-history text collect-history
  expect_text "dialog names the Reseller" "$d" "Ka Pedring"
  expect_text "dialog shows what is owed" "$d" "Owes ₱15.00"
  expect_text "dialog offers a note" "$d" "Note (optional)"
  expect_text "confirmation states the Reseller and the pre-filled amount" "$k" "Record ₱15.00 from Ka Pedring?"
  expect_text "confirmation states what will remain owed" "$k" "₱0.00 will remain owed"
  expect_text "confirmation says it cannot be undone" "$k" "cannot be undone"
  expect_text "history lists the 1st payment's note" "$h" "1st payment"
  for amount in "₱25.00" "₱20.00" "₱15.00"; do expect_text "history lists $amount" "$h" "$amount"; done

  owner_get co-list-settled "$owner/web-admin/resellers"
  check "settled through the dialog: collected 6000, owes 0" "$out/co-list-settled.json" \
    '.[] | select(.id == $id) | .sales_cents == 6000 and .collected_cents == 6000 and .uncollected_cents == 0' --arg id "$pe"
  refuse co-refuse-settled 409 "nothing owed: a further payment refused" "{\"kind\":\"reseller\",\"reseller_id\":\"$pe\",\"amount_cents\":1}"

  owner_get co-history "$owner/web-admin/resellers/$pe/collections"
  check "history: newest first, amount, time and note" "$out/co-history.json" \
    '[.[] | {amount_cents, note}] == [{amount_cents: 1500, note: null}, {amount_cents: 2000, note: $race}, {amount_cents: 2500, note: "1st payment"}]
     and all(.[]; .collected_at | length > 0)' \
    --arg race "$race_note"
  owner_status co-history-unknown -X GET "$owner/web-admin/resellers/no-such-reseller/collections"
  expect_status "history of an unknown Reseller refused" "$out/co-history-unknown.status" 404

  # Custody only: no sales or revenue figure moved, nor counter cash.
  owner_mutation co-summary-after -d "$all_time" "$owner/web-admin/reports/summary"
  check "Voucher Sales and Cash Revenue unchanged by every payment" "$out/co-summary-after.json" \
    '.voucher_sales_cents == $s[0].voucher_sales_cents and .cash_revenue_cents == $s[0].cash_revenue_cents' \
    --slurpfile s "$out/co-summary-before.json"
  owner_get co-on-hand-after "$owner/web-admin/cash-on-hand"
  check "Voucher Cash Uncollected unchanged; Resellers owe fell by 6000" "$out/co-on-hand-after.json" \
    '.voucher_cash == $h[0].voucher_cash and .coin_box == $h[0].coin_box
     and .resellers.uncollected_cents == $h[0].resellers.uncollected_cents - 6000' --slurpfile h "$out/co-on-hand-before.json"

  # No route edits, deletes or undoes a collection.
  owner_status co-no-put -X PUT -d '{"kind":"reseller"}' "$c"
  owner_status co-no-delete -X DELETE "$c"
  owner_status co-no-history-delete -X DELETE "$owner/web-admin/resellers/$pe/collections"
  expect_status "no PUT on collections" "$out/co-no-put.status" 405
  expect_status "no DELETE on collections" "$out/co-no-delete.status" 405
  expect_status "no DELETE on a Reseller's collections" "$out/co-no-history-delete.status" 405

  # One non-cash custody event per payment, carrying the kind, the Reseller and the note.
  owner_mutation co-audit -d '{"category":"custody"}' "$owner/web-admin/audit/search"
  # Same-second events have no defined order in the search, so compare by amount.
  check "Audit Log custody: one non-cash cash_collected per payment, with kind, Reseller and note" "$out/co-audit.json" \
    '[.rows[] | select(.event_type == "cash_collected") | (.metadata_json | fromjson) as $m | select($m.reseller_id == $id)
      | {amount_cents, cash_flag, category, kind: $m.kind, note: $m.note}] | sort_by(-.amount_cents)
     == [{amount_cents: 2500, cash_flag: false, category: "custody", kind: "reseller", note: "1st payment"},
         {amount_cents: 2000, cash_flag: false, category: "custody", kind: "reseller", note: $race},
         {amount_cents: 1500, cash_flag: false, category: "custody", kind: "reseller", note: null}]' \
    --arg id "$pe" --arg race "$race_note"
}

# ---------- archive (Ate Archie is this section's alone)
section_archive() {
  local b="$owner/web-admin/voucher-batches" ar ab tok
  owner_mutation ar-create -d '{"name":"Ate Archie"}' "$owner/web-admin/resellers"
  ar=$(jq -r .id "$out/ar-create.json")
  owner_mutation ar-pc -d '{"id":"pc-ar","name":"PC AR"}' "$owner/web-admin/pcs"
  owner_mutation ar-mint -d "$(batch_body ARCH 3 2000 "\"reseller_id\":\"$ar\",\"reseller_price_cents\":1000")" "$b"
  ab=$(jq -r .id "$out/ar-mint.json")
  owner_get ar-detail "$b/$ab"
  mapfile -t acodes < <(codes_of "$out/ar-detail.json")
  tok=$(signup_on ar-signup ar_buyer pc-ar)
  redeem ar-redeem-1 "$tok" "${acodes[0]}"
  owner_mutation ar-archive -d '{}' "$owner/web-admin/resellers/$ar/archive"
  owner_status ar-refuse-mint -d "$(batch_body ARCH2 1 2000 "\"reseller_id\":\"$ar\",\"reseller_price_cents\":1000")" "$b"
  expect_status "an archived Reseller is refused on a new batch" "$out/ar-refuse-mint.status" 409
  redeem ar-redeem-2 "$tok" "${acodes[1]}"
  expect_status "an archived Reseller's card still redeems" "$out/ar-redeem-2.status" 200
  owner_get ar-list "$owner/web-admin/resellers"
  check "the archived Reseller's Uncollected still grows: 2000" "$out/ar-list.json" \
    '.[] | select(.id == $id) | (.archived_at | length > 0) and .sales_cents == 2000 and .uncollected_cents == 2000' --arg id "$ar"
  owner_mutation ar-pay -d "{\"kind\":\"reseller\",\"reseller_id\":\"$ar\",\"amount_cents\":500,\"note\":\"after archiving\"}" \
    "$owner/web-admin/cash-collections"
  check "a payment can still be recorded for an archived Reseller" "$out/ar-pay.json" \
    '.reseller_id == $id and .amount_cents == 500 and .note == "after archiving"' --arg id "$ar"
  owner_get ar-list-paid "$owner/web-admin/resellers"
  check "the archived Reseller then owes 1500, collected 500" "$out/ar-list-paid.json" \
    '.[] | select(.id == $id) | .collected_cents == 500 and .uncollected_cents == 1500' --arg id "$ar"
  bun "$here/shot.ts" "$jar" goto /admin/resellers wait "Ate Archie" shot archive text archive
  expect_text "an archived Reseller that owes is shown without the toggle" "$out/archive.txt" "Ate Archie"
  expect_text "shown marked Archived" "$out/archive.txt" "Archived"
  expect_no_text "an archived Reseller owing nothing stays behind the toggle" "$out/archive.txt" "Old Supplier"
}

for s in "${sections[@]}"; do
  if [[ " ${selected[*]} " == *" $s "* ]]; then "section_${s//-/_}"; fi
done

if (( failures > 0 )); then echo "FAIL: $failures check(s)" >&2; exit 1; fi
echo "PASS"
