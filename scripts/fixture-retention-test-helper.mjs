import { DatabaseSync } from 'node:sqlite';
import { join } from 'node:path';
import { execFileSync } from 'node:child_process';

// Age just these rows in the disposable host, then let its real retention
// transaction run. No client sync through the fixture announces the change.
export async function expireFixtureRows(h, c, seqs) {
  const storage = (seconds) => execFileSync(h.binary, ['admin', h.state], {
    input: JSON.stringify({ op: 'set_storage', retention_secs: seconds }), windowsHide: true,
  });
  const db = new DatabaseSync(join(h.state, 'noise.sqlite3'));
  try {
    db.prepare('UPDATE history_messages SET created_at_ms=1 WHERE channel_id=? AND seq IN (SELECT value FROM json_each(?))').run(c, JSON.stringify(seqs));
    storage(86400);
    await h.api('jamie', 'history', { op: 'sync', channel_id: c, after_seq: 0, limit: 1 });
  } finally { storage(null); db.close(); }
}
