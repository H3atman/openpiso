-- Reseller (ADR-0093): an owner-kept record of who buys Voucher Batches in
-- bulk. Not an Account. Archived, never deleted: the application has no
-- delete path, so batches and collections always keep a name attached.
CREATE TABLE resellers (
  id TEXT PRIMARY KEY,
  -- Trimmed by the server; 1-60 characters.
  name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 60),
  -- The name lowercased by the server (Unicode, so 'Ñ' matches 'ñ'); SQLite's
  -- NOCASE folds ASCII only.
  name_key TEXT NOT NULL,
  -- NULL when the owner left it empty.
  note TEXT CHECK (note IS NULL OR length(note) BETWEEN 1 AND 200),
  -- NULL while active; archiving only hides it from the batch picker.
  archived_at TEXT,
  created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

-- Names are unique case-insensitively, archived Resellers included.
CREATE UNIQUE INDEX idx_resellers_name ON resellers (name_key);
