CREATE TABLE folder (id INTEGER PRIMARY KEY, parent_id INTEGER REFERENCES folder(id), name TEXT NOT NULL,
  colour TEXT, icon TEXT, sort INTEGER NOT NULL DEFAULT 0, rule TEXT, created_ms INTEGER NOT NULL);
CREATE TABLE folder_item (folder_id INTEGER NOT NULL REFERENCES folder(id), kind TEXT NOT NULL CHECK (kind IN ('avatar','look')),
  ref_id TEXT NOT NULL, sort INTEGER NOT NULL DEFAULT 0, excluded INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (folder_id, kind, ref_id));
CREATE TABLE look (id INTEGER PRIMARY KEY, avatar_id TEXT NOT NULL, name TEXT NOT NULL, colour TEXT,
  params TEXT NOT NULL, created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL);
CREATE TABLE note (id INTEGER PRIMARY KEY, avatar_id TEXT, kind TEXT NOT NULL CHECK (kind IN ('bug','idea')), text TEXT NOT NULL DEFAULT '',
  status TEXT NOT NULL DEFAULT 'open', fixed_in TEXT, created_ms INTEGER NOT NULL, context TEXT NOT NULL,
  audio_path TEXT, transcript TEXT, transcript_model TEXT);
CREATE TABLE family (avatar_id TEXT PRIMARY KEY, base TEXT, version TEXT, outfit TEXT, colourway TEXT, project TEXT,
  unity_root TEXT, notes TEXT, parent_id TEXT, relation TEXT, typed_fields TEXT NOT NULL DEFAULT '');
CREATE TABLE avatar_style (avatar_id TEXT PRIMARY KEY, colour TEXT);

PRAGMA user_version = 2;
