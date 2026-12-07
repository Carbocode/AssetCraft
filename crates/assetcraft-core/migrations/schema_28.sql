PRAGMA user_version = 28;

CREATE TABLE IF NOT EXISTS library_watch_folder (
    id BLOB NOT NULL PRIMARY KEY CHECK (length(id) = 16),
    folder_path BLOB NOT NULL UNIQUE CHECK (length(folder_path) > 0),
    category_id BLOB REFERENCES folder(id) ON DELETE SET NULL,
    recursive INTEGER NOT NULL DEFAULT 0 CHECK (recursive IN (0, 1)),
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at_unix_ms INTEGER NOT NULL,
    last_scan_unix_ms INTEGER
) STRICT;
