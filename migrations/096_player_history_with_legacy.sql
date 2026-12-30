-- Every history row's time, source and name, whether or not the background
-- move has reached the player yet. Names, sightings and lookups read this
-- until player_snapshots is empty and dropped. The move drops promotions,
-- which only repeated a state already recorded, so they are left out here too.
CREATE OR REPLACE VIEW player_history_with_legacy AS
SELECT uuid, timestamp, id, source, username FROM player_history
UNION ALL
SELECT uuid, timestamp, id, source, username FROM player_snapshots
WHERE NOT (is_baseline AND source IS NOT DISTINCT FROM 'promotion');
