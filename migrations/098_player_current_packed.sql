SET LOCAL lock_timeout = '3s';

-- The latest stats become the same packed JSON as quests and history: a zstd
-- frame, or the JSON itself. Search reads player_stats, so the jsonb copy only
-- cost space. Rows already here become plain JSON, and pack on their next write.
SELECT backfill_player_stats('', 2147483647);
DROP FUNCTION backfill_player_stats(text, integer);
DROP TRIGGER player_current_stats ON player_current;
DROP INDEX idx_player_current_discord;

ALTER TABLE player_current ADD COLUMN discord TEXT;
UPDATE player_current SET discord = data->'socialMedia'->'links'->>'DISCORD'
WHERE data->'socialMedia'->'links'->>'DISCORD' IS NOT NULL;
ALTER TABLE player_current
    ALTER COLUMN data TYPE BYTEA USING convert_to(data::text, 'UTF8');

CREATE INDEX idx_player_current_discord ON player_current (LOWER(discord))
    WHERE discord IS NOT NULL;

-- Inserting a player's JSON here writes their player_stats row. SQL cannot
-- unpack player_current, so its writers hand over the JSON themselves.
CREATE VIEW player_stats_input AS SELECT uuid, NULL::jsonb AS data FROM player_stats;

CREATE TRIGGER player_stats_input
    INSTEAD OF INSERT ON player_stats_input
    FOR EACH ROW EXECUTE FUNCTION player_current_stats();
