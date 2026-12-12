-- Ends an account command's hold on the access triggers (access_hold.sql):
-- drops the staged uploads, read markers, thread markers, scan floors and
-- mentions that the command's final state no longer lets their member view,
-- among the members and channels its edits noted in access_pending, and
-- moves the read clock of each member who lost rows, once. Runs in the
-- command's transaction, after access_hold is emptied.
DELETE FROM history_uploads WHERE id IN (
    SELECT id FROM inaccessible_staged_uploads
    WHERE member_id IN (SELECT member_id FROM access_pending WHERE channel_id = 0)
    UNION
    SELECT id FROM inaccessible_staged_uploads
    WHERE channel_id IN (SELECT channel_id FROM access_pending WHERE member_id = 0)
    UNION
    SELECT u.id FROM access_pending AS p
    JOIN inaccessible_staged_uploads AS u ON u.member_id = p.member_id AND u.channel_id = p.channel_id
);

UPDATE history_read_clock SET clock = clock + 1, reset = clock + 1 WHERE member_id IN (
    SELECT member_id FROM inaccessible_read_state
    WHERE member_id IN (SELECT member_id FROM access_pending WHERE channel_id = 0)
    UNION
    SELECT member_id FROM inaccessible_read_state
    WHERE channel_id IN (SELECT channel_id FROM access_pending WHERE member_id = 0)
    UNION
    SELECT s.member_id FROM access_pending AS p
    JOIN inaccessible_read_state AS s ON s.member_id = p.member_id AND s.channel_id = p.channel_id
    UNION
    SELECT member_id FROM inaccessible_thread_read
    WHERE member_id IN (SELECT member_id FROM access_pending WHERE channel_id = 0)
    UNION
    SELECT member_id FROM inaccessible_thread_read
    WHERE channel_id IN (SELECT channel_id FROM access_pending WHERE member_id = 0)
    UNION
    SELECT s.member_id FROM access_pending AS p
    JOIN inaccessible_thread_read AS s ON s.member_id = p.member_id AND s.channel_id = p.channel_id
);

DELETE FROM history_read_state WHERE (member_id, channel_id) IN (
    SELECT member_id, channel_id FROM inaccessible_read_state
    WHERE member_id IN (SELECT member_id FROM access_pending WHERE channel_id = 0)
    UNION
    SELECT member_id, channel_id FROM inaccessible_read_state
    WHERE channel_id IN (SELECT channel_id FROM access_pending WHERE member_id = 0)
    UNION
    SELECT s.member_id, s.channel_id FROM access_pending AS p
    JOIN inaccessible_read_state AS s ON s.member_id = p.member_id AND s.channel_id = p.channel_id
);

DELETE FROM history_thread_scan WHERE (member_id, channel_id) IN (
    SELECT member_id, channel_id FROM inaccessible_thread_scan
    WHERE member_id IN (SELECT member_id FROM access_pending WHERE channel_id = 0)
    UNION
    SELECT member_id, channel_id FROM inaccessible_thread_scan
    WHERE channel_id IN (SELECT channel_id FROM access_pending WHERE member_id = 0)
    UNION
    SELECT s.member_id, s.channel_id FROM access_pending AS p
    JOIN inaccessible_thread_scan AS s ON s.member_id = p.member_id AND s.channel_id = p.channel_id
);

DELETE FROM history_thread_read WHERE (member_id, channel_id) IN (
    SELECT member_id, channel_id FROM inaccessible_thread_read
    WHERE member_id IN (SELECT member_id FROM access_pending WHERE channel_id = 0)
    UNION
    SELECT member_id, channel_id FROM inaccessible_thread_read
    WHERE channel_id IN (SELECT channel_id FROM access_pending WHERE member_id = 0)
    UNION
    SELECT s.member_id, s.channel_id FROM access_pending AS p
    JOIN inaccessible_thread_read AS s ON s.member_id = p.member_id AND s.channel_id = p.channel_id
);

DELETE FROM history_mentions WHERE (member_id, channel_id) IN (
    SELECT member_id, channel_id FROM inaccessible_mentions
    WHERE member_id IN (SELECT member_id FROM access_pending WHERE channel_id = 0)
    UNION
    SELECT member_id, channel_id FROM inaccessible_mentions
    WHERE channel_id IN (SELECT channel_id FROM access_pending WHERE member_id = 0)
    UNION
    SELECT s.member_id, s.channel_id FROM access_pending AS p
    JOIN inaccessible_mentions AS s ON s.member_id = p.member_id AND s.channel_id = p.channel_id
);

DELETE FROM access_pending;
