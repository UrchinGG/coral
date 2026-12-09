UPDATE player_events e
SET expires_at = e.ts + INTERVAL '6 months'
FROM (
    SELECT DISTINCT ON (uuid) id, kind
    FROM player_events
    WHERE tag_type = 'replays_needed' AND kind IN ('tag_set', 'tag_clear')
    ORDER BY uuid, ts DESC, id DESC
) latest
WHERE e.id = latest.id
  AND latest.kind = 'tag_set'
  AND e.expires_at IS NULL
  AND e.ts < '2026-07-21T00:00:00Z';
