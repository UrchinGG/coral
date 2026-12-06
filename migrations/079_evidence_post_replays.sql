CREATE TABLE IF NOT EXISTS evidence_post_replays (
    thread_id BIGINT NOT NULL REFERENCES evidence_post (thread_id) ON DELETE CASCADE,
    replay_id UUID NOT NULL,
    added_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (thread_id, replay_id)
);
