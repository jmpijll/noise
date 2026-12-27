//! Installed web app notifications. The message and call writers do only a
//! nonblocking offer of a committed identifier. Everything else is best effort.
use super::*;
use rusqlite::{OptionalExtension, params};
use tokio::sync::mpsc;

mod crypto;
mod delivery;
mod receipts;
#[cfg(test)]
mod tests;
mod transport;

pub(super) use delivery::run;

pub(super) fn schema(db: &Db) -> Result<()> {
    // All session revocations (including guest removal, sign-out, expiry
    // sweeps and the account cap) cascade. Password change deliberately
    // retains the current session, so clear that device in the same commit.
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS push_subscriptions(
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            token_hash BLOB NOT NULL REFERENCES sessions(token_hash) ON DELETE CASCADE,
            binding TEXT NOT NULL UNIQUE,
            endpoint TEXT NOT NULL UNIQUE,
            p256dh BLOB NOT NULL CHECK(length(p256dh)=65),
            auth BLOB NOT NULL CHECK(length(auth)=16),
            vapid TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS push_session ON push_subscriptions(token_hash);
         CREATE TABLE IF NOT EXISTS push_consents(
            binding TEXT PRIMARY KEY NOT NULL,
            token_hash BLOB NOT NULL REFERENCES sessions(token_hash) ON DELETE CASCADE
         );
         CREATE INDEX IF NOT EXISTS push_consent_session ON push_consents(token_hash);
         INSERT OR IGNORE INTO push_consents SELECT binding,token_hash FROM push_subscriptions;
         CREATE TRIGGER IF NOT EXISTS push_consent_added AFTER INSERT ON push_subscriptions
         BEGIN
            INSERT INTO push_consents VALUES(NEW.binding,NEW.token_hash);
         END;
         CREATE TRIGGER IF NOT EXISTS push_consent_removed AFTER DELETE ON push_consents
         BEGIN
            DELETE FROM push_subscriptions WHERE binding=OLD.binding;
         END;
         CREATE TRIGGER IF NOT EXISTS push_password_consent AFTER UPDATE OF password_hash ON accounts
         BEGIN
            DELETE FROM push_consents WHERE token_hash IN
                (SELECT token_hash FROM sessions WHERE member_id=NEW.member_id);
         END;
         ",
    )?;
    Ok(())
}

pub(super) struct Service {
    identity: crypto::Identity,
    queue: mpsc::Sender<Job>,
    active: Mutex<HashMap<Vec<u8>, HashMap<String, Instant>>>,
    receipts: Mutex<receipts::Book>,
    http: transport::Transport,
}

#[derive(Clone, Copy)]
pub(super) enum Job {
    Message(i64),
    Invite(u64),
}

const QUEUE_SIZE: usize = 128;
const ACTIVE: Duration = Duration::from_secs(30);

pub(super) fn start(
    dir: &Path,
    origins: &[String],
    _hooks: &PresenceHooks,
) -> (Option<Arc<Service>>, Option<mpsc::Receiver<Job>>) {
    let Some(origin) = transport::contact(origins) else {
        return (None, None);
    };
    let Ok(identity) = crypto::Identity::load(dir, origin) else {
        eprintln!("Phone notifications unavailable. Check the server’s push identity.");
        return (None, None);
    };
    let (queue, receiver) = mpsc::channel(QUEUE_SIZE);
    let service = Service {
        identity,
        queue,
        active: Mutex::default(),
        receipts: Mutex::default(),
        http: transport::Transport {
            #[cfg(test)]
            local: _hooks.push_relay.clone(),
        },
    };
    (Some(Arc::new(service)), Some(receiver))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl Service {
    pub(super) fn message(&self, value: &Value) {
        if value["deduplicated"] == false
            && let Some(id) = value["message"]["message_id"].as_i64()
        {
            let _ = self.queue.try_send(Job::Message(id));
        }
    }

    pub(super) fn invite(&self, id: u64) {
        let _ = self.queue.try_send(Job::Invite(id));
    }

    // Only explicit focused interaction reports count. Neither a long
    // poll nor a presence heartbeat refreshes this short in-memory lease.
    fn activity(&self, hash: Vec<u8>, page: String, focused: bool, now: Instant) {
        let mut active = self.active.lock().unwrap();
        active.retain(|_, pages| {
            pages.retain(|_, until| *until > now);
            !pages.is_empty()
        });
        if !focused {
            if let Some(pages) = active.get_mut(&hash) {
                pages.remove(&page);
            }
        } else if active.len() < 4096 || active.contains_key(&hash) {
            let pages = active.entry(hash).or_default();
            if pages.len() < 16 || pages.contains_key(&page) {
                pages.insert(page, now + ACTIVE);
            }
        }
    }

    fn active(&self, db: &Db, member: i64, now: Instant) -> Result<bool> {
        let mut stmt = db.prepare_cached(
            "SELECT s.token_hash FROM sessions s LEFT JOIN session_expiries e USING(token_hash)
             WHERE s.member_id=?1 AND (e.expires_at IS NULL OR e.expires_at>unixepoch())",
        )?;
        let mut rows = stmt.query([member])?;
        while let Some(row) = rows.next()? {
            let hash = row.get_ref(0)?.as_blob()?;
            if self
                .active
                .lock()
                .unwrap()
                .get(hash)
                .is_some_and(|pages| pages.values().any(|until| *until > now))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Command {
    State {
        binding: Option<String>,
    },
    Subscribe {
        endpoint: String,
        p256dh: String,
        auth: String,
        public_key: String,
        previous: Option<String>,
        enrollment: Option<String>,
    },
    Unsubscribe {
        binding: Option<String>,
    },
    Activity {
        page: String,
        active: bool,
    },
    // A worker authenticates only the event and installation, never a login.
    Check {
        binding: String,
        receipt: String,
    },
}

pub(super) async fn request(
    product: &Arc<Product>,
    session: Option<String>,
    command: Command,
    web: bool,
) -> Result<Value> {
    if !web {
        return Err(forbidden());
    }
    let service = product.push.clone();
    if let Command::Check { binding, receipt } = command {
        let ticket = service.as_ref().and_then(|s| {
            s.receipts
                .lock()
                .unwrap()
                .lookup(&binding, &receipt, Instant::now())
        });
        let Some(ticket) = ticket else {
            return Ok(Value::Null);
        };
        return Ok(delivery::check(product, ticket, binding)
            .await
            .unwrap_or(Value::Null));
    }
    let session = session.ok_or(accounts::Denied::Unauthenticated)?;
    let write = matches!(
        command,
        Command::Subscribe { .. } | Command::Unsubscribe { .. }
    );
    let handle = move |db: &mut Db| {
        let tx = db.transaction_with_behavior(if write {
            rusqlite::TransactionBehavior::Immediate
        } else {
            rusqlite::TransactionBehavior::Deferred
        })?;
        let member = accounts::authenticate(&tx, &session)?;
        let hash = accounts::session_token_hash(&session);
        let value = match command {
            Command::Unsubscribe { binding } => {
                if let Some(binding) = binding {
                    remove(&tx, &hash, &binding)?;
                } else {
                    // Storage was lost. This authenticated login can still
                    // withdraw its own consent, including orphaned rows.
                    tx.execute("DELETE FROM push_consents WHERE token_hash=?1", [hash])?;
                }
                json!({"enabled":false})
            }
            Command::State { binding } => {
                let key = service.as_ref().map(|s| &s.identity.public);
                let stored: Option<Option<String>> = tx.query_row(
                        "SELECT p.vapid FROM push_consents c LEFT JOIN push_subscriptions p USING(binding,token_hash)
                         WHERE c.token_hash=?1 AND c.binding=?2",
                        params![hash, binding], |r| r.get(0),
                    ).optional()?;
                let consent = stored.is_some();
                let address = stored.flatten();
                json!({"public_key":key,"consent":consent,"registered":address.is_some(),
                       "current":address.is_some() && address.as_ref()==key})
            }
            Command::Activity { page, active } => {
                ensure!(
                    !page.is_empty() && page.len() <= 64,
                    accounts::Denied::InvalidInput("page")
                );
                if let Some(service) = service {
                    service.activity(hash, page, active, Instant::now());
                }
                json!({})
            }
            command @ Command::Subscribe { .. } => {
                let service = service.ok_or_else(forbidden)?;
                subscribe(&tx, member, &hash, &service.identity.public, command)?
            }
            Command::Check { .. } => unreachable!(),
        };
        tx.commit()?;
        Ok(value)
    };
    if write {
        product.with_write_db(handle).await
    } else {
        product.with_read_db(handle).await
    }
}

#[cfg(test)]
fn valid_binding(db: &Db, binding: &str, key: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM push_subscriptions p
         JOIN sessions s USING(token_hash) JOIN members m ON m.id=s.member_id
         LEFT JOIN session_expiries e USING(token_hash)
         WHERE p.binding=?1 AND p.vapid=?2 AND m.removed_at IS NULL
           AND (e.expires_at IS NULL OR e.expires_at>unixepoch())
           AND NOT EXISTS(SELECT 1 FROM bans WHERE member_id=m.id))",
        params![binding, key],
        |r| r.get(0),
    )?)
}

fn remove(db: &Db, hash: &[u8], binding: &str) -> Result<usize> {
    Ok(db.execute(
        "DELETE FROM push_consents WHERE token_hash=?1 AND binding=?2",
        params![hash, binding],
    )?)
}

fn subscribe(db: &Db, member: i64, hash: &[u8], key: &str, command: Command) -> Result<Value> {
    let Command::Subscribe {
        endpoint,
        p256dh,
        auth,
        public_key,
        previous,
        enrollment,
    } = command
    else {
        return Err(invalid_request());
    };
    let invalid = || accounts::Denied::InvalidInput("subscription");
    if transport::target(&endpoint).is_none() {
        return Err(accounts::Denied::InvalidInput("push_unsupported").into());
    }
    if public_key != key || p256dh.len() != 87 || auth.len() != 22 {
        return Err(invalid().into());
    }
    let ua = URL_SAFE_NO_PAD.decode(p256dh).map_err(|_| invalid())?;
    let secret = URL_SAFE_NO_PAD.decode(auth).map_err(|_| invalid())?;
    crypto::validate(&ua)?;
    // Explicit Enable can retry with the handle saved before its first
    // request. Automatic renewal must never recreate withdrawn consent.
    let binding = match (previous, enrollment) {
        (None, Some(id)) => {
            if id.len() != 43 || URL_SAFE_NO_PAD.decode(&id).is_err() {
                return Err(invalid().into());
            }
            remove(db, hash, &id)?;
            id
        }
        (Some(id), None) if remove(db, hash, &id)? == 1 => id,
        (None, None) => URL_SAFE_NO_PAD.encode(crypto::random::<32>()?),
        _ => return Err(accounts::Denied::Conflict("push_changed").into()),
    };
    db.execute(
        "DELETE FROM push_consents WHERE token_hash IN (
        SELECT s.token_hash FROM sessions s JOIN session_expiries e USING(token_hash)
        WHERE s.member_id=?1 AND e.expires_at<=unixepoch())",
        [member],
    )?;
    // A retry can only replace this session's own endpoint. Never take
    // over a subscription from another account or session.
    db.execute(
        "DELETE FROM push_consents WHERE token_hash=?1 AND binding IN
            (SELECT binding FROM push_subscriptions WHERE token_hash=?1 AND endpoint=?2)",
        params![hash, endpoint],
    )?;
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM sessions JOIN push_consents USING(token_hash) WHERE member_id=?1",
        [member],
        |r| r.get(0),
    )?;
    if count >= 8 {
        return Err(accounts::Denied::Conflict("push_limit").into());
    }
    if db.execute(
        "INSERT INTO push_subscriptions(token_hash,binding,endpoint,p256dh,auth,vapid)
         SELECT ?1,?2,?3,?4,?5,?6 WHERE NOT EXISTS(SELECT 1 FROM push_consents WHERE binding=?2)
         ON CONFLICT(endpoint) DO NOTHING",
        params![hash, binding, endpoint, ua, secret, key],
    )? != 1
    {
        return Err(accounts::Denied::Conflict("push_changed").into());
    }
    Ok(json!({"binding":binding}))
}
