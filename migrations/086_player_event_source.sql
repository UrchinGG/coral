SET LOCAL lock_timeout = '3s';

ALTER TABLE player_events ADD COLUMN IF NOT EXISTS source text;
ALTER TABLE player_events
  ALTER COLUMN source SET DEFAULT NULLIF(current_setting('application_name', true), '');
