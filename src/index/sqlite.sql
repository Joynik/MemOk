PRAGMA journal_mode=WAL;
BEGIN IMMEDIATE;

CREATE TABLE IF NOT EXISTS profile (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    model TEXT NOT NULL,
    dim INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS notes (
    id INTEGER PRIMARY KEY,
    vault TEXT NOT NULL,
    path TEXT NOT NULL,
    hash BLOB NOT NULL,
    graph TEXT NOT NULL,
    indexed_at TEXT NOT NULL,
    context TEXT NOT NULL,
    UNIQUE(vault, path)
);
CREATE TABLE IF NOT EXISTS parts (
    id INTEGER PRIMARY KEY,
    note INTEGER NOT NULL REFERENCES notes ON DELETE CASCADE,
    body TEXT NOT NULL,
    embedding BLOB
);
CREATE INDEX IF NOT EXISTS by_note ON parts(note);
CREATE VIRTUAL TABLE IF NOT EXISTS words USING fts5(body, content='parts', content_rowid='id');

CREATE TRIGGER IF NOT EXISTS add_part AFTER INSERT ON parts BEGIN
    INSERT INTO words(rowid, body) VALUES(new.id, new.body);
END;
CREATE TRIGGER IF NOT EXISTS del_part AFTER DELETE ON parts BEGIN
    INSERT INTO words(words, rowid, body) VALUES('delete', old.id, old.body);
END;
PRAGMA user_version=1;
COMMIT;
