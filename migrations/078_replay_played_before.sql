ALTER TABLE replay_recordings
    ADD COLUMN played_before TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    ADD COLUMN recorded_ms INTEGER[] NOT NULL DEFAULT '{}';

UPDATE replay_recordings r
SET played_before = cited.first_cited
FROM (
    SELECT lower(replay_id) AS replay_id, MIN(added_at) AS first_cited
    FROM review_evidence
    WHERE kind = 'replay'
    GROUP BY 1
) cited
WHERE cited.replay_id = r.replay_id::text AND cited.first_cited < r.played_before;

DROP INDEX idx_replay_recordings_queue;
CREATE INDEX idx_replay_recordings_queue ON replay_recordings (played_before) WHERE state = 'queued';
