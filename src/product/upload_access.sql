-- Staged bytes are a reservation by a member in a particular text channel.
-- Committed attachments remain part of the channel's retained history. A DM
-- is private with no grants: its two members can read it, nobody else.
-- Server channels follow the rc.4 5-step permission resolution for view_channels (bit 0)
-- with owner and administrator (bit 15 = 32768) winning over everything.
-- rc.5: like read_state.sql, the triggers fire only when an edit can take
-- view_channels or administrator away, on the members and channels it can
-- reach (access_override_targets is in read_state.sql, which runs first),
-- and stand down while an account command holds them (access_hold.sql).
-- Startup reconciliation lives in access_reconcile.sql.
DROP VIEW IF EXISTS inaccessible_staged_uploads;
CREATE VIEW inaccessible_staged_uploads AS /* rc5_access_triggers_v3 */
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

-- Legacy rc.4 / 1.x channel_grants trigger: grants are no longer written.
DROP TRIGGER IF EXISTS release_uploads_on_grant_loss;

DROP TRIGGER IF EXISTS release_uploads_on_role_loss;
CREATE TRIGGER release_uploads_on_role_loss AFTER DELETE ON member_roles
WHEN NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE member_id = OLD.member_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_role_gain;
CREATE TRIGGER release_uploads_on_role_gain AFTER INSERT ON member_roles
WHEN NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE member_id = NEW.member_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_owner_loss;
CREATE TRIGGER release_uploads_on_owner_loss AFTER UPDATE OF rank ON members
WHEN (OLD.rank = 'owner' AND NEW.rank IS NOT 'owner' AND NEW.removed_at IS NULL)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE member_id = NEW.id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_override_ins;
CREATE TRIGGER release_uploads_on_channel_override_ins AFTER INSERT ON channel_overrides
WHEN ((NEW.deny_bits & 1) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_override_upd;
CREATE TRIGGER release_uploads_on_channel_override_upd AFTER UPDATE ON channel_overrides
WHEN (OLD.channel_id = NEW.channel_id AND OLD.target_type = NEW.target_type
    AND OLD.target_id = NEW.target_id
    AND (((OLD.allow_bits & 1) != 0 AND (NEW.allow_bits & 1) = 0)
        OR ((OLD.deny_bits & 1) = 0 AND (NEW.deny_bits & 1) != 0)))
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = NEW.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_override_rekey;
CREATE TRIGGER release_uploads_on_channel_override_rekey AFTER UPDATE ON channel_overrides
WHEN (OLD.channel_id != NEW.channel_id OR OLD.target_type != NEW.target_type
    OR OLD.target_id != NEW.target_id)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_override_del;
CREATE TRIGGER release_uploads_on_channel_override_del AFTER DELETE ON channel_overrides
WHEN ((OLD.allow_bits & 1) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = OLD.channel_id AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_section_override_ins;
CREATE TRIGGER release_uploads_on_section_override_ins AFTER INSERT ON section_overrides
WHEN ((NEW.deny_bits & 1) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_section_override_upd;
CREATE TRIGGER release_uploads_on_section_override_upd AFTER UPDATE ON section_overrides
WHEN (OLD.section_id = NEW.section_id AND OLD.target_type = NEW.target_type
    AND OLD.target_id = NEW.target_id
    AND (((OLD.allow_bits & 1) != 0 AND (NEW.allow_bits & 1) = 0)
        OR ((OLD.deny_bits & 1) = 0 AND (NEW.deny_bits & 1) != 0)))
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = NEW.section_id)
          AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = NEW.target_type AND target_id = NEW.target_id)
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_section_override_rekey;
CREATE TRIGGER release_uploads_on_section_override_rekey AFTER UPDATE ON section_overrides
WHEN (OLD.section_id != NEW.section_id OR OLD.target_type != NEW.target_type
    OR OLD.target_id != NEW.target_id)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id IN (
            SELECT channel_id FROM channel_sections WHERE section_id IN (OLD.section_id, NEW.section_id))
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_section_override_del;
CREATE TRIGGER release_uploads_on_section_override_del AFTER DELETE ON section_overrides
WHEN ((OLD.allow_bits & 1) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id IN (SELECT channel_id FROM channel_sections WHERE section_id = OLD.section_id)
          AND member_id IN (
            SELECT member_id FROM access_override_targets
            WHERE target_type = OLD.target_type AND target_id = OLD.target_id)
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_role_perm_update;
CREATE TRIGGER release_uploads_on_role_perm_update AFTER UPDATE OF permissions ON roles
WHEN (OLD.is_everyone = 0 AND NEW.is_everyone = 0
    AND (OLD.permissions & ~NEW.permissions & 32769) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE member_id IN (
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

DROP TRIGGER IF EXISTS release_uploads_on_everyone_perm_update;
CREATE TRIGGER release_uploads_on_everyone_perm_update AFTER UPDATE OF permissions ON roles
WHEN ((OLD.is_everyone = 1 OR NEW.is_everyone = 1)
    AND (OLD.permissions & ~NEW.permissions & 32769) != 0)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE member_id IN (
            SELECT m.id FROM members AS m
            WHERE ((OLD.permissions & ~NEW.permissions & 1) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 1) != 0))
                OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
                    AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                                    WHERE o.member_id = m.id AND (r.permissions & 32768) != 0)))
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_section_ins;
CREATE TRIGGER release_uploads_on_channel_section_ins AFTER INSERT ON channel_sections
WHEN (EXISTS (SELECT 1 FROM section_overrides WHERE section_id = NEW.section_id AND (deny_bits & 1) != 0))
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = NEW.channel_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_section_upd;
CREATE TRIGGER release_uploads_on_channel_section_upd AFTER UPDATE ON channel_sections
WHEN ((OLD.channel_id != NEW.channel_id OR OLD.section_id != NEW.section_id)
    AND (EXISTS (SELECT 1 FROM section_overrides WHERE section_id = OLD.section_id AND (allow_bits & 1) != 0)
        OR EXISTS (SELECT 1 FROM section_overrides WHERE section_id = NEW.section_id AND (deny_bits & 1) != 0)))
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id IN (OLD.channel_id, NEW.channel_id)
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_channel_section_del;
CREATE TRIGGER release_uploads_on_channel_section_del AFTER DELETE ON channel_sections
WHEN (EXISTS (SELECT 1 FROM section_overrides WHERE section_id = OLD.section_id AND (allow_bits & 1) != 0))
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE id IN (
        SELECT id FROM inaccessible_staged_uploads WHERE channel_id = OLD.channel_id
    );
END;

DROP TRIGGER IF EXISTS release_uploads_on_removal;
CREATE TRIGGER release_uploads_on_removal AFTER UPDATE OF removed_at ON members
WHEN (OLD.removed_at IS NULL AND NEW.removed_at IS NOT NULL)
    AND NOT EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    DELETE FROM history_uploads WHERE member_id = NEW.id AND state = 'staging';
END;
