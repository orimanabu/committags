CREATE TABLE IF NOT EXISTS blocks (
    id INTEGER PRIMARY KEY,
    first TEXT NOT NULL,
    last TEXT NOT NULL,
    base INTEGER NOT NULL,
    filter BLOB NOT NULL,
    data BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS bounds ON blocks(first,last);
