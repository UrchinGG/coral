SET LOCAL lock_timeout = '3s';

-- first_kind is the first verdict a voter gave on the revision they voted on; NULL means the vote
-- predates the column, so its current kind stands in for it.
ALTER TABLE review_vote
  ADD COLUMN IF NOT EXISTS first_kind    text,
  ADD COLUMN IF NOT EXISTS after_dispute boolean NOT NULL DEFAULT FALSE;
