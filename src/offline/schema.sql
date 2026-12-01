CREATE TABLE IF NOT EXISTS settings (
    budget INTEGER NOT NULL
);
INSERT INTO settings SELECT 5000000000 WHERE NOT EXISTS (SELECT 1 FROM settings);
CREATE TABLE IF NOT EXISTS profiles (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    pin TEXT NOT NULL,
    member INTEGER NOT NULL,
    session_key TEXT NOT NULL,
    locked INTEGER NOT NULL DEFAULT 0,
    signing_out INTEGER NOT NULL DEFAULT 0,
    UNIQUE(pin,member),
    UNIQUE(pin,session_key)
);
CREATE TABLE IF NOT EXISTS channels (
    profile INTEGER REFERENCES profiles ON DELETE CASCADE,
    channel INTEGER,
    checked INTEGER NOT NULL,
    synced INTEGER,
    max_file INTEGER,
    deadline INTEGER,
    seq INTEGER NOT NULL DEFAULT 0,
    changes INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(profile,channel)
);
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    profile INTEGER NOT NULL,
    channel INTEGER NOT NULL,
    seq INTEGER NOT NULL,
    created INTEGER NOT NULL,
    expires INTEGER,
    value TEXT NOT NULL,
    UNIQUE(profile,channel,seq),
    FOREIGN KEY(profile,channel) REFERENCES channels ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS files (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    message INTEGER REFERENCES messages ON DELETE CASCADE,
    profile INTEGER NOT NULL,
    attachment TEXT NOT NULL,
    size INTEGER NOT NULL,
    ready INTEGER NOT NULL DEFAULT 0,
    UNIQUE(profile,attachment)
);
CREATE TABLE IF NOT EXISTS chunks (
    file INTEGER REFERENCES files ON DELETE CASCADE,
    offset INTEGER,
    data BLOB NOT NULL,
    PRIMARY KEY(file,offset)
);
CREATE TABLE IF NOT EXISTS pending (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    profile INTEGER REFERENCES profiles ON DELETE CASCADE,
    channel INTEGER NOT NULL,
    nonce TEXT UNIQUE,
    body TEXT,
    created INTEGER,
    state TEXT NOT NULL DEFAULT 'pending',
    reason TEXT
);
CREATE TABLE IF NOT EXISTS drafts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    item INTEGER REFERENCES pending ON DELETE CASCADE,
    name TEXT NOT NULL,
    mime TEXT NOT NULL,
    inline INTEGER NOT NULL,
    size INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS draft_bytes (
    file INTEGER REFERENCES drafts ON DELETE CASCADE,
    offset INTEGER,
    data BLOB NOT NULL,
    PRIMARY KEY(file,offset)
);
CREATE TABLE IF NOT EXISTS signed_out (
    pin TEXT NOT NULL,
    session_key TEXT NOT NULL,
    PRIMARY KEY(pin,session_key)
);
