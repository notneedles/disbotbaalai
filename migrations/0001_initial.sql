CREATE TABLE lessons (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    guild_id TEXT,
    public INTEGER NOT NULL DEFAULT 0 CHECK(public IN (0, 1)),
    instruction TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE workflows (
    name TEXT NOT NULL,
    scope TEXT NOT NULL,
    procedure TEXT NOT NULL,
    PRIMARY KEY (name, scope)
);
CREATE TABLE audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    requester TEXT NOT NULL,
    guild_id TEXT,
    action TEXT NOT NULL,
    approval TEXT,
    outcome TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
