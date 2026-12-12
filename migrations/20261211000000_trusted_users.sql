-- Trusted users: their requests are approved the moment they are made, with no admin in the loop.
-- Set by an admin from the Users page (POST /api/admin/users/{id}/trusted). Everyone starts
-- untrusted, so existing behaviour is unchanged until an admin marks someone.
ALTER TABLE users ADD COLUMN auto_approve INTEGER NOT NULL DEFAULT 0;
