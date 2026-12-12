-- The id a session had before its last rotation, so requests already in flight with the old id
-- (a page fires several at once) still resolve for a short grace period instead of signing out.
ALTER TABLE sessions ADD COLUMN previous_id TEXT;
CREATE INDEX idx_sessions_previous_id ON sessions(previous_id);
