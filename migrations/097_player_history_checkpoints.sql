-- The player as of the row, as a zstd frame of their JSON or the JSON itself,
-- on one row in every few hundred. Rebuilding a past state walks back from
-- the oldest checkpoint after it instead of from player_current.
ALTER TABLE player_history ADD COLUMN IF NOT EXISTS checkpoint BYTEA;

CREATE INDEX IF NOT EXISTS idx_player_history_checkpoint
    ON player_history (uuid, timestamp, id)
    WHERE checkpoint IS NOT NULL;
