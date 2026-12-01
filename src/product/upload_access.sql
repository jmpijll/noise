-- Staged bytes are a reservation by a member in a particular text channel.
-- Committed attachments remain part of the channel's retained history.
CREATE VIEW IF NOT EXISTS inaccessible_staged_uploads AS
SELECT u.id, u.member_id, u.channel_id
FROM history_uploads AS u
JOIN channels AS c ON c.id = u.channel_id
WHERE u.state = 'staging' AND (
    NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = u.member_id AND m.removed_at IS NULL)
    OR (c.private = 1 AND NOT EXISTS (
        SELECT 1 FROM member_roles AS r
        JOIN channel_grants AS g ON g.role_id = r.role_id
        WHERE r.member_id = u.member_id AND g.channel_id = u.channel_id
    ))
);

CREATE TRIGGER IF NOT EXISTS release_uploads_on_role_loss AFTER DELETE ON member_roles
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE member_id = OLD.member_id
    );
END;

CREATE TRIGGER IF NOT EXISTS release_uploads_on_grant_loss AFTER DELETE ON channel_grants
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = OLD.channel_id
    );
END;

CREATE TRIGGER IF NOT EXISTS release_uploads_on_removal AFTER UPDATE OF removed_at ON members
WHEN OLD.removed_at IS NULL AND NEW.removed_at IS NOT NULL
BEGIN
    DELETE FROM history_uploads WHERE member_id = NEW.id AND state = 'staging';
END;

-- Reconcile reservations left by earlier hosts on startup. Cascading chunk
-- deletion and the history_usage triggers share this transaction.
DELETE FROM history_uploads WHERE id IN (SELECT id FROM inaccessible_staged_uploads);
