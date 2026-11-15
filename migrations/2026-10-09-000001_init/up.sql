CREATE TABLE sessions (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    protocol TEXT NOT NULL,
    host TEXT,
    port INTEGER,
    username TEXT,
    auth_kind TEXT NOT NULL,
    key_path TEXT,
    keyring_id TEXT,
    secret_blob TEXT,
    ftp_passive INTEGER NOT NULL DEFAULT 1,
    ftp_explicit_tls INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE known_hosts (
    host TEXT NOT NULL,
    port INTEGER NOT NULL,
    key_type TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    public_key TEXT NOT NULL,
    PRIMARY KEY (host, port, key_type)
);

CREATE TABLE themes (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    builtin INTEGER NOT NULL,
    tokens TEXT NOT NULL
);

CREATE TABLE settings (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

CREATE TABLE windows (
    id TEXT PRIMARY KEY NOT NULL,
    pos_x INTEGER,
    pos_y INTEGER,
    width INTEGER,
    height INTEGER,
    sort_index INTEGER NOT NULL
);

CREATE TABLE tabs (
    id TEXT PRIMARY KEY NOT NULL,
    window_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    session_id TEXT,
    path TEXT,
    sort_index INTEGER NOT NULL,
    active INTEGER NOT NULL,
    FOREIGN KEY (window_id) REFERENCES windows(id) ON DELETE CASCADE
);

CREATE INDEX idx_tabs_window ON tabs(window_id);

CREATE TABLE transfer_tasks (
    id TEXT PRIMARY KEY NOT NULL,
    parent_id TEXT,
    op TEXT NOT NULL,
    source_session_id TEXT NOT NULL,
    source_name TEXT NOT NULL,
    source_path TEXT NOT NULL,
    dest_session_id TEXT NOT NULL,
    dest_name TEXT NOT NULL,
    dest_path TEXT NOT NULL,
    is_dir INTEGER NOT NULL,
    total_bytes BIGINT,
    cached_bytes BIGINT NOT NULL DEFAULT 0,
    written_bytes BIGINT NOT NULL DEFAULT 0,
    cache_path TEXT,
    status TEXT NOT NULL,
    error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX idx_tasks_status ON transfer_tasks(status);
CREATE INDEX idx_tasks_parent ON transfer_tasks(parent_id);
