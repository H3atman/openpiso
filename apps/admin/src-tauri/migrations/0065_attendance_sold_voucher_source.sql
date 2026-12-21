-- Sold Voucher redemptions qualify for Attendance (ADR-0084 amendment). A
-- redeemed `sold` Voucher contributes its Face Value, even on a reseller batch
-- whose Reseller Price is lower. Promo Vouchers never qualify. No historical
-- backfill.
--
-- SQLite cannot alter a CHECK constraint, so attendance_contributions is
-- rebuilt with the extended source set; every row keeps its admission
-- sequence. Its index and triggers are recreated, as is the Check-In guard
-- that reads it (unchanged from 0056). Nothing references the table by
-- foreign key.

DROP TRIGGER attendance_check_ins_type_guard;

CREATE TABLE attendance_contributions_rebuilt (
  admission_sequence INTEGER PRIMARY KEY AUTOINCREMENT,
  source_audit_event_id TEXT NOT NULL UNIQUE REFERENCES audit_log(id),
  source_kind TEXT NOT NULL CHECK (
    source_kind IN ('coin_accepted', 'rejection_credit', 'sold_voucher_redeemed')
  ),
  configuration_version INTEGER NOT NULL REFERENCES attendance_settings_versions(version),
  account_id TEXT NOT NULL REFERENCES accounts(id),
  earning_date TEXT NOT NULL CHECK (earning_date GLOB '[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'),
  cents INTEGER NOT NULL CHECK (cents > 0),
  source_at TEXT NOT NULL CHECK (julianday(source_at) IS NOT NULL AND source_at LIKE '%Z'),
  original_rejection_audit_event_id TEXT REFERENCES audit_log(id),
  CHECK ((source_kind = 'rejection_credit') = (original_rejection_audit_event_id IS NOT NULL))
);

INSERT INTO attendance_contributions_rebuilt (
  admission_sequence, source_audit_event_id, source_kind, configuration_version,
  account_id, earning_date, cents, source_at, original_rejection_audit_event_id
)
SELECT admission_sequence, source_audit_event_id, source_kind, configuration_version,
  account_id, earning_date, cents, source_at, original_rejection_audit_event_id
FROM attendance_contributions;

DROP TABLE attendance_contributions;
ALTER TABLE attendance_contributions_rebuilt RENAME TO attendance_contributions;

CREATE INDEX idx_attendance_contributions_account_date
  ON attendance_contributions(account_id, earning_date);

-- Linked events must carry the successful source types. Coin and Rejection
-- Credit events carry the contributed cents. A sold Voucher's cents are the
-- redeemed card's Face Value, read from the card: a single-mint redemption
-- event carries no cash amount (booked at mint), and a reseller card's event
-- carries the lower Reseller Price.
CREATE TRIGGER attendance_contributions_type_guard BEFORE INSERT ON attendance_contributions
BEGIN
  SELECT RAISE(ABORT, 'attendance contribution source event mismatch')
  WHERE NOT EXISTS (
    SELECT 1 FROM audit_log
    WHERE id = NEW.source_audit_event_id
      AND event_type = NEW.source_kind
      AND outcome = 'success'
      AND account_id = NEW.account_id
      AND (NEW.source_kind = 'sold_voucher_redeemed' OR amount_cents = NEW.cents)
  );
  SELECT RAISE(ABORT, 'attendance voucher source mismatch')
  WHERE NEW.source_kind = 'sold_voucher_redeemed'
    AND NOT EXISTS (
      SELECT 1 FROM vouchers v
      WHERE v.redeemed_audit_event_id = NEW.source_audit_event_id
        AND v.kind = 'sold'
        AND v.redeemed_by_account_id = NEW.account_id
        AND v.sold_amount_cents = NEW.cents
    );
  SELECT RAISE(ABORT, 'attendance rejection source event mismatch')
  WHERE NEW.original_rejection_audit_event_id IS NOT NULL
    AND NOT EXISTS (
      SELECT 1 FROM audit_log
      WHERE id = NEW.original_rejection_audit_event_id
        AND event_type = 'coin_batch_rejected'
        AND outcome = 'failure'
        AND account_id = NEW.account_id
    );
END;

CREATE TRIGGER attendance_check_ins_type_guard BEFORE INSERT ON attendance_check_ins
BEGIN
  SELECT RAISE(ABORT, 'attendance check-in event mismatch')
  WHERE NOT EXISTS (
    SELECT 1 FROM audit_log
    WHERE id = NEW.audit_event_id
      AND event_type = 'attendance_check_in'
      AND outcome = 'success'
      AND account_id = NEW.account_id
      AND seconds_delta IS NULL
      AND attendance_seconds_delta = NEW.reward_seconds
  );
  SELECT RAISE(ABORT, 'attendance check-in source mismatch')
  WHERE NOT EXISTS (
    SELECT 1 FROM attendance_contributions c
    JOIN audit_log a ON a.id = c.source_audit_event_id
    WHERE c.source_audit_event_id = NEW.threshold_crossing_source_audit_event_id
      AND c.account_id = NEW.account_id
      AND c.earning_date = NEW.earning_date
      AND a.outcome = 'success'
  );
END;

CREATE TRIGGER attendance_contributions_no_update BEFORE UPDATE ON attendance_contributions
BEGIN SELECT RAISE(ABORT, 'immutable attendance evidence'); END;
CREATE TRIGGER attendance_contributions_no_delete BEFORE DELETE ON attendance_contributions
BEGIN SELECT RAISE(ABORT, 'immutable attendance evidence'); END;
