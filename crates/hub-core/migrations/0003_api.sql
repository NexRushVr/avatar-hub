ALTER TABLE avatar ADD COLUMN server_version INTEGER;
ALTER TABLE avatar ADD COLUMN performance TEXT;
ALTER TABLE avatar ADD COLUMN api_updated_at TEXT;

PRAGMA user_version = 3;
