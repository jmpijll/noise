use super::*;
use ring::hmac;
use transport::Provider;

const PER_PROVIDER: usize = 2;
const PAGE: usize = 256;
type Room = [usize; 4];
const COALESCE: Duration = Duration::from_millis(300);

#[derive(Clone, Copy)]
pub(super) struct Pending {
    pub id: i64,
    pub job: Job,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Topic {
    subscription: i64,
    channel: i64,
    invite: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Candidate {
    pub item: Pending,
    provider: Provider,
    topic: Topic,
    created: i64,
    deadline: i64,
}

// Resume by subscription ID. A full provider must not hold up the others
// in the same event. Each cursor advances only past admitted recipients.
#[derive(Clone, Copy)]
pub(super) struct Fanout {
    job: Job,
    after: [i64; 4],
}

impl From<Job> for Fanout {
    fn from(job: Job) -> Self {
        Self { job, after: [0; 4] }
    }
}

impl Fanout {
    fn resume(&self, room: Room) -> Option<i64> {
        self.after
            .into_iter()
            .zip(room)
            .filter_map(|(id, free)| (free > 0 && id < i64::MAX).then_some(id))
            .min()
    }
}

pub(super) fn batch(
    db: &Db,
    jobs: &mut VecDeque<Fanout>,
    mut room: Room,
) -> Result<Vec<Candidate>> {
    let mut pending = Vec::new();
    if !db.query_row("SELECT EXISTS(SELECT 1 FROM push_subscriptions)", [], |r| {
        r.get::<_, bool>(0)
    })? {
        jobs.clear();
        return Ok(pending);
    }
    let mut messages = db.prepare_cached(
        "WITH recipients(member_id) AS (
           SELECT member_id FROM history_mentions WHERE message_id=?1
           UNION ALL
           SELECT CASE m.author_id WHEN d.member_a THEN d.member_b ELSE d.member_a END
             FROM history_messages m JOIN dm_channels d USING(channel_id)
             WHERE m.id=?1 AND m.thread_root_seq IS NULL AND NOT EXISTS(
               SELECT 1 FROM history_mentions h WHERE h.message_id=m.id
                   AND h.member_id=CASE m.author_id WHEN d.member_a THEN d.member_b ELSE d.member_a END))
         SELECT p.id,m.channel_id,p.endpoint,m.created_at_ms,m.created_at_ms+180000 FROM recipients r
         JOIN sessions s ON s.member_id=r.member_id JOIN push_subscriptions p USING(token_hash)
         JOIN history_messages m ON m.id=?1
         WHERE m.kind IS NULL AND m.author_id<>r.member_id AND m.created_at_ms+180000>?2
           AND p.id>?3 ORDER BY p.id LIMIT ?4"
    )?;
    let mut invites = db.prepare_cached(
        "SELECT p.id,v.channel_id,p.endpoint,v.created_at_ms,v.expires_at_ms FROM voice_invites v
         JOIN sessions s ON s.member_id=v.target_id JOIN push_subscriptions p USING(token_hash)
         WHERE v.id=?1 AND v.expires_at_ms>?2 AND p.id>?3 ORDER BY p.id LIMIT ?4",
    )?;
    let mut left = PAGE;
    let now = now_ms();
    for _ in 0..jobs.len() {
        let mut page = jobs.pop_front().unwrap();
        let Some(after) = page.resume(room) else {
            jobs.push_back(page);
            continue;
        };
        let job = page.job;
        let mut rows = match job {
            Job::Message(id) => messages.query(params![id, now, after, left])?,
            Job::Invite(id) => invites.query(params![id, now, after, left])?,
        };
        let mut paused = [false; 4];
        let mut last = after;
        while let Some(row) = rows.next()? {
            left -= 1;
            let id = row.get(0)?;
            last = id;
            let Some(target) = transport::target(row.get_ref(2)?.as_str()?) else {
                continue;
            };
            let lane = target.provider as usize;
            if id <= page.after[lane] {
                continue;
            }
            if room[lane] == 0 {
                paused[lane] = true;
                continue;
            }
            room[lane] -= 1;
            page.after[lane] = id;
            pending.push(Candidate {
                item: Pending { id, job },
                topic: Topic {
                    subscription: id,
                    channel: row.get(1)?,
                    invite: matches!(job, Job::Invite(_)),
                },
                created: row.get(3)?,
                deadline: row.get(4)?,
                provider: target.provider,
            });
        }
        for (cursor, blocked) in page.after.iter_mut().zip(paused) {
            // A full lane may still need rows before this page's start.
            if !blocked && *cursor >= after {
                *cursor = if left == 0 {
                    last.max(*cursor)
                } else {
                    i64::MAX
                };
            }
        }
        if page.after != [i64::MAX; 4] {
            jobs.push_back(page);
        }
        if left == 0 {
            break;
        }
    }
    Ok(pending)
}

// Each company has its own budget. A blocked topic can accumulate newer
// candidates, but can never occupy a second transport slot. FIFO among
// ready topics, with one offer per provider on each scheduling pass.
#[derive(Default)]
struct Lane {
    waiting: VecDeque<Candidate>,
    running: BTreeSet<Topic>,
}

fn available(lanes: &BTreeMap<Provider, Lane>) -> Room {
    let mut room = [PAGE; 4];
    for (&provider, lane) in lanes {
        room[provider as usize] -= lane.waiting.len();
    }
    room
}

impl Lane {
    fn next(&mut self, now: i64) -> Option<(Topic, Vec<Candidate>)> {
        self.waiting.retain(|c| c.deadline > now);
        if self.running.len() >= PER_PROVIDER {
            return None;
        }
        let topic = self
            .waiting
            .iter()
            .find(|c| !self.running.contains(&c.topic))?
            .topic;
        let mut group = Vec::new();
        self.waiting.retain(|c| {
            if c.topic == topic {
                group.push(*c);
            }
            c.topic != topic
        });
        self.running.insert(topic);
        Some((topic, group))
    }
}

// Bypass the interactive queue. Leave at least four of the 8–16 readers
// free, yield briefly under load, then let a best-effort alert go.
async fn read_db<T: Send + 'static>(
    product: &Product,
    work: impl FnOnce(&mut Db) -> Result<T> + Send + 'static,
) -> Result<T> {
    for _ in 0..10 {
        ensure!(!product.requests.is_stopping(), "server stopping");
        if product.read_jobs.available_permits() > 4
            && let Ok(slot) = product.read_jobs.clone().try_acquire_owned()
            && product.read_jobs.available_permits() >= 4
        {
            return product.run_on_read_slot(slot, work).await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(anyhow!("server busy"))
}

pub(in crate::product) async fn run(product: Arc<Product>, mut queue: mpsc::Receiver<Job>) {
    let mut sending = JoinSet::new();
    let mut lanes = BTreeMap::<Provider, Lane>::new();
    let mut jobs = VecDeque::<Fanout>::new();
    let mut flush_at = Instant::now();
    loop {
        let room = available(&lanes);
        tokio::select! {
            _ = product.requests.wait_stopping() => break,
            done = sending.join_next(), if !sending.is_empty() => {
                if let Some(Ok((provider, topic))) = done {
                    lanes.get_mut(&provider).unwrap().running.remove(&topic);
                }
            },
            next = queue.recv(), if jobs.len() < QUEUE_SIZE => {
                let Some(job) = next else {break};
                if jobs.is_empty() { flush_at = Instant::now() + COALESCE; }
                jobs.push_back(job.into());
                continue;
            },
            _ = tokio::time::sleep_until(flush_at), if jobs.iter().any(|job| job.resume(room).is_some()) => {
                let mut group = jobs.clone();
                if let Ok((pending, remaining)) = read_db(&product, move |db| {
                    let tx = db.transaction()?;
                    Ok((batch(&tx, &mut group, room)?, group))
                }).await {
                    jobs = remaining;
                    for candidate in pending {
                        lanes.entry(candidate.provider).or_default().waiting.push_back(candidate);
                    }
                } else {
                    flush_at = Instant::now() + COALESCE;
                }
            }
        }
        for _ in 0..PER_PROVIDER {
            for (&provider, lane) in &mut lanes {
                if let Some((topic, group)) = lane.next(now_ms()) {
                    let host = product.clone();
                    sending.spawn(async move {
                        // Never log error chains from DNS, TLS or HTTP.
                        let _ = deliver(host, group).await;
                        (provider, topic)
                    });
                }
            }
        }
    }
}

pub(super) struct Device {
    member: i64,
    pub binding: String,
    endpoint: String,
    ua: Vec<u8>,
    auth: Vec<u8>,
    expiry: Option<i64>,
}

pub(super) struct Notice {
    pub kind: &'static str,
    sender: String,
    place: String,
    pub channel: i64,
    seq: Option<i64>,
    pub deadline: i64,
}

// Rebuild from identifiers in a fresh, short read transaction on each
// side of the handshake. No history body, attachment or invite secret is
// ever selected, serialized or put on a worker queue.
pub(super) fn snapshot(
    db: &Db,
    service: &Service,
    item: Pending,
    now: i64,
    in_voice: impl Fn(i64, i64) -> Result<bool>,
) -> Result<(Device, Notice)> {
    let device = db.query_row(
        "SELECT s.member_id,p.binding,p.endpoint,p.p256dh,p.auth,e.expires_at
         FROM push_subscriptions p JOIN sessions s USING(token_hash)
         JOIN members m ON m.id=s.member_id LEFT JOIN session_expiries e USING(token_hash)
         WHERE p.id=?1 AND p.vapid=?2 AND m.removed_at IS NULL
           AND NOT EXISTS(SELECT 1 FROM bans WHERE member_id=m.id)
           AND (e.expires_at IS NULL OR e.expires_at>?3)",
        params![item.id, service.identity.public, now / 1000],
        |r| {
            Ok(Device {
                member: r.get(0)?,
                binding: r.get(1)?,
                endpoint: r.get(2)?,
                ua: r.get(3)?,
                auth: r.get(4)?,
                expiry: r.get(5)?,
            })
        },
    )?;
    let member = device.member;
    ensure!(
        !service.active(db, member, Instant::now())?,
        "already active"
    );
    let notice = match item.job {
        Job::Message(id) => {
            let notice = db.query_row(
                "SELECT m.channel_id,a.display_name,
                   CASE WHEN d.channel_id IS NULL THEN c.name ELSE coalesce((SELECT name FROM server_profile WHERE id=1),'Noise') END,
                   h.member_id IS NOT NULL,
                   min(m.created_at_ms+180000,coalesce(m.created_at_ms+cfg.retention_secs*1000,m.created_at_ms+180000)), m.seq
                 FROM history_messages m JOIN members a ON a.id=m.author_id
                 JOIN channels c ON c.id=m.channel_id JOIN history_config cfg ON cfg.id=1
                 LEFT JOIN dm_channels d ON d.channel_id=c.id AND ?2 IN (d.member_a,d.member_b)
                    AND m.author_id IN (d.member_a,d.member_b)
                 LEFT JOIN history_mentions h ON h.message_id=m.id AND h.member_id=?2
                 LEFT JOIN history_read_state rs ON rs.channel_id=c.id AND rs.member_id=?2
                 LEFT JOIN history_thread_read t ON t.channel_id=c.id AND t.member_id=?2 AND t.root_seq=m.thread_root_seq
                 WHERE m.id=?1 AND m.kind IS NULL AND a.removed_at IS NULL AND a.id<>?2
                   AND (m.thread_root_seq IS NULL OR EXISTS(
                      SELECT 1 FROM history_messages root WHERE root.channel_id=m.channel_id
                        AND root.seq=m.thread_root_seq AND root.thread_root_seq IS NULL
                        AND (cfg.retention_secs IS NULL OR root.created_at_ms+cfg.retention_secs*1000>?3)))
                   AND NOT EXISTS(SELECT 1 FROM bans WHERE member_id=a.id)
                   AND coalesce(rs.muted_until_ms,0)<=?3 AND coalesce(rs.level,'all')<>'nothing'
                   AND (h.member_id IS NOT NULL OR (d.channel_id IS NOT NULL AND m.thread_root_seq IS NULL
                       AND coalesce(rs.level,'all')='all'))
                   AND m.seq>CASE WHEN m.thread_root_seq IS NULL THEN coalesce(rs.last_read_seq,0)
                       ELSE coalesce(t.last_read_seq,0) END",
                params![id,member,now],
                |r| Ok(Notice { channel:r.get(0)?, sender:r.get(1)?, place:r.get(2)?,
                    kind:if r.get::<_,bool>(3)? { "mention" } else { "dm" }, deadline:r.get(4)?, seq:r.get(5)? }),
            )?;
            accounts::require_chat_channel(db, member, notice.channel)?;
            notice
        }
        Job::Invite(id) => {
            // The inviter's DM controls the cue, including at the
            // Mentions level. Its history row never queues another push.
            let (notice, dm, inviter, required): (_,i64,i64,bool) = db.query_row(
                "SELECT v.channel_id,a.display_name,c.name,v.expires_at_ms,d.channel_id,v.inviter_id,v.require_inviter_in_channel
                 FROM voice_invites v JOIN members a ON a.id=v.inviter_id JOIN channels c ON c.id=v.channel_id
                 JOIN dm_channels d ON d.member_a=min(v.inviter_id,v.target_id) AND d.member_b=max(v.inviter_id,v.target_id)
                 LEFT JOIN history_read_state rs ON rs.member_id=v.target_id AND rs.channel_id=d.channel_id
                 WHERE v.id=?1 AND v.target_id=?2 AND v.expires_at_ms>?3 AND a.removed_at IS NULL
                   AND NOT EXISTS(SELECT 1 FROM bans WHERE member_id=a.id)
                   AND coalesce(rs.muted_until_ms,0)<=?3 AND coalesce(rs.level,'all')<>'nothing'",
                params![id,member,now],
                |r| Ok((Notice { channel:r.get(0)?, sender:r.get(1)?, place:r.get(2)?, kind:"invite",
                    deadline:r.get(3)?, seq:None },r.get(4)?,r.get(5)?,r.get(6)?)),
            )?;
            accounts::require_chat_channel(db, member, dm)?;
            accounts::require_voice_connect(db, member, notice.channel)?;
            ensure!(
                !in_voice(member, notice.channel)?
                    && (!required || in_voice(inviter, notice.channel)?),
                "stale invite"
            );
            notice
        }
    };
    ensure!(notice.deadline > now, "expired alert");
    Ok((device, notice))
}

impl Notice {
    pub fn fields(&self) -> Value {
        // Only the pinned check returns the sequence used to match a local
        // cue. The relay and notification data still get just the receipt pair.
        let mut fields = json!({"kind":self.kind,"sender":self.sender,"place":self.place,"channel":self.channel});
        if let Some(seq) = self.seq {
            fields["seq"] = json!(seq);
        }
        fields
    }
}

pub(super) fn content(
    service: &Service,
    device: &Device,
    notice: &Notice,
    item: Pending,
) -> Result<(Vec<u8>, String)> {
    let ticket = receipts::Ticket {
        item,
        kind: notice.kind,
        deadline: notice.deadline,
    };
    let receipt =
        service
            .receipts
            .lock()
            .unwrap()
            .issue(&device.binding, ticket, Instant::now())?;
    let data = serde_json::to_vec(&json!({"binding":device.binding,"receipt":receipt}))?;
    Ok((data, receipt))
}

fn alert(device: Device, notice: Notice, content: &[u8]) -> Result<transport::Alert> {
    let data = crypto::encrypt(&device.ua, &device.auth, content)?;
    let deadline = device.expiry.map_or(notice.deadline, |exp| {
        notice.deadline.min(exp.saturating_mul(1000))
    });
    let now = now_ms();
    ensure!(deadline > now, "expired session");
    // Opaque and per subscription. The service can coalesce a conversation
    // without learning its id or matching it across devices.
    let urgent = notice.kind == "invite";
    let key = hmac::Key::new(hmac::HMAC_SHA256, &device.auth);
    let digest = hmac::sign(&key, format!("{}:{urgent}", notice.channel).as_bytes());
    Ok(transport::Alert {
        data,
        ttl: ((deadline - now) / 1000).min(180) as u64,
        urgent,
        topic: URL_SAFE_NO_PAD.encode(&digest.as_ref()[..24]),
    })
}

// All candidates for one subscription and conversation. Re-evaluate the
// whole group after TLS in case the preferred candidate ceased to qualify.
pub(super) fn select(
    db: &Db,
    service: &Service,
    group: &[Candidate],
    now: i64,
    in_voice: impl Fn(i64, i64) -> Result<bool>,
) -> Result<(Device, Notice, Pending)> {
    let mut best = None;
    for c in group {
        if c.deadline <= now {
            continue;
        }
        if let Ok((device, notice)) = snapshot(db, service, c.item, now, &in_voice) {
            let priority = (
                notice.kind == "mention",
                c.created,
                match c.item.job {
                    Job::Message(id) => id,
                    Job::Invite(id) => id as i64,
                },
            );
            if best.as_ref().is_none_or(|(rank, _)| priority > *rank) {
                best = Some((priority, (device, notice, c.item)));
            }
        }
    }
    Ok(best.context("no eligible alert")?.1)
}

fn in_voice(host: &Product, db: &Db, member: i64, channel: i64) -> Result<bool> {
    let live = host.live.lock().unwrap().values().any(|p| {
        p.member == member && p.channel == channel && p.connection.close_reason().is_none()
    });
    if live {
        return Ok(true);
    }
    let cutoff = accounts::workspace_presence::cutoff_at(host.now_ms());
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM workspace_presence p JOIN sessions s USING(token_hash)
         WHERE s.member_id=?1 AND p.voice_channel=?2 AND p.seen_at>?3)",
        params![member, channel, cutoff],
        |r| r.get(0),
    )?)
}

async fn read(
    product: &Arc<Product>,
    group: Arc<Vec<Candidate>>,
) -> Result<(Device, Notice, Pending)> {
    let host = product.clone();
    read_db(product, move |db| {
        let tx = db.transaction()?;
        select(
            &tx,
            host.push.as_ref().context("push disabled")?,
            &group,
            now_ms(),
            |member, channel| in_voice(&host, &tx, member, channel),
        )
    })
    .await
}

pub(super) fn checked_notice(
    db: &Db,
    service: &Service,
    ticket: receipts::Ticket,
    binding: &str,
    in_voice: impl Fn(i64, i64) -> Result<bool>,
) -> Result<Value> {
    let now = now_ms();
    ensure!(ticket.deadline > now, "expired ticket");
    let (device, notice) = snapshot(db, service, ticket.item, now, in_voice)?;
    ensure!(
        bool::from(device.binding.as_bytes().ct_eq(binding.as_bytes()))
            && notice.kind == ticket.kind,
        "alert changed"
    );
    Ok(notice.fields())
}

pub(super) async fn check(
    product: &Arc<Product>,
    ticket: receipts::Ticket,
    binding: String,
) -> Result<Value> {
    let host = product.clone();
    read_db(product, move |db| {
        let tx = db.transaction()?;
        checked_notice(
            &tx,
            host.push.as_ref().context("push disabled")?,
            ticket,
            &binding,
            |member, channel| in_voice(&host, &tx, member, channel),
        )
    })
    .await
}

// A replacement gets a new row ID even when it keeps the same binding.
pub(super) fn retire(db: &Db, id: i64) -> Result<()> {
    db.execute("DELETE FROM push_subscriptions WHERE id=?1", [id])?;
    Ok(())
}

async fn deliver(product: Arc<Product>, group: Vec<Candidate>) -> Result<()> {
    let service = product.push.as_ref().context("push disabled")?;
    let group = Arc::new(group);
    let (device, _, sent) = read(&product, group.clone()).await?;
    let mut issued = None;
    let mut ready = false;
    let status = service
        .http
        .post(&service.identity, &device.endpoint, async {
            let (current, notice, item) = read(&product, group).await?;
            ensure!(
                current.binding == device.binding && !product.requests.is_stopping(),
                "stale delivery"
            );
            let (content, receipt) = content(service, &current, &notice, item)?;
            issued = Some(receipt);
            let alert = alert(current, notice, &content)?;
            ready = true;
            Ok(alert)
        })
        .await;
    // A lost response after POST is ambiguous. Keep that ticket until expiry.
    if let Some(receipt) = issued
        && (!ready || status.as_ref().is_ok_and(|s| !s.is_success()))
    {
        service
            .receipts
            .lock()
            .unwrap()
            .discard(&device.binding, &receipt);
    }
    let status = status?;
    if matches!(status.as_u16(), 404 | 410) {
        // Keep consent for the signed-in phone to replace a dead address.
        // Never queue behind a chat write, and never remove a replacement.
        for _ in 0..10 {
            if product
                .with_write_db_try(Duration::from_millis(50), move |db| retire(db, sent.id))
                .await
                .is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_send_per_topic_and_expired_backlog_is_dropped() {
        let candidate = Candidate {
            item: Pending {
                id: 1,
                job: Job::Message(1),
            },
            provider: Provider::Apple,
            topic: Topic {
                subscription: 1,
                channel: 2,
                invite: false,
            },
            created: 1,
            deadline: 100,
        };
        let mut lane = Lane::default();
        lane.waiting.push_back(candidate);
        let (first, _) = lane.next(1).unwrap();
        lane.waiting.push_back(candidate);
        assert!(lane.next(2).is_none());
        lane.waiting.push_back(Candidate {
            topic: Topic {
                invite: true,
                ..first
            },
            deadline: 4,
            ..candidate
        });
        assert!(lane.next(2).unwrap().0.invite);
        lane.waiting.push_back(Candidate {
            topic: Topic {
                channel: 3,
                ..first
            },
            deadline: 3,
            ..candidate
        });
        assert!(lane.next(2).is_none());
        lane.running.remove(&first);
        assert_eq!(lane.next(4).unwrap().1.len(), 1);
        assert!(lane.waiting.is_empty());
        lane.waiting.resize(PAGE, candidate);
        let mut lanes = BTreeMap::from([(Provider::Apple, lane)]);
        let mut paused = Fanout {
            job: candidate.item.job,
            after: [i64::MAX; 4],
        };
        paused.after[Provider::Apple as usize] = 256;
        assert_eq!(available(&lanes), [0, 256, 256, 256]);
        assert_eq!(paused.resume(available(&lanes)), None);
        let lane = lanes.get_mut(&Provider::Apple).unwrap();
        assert!(lane.next(100).is_none() && lane.waiting.is_empty());
        assert_eq!(paused.resume(available(&lanes)), Some(256));
    }
}
