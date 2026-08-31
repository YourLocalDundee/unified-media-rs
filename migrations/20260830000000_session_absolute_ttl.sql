-- The absolute session ceiling needs a creation time that rotation does not move.
--
-- The reference rewrites `created_at` every time it rotates an id, which is also the column its
-- 90-day ceiling is measured from, so on any session in continuous use the ceiling is never more
-- than a day away from `now` and never fires. Recording the rotation separately leaves
-- `created_at` meaning what it says.
--
-- Additive and nullable: existing rows read as "not rotated since creation", which is the same
-- answer the old column gave.
ALTER TABLE sessions ADD COLUMN rotated_at INTEGER;
