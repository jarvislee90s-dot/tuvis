CREATE TABLE IF NOT EXISTS agy_uploads(
 object_id TEXT PRIMARY KEY, device TEXT NOT NULL, host TEXT NOT NULL,
 scope TEXT NOT NULL, view_stamp TEXT NOT NULL, folder_key TEXT NOT NULL,
 path TEXT NOT NULL, file_key TEXT NOT NULL, dir_key TEXT NOT NULL,
 size INTEGER NOT NULL CHECK(size BETWEEN 0 AND 20971520),
 fingerprint TEXT NOT NULL, is_image INTEGER NOT NULL CHECK(is_image IN (0,1)),
 state TEXT NOT NULL CHECK(state IN ('ready','owned')),
 expires_ms INTEGER NOT NULL, owner_action TEXT,
 CHECK ((state='ready' AND owner_action IS NULL) OR (state='owned' AND owner_action IS NOT NULL))
);
