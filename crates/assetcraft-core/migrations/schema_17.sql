CREATE TABLE library_format (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    version INTEGER NOT NULL CHECK (version > 0)
) STRICT;

INSERT INTO library_format VALUES (1, 1);
PRAGMA user_version = 17;
