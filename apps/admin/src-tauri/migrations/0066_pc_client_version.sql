-- The Client version each registered PC last reported in a Heartbeat (ADR-0095).
ALTER TABLE pcs ADD COLUMN client_version TEXT;
