CREATE TABLE recorder_accounts (
    id BIGSERIAL PRIMARY KEY,
    added_by BIGINT NOT NULL,
    minecraft_uuid UUID UNIQUE,
    minecraft_name TEXT,
    refresh_token BYTEA,
    hypixel_rank TEXT CHECK (hypixel_rank IN ('none', 'vip', 'vip_plus', 'mvp', 'mvp_plus', 'mvp_plus_plus')),
    network_level REAL,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    state TEXT NOT NULL DEFAULT 'sign_in_requested' CHECK (state IN (
        'sign_in_requested', 'awaiting_approval', 'connecting', 'ready', 'busy', 'reconnecting', 'stopped'
    )),
    state_detail TEXT NOT NULL DEFAULT '',
    state_since TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    sign_in_code TEXT,
    sign_in_url TEXT,
    sign_in_expires_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK ((minecraft_uuid IS NULL) = (refresh_token IS NULL))
);

CREATE INDEX idx_recorder_accounts_added_by ON recorder_accounts (added_by);

CREATE TABLE recorder_proxies (
    id BIGSERIAL PRIMARY KEY,
    address TEXT NOT NULL UNIQUE,
    credentials BYTEA,
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    account_id BIGINT UNIQUE REFERENCES recorder_accounts (id) ON DELETE SET NULL,
    note TEXT NOT NULL DEFAULT '',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
