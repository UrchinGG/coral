CREATE TABLE IF NOT EXISTS replay_recording_players (
    replay_id UUID NOT NULL REFERENCES replay_recordings (replay_id) ON DELETE CASCADE,
    uuid VARCHAR(32) NOT NULL,
    PRIMARY KEY (replay_id, uuid)
);
