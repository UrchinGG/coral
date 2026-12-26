ALTER TABLE review
    ADD COLUMN evidence_posted_at TIMESTAMPTZ,
    ADD COLUMN evidence_thread_id BIGINT,
    ADD COLUMN evidence_replays_copied BOOLEAN NOT NULL DEFAULT FALSE,
    ADD COLUMN evidence_media_copied BIGINT[] NOT NULL DEFAULT '{}';
