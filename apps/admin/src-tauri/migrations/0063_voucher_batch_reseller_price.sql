-- Reseller Price on a Voucher Batch (ADR-0093). Both columns are set or both
-- are NULL; when set, the batch is `sold` and 0 < Reseller Price <= the
-- per-card cash amount (the Face Value). Existing batches keep neither.
ALTER TABLE voucher_batches ADD COLUMN reseller_id TEXT REFERENCES resellers (id);
ALTER TABLE voucher_batches ADD COLUMN reseller_price_cents INTEGER CHECK (
  (reseller_id IS NULL) = (reseller_price_cents IS NULL)
  AND (
    reseller_price_cents IS NULL
    OR (kind = 'sold' AND reseller_price_cents > 0 AND reseller_price_cents <= cash_amount_cents)
  )
);

-- A batch's money terms are fixed at mint.
CREATE TRIGGER voucher_batches_reseller_fixed
BEFORE UPDATE OF reseller_id, reseller_price_cents ON voucher_batches
BEGIN
  SELECT RAISE(ABORT, 'voucher batch Reseller and Reseller Price are fixed at mint');
END;
