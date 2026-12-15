CREATE TABLE IF NOT EXISTS player_current (
    uuid VARCHAR(32) PRIMARY KEY REFERENCES players (uuid) ON DELETE CASCADE,
    updated_at TIMESTAMPTZ NOT NULL,
    data JSONB NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_player_current_discord
    ON player_current (LOWER(data->'socialMedia'->'links'->>'DISCORD'))
    WHERE data->'socialMedia'->'links'->>'DISCORD' IS NOT NULL;

CREATE TABLE IF NOT EXISTS player_history (
    uuid VARCHAR(32) NOT NULL,
    timestamp TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    id BIGINT GENERATED ALWAYS AS IDENTITY,
    source VARCHAR(32),
    username VARCHAR(16),
    -- Plain json: undos are small and only ever read whole, where jsonb's
    -- per-key offsets and numeric encoding cost about a fifth more space.
    data JSON NOT NULL,
    PRIMARY KEY (uuid, timestamp, id)
);

CREATE INDEX IF NOT EXISTS idx_player_history_username
    ON player_history (LOWER(username), timestamp DESC)
    WHERE username IS NOT NULL;
