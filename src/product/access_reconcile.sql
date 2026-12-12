-- Reconcile what earlier hosts (or a host without these triggers) left:
-- staged uploads, read markers, thread markers and mentions of channels the
-- member can no longer view. product::migrate runs this once, together with
-- read_state.sql and upload_access.sql, when their tagged objects are not all
-- in place; the triggers keep it true from then on. Cascading chunk deletion
-- and the history_usage triggers share this transaction.
DELETE FROM history_uploads WHERE id IN (SELECT id FROM inaccessible_staged_uploads);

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
