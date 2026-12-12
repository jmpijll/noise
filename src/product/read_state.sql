-- Read markers, notification settings and recorded mentions are a member's
-- data about a channel (UX work package 4). They go when the member can no
-- longer view the channel under the rc.4 5-step permission model (or on
-- removal from the server). A DM is readable by its two members only.
-- Deleting a channel cascades on its own. Dropping rows moves the member's
-- read clock and its reset (history_read_clock), so the states the member
-- is sent afterwards are never older than the ones dropped.
--
-- rc.5: the triggers fire only when an edit can take view_channels (bit 0)
-- or administrator (bit 15) away, and look only at the members and channels
-- that edit can reach. They stand down while an account command holds them
-- (access_hold.sql): the command then drops what its final state takes, so
-- no trigger judges access on a state halfway through a command.
-- product::migrate recreates these objects, and reconciles the rows earlier
-- hosts left (access_reconcile.sql), only when the installed objects differ
-- from this version's.
DROP VIEW IF EXISTS inaccessible_read_state;
CREATE VIEW inaccessible_read_state AS /* rc5_access_triggers_v3 */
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
CREATE VIEW inaccessible_mentions AS /* rc5_access_triggers_v3 */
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
CREATE VIEW inaccessible_thread_read AS /* rc5_access_triggers_v3 */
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
CREATE VIEW inaccessible_thread_scan AS /* rc5_access_triggers_v3 */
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

-- The members an override row applies to: a role's holders (every member for
-- the built-in everyone role) or the one member it names. A trigger on an
-- override looks only at these members' rows.
DROP VIEW IF EXISTS access_override_targets;
CREATE VIEW access_override_targets AS /* rc5_access_triggers_v3 */
SELECT 'role' AS target_type, mr.role_id AS target_id, mr.member_id AS member_id
FROM member_roles AS mr
UNION ALL
SELECT 'role', r.id, m.id FROM roles AS r JOIN members AS m WHERE r.is_everyone = 1
UNION ALL
SELECT 'member', m.id, m.id FROM members AS m;

-- Legacy rc.4 / 1.x channel_grants triggers: grants are no longer written.
DROP TRIGGER IF EXISTS drop_read_state_on_grant_loss;

-- A member's own role set changed: gaining a role can bring a role deny,
-- losing one can take a role allow, view_channels or administrator away.
DROP TRIGGER IF EXISTS drop_read_state_on_role_loss;
CREATE TRIGGER drop_read_state_on_role_loss AFTER DELETE ON member_roles
WHEN NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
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
WHEN NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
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

-- The owner wins over every override; an owner who stops being one is
-- checked at once (earlier hosts left this to the next start). Removal has
-- its own trigger.
DROP TRIGGER IF EXISTS drop_read_state_on_owner_loss;
CREATE TRIGGER drop_read_state_on_owner_loss AFTER UPDATE OF rank ON members
WHEN (OLD.rank = 'owner' AND NEW.rank IS NOT 'owner' AND NEW.removed_at IS NULL)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id = NEW.id AND (
        EXISTS (SELECT 1 FROM inaccessible_read_state WHERE member_id = NEW.id)
        OR EXISTS (SELECT 1 FROM inaccessible_thread_read WHERE member_id = NEW.id)
    );
    DELETE FROM history_read_state WHERE member_id = NEW.id AND channel_id IN (
        SELECT channel_id FROM inaccessible_read_state WHERE member_id = NEW.id
    );
    DELETE FROM history_thread_scan WHERE member_id = NEW.id AND channel_id IN (
        SELECT channel_id FROM inaccessible_thread_scan WHERE member_id = NEW.id
    );
    DELETE FROM history_thread_read WHERE member_id = NEW.id AND channel_id IN (
        SELECT channel_id FROM inaccessible_thread_read WHERE member_id = NEW.id
    );
    DELETE FROM history_mentions WHERE member_id = NEW.id AND channel_id IN (
        SELECT channel_id FROM inaccessible_mentions WHERE member_id = NEW.id
    );
END;

-- Channel overrides. An override decides view_channels at its step: allow
-- wins over deny, so access can only drop when an allow bit goes or a deny
-- bit comes, and only for the override's target members on its channel.
DROP TRIGGER IF EXISTS drop_read_state_on_channel_override_ins;
CREATE TRIGGER drop_read_state_on_channel_override_ins AFTER INSERT ON channel_overrides
WHEN ((NEW.deny_bits & 1) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_read_state WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_thread_scan WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_scan WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_thread_read WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_mentions WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_mentions WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_channel_override_upd;
CREATE TRIGGER drop_read_state_on_channel_override_upd AFTER UPDATE ON channel_overrides
WHEN (OLD.channel_id = NEW.channel_id AND OLD.target_type = NEW.target_type
    AND OLD.target_id = NEW.target_id
    AND (((OLD.allow_bits & 1) != 0 AND (NEW.allow_bits & 1) = 0)
        OR ((OLD.deny_bits & 1) = 0 AND (NEW.deny_bits & 1) != 0)))
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_read_state WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_thread_scan WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_scan WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_thread_read WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_mentions WHERE channel_id = NEW.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_mentions WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
END;

-- An override moved to another channel or target (no host does this):
-- check both channels for everyone.
DROP TRIGGER IF EXISTS drop_read_state_on_channel_override_rekey;
CREATE TRIGGER drop_read_state_on_channel_override_rekey AFTER UPDATE ON channel_overrides
WHEN (OLD.channel_id != NEW.channel_id OR OLD.target_type != NEW.target_type
    OR OLD.target_id != NEW.target_id)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_read_state WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_scan WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_read WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_mentions WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_channel_override_del;
CREATE TRIGGER drop_read_state_on_channel_override_del AFTER DELETE ON channel_overrides
WHEN ((OLD.allow_bits & 1) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = OLD.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = OLD.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
    DELETE FROM history_read_state WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id = OLD.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
    DELETE FROM history_thread_scan WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_scan WHERE channel_id = OLD.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
    DELETE FROM history_thread_read WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id = OLD.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
    DELETE FROM history_mentions WHERE channel_id = OLD.channel_id AND member_id IN (
        SELECT member_id FROM inaccessible_mentions WHERE channel_id = OLD.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
END;

-- Section overrides: the same rule, on the channels inside the section.
DROP TRIGGER IF EXISTS drop_read_state_on_section_override_ins;
CREATE TRIGGER drop_read_state_on_section_override_ins AFTER INSERT ON section_overrides
WHEN ((NEW.deny_bits & 1) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
        UNION
        SELECT member_id FROM inaccessible_thread_read
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_read_state
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_scan
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_read
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_mentions
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_section_override_upd;
CREATE TRIGGER drop_read_state_on_section_override_upd AFTER UPDATE ON section_overrides
WHEN (OLD.section_id = NEW.section_id AND OLD.target_type = NEW.target_type
    AND OLD.target_id = NEW.target_id
    AND (((OLD.allow_bits & 1) != 0 AND (NEW.allow_bits & 1) = 0)
        OR ((OLD.deny_bits & 1) = 0 AND (NEW.deny_bits & 1) != 0)))
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
        UNION
        SELECT member_id FROM inaccessible_thread_read
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_read_state
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_scan
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_read
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_mentions
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_section_override_rekey;
CREATE TRIGGER drop_read_state_on_section_override_rekey AFTER UPDATE ON section_overrides
WHEN (OLD.section_id != NEW.section_id OR OLD.target_type != NEW.target_type
    OR OLD.target_id != NEW.target_id)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id IN (
            SELECT channel_id FROM channel_sections WHERE section_id IN (OLD.section_id, NEW.section_id))
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id IN (
            SELECT channel_id FROM channel_sections WHERE section_id IN (OLD.section_id, NEW.section_id))
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_read_state WHERE channel_id IN (
            SELECT channel_id FROM channel_sections WHERE section_id IN (OLD.section_id, NEW.section_id))
    );
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_scan WHERE channel_id IN (
            SELECT channel_id FROM channel_sections WHERE section_id IN (OLD.section_id, NEW.section_id))
    );
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_read WHERE channel_id IN (
            SELECT channel_id FROM channel_sections WHERE section_id IN (OLD.section_id, NEW.section_id))
    );
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_mentions WHERE channel_id IN (
            SELECT channel_id FROM channel_sections WHERE section_id IN (OLD.section_id, NEW.section_id))
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_section_override_del;
CREATE TRIGGER drop_read_state_on_section_override_del AFTER DELETE ON section_overrides
WHEN ((OLD.allow_bits & 1) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = OLD.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
        UNION
        SELECT member_id FROM inaccessible_thread_read
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = OLD.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_read_state
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = OLD.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_scan
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = OLD.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_read
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = OLD.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_mentions
        WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = OLD.section_id)
          AND member_id IN (SELECT member_id FROM access_override_targets
                            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
END;

-- A role's permissions: only losing view_channels or administrator (32769)
-- can take access, and only from the role's holders.
-- A role's permissions only reach channels through each holder's combined
-- base: losing view_channels (1) or administrator (32768) can only take
-- access from holders that no other role of theirs, nor everyone, still
-- grants that bit (the edited role already carries its new bits here).
DROP TRIGGER IF EXISTS drop_read_state_on_role_perm_update;
CREATE TRIGGER drop_read_state_on_role_perm_update AFTER UPDATE OF permissions ON roles
WHEN (OLD.is_everyone = 0 AND NEW.is_everyone = 0
    AND (OLD.permissions & ~NEW.permissions & 32769) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE member_id IN (
            SELECT mr.member_id FROM member_roles AS mr
            WHERE mr.role_id = NEW.id AND (
                ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 32768) != 0))))
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE member_id IN (
            SELECT mr.member_id FROM member_roles AS mr
            WHERE mr.role_id = NEW.id AND (
                ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 32768) != 0))))
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_read_state WHERE member_id IN (
            SELECT mr.member_id FROM member_roles AS mr
            WHERE mr.role_id = NEW.id AND (
                ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 32768) != 0))))
    );
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_scan WHERE member_id IN (
            SELECT mr.member_id FROM member_roles AS mr
            WHERE mr.role_id = NEW.id AND (
                ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 32768) != 0))))
    );
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_read WHERE member_id IN (
            SELECT mr.member_id FROM member_roles AS mr
            WHERE mr.role_id = NEW.id AND (
                ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 32768) != 0))))
    );
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_mentions WHERE member_id IN (
            SELECT mr.member_id FROM member_roles AS mr
            WHERE mr.role_id = NEW.id AND (
                ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = mr.member_id AND (r.permissions & 32768) != 0))))
    );
END;

-- The everyone role reaches every member that no role of theirs gives the
-- lost bit.
DROP TRIGGER IF EXISTS drop_read_state_on_everyone_perm_update;
CREATE TRIGGER drop_read_state_on_everyone_perm_update AFTER UPDATE OF permissions ON roles
WHEN ((OLD.is_everyone = 1 OR NEW.is_everyone = 1)
    AND (OLD.permissions & ~NEW.permissions & 32769) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE member_id IN (
            SELECT m.id FROM members AS m
            WHERE ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 32768) != 0)))
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE member_id IN (
            SELECT m.id FROM members AS m
            WHERE ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 32768) != 0)))
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_read_state WHERE member_id IN (
            SELECT m.id FROM members AS m
            WHERE ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 32768) != 0)))
    );
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_scan WHERE member_id IN (
            SELECT m.id FROM members AS m
            WHERE ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 32768) != 0)))
    );
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_read WHERE member_id IN (
            SELECT m.id FROM members AS m
            WHERE ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 32768) != 0)))
    );
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_mentions WHERE member_id IN (
            SELECT m.id FROM members AS m
            WHERE ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 32768) != 0)))
    );
END;

-- A channel entering, leaving or changing section swaps the section step of
-- its permissions. That can only take access when the section it leaves has
-- a view_channels allow or the section it enters has a view_channels deny.
DROP TRIGGER IF EXISTS drop_read_state_on_channel_section_ins;
CREATE TRIGGER drop_read_state_on_channel_section_ins AFTER INSERT ON channel_sections
WHEN (EXISTS (SELECT 1 FROM section_overrides WHERE section_id = NEW.section_id AND (deny_bits & 1) != 0))
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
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
WHEN ((OLD.channel_id != NEW.channel_id OR OLD.section_id != NEW.section_id)
    AND (EXISTS (SELECT 1 FROM section_overrides WHERE section_id = OLD.section_id AND (allow_bits & 1) != 0)
        OR EXISTS (SELECT 1 FROM section_overrides WHERE section_id = NEW.section_id AND (deny_bits & 1) != 0)))
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1
    WHERE member_id IN (
        SELECT member_id FROM inaccessible_read_state WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
        UNION
        SELECT member_id FROM inaccessible_thread_read WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
    DELETE FROM history_read_state WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_read_state WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
    DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_scan WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
    DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_thread_read WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
    DELETE FROM history_mentions WHERE (member_id, channel_id) IN (
        SELECT member_id, channel_id FROM inaccessible_mentions WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
END;

DROP TRIGGER IF EXISTS drop_read_state_on_channel_section_del;
CREATE TRIGGER drop_read_state_on_channel_section_del AFTER DELETE ON channel_sections
WHEN (EXISTS (SELECT 1 FROM section_overrides WHERE section_id = OLD.section_id AND (allow_bits & 1) != 0))
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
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
WHEN (OLD.removed_at IS NULL AND NEW.removed_at IS NOT NULL)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1 WHERE member_id = NEW.id;
    DELETE FROM history_read_state WHERE member_id = NEW.id;
    DELETE FROM history_thread_read WHERE member_id = NEW.id;
    DELETE FROM history_thread_scan WHERE member_id = NEW.id;
    DELETE FROM history_mentions WHERE member_id = NEW.id;
END;

-- Indexes for the channel-scoped lookups above (history_read_state and
-- history_thread_read have theirs in history.rs).
CREATE INDEX IF NOT EXISTS idx_history_mentions_channel_member
    ON history_mentions (channel_id, member_id);
CREATE INDEX IF NOT EXISTS idx_history_thread_scan_channel
    ON history_thread_scan (channel_id);
