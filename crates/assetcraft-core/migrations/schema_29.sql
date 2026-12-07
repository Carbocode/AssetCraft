PRAGMA user_version = 29;
-- `asset_comment.timestamp_ms` and `asset_comment_timestamp` are ensured idempotently
-- by `ensure_v29_columns` in `apply_migrations` so downgraded-version migration tests
-- remain idempotent.
