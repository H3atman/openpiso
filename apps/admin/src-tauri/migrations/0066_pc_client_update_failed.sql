-- The version at which this PC's Guard last reported a failed Client Update (ADR-0094).
ALTER TABLE pcs ADD COLUMN client_update_failed_version TEXT;
