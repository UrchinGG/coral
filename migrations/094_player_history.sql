CREATE TABLE IF NOT EXISTS player_current (
    uuid VARCHAR(32) PRIMARY KEY REFERENCES players (uuid) ON DELETE CASCADE,
    updated_at TIMESTAMPTZ NOT NULL,
    data JSONB NOT NULL,
    -- data's "quests", as a zstd frame of their JSON. They are a quarter of a
    -- player, nothing filters on them, and compressed apart they take half
    -- the space they do in jsonb.
    quests BYTEA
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
    -- The undo's JSON as a zstd frame, or as plain UTF-8 JSON when that is
    -- shorter. Undos are only ever read whole, and are mostly key names that
    -- zstd shrinks well while Postgres leaves rows this small uncompressed.
    data BYTEA NOT NULL,
    PRIMARY KEY (uuid, timestamp, id)
);

CREATE INDEX IF NOT EXISTS idx_player_history_username
    ON player_history (LOWER(username), timestamp DESC)
    WHERE username IS NOT NULL;
