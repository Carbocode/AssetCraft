CREATE INDEX IF NOT EXISTS asset_recent_order ON asset(imported_at_unix_ms DESC, display_name, path);
CREATE INDEX IF NOT EXISTS asset_display_order ON asset(display_name, path);
CREATE INDEX IF NOT EXISTS asset_format_idx ON asset(format);
CREATE INDEX IF NOT EXISTS asset_state_trashed ON asset_state(trashed);
PRAGMA user_version = 19;
