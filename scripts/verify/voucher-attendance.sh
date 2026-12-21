#!/usr/bin/env bash
# Sold Vouchers earn Attendance (ADR-0084 amendment) against a fresh Admin; run via
# `scripts/verify/openpiso-run.sh run --clock '2026-12-04 10:00:00' -- scripts/verify/voucher-attendance.sh`.
# clock: 2026-12-04 10:00:00
#
# Through the real API: Attendance enabled at a ₱10 threshold, one Account per
# case on its own PC. Asserts, reading the run database:
#   - a sold Voucher redeemed while Attendance is disabled writes no rows;
#   - a ₱10 single-mint sold Voucher writes one `sold_voucher_redeemed`
#     Contribution of 1000 cents and one Check-In;
#   - a promo Voucher writes nothing;
#   - a reseller card (₱25 Face Value, ₱15 Reseller Price) contributes its Face
#     Value 2500 while its redemption event's cash stays 1500; a plain ₱20 sold
#     batch card contributes 2000;
#   - invalid, spent, voided and expired (clock moved past expiry) redemptions
#     are refused and write nothing;
#   - two concurrent redemptions of one card: one wins, one Contribution;
#   - the 0065 insert guard aborts a voucher Contribution whose cents differ
#     from the card's Face Value and accepts the matching one (rolled back).
# Exits non-zero on any non-2xx setup step or failed check.
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
. "$here/lib.sh"
clock="$OPENPISO_RUN_DIR/clock"
[[ -f $clock ]] || { echo "FAIL: run with --clock" >&2; exit 1; }
set_clock() { echo "$1" >"$clock.tmp" && mv "$clock.tmp" "$clock"; echo "clock -> $1"; }
q() { sqlite3 -readonly -cmd ".timeout 5000" "$db" "$1"; }
expect_eq() { # expect_eq <label> <got> <want>
  if [[ $2 == "$3" ]]; then echo "ok   $1 ($2)"; else echo "FAIL $1: got '$2', want '$3'" >&2; failures=$((failures + 1)); fi
}
contribs() { q "SELECT c.source_kind || ':' || c.cents FROM attendance_contributions c JOIN accounts a ON a.id = c.account_id WHERE a.username = '$1' ORDER BY c.admission_sequence" | paste -sd, -; }
checkins() { q "SELECT COUNT(*) FROM attendance_check_ins c JOIN accounts a ON a.id = c.account_id WHERE a.username = '$1'"; }
signup_on() {
  call "$1" -H 'Content-Type: application/json' \
    -d "{\"username\":\"$2\",\"password\":\"$pw\",\"pc_id\":\"$3\"}" "$api/api/accounts/signup" >&2
  jq -r .token "$out/$1.json"
}
redeem() {
  curl -sS -o "$out/$1.json" -w '%{http_code}\n' -H 'Content-Type: application/json' \
    -H "Authorization: Bearer $2" -d "{\"code\":\"$3\"}" "$api/api/vouchers/redeem" >"$out/$1.status" || true
  echo "$1: HTTP $(cat "$out/$1.status") $(head -c 160 "$out/$1.json")"
}
mint() { # mint <name> <sold cents> [expires_at] -> code
  local exp=${3:+,\"expires_at\":\"$3\"}
  owner_mutation "$1" -d "{\"seconds_value\":600,\"points_value_centi\":0,\"sold_amount_cents\":$2$exp}" "$owner/web-admin/vouchers" >&2
  jq -r .code "$out/$1.json"
}

owner_setup
for n in 01 02 03 04 05 06 07 08; do
  owner_mutation "pc-$n" -d "{\"id\":\"pc-$n\",\"name\":\"PC $n\"}" "$owner/web-admin/pcs" >/dev/null
done

# ---- 6: Attendance ships disabled
owner_get settings-initial "$owner/web-admin/attendance/settings"
tok_e=$(signup_on signup-e acct_e pc-05)
redeem e-disabled "$tok_e" "$(mint mint-e 1000)"
expect_status "6 redemption while disabled succeeds" "$out/e-disabled.status" 200
expect_eq "6 disabled: E contributions" "$(contribs acct_e)" ""
expect_eq "6 disabled: E check-ins" "$(checkins acct_e)" "0"
disabled_event=$(q "SELECT redeemed_audit_event_id FROM vouchers v JOIN accounts a ON a.id = v.redeemed_by_account_id WHERE a.username = 'acct_e'")

# Enable: ₱10 threshold, 60 min reward.
version=$(jq -r '.. | objects | select(has("version")) | .version' "$out/settings-initial.json" | head -1)
owner_mutation settings-enable -X PUT -d "{\"enabled\":true,\"daily_threshold_cents\":1000,\"reward_minutes\":60,\"claim_window_months\":1,\"expected_version\":$version}" \
  "$owner/web-admin/attendance/settings"

# ---- 3: single-mint sold ₱10
tok_a=$(signup_on signup-a acct_a pc-01)
redeem a-sold "$tok_a" "$(mint mint-a 1000)"
expect_status "3 sold redemption" "$out/a-sold.status" 200
expect_eq "3 A contributions" "$(contribs acct_a)" "sold_voucher_redeemed:1000"
expect_eq "3 A check-ins" "$(checkins acct_a)" "1"
call a-attendance -H "Authorization: Bearer $tok_a" "$api/api/attendance" >/dev/null

# ---- 4: promo
tok_b=$(signup_on signup-b acct_b pc-02)
redeem b-promo "$tok_b" "$(mint mint-b 0)"
expect_status "4 promo redemption" "$out/b-promo.status" 200
expect_eq "4 B contributions" "$(contribs acct_b)" ""
expect_eq "4 B check-ins" "$(checkins acct_b)" "0"

# ---- 5: reseller card and plain sold batch card
owner_mutation reseller -d '{"name":"Aling Nena"}' "$owner/web-admin/resellers"
nena=$(jq -r .id "$out/reseller.json")
owner_mutation batch-r -d "{\"prefix\":\"NENA\",\"count\":1,\"seconds_value\":600,\"points_value_centi\":0,\"cash_amount_cents\":2500,\"reseller_id\":\"$nena\",\"reseller_price_cents\":1500}" "$owner/web-admin/voucher-batches"
owner_get batch-r-detail "$owner/web-admin/voucher-batches/$(jq -r .id "$out/batch-r.json")"
owner_mutation batch-p -d '{"prefix":"PLAIN","count":1,"seconds_value":600,"points_value_centi":0,"cash_amount_cents":2000}' "$owner/web-admin/voucher-batches"
owner_get batch-p-detail "$owner/web-admin/voucher-batches/$(jq -r .id "$out/batch-p.json")"
tok_c=$(signup_on signup-c acct_c pc-03)
tok_d=$(signup_on signup-d acct_d pc-04)
redeem c-reseller "$tok_c" "$(jq -r '.vouchers[0].code' "$out/batch-r-detail.json")"
redeem d-plain "$tok_d" "$(jq -r '.vouchers[0].code' "$out/batch-p-detail.json")"
expect_eq "5 C reseller card contributes Face Value, not Reseller Price" "$(contribs acct_c)" "sold_voucher_redeemed:2500"
c_cash=$(q "SELECT amount_cents FROM audit_log l JOIN accounts a ON a.id = l.account_id WHERE a.username = 'acct_c' AND l.event_type = 'sold_voucher_redeemed'")
expect_eq "5 C cash on the redemption event stays the Reseller Price" "$c_cash" "1500"
expect_eq "5 D plain batch card contributes Face Value" "$(contribs acct_d)" "sold_voucher_redeemed:2000"

# ---- 7: refused redemptions
tok_f=$(signup_on signup-f acct_f pc-06)
redeem f-invalid "$tok_f" "OP-NOSUCH99"
redeem f-spent "$tok_f" "$(jq -r .code "$out/mint-a.json")"
void_code=$(mint mint-void 1000)
owner_mutation void -d '{}' "$owner/web-admin/vouchers/$(jq -r .id "$out/mint-void.json")/void"
redeem f-voided "$tok_f" "$void_code"
exp=$(date -d '2026-12-04 10:05:00' --iso-8601=seconds)
exp_code=$(mint mint-exp 1000 "$exp")
set_clock "2026-12-04 10:30:00"
redeem f-expired "$tok_f" "$exp_code"
expect_status "7 invalid refused" "$out/f-invalid.status" 404
for s in spent voided expired; do expect_status "7 $s refused" "$out/f-$s.status" 409; done
expect_eq "7 F contributions" "$(contribs acct_f)" ""

# ---- 8: concurrent redemption of one card
tok_g=$(signup_on signup-g acct_g pc-07)
tok_h=$(signup_on signup-h acct_h pc-08)
race_code=$(mint mint-race 1000)
redeem g-race "$tok_g" "$race_code" & redeem h-race "$tok_h" "$race_code" & wait
statuses=$(sort "$out/g-race.status" "$out/h-race.status" | paste -sd,)
expect_eq "8 one redemption wins, the other is refused as spent" "$statuses" "200,409"
expect_eq "8 race contributions (G+H)" "$(contribs acct_g)|$(contribs acct_h)" \
  "$([[ $(cat "$out/g-race.status") == 2* ]] && echo 'sold_voucher_redeemed:1000|' || echo '|sold_voucher_redeemed:1000')"

# ---- 10: guard on the E event (redeemed while disabled, so it has no contribution)
row=$(q "SELECT account_id, configuration_version, earning_date FROM attendance_contributions LIMIT 1")
ver=$(cut -d'|' -f2 <<<"$row"); date_key=$(cut -d'|' -f3 <<<"$row")
acct_e_id=$(q "SELECT id FROM accounts WHERE username = 'acct_e'")
ins() { sqlite3 -cmd ".timeout 5000" "$db" "PRAGMA foreign_keys=ON; BEGIN; INSERT INTO attendance_contributions (source_audit_event_id, source_kind, configuration_version, account_id, earning_date, cents, source_at) VALUES ('$disabled_event','sold_voucher_redeemed',$ver,'$acct_e_id','$date_key',$1,'2026-12-04T02:00:00.000Z'); ROLLBACK;" 2>&1; }
bad=$(ins 999 || true); good=$(ins 1000 || true)
echo "10 wrong cents -> ${bad:-<accepted>}"; echo "10 right cents -> ${good:-<accepted>}"
[[ $bad == *"attendance voucher source mismatch"* ]] && echo "ok   10 wrong cents aborted" || { echo "FAIL 10 wrong cents not aborted" >&2; failures=$((failures + 1)); }
[[ -z $good ]] && echo "ok   10 right cents accepted (rolled back)" || { echo "FAIL 10 right cents refused: $good" >&2; failures=$((failures + 1)); }

q "SELECT a.username, c.source_kind, c.cents, c.earning_date FROM attendance_contributions c JOIN accounts a ON a.id = c.account_id ORDER BY admission_sequence" | tee "$out/contributions.txt"
echo "failures=$failures"
(( failures == 0 ))
