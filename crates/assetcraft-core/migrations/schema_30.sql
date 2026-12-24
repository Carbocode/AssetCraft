PRAGMA user_version = 30;
-- `folder.sort_order` and `folder_parent_order` are ensured idempotently
-- by `ensure_v30_columns` in `apply_migrations` so downgraded-version migration tests
-- remain idempotent.
