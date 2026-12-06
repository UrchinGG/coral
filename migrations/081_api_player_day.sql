SET LOCAL lock_timeout = '3s';

CREATE TABLE IF NOT EXISTS api_player_day (
  day      date NOT NULL,
  player   uuid NOT NULL,
  requests integer NOT NULL,
  PRIMARY KEY (day, player)
);

CREATE INDEX IF NOT EXISTS idx_api_player_day_player ON api_player_day (player, day);
