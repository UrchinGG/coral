ALTER TABLE replay_recordings ADD COLUMN IF NOT EXISTS ready_estimate TIMESTAMPTZ;

CREATE TABLE IF NOT EXISTS review_recorder_status (
    review_id BIGINT PRIMARY KEY REFERENCES review (id) ON DELETE CASCADE,
    message_id BIGINT NOT NULL
);

CREATE OR REPLACE FUNCTION notify_replay_recording_changed() RETURNS TRIGGER AS $$
BEGIN
    PERFORM pg_notify('replay_recording_changed', NEW.replay_id::text);
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER replay_recordings_added
    AFTER INSERT ON replay_recordings
    FOR EACH ROW EXECUTE FUNCTION notify_replay_recording_changed();

CREATE OR REPLACE TRIGGER replay_recordings_changed
    AFTER UPDATE OF state, ready_estimate ON replay_recordings
    FOR EACH ROW
    WHEN (OLD.state IS DISTINCT FROM NEW.state
          OR OLD.ready_estimate IS DISTINCT FROM NEW.ready_estimate)
    EXECUTE FUNCTION notify_replay_recording_changed();
