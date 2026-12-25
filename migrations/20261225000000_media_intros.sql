-- Where each episode's opening is, found by the intro-scan job in um-media. A row with no times
-- is an episode that was looked at and has none that could be found.
CREATE TABLE media_intros (
  media_id    TEXT PRIMARY KEY,   -- media_items.id
  file_path   TEXT NOT NULL,      -- the file that was looked at; another file is looked at again
  file_size   INTEGER NOT NULL,
  start_ms    INTEGER,
  end_ms      INTEGER,
  season_size INTEGER NOT NULL,   -- files in the season then: with more to compare, try again
  checked_at  INTEGER NOT NULL
);
