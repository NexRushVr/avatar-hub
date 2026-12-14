CREATE TABLE avatar (id TEXT PRIMARY KEY, name TEXT, owned INTEGER NOT NULL DEFAULT 0, release_status TEXT,
  thumbnail_url TEXT, first_seen_ms INTEGER, last_seen_ms INTEGER, sources TEXT NOT NULL DEFAULT '');
CREATE TABLE avatar_name (avatar_id TEXT NOT NULL, name_norm TEXT NOT NULL, name_raw TEXT NOT NULL,
  first_seen_ms INTEGER NOT NULL, last_seen_ms INTEGER NOT NULL, PRIMARY KEY (avatar_id, name_norm));
CREATE TABLE log_file (id INTEGER PRIMARY KEY, file_name TEXT NOT NULL UNIQUE, first_ts_ms INTEGER,
  last_ts_ms INTEGER, size_bytes INTEGER NOT NULL DEFAULT 0, archived_path TEXT, closed INTEGER NOT NULL DEFAULT 0);
CREATE TABLE session (log_file_id INTEGER NOT NULL REFERENCES log_file(id), start_ms INTEGER NOT NULL,
  end_ms INTEGER, end_kind TEXT NOT NULL, avatar_id TEXT, name_raw TEXT NOT NULL, id_source TEXT NOT NULL,
  candidates TEXT NOT NULL DEFAULT '', PRIMARY KEY (log_file_id, start_ms));
CREATE TABLE session_world (log_file_id INTEGER NOT NULL, session_start_ms INTEGER NOT NULL,
  start_ms INTEGER NOT NULL, end_ms INTEGER, world_id TEXT, world_name TEXT,
  PRIMARY KEY (log_file_id, session_start_ms, start_ms));
CREATE TABLE param (avatar_id TEXT NOT NULL, name TEXT NOT NULL, ty TEXT NOT NULL, seen_ms INTEGER NOT NULL,
  PRIMARY KEY (avatar_id, name));
CREATE TABLE settings_snapshot (id INTEGER PRIMARY KEY, avatar_id TEXT NOT NULL, taken_ms INTEGER NOT NULL,
  sha256 TEXT NOT NULL, raw TEXT NOT NULL, diff TEXT NOT NULL DEFAULT '');
CREATE INDEX settings_snapshot_av ON settings_snapshot(avatar_id, taken_ms);
CREATE TABLE vrcx_total (avatar_id TEXT PRIMARY KEY, total_ms INTEGER NOT NULL, last_switched_ms INTEGER);
CREATE TABLE logger_run (id INTEGER PRIMARY KEY, started_ms INTEGER NOT NULL, last_beat_ms INTEGER NOT NULL);
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);

PRAGMA user_version = 1;
