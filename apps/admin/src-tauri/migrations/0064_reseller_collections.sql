-- Reseller Collection (ADR-0093): a third kind of Cash Collection, naming the
-- Reseller who paid and carrying the owner's optional note. SQLite cannot alter
-- a CHECK, so the append-only table is rebuilt; existing rows copy unchanged.
CREATE TABLE cash_collections_new (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL CHECK (kind IN ('coin_box', 'voucher_cash', 'reseller')),
  amount_cents INTEGER NOT NULL CHECK (amount_cents > 0),
  collected_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
  reseller_id TEXT REFERENCES resellers (id),
  -- Trimmed by the server; NULL when the owner left it empty.
  note TEXT CHECK (note IS NULL OR length(note) BETWEEN 1 AND 200),
  -- A row names a Reseller if and only if it is a Reseller Collection.
  CHECK ((kind = 'reseller') = (reseller_id IS NOT NULL))
);

INSERT INTO cash_collections_new (id, kind, amount_cents, collected_at)
  SELECT id, kind, amount_cents, collected_at FROM cash_collections;

DROP TABLE cash_collections;
ALTER TABLE cash_collections_new RENAME TO cash_collections;

-- Serves Uncollected (SUM per kind) and the last-collection lookup.
CREATE INDEX idx_cash_collections_kind
  ON cash_collections (kind, collected_at);

-- Serves one Reseller's Uncollected and collection history.
CREATE INDEX idx_cash_collections_reseller
  ON cash_collections (reseller_id, collected_at)
  WHERE reseller_id IS NOT NULL;

-- Append-only like audit_log: there is no undo.
CREATE TRIGGER cash_collections_no_update
BEFORE UPDATE ON cash_collections
BEGIN
  SELECT RAISE(ABORT, 'cash_collections is append-only');
END;

CREATE TRIGGER cash_collections_no_delete
BEFORE DELETE ON cash_collections
BEGIN
  SELECT RAISE(ABORT, 'cash_collections is append-only');
END;
