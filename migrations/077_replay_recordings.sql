CREATE TABLE replay_recordings (
    replay_id UUID PRIMARY KEY,
    requested_by BIGINT NOT NULL,
    public BOOLEAN NOT NULL DEFAULT FALSE,
    share_key TEXT NOT NULL DEFAULT replace(gen_random_uuid()::text, '-', ''),
    state TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued', 'recording', 'ready', 'failed')),
    state_detail TEXT NOT NULL DEFAULT '',
    account_id BIGINT REFERENCES recorder_accounts (id) ON DELETE SET NULL,
    attempts SMALLINT NOT NULL DEFAULT 0,
    needs_rank_above TEXT,
    retry_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    duration_ms INTEGER,
    size_bytes BIGINT,
    queued_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    started_at TIMESTAMPTZ,
    finished_at TIMESTAMPTZ
);

CREATE INDEX idx_replay_recordings_queue ON replay_recordings (queued_at) WHERE state = 'queued';
CREATE INDEX idx_replay_recordings_account ON replay_recordings (account_id, started_at);
