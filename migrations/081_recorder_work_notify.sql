CREATE OR REPLACE FUNCTION notify_recorder_work() RETURNS TRIGGER AS $$
BEGIN
    PERFORM pg_notify('recorder_work', '');
    RETURN NULL;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER replay_recordings_queued
    AFTER INSERT OR UPDATE OF state, retry_at ON replay_recordings
    FOR EACH ROW WHEN (NEW.state = 'queued')
    EXECUTE FUNCTION notify_recorder_work();

CREATE OR REPLACE TRIGGER review_revision_published
    AFTER INSERT OR UPDATE OF published_at ON review_revision
    FOR EACH ROW WHEN (NEW.published_at IS NOT NULL)
    EXECUTE FUNCTION notify_recorder_work();

CREATE OR REPLACE TRIGGER review_evidence_replay_added
    AFTER INSERT ON review_evidence
    FOR EACH ROW WHEN (NEW.kind = 'replay')
    EXECUTE FUNCTION notify_recorder_work();
