CREATE TABLE param_set (
  avatar_id TEXT PRIMARY KEY,
  params TEXT NOT NULL, -- JSON [[name,type],...]
  seen_ms INTEGER NOT NULL
) WITHOUT ROWID;

INSERT INTO param_set (avatar_id, params, seen_ms)
SELECT avatar_id, json_group_array(json_array(name, ty) ORDER BY name), max(seen_ms)
FROM param
GROUP BY avatar_id;

-- The logger reclaims freed pages at its next daily backup.
INSERT INTO meta (key, value)
SELECT 'param_set_vacuum_pending', '1' WHERE EXISTS (SELECT 1 FROM param_set);
DROP TABLE param;

PRAGMA user_version = 4;
