-- rc.4 (09b53a0) src/product/upload_access.sql followed by src/product/read_state.sql,
-- kept verbatim as the reference the rc.5 scoped triggers are compared with
-- (tests/access_triggers.rs). Running it recreates the rc.4 views and triggers
-- and reconciles, as every rc.4 start did.
-- Staged bytes are a reservation by a member in a particular text channel.
-- Committed attachments remain part of the channel's retained history. A DM
-- is private with no grants: its two members can read it, nobody else.
-- Server channels follow the rc.4 5-step permission resolution for view_channels (bit 0)
-- with owner and administrator (bit 15 = 32768) winning over everything.
-- (Recreated on every start so older hosts upgrade cleanly.)
DROP VIEW IF EXISTS inaccessible_staged_uploads;
CREATE VIEW inaccessible_staged_uploads AS
SELECT u.id, u.member_id, u.channel_id
FROM history_uploads AS u
JOIN channels AS c ON c.id = u.channel_id
LEFT JOIN dm_channels AS d ON d.channel_id = c.id
WHERE u.state = 'staging' AND (
    NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = u.member_id AND m.removed_at IS NULL)
    OR (d.channel_id IS NOT NULL AND u.member_id NOT IN (d.member_a, d.member_b))
    OR (
        d.channel_id IS NULL
        AND NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = u.member_id AND m.rank = 'owner')
        AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
        AND NOT EXISTS (
            SELECT 1 FROM member_roles AS mr JOIN roles AS r ON r.id = mr.role_id
            WHERE mr.member_id = u.member_id AND (r.permissions & 32768) != 0
        )
        AND COALESCE(
            (SELECT CASE WHEN (co.allow_bits & 1) != 0 THEN 1 WHEN (co.deny_bits & 1) != 0 THEN 0 END
             FROM channel_overrides AS co
             WHERE co.channel_id = u.channel_id AND co.target_type = 'member' AND co.target_id = u.member_id),
            (SELECT CASE WHEN MAX(CASE WHEN (co.allow_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 1
                         WHEN MAX(CASE WHEN (co.deny_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 0 END
             FROM channel_overrides AS co
             JOIN member_roles AS mr ON mr.role_id = co.target_id
             WHERE co.channel_id = u.channel_id AND co.target_type = 'role' AND mr.member_id = u.member_id),
            (SELECT CASE WHEN (co.allow_bits & 1) != 0 THEN 1 WHEN (co.deny_bits & 1) != 0 THEN 0 END
             FROM channel_overrides AS co
             JOIN roles AS r ON r.id = co.target_id
             WHERE co.channel_id = u.channel_id AND co.target_type = 'role' AND r.is_everyone = 1),
            (SELECT CASE WHEN (so.allow_bits & 1) != 0 THEN 1 WHEN (so.deny_bits & 1) != 0 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             WHERE cs.channel_id = u.channel_id AND so.target_type = 'member' AND so.target_id = u.member_id),
            (SELECT CASE WHEN MAX(CASE WHEN (so.allow_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 1
                         WHEN MAX(CASE WHEN (so.deny_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             JOIN member_roles AS mr ON mr.role_id = so.target_id
             WHERE cs.channel_id = u.channel_id AND so.target_type = 'role' AND mr.member_id = u.member_id),
            (SELECT CASE WHEN (so.allow_bits & 1) != 0 THEN 1 WHEN (so.deny_bits & 1) != 0 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             JOIN roles AS r ON r.id = so.target_id
             WHERE cs.channel_id = u.channel_id AND so.target_type = 'role' AND r.is_everyone = 1),
            (SELECT 1 FROM member_roles AS mr JOIN roles AS r ON r.id = mr.role_id
             WHERE mr.member_id = u.member_id AND (r.permissions & 1) != 0 LIMIT 1),
            (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0 LIMIT 1),
            0
        ) != 1
    )
);

DROP TRIGGER IF EXISTS release_uploads_on_role_loss;
CREATE TRIGGER release_uploads_on_role_loss AFTER DELETE ON member_roles
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE member_id = OLD.member_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_role_gain;
CREATE TRIGGER release_uploads_on_role_gain AFTER INSERT ON member_roles
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE member_id = NEW.member_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_grant_loss;
CREATE TRIGGER release_uploads_on_grant_loss AFTER DELETE ON channel_grants
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = OLD.channel_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_override_ins;
CREATE TRIGGER release_uploads_on_channel_override_ins AFTER INSERT ON channel_overrides
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = NEW.channel_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_override_upd;
CREATE TRIGGER release_uploads_on_channel_override_upd AFTER UPDATE ON channel_overrides
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = NEW.channel_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_override_del;
CREATE TRIGGER release_uploads_on_channel_override_del AFTER DELETE ON channel_overrides
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = OLD.channel_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_section_override_ins;
CREATE TRIGGER release_uploads_on_section_override_ins AFTER INSERT ON section_overrides
BEGIN
    DELETE FROM history_uploads WHERE id IN (SELECT id FROM inaccessible_staged_uploads);
END;

DROP TRIGGER IF EXISTS release_uploads_on_section_override_upd;
CREATE TRIGGER release_uploads_on_section_override_upd AFTER UPDATE ON section_overrides
BEGIN
    DELETE FROM history_uploads WHERE id IN (SELECT id FROM inaccessible_staged_uploads);
END;

DROP TRIGGER IF EXISTS release_uploads_on_section_override_del;
CREATE TRIGGER release_uploads_on_section_override_del AFTER DELETE ON section_overrides
BEGIN
    DELETE FROM history_uploads WHERE id IN (SELECT id FROM inaccessible_staged_uploads);
END;

DROP TRIGGER IF EXISTS release_uploads_on_role_perm_update;
CREATE TRIGGER release_uploads_on_role_perm_update AFTER UPDATE OF permissions ON roles
BEGIN
    DELETE FROM history_uploads WHERE id IN (SELECT id FROM inaccessible_staged_uploads);
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_section_ins;
CREATE TRIGGER release_uploads_on_channel_section_ins AFTER INSERT ON channel_sections
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = NEW.channel_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_section_upd;
CREATE TRIGGER release_uploads_on_channel_section_upd AFTER UPDATE ON channel_sections
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = NEW.channel_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_section_del;
CREATE TRIGGER release_uploads_on_channel_section_del AFTER DELETE ON channel_sections
BEGIN
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = OLD.channel_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_removal;
CREATE TRIGGER release_uploads_on_removal AFTER UPDATE OF removed_at ON members
WHEN OLD.removed_at IS NULL AND NEW.removed_at IS NOT NULL
BEGIN
    DELETE FROM history_uploads WHERE member_id = NEW.id AND state = 'staging';
END;

-- Reconcile reservations left by earlier hosts on startup. Cascading chunk
-- deletion and the history_usage triggers share this transaction.
DELETE FROM history_uploads WHERE id IN (SELECT id FROM inaccessible_staged_uploads);

-- Read markers, notification settings and recorded mentions are a member's
-- data about a channel (UX work package 4). They go when the member can no
-- longer view the channel under the rc.4 5-step permission model (or on
-- removal from the server). A DM is readable by its two members only.
-- Deleting a channel cascades on its own. Dropping rows moves the member's
-- read clock and its reset (history_read_clock), so the states the member
-- is sent afterwards are never older than the ones dropped.
DROP VIEW IF EXISTS inaccessible_read_state;
CREATE VIEW inaccessible_read_state AS
SELECT s.member_id, s.channel_id
FROM history_read_state AS s
JOIN channels AS c ON c.id = s.channel_id
LEFT JOIN dm_channels AS d ON d.channel_id = c.id
WHERE NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = s.member_id AND m.removed_at IS NULL)
    OR (d.channel_id IS NOT NULL AND s.member_id NOT IN (d.member_a, d.member_b))
    OR (
        d.channel_id IS NULL
        AND NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = s.member_id AND m.rank = 'owner')
        AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
        AND NOT EXISTS (
            SELECT 1 FROM member_roles AS mr JOIN roles AS r ON r.id = mr.role_id
            WHERE mr.member_id = s.member_id AND (r.permissions & 32768) != 0
        )
        AND COALESCE(
            (SELECT CASE WHEN (co.allow_bits & 1) != 0 THEN 1 WHEN (co.deny_bits & 1) != 0 THEN 0 END
             FROM channel_overrides AS co
             WHERE co.channel_id = s.channel_id AND co.target_type = 'member' AND co.target_id = s.member_id),
            (SELECT CASE WHEN MAX(CASE WHEN (co.allow_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 1
                         WHEN MAX(CASE WHEN (co.deny_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 0 END
             FROM channel_overrides AS co
             JOIN member_roles AS mr ON mr.role_id = co.target_id
             WHERE co.channel_id = s.channel_id AND co.target_type = 'role' AND mr.member_id = s.member_id),
            (SELECT CASE WHEN (co.allow_bits & 1) != 0 THEN 1 WHEN (co.deny_bits & 1) != 0 THEN 0 END
             FROM channel_overrides AS co
             JOIN roles AS r ON r.id = co.target_id
             WHERE co.channel_id = s.channel_id AND co.target_type = 'role' AND r.is_everyone = 1),
            (SELECT CASE WHEN (so.allow_bits & 1) != 0 THEN 1 WHEN (so.deny_bits & 1) != 0 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'member' AND so.target_id = s.member_id),
            (SELECT CASE WHEN MAX(CASE WHEN (so.allow_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 1
                         WHEN MAX(CASE WHEN (so.deny_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             JOIN member_roles AS mr ON mr.role_id = so.target_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'role' AND mr.member_id = s.member_id),
            (SELECT CASE WHEN (so.allow_bits & 1) != 0 THEN 1 WHEN (so.deny_bits & 1) != 0 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             JOIN roles AS r ON r.id = so.target_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'role' AND r.is_everyone = 1),
            (SELECT 1 FROM member_roles AS mr JOIN roles AS r ON r.id = mr.role_id
             WHERE mr.member_id = s.member_id AND (r.permissions & 1) != 0 LIMIT 1),
            (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0 LIMIT 1),
            0
        ) != 1
    );

DROP VIEW IF EXISTS inaccessible_mentions;
CREATE VIEW inaccessible_mentions AS
SELECT DISTINCT s.member_id, s.channel_id
FROM history_mentions AS s
JOIN channels AS c ON c.id = s.channel_id
LEFT JOIN dm_channels AS d ON d.channel_id = c.id
WHERE NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = s.member_id AND m.removed_at IS NULL)
    OR (d.channel_id IS NOT NULL AND s.member_id NOT IN (d.member_a, d.member_b))
    OR (
        d.channel_id IS NULL
        AND NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = s.member_id AND m.rank = 'owner')
        AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
        AND NOT EXISTS (
            SELECT 1 FROM member_roles AS mr JOIN roles AS r ON r.id = mr.role_id
            WHERE mr.member_id = s.member_id AND (r.permissions & 32768) != 0
        )
        AND COALESCE(
            (SELECT CASE WHEN (co.allow_bits & 1) != 0 THEN 1 WHEN (co.deny_bits & 1) != 0 THEN 0 END
             FROM channel_overrides AS co
             WHERE co.channel_id = s.channel_id AND co.target_type = 'member' AND co.target_id = s.member_id),
            (SELECT CASE WHEN MAX(CASE WHEN (co.allow_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 1
                         WHEN MAX(CASE WHEN (co.deny_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 0 END
             FROM channel_overrides AS co
             JOIN member_roles AS mr ON mr.role_id = co.target_id
             WHERE co.channel_id = s.channel_id AND co.target_type = 'role' AND mr.member_id = s.member_id),
            (SELECT CASE WHEN (co.allow_bits & 1) != 0 THEN 1 WHEN (co.deny_bits & 1) != 0 THEN 0 END
             FROM channel_overrides AS co
             JOIN roles AS r ON r.id = co.target_id
             WHERE co.channel_id = s.channel_id AND co.target_type = 'role' AND r.is_everyone = 1),
            (SELECT CASE WHEN (so.allow_bits & 1) != 0 THEN 1 WHEN (so.deny_bits & 1) != 0 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'member' AND so.target_id = s.member_id),
            (SELECT CASE WHEN MAX(CASE WHEN (so.allow_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 1
                         WHEN MAX(CASE WHEN (so.deny_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             JOIN member_roles AS mr ON mr.role_id = so.target_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'role' AND mr.member_id = s.member_id),
            (SELECT CASE WHEN (so.allow_bits & 1) != 0 THEN 1 WHEN (so.deny_bits & 1) != 0 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             JOIN roles AS r ON r.id = so.target_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'role' AND r.is_everyone = 1),
            (SELECT 1 FROM member_roles AS mr JOIN roles AS r ON r.id = mr.role_id
             WHERE mr.member_id = s.member_id AND (r.permissions & 1) != 0 LIMIT 1),
            (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0 LIMIT 1),
            0
        ) != 1
    );

DROP VIEW IF EXISTS inaccessible_thread_read;
CREATE VIEW inaccessible_thread_read AS
SELECT DISTINCT s.member_id, s.channel_id
FROM history_thread_read AS s
JOIN channels AS c ON c.id = s.channel_id
LEFT JOIN dm_channels AS d ON d.channel_id = c.id
WHERE NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = s.member_id AND m.removed_at IS NULL)
    OR (d.channel_id IS NOT NULL AND s.member_id NOT IN (d.member_a, d.member_b))
    OR (
        d.channel_id IS NULL
        AND NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = s.member_id AND m.rank = 'owner')
        AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
        AND NOT EXISTS (
            SELECT 1 FROM member_roles AS mr JOIN roles AS r ON r.id = mr.role_id
            WHERE mr.member_id = s.member_id AND (r.permissions & 32768) != 0
        )
        AND COALESCE(
            (SELECT CASE WHEN (co.allow_bits & 1) != 0 THEN 1 WHEN (co.deny_bits & 1) != 0 THEN 0 END
             FROM channel_overrides AS co
             WHERE co.channel_id = s.channel_id AND co.target_type = 'member' AND co.target_id = s.member_id),
            (SELECT CASE WHEN MAX(CASE WHEN (co.allow_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 1
                         WHEN MAX(CASE WHEN (co.deny_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 0 END
             FROM channel_overrides AS co
             JOIN member_roles AS mr ON mr.role_id = co.target_id
             WHERE co.channel_id = s.channel_id AND co.target_type = 'role' AND mr.member_id = s.member_id),
            (SELECT CASE WHEN (co.allow_bits & 1) != 0 THEN 1 WHEN (co.deny_bits & 1) != 0 THEN 0 END
             FROM channel_overrides AS co
             JOIN roles AS r ON r.id = co.target_id
             WHERE co.channel_id = s.channel_id AND co.target_type = 'role' AND r.is_everyone = 1),
            (SELECT CASE WHEN (so.allow_bits & 1) != 0 THEN 1 WHEN (so.deny_bits & 1) != 0 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'member' AND so.target_id = s.member_id),
            (SELECT CASE WHEN MAX(CASE WHEN (so.allow_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 1
                         WHEN MAX(CASE WHEN (so.deny_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             JOIN member_roles AS mr ON mr.role_id = so.target_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'role' AND mr.member_id = s.member_id),
            (SELECT CASE WHEN (so.allow_bits & 1) != 0 THEN 1 WHEN (so.deny_bits & 1) != 0 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             JOIN roles AS r ON r.id = so.target_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'role' AND r.is_everyone = 1),
            (SELECT 1 FROM member_roles AS mr JOIN roles AS r ON r.id = mr.role_id
             WHERE mr.member_id = s.member_id AND (r.permissions & 1) != 0 LIMIT 1),
            (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0 LIMIT 1),
            0
        ) != 1
    );

-- Thread scan floors (history_thread_scan) go with the thread markers: a
-- floor left behind would treat threads as read whose markers were dropped.
DROP VIEW IF EXISTS inaccessible_thread_scan;
CREATE VIEW inaccessible_thread_scan AS
SELECT s.member_id, s.channel_id
FROM history_thread_scan AS s
JOIN channels AS c ON c.id = s.channel_id
LEFT JOIN dm_channels AS d ON d.channel_id = c.id
WHERE NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = s.member_id AND m.removed_at IS NULL)
    OR (d.channel_id IS NOT NULL AND s.member_id NOT IN (d.member_a, d.member_b))
    OR (
        d.channel_id IS NULL
        AND NOT EXISTS (SELECT 1 FROM members AS m WHERE m.id = s.member_id AND m.rank = 'owner')
        AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
        AND NOT EXISTS (
            SELECT 1 FROM member_roles AS mr JOIN roles AS r ON r.id = mr.role_id
            WHERE mr.member_id = s.member_id AND (r.permissions & 32768) != 0
        )
        AND COALESCE(
            (SELECT CASE WHEN (co.allow_bits & 1) != 0 THEN 1 WHEN (co.deny_bits & 1) != 0 THEN 0 END
             FROM channel_overrides AS co
             WHERE co.channel_id = s.channel_id AND co.target_type = 'member' AND co.target_id = s.member_id),
            (SELECT CASE WHEN MAX(CASE WHEN (co.allow_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 1
                         WHEN MAX(CASE WHEN (co.deny_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 0 END
             FROM channel_overrides AS co
             JOIN member_roles AS mr ON mr.role_id = co.target_id
             WHERE co.channel_id = s.channel_id AND co.target_type = 'role' AND mr.member_id = s.member_id),
            (SELECT CASE WHEN (co.allow_bits & 1) != 0 THEN 1 WHEN (co.deny_bits & 1) != 0 THEN 0 END
             FROM channel_overrides AS co
             JOIN roles AS r ON r.id = co.target_id
             WHERE co.channel_id = s.channel_id AND co.target_type = 'role' AND r.is_everyone = 1),
            (SELECT CASE WHEN (so.allow_bits & 1) != 0 THEN 1 WHEN (so.deny_bits & 1) != 0 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'member' AND so.target_id = s.member_id),
            (SELECT CASE WHEN MAX(CASE WHEN (so.allow_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 1
                         WHEN MAX(CASE WHEN (so.deny_bits & 1) != 0 THEN 1 ELSE 0 END) = 1 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             JOIN member_roles AS mr ON mr.role_id = so.target_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'role' AND mr.member_id = s.member_id),
            (SELECT CASE WHEN (so.allow_bits & 1) != 0 THEN 1 WHEN (so.deny_bits & 1) != 0 THEN 0 END
             FROM channel_sections AS cs
             JOIN section_overrides AS so ON so.section_id = cs.section_id
             JOIN roles AS r ON r.id = so.target_id
             WHERE cs.channel_id = s.channel_id AND so.target_type = 'role' AND r.is_everyone = 1),
            (SELECT 1 FROM member_roles AS mr JOIN roles AS r ON r.id = mr.role_id
             WHERE mr.member_id = s.member_id AND (r.permissions & 1) != 0 LIMIT 1),
            (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0 LIMIT 1),
            0
        ) != 1
    );

DROP TRIGGER IF EXISTS drop_read_state_on_role_loss;
CREATE TRIGGER drop_read_state_on_role_loss AFTER DELETE ON member_roles
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id = OLD.member_id AND (
        EXISTS (SELECT 1 FROM inaccessible_read_state WHERE member_id = OLD.member_id)
        OR EXISTS (SELECT 1 FROM inaccessible_thread_read WHERE member_id = OLD.member_id)
    );
    DELETE FROM history_read_state WHERE member_id = OLD.member_id AND channel_id IN (
        SELECT channel_id FROM inaccessible_read_state WHERE member_id = OLD.member_id
    );
    DELETE FROM history_thread_scan WHERE member_id = OLD.member_id AND channel_id IN (
        SELECT channel_id FROM inaccessible_thread_scan WHERE member_id = OLD.member_id
    );
    DELETE FROM history_thread_read WHERE member_id = OLD.member_id AND channel_id IN (
        SELECT channel_id FROM inaccessible_thread_read WHERE member_id = OLD.member_id
    );
    DELETE FROM history_mentions WHERE member_id = OLD.member_id AND channel_id IN (
        SELECT channel_id FROM inaccessible_mentions WHERE member_id = OLD.member_id
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_role_gain;
CREATE TRIGGER drop_read_state_on_role_gain AFTER INSERT ON member_roles
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id = NEW.member_id AND (
        EXISTS (SELECT 1 FROM inaccessible_read_state WHERE member_id = NEW.member_id)
        OR EXISTS (SELECT 1 FROM inaccessible_thread_read WHERE member_id = NEW.member_id)
    );
    DELETE FROM history_read_state WHERE member_id = NEW.member_id AND channel_id IN (
        SELECT channel_id FROM inaccessible_read_state WHERE member_id = NEW.member_id
    );
    DELETE FROM history_thread_scan WHERE member_id = NEW.member_id AND channel_id IN (
        SELECT channel_id FROM inaccessible_thread_scan WHERE member_id = NEW.member_id
    );
    DELETE FROM history_thread_read WHERE member_id = NEW.member_id AND channel_id IN (
        SELECT channel_id FROM inaccessible_thread_read WHERE member_id = NEW.member_id
    );
    DELETE FROM history_mentions WHERE member_id = NEW.member_id AND channel_id IN (
        SELECT channel_id FROM inaccessible_mentions WHERE member_id = NEW.member_id
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_grant_loss;
CREATE TRIGGER drop_read_state_on_grant_loss AFTER DELETE ON channel_grants
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = OLD.channel_id
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_read_state WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_thread_scan WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_scan WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_thread_read WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_mentions WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_mentions WHERE channel_id = OLD.channel_id
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_channel_override_ins;
CREATE TRIGGER drop_read_state_on_channel_override_ins AFTER INSERT ON channel_overrides
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_read_state WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_thread_scan WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_scan WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_thread_read WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_mentions WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_mentions WHERE channel_id = NEW.channel_id
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_channel_override_upd;
CREATE TRIGGER drop_read_state_on_channel_override_upd AFTER UPDATE ON channel_overrides
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_read_state WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_thread_scan WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_scan WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_thread_read WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_mentions WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_mentions WHERE channel_id = NEW.channel_id
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_channel_override_del;
CREATE TRIGGER drop_read_state_on_channel_override_del AFTER DELETE ON channel_overrides
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = OLD.channel_id
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_read_state WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_thread_scan WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_scan WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_thread_read WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_mentions WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_mentions WHERE channel_id = OLD.channel_id
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_section_override_ins;
CREATE TRIGGER drop_read_state_on_section_override_ins AFTER INSERT ON section_overrides
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state
        UNION
        SELECT member_id FROM inaccessible_thread_read
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_read_state);
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_thread_scan);
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_thread_read);
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_mentions);
END;

DROP TRIGGER IF EXISTS drop_read_state_on_section_override_upd;
CREATE TRIGGER drop_read_state_on_section_override_upd AFTER UPDATE ON section_overrides
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state
        UNION
        SELECT member_id FROM inaccessible_thread_read
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_read_state);
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_thread_scan);
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_thread_read);
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_mentions);
END;

DROP TRIGGER IF EXISTS drop_read_state_on_section_override_del;
CREATE TRIGGER drop_read_state_on_section_override_del AFTER DELETE ON section_overrides
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state
        UNION
        SELECT member_id FROM inaccessible_thread_read
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_read_state);
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_thread_scan);
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_thread_read);
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_mentions);
END;

DROP TRIGGER IF EXISTS drop_read_state_on_role_perm_update;
CREATE TRIGGER drop_read_state_on_role_perm_update AFTER UPDATE OF permissions ON roles
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state
        UNION
        SELECT member_id FROM inaccessible_thread_read
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_read_state);
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_thread_scan);
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_thread_read);
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (SELECT member_id, channel_id FROM inaccessible_mentions);
END;

DROP TRIGGER IF EXISTS drop_read_state_on_channel_section_ins;
CREATE TRIGGER drop_read_state_on_channel_section_ins AFTER INSERT ON channel_sections
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_read_state WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_thread_scan WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_scan WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_thread_read WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_mentions WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_mentions WHERE channel_id = NEW.channel_id
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_channel_section_upd;
CREATE TRIGGER drop_read_state_on_channel_section_upd AFTER UPDATE ON channel_sections
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_read_state WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_thread_scan WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_scan WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_thread_read WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id
    );
    DELETE FROM history_mentions WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_mentions WHERE channel_id = NEW.channel_id
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_channel_section_del;
CREATE TRIGGER drop_read_state_on_channel_section_del AFTER DELETE ON channel_sections
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = OLD.channel_id
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_read_state WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_thread_scan WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_scan WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_thread_read WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = OLD.channel_id
    );
    DELETE FROM history_mentions WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_mentions WHERE channel_id = OLD.channel_id
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_removal;
CREATE TRIGGER drop_read_state_on_removal AFTER UPDATE OF removed_at ON members
WHEN OLD.removed_at IS NULL AND NEW.removed_at IS NOT NULL
BEGIN
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1 WHERE member_id = NEW.id;
    DELETE FROM history_read_state WHERE member_id = NEW.id;
    DELETE FROM history_thread_read WHERE member_id = NEW.id;
    DELETE FROM history_thread_scan WHERE member_id = NEW.id;
    DELETE FROM history_mentions WHERE member_id = NEW.id;
END;

-- Reconcile what earlier hosts left on startup.
UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
WHERE member_id IN (
    SELECT member_id FROM inaccessible_read_state
    UNION
    SELECT member_id FROM inaccessible_thread_read
);
DELETE FROM history_read_state WHERE (member_id, channel_id) IN (
    SELECT member_id, channel_id FROM inaccessible_read_state
);
DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (
    SELECT member_id, channel_id FROM inaccessible_thread_read
);
DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (
    SELECT member_id, channel_id FROM inaccessible_thread_scan
);
DELETE FROM history_mentions WHERE (member_id, channel_id) IN (
    SELECT member_id, channel_id FROM inaccessible_mentions
);
