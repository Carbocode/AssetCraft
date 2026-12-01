ALTER TABLE library ADD COLUMN kind TEXT NOT NULL DEFAULT 'linked'
    CHECK (kind IN ('linked', 'managed'));
PRAGMA user_version = 14;
