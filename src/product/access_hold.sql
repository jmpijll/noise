-- An account command makes several edits in one transaction, and a row
-- trigger sees each one on its own: copying a section's overrides onto a
-- channel inserts the everyone deny before the role allow, deleting a role
-- drops its channel allow while its section deny still applies. A trigger
-- that judged access there would drop the rows of members who keep view at
-- the end of the command.
--
-- So accounts::execute holds the triggers for the length of a command: it
-- puts the one row in access_hold, the drop_read_state_* and
-- release_uploads_* triggers stand down while it is there, and the
-- defer_access_* triggers below note instead which members and channels
-- each edit could take view from (the same edits and the same scope as the
-- triggers they stand in for). Before the command commits, accounts::execute
-- empties access_hold and runs access_release.sql on what was noted: it
-- drops exactly the rows the command's final state no longer lets their
-- member view. Neither table holds a row outside a command's transaction.
--
-- access_pending: 0 stands for every member or every channel. It has no
-- key on purpose: the statement that fires a trigger can impose its own
-- conflict handling on the trigger's statements (under the upsert that
-- copies section overrides, OR IGNORE here still failed on a repeat), and a
-- repeated row costs release nothing.
DROP TABLE IF EXISTS access_hold;
CREATE TABLE access_hold(held INTEGER PRIMARY KEY CHECK (held = 1));
DROP TABLE IF EXISTS access_pending;
CREATE TABLE access_pending(member_id INTEGER NOT NULL, channel_id INTEGER NOT NULL);

-- The members an override row applies to, as access_override_targets in
-- read_state.sql, with the everyone role's as 0 (every member).
DROP VIEW IF EXISTS access_override_scope;
CREATE VIEW access_override_scope AS /* rc5_access_triggers_v3 */
SELECT 'role' AS target_type, mr.role_id AS target_id, mr.member_id AS member_id
FROM member_roles AS mr
UNION ALL
SELECT 'role', r.id, 0 FROM roles AS r WHERE r.is_everyone = 1
UNION ALL
SELECT 'member', m.id, m.id FROM members AS m;

DROP TRIGGER IF EXISTS defer_access_on_role_loss;
CREATE TRIGGER defer_access_on_role_loss AFTER DELETE ON member_roles
WHEN EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id) VALUES (OLD.member_id, 0);
END;

DROP TRIGGER IF EXISTS defer_access_on_role_gain;
CREATE TRIGGER defer_access_on_role_gain AFTER INSERT ON member_roles
WHEN EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id) VALUES (NEW.member_id, 0);
END;

DROP TRIGGER IF EXISTS defer_access_on_owner_loss;
CREATE TRIGGER defer_access_on_owner_loss AFTER UPDATE OF rank ON members
WHEN OLD.rank = 'owner' AND NEW.rank IS NOT 'owner' AND NEW.removed_at IS NULL
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id) VALUES (NEW.id, 0);
END;

DROP TRIGGER IF EXISTS defer_access_on_removal;
CREATE TRIGGER defer_access_on_removal AFTER UPDATE OF removed_at ON members
WHEN OLD.removed_at IS NULL AND NEW.removed_at IS NOT NULL
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id) VALUES (NEW.id, 0);
END;

DROP TRIGGER IF EXISTS defer_access_on_channel_override_ins;
CREATE TRIGGER defer_access_on_channel_override_ins AFTER INSERT ON channel_overrides
WHEN (NEW.deny_bits & 1) != 0 AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    SELECT member_id, NEW.channel_id FROM access_override_scope
    WHERE target_type = NEW.target_type AND target_id = NEW.target_id;
END;

DROP TRIGGER IF EXISTS defer_access_on_channel_override_upd;
CREATE TRIGGER defer_access_on_channel_override_upd AFTER UPDATE ON channel_overrides
WHEN OLD.channel_id = NEW.channel_id AND OLD.target_type = NEW.target_type
    AND OLD.target_id = NEW.target_id
    AND (((OLD.allow_bits & 1) != 0 AND (NEW.allow_bits & 1) = 0)
        OR ((OLD.deny_bits & 1) = 0 AND (NEW.deny_bits & 1) != 0))
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    SELECT member_id, NEW.channel_id FROM access_override_scope
    WHERE target_type = NEW.target_type AND target_id = NEW.target_id;
END;

DROP TRIGGER IF EXISTS defer_access_on_channel_override_rekey;
CREATE TRIGGER defer_access_on_channel_override_rekey AFTER UPDATE ON channel_overrides
WHEN (OLD.channel_id != NEW.channel_id OR OLD.target_type != NEW.target_type
        OR OLD.target_id != NEW.target_id)
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    VALUES (0, OLD.channel_id), (0, NEW.channel_id);
END;

DROP TRIGGER IF EXISTS defer_access_on_channel_override_del;
CREATE TRIGGER defer_access_on_channel_override_del AFTER DELETE ON channel_overrides
WHEN (OLD.allow_bits & 1) != 0 AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    SELECT member_id, OLD.channel_id FROM access_override_scope
    WHERE target_type = OLD.target_type AND target_id = OLD.target_id;
END;

DROP TRIGGER IF EXISTS defer_access_on_section_override_ins;
CREATE TRIGGER defer_access_on_section_override_ins AFTER INSERT ON section_overrides
WHEN (NEW.deny_bits & 1) != 0 AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    SELECT s.member_id, cs.channel_id FROM channel_sections AS cs, access_override_scope AS s
    WHERE cs.section_id = NEW.section_id AND s.target_type = NEW.target_type AND s.target_id = NEW.target_id;
END;

DROP TRIGGER IF EXISTS defer_access_on_section_override_upd;
CREATE TRIGGER defer_access_on_section_override_upd AFTER UPDATE ON section_overrides
WHEN OLD.section_id = NEW.section_id AND OLD.target_type = NEW.target_type
    AND OLD.target_id = NEW.target_id
    AND (((OLD.allow_bits & 1) != 0 AND (NEW.allow_bits & 1) = 0)
        OR ((OLD.deny_bits & 1) = 0 AND (NEW.deny_bits & 1) != 0))
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    SELECT s.member_id, cs.channel_id FROM channel_sections AS cs, access_override_scope AS s
    WHERE cs.section_id = NEW.section_id AND s.target_type = NEW.target_type AND s.target_id = NEW.target_id;
END;

DROP TRIGGER IF EXISTS defer_access_on_section_override_rekey;
CREATE TRIGGER defer_access_on_section_override_rekey AFTER UPDATE ON section_overrides
WHEN (OLD.section_id != NEW.section_id OR OLD.target_type != NEW.target_type
        OR OLD.target_id != NEW.target_id)
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    SELECT 0, channel_id FROM channel_sections WHERE section_id IN (OLD.section_id, NEW.section_id);
END;

DROP TRIGGER IF EXISTS defer_access_on_section_override_del;
CREATE TRIGGER defer_access_on_section_override_del AFTER DELETE ON section_overrides
WHEN (OLD.allow_bits & 1) != 0 AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    SELECT s.member_id, cs.channel_id FROM channel_sections AS cs, access_override_scope AS s
    WHERE cs.section_id = OLD.section_id AND s.target_type = OLD.target_type AND s.target_id = OLD.target_id;
END;

DROP TRIGGER IF EXISTS defer_access_on_role_perm_update;
CREATE TRIGGER defer_access_on_role_perm_update AFTER UPDATE OF permissions ON roles
WHEN OLD.is_everyone = 0 AND NEW.is_everyone = 0
    AND (OLD.permissions & ~NEW.permissions & 32769) != 0
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    SELECT mr.member_id, 0 FROM member_roles AS mr
    WHERE mr.role_id = NEW.id AND (
        ((OLD.permissions & ~NEW.permissions & 1) != 0
            AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 1) != 0)
            AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                            WHERE o.member_id = mr.member_id AND (r.permissions & 1) != 0))
        OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
            AND NOT EXISTS (SELECT 1 FROM roles AS r WHERE r.is_everyone = 1 AND (r.permissions & 32768) != 0)
            AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                            WHERE o.member_id = mr.member_id AND (r.permissions & 32768) != 0)));
END;

DROP TRIGGER IF EXISTS defer_access_on_everyone_perm_update;
CREATE TRIGGER defer_access_on_everyone_perm_update AFTER UPDATE OF permissions ON roles
WHEN (OLD.is_everyone = 1 OR NEW.is_everyone = 1)
    AND (OLD.permissions & ~NEW.permissions & 32769) != 0
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    SELECT m.id, 0 FROM members AS m
    WHERE ((OLD.permissions & ~NEW.permissions & 1) != 0
            AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                            WHERE o.member_id = m.id AND (r.permissions & 1) != 0))
        OR ((OLD.permissions & ~NEW.permissions & 32768) != 0
            AND NOT EXISTS (SELECT 1 FROM member_roles AS o JOIN roles AS r ON r.id = o.role_id
                            WHERE o.member_id = m.id AND (r.permissions & 32768) != 0));
END;

DROP TRIGGER IF EXISTS defer_access_on_channel_section_ins;
CREATE TRIGGER defer_access_on_channel_section_ins AFTER INSERT ON channel_sections
WHEN EXISTS (SELECT 1 FROM section_overrides WHERE section_id = NEW.section_id AND (deny_bits & 1) != 0)
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id) VALUES (0, NEW.channel_id);
END;

DROP TRIGGER IF EXISTS defer_access_on_channel_section_upd;
CREATE TRIGGER defer_access_on_channel_section_upd AFTER UPDATE ON channel_sections
WHEN (OLD.channel_id != NEW.channel_id OR OLD.section_id != NEW.section_id)
    AND (EXISTS (SELECT 1 FROM section_overrides WHERE section_id = OLD.section_id AND (allow_bits & 1) != 0)
        OR EXISTS (SELECT 1 FROM section_overrides WHERE section_id = NEW.section_id AND (deny_bits & 1) != 0))
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id)
    VALUES (0, OLD.channel_id), (0, NEW.channel_id);
END;

DROP TRIGGER IF EXISTS defer_access_on_channel_section_del;
CREATE TRIGGER defer_access_on_channel_section_del AFTER DELETE ON channel_sections
WHEN EXISTS (SELECT 1 FROM section_overrides WHERE section_id = OLD.section_id AND (allow_bits & 1) != 0)
    AND EXISTS (SELECT 1 FROM access_hold)
BEGIN /* rc5_access_triggers_v3 */
    INSERT INTO access_pending(member_id, channel_id) VALUES (0, OLD.channel_id);
END;
