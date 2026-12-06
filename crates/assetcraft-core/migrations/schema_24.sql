PRAGMA user_version = 24;
-- Match the descending keyset cursor used by background indexing and OCR paging.
CREATE INDEX IF NOT EXISTS asset_cursor_order ON asset(imported_at_unix_ms DESC, id DESC);
