//! A capability for one event on one installation. No names or credentials
//! in this index, and no database lookup for a malformed or unknown pair.
use super::*;
use delivery::Pending;
use ring::digest::{SHA256, digest};

const CAPACITY: usize = 4096;
const LIFETIME: Duration = Duration::from_secs(180);
const CHECKS_PER_SECOND: usize = 256;
const CHECKS_PER_RECEIPT: usize = 8;

type Key = [u8; 32];

fn key(binding: &str, receipt: &str) -> Key {
    // Both components are fixed-width, independently random 256-bit values.
    let bytes = digest(&SHA256, format!("{binding}{receipt}").as_bytes());
    bytes.as_ref().try_into().unwrap()
}

#[derive(Clone, Copy)]
pub(super) struct Ticket {
    pub item: Pending,
    pub kind: &'static str,
    pub deadline: i64,
}

#[derive(Default)]
pub(super) struct Book {
    tickets: HashMap<Key, (Ticket, usize)>,
    issued: VecDeque<(Instant, Key)>,
    checks: VecDeque<Instant>,
}

impl Book {
    fn prune(&mut self, now: Instant) {
        while self
            .issued
            .front()
            .is_some_and(|(issued, _)| now.duration_since(*issued) >= LIFETIME)
        {
            self.tickets.remove(&self.issued.pop_front().unwrap().1);
        }
    }

    pub fn issue(&mut self, binding: &str, ticket: Ticket, now: Instant) -> Result<String> {
        self.prune(now);
        if self.issued.len() == CAPACITY {
            self.tickets.remove(&self.issued.pop_front().unwrap().1);
        }
        let receipt = URL_SAFE_NO_PAD.encode(crypto::random::<32>()?);
        let id = key(binding, &receipt);
        self.tickets.insert(id, (ticket, 0));
        self.issued.push_back((now, id));
        Ok(receipt)
    }

    pub fn discard(&mut self, binding: &str, receipt: &str) {
        let id = key(binding, receipt);
        self.tickets.remove(&id);
        self.issued.retain(|(_, k)| *k != id);
    }

    pub fn lookup(&mut self, binding: &str, receipt: &str, now: Instant) -> Option<Ticket> {
        if binding.len() != 43 || receipt.len() != 43 {
            return None;
        }
        let id = key(binding, receipt);
        if !self.tickets.contains_key(&id) {
            return None;
        }
        self.prune(now);
        while self
            .checks
            .front()
            .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(1))
        {
            self.checks.pop_front();
        }
        if self.checks.len() >= CHECKS_PER_SECOND {
            return None;
        }
        let (ticket, uses) = self.tickets.get_mut(&id)?;
        if *uses >= CHECKS_PER_RECEIPT || ticket.deadline <= now_ms() {
            return None;
        }
        self.checks.push_back(now);
        *uses += 1;
        Some(*ticket)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_hashed_pairs_expire_and_limit_reuse() -> Result<()> {
        let now = Instant::now();
        let mut book = Book::default();
        let ticket = Ticket {
            item: Pending {
                id: 1,
                job: Job::Message(1),
            },
            kind: "dm",
            deadline: now_ms() + 180_000,
        };
        let binding = "a".repeat(43);
        let first = book.issue(&binding, ticket, now)?;
        let second = book.issue(&binding, ticket, now)?;
        assert_ne!(first, second);
        assert!(book.lookup(&"b".repeat(43), &first, now).is_none());
        for _ in 0..CHECKS_PER_RECEIPT {
            assert!(book.lookup(&binding, &first, now).is_some());
        }
        assert!(book.lookup(&binding, &first, now).is_none());
        for _ in 0..CHECKS_PER_SECOND {
            assert!(book.lookup(&binding, &binding, now).is_none());
        }
        assert!(book.lookup(&binding, &second, now).is_some());
        for _ in CHECKS_PER_RECEIPT + 1..CHECKS_PER_SECOND {
            let receipt = book.issue(&binding, ticket, now)?;
            assert!(book.lookup(&binding, &receipt, now).is_some());
        }
        assert!(book.lookup(&binding, &second, now).is_none());
        let next = now + Duration::from_secs(1);
        assert!(book.lookup(&binding, &second, next).is_some());
        for _ in 0..CAPACITY {
            book.issue(&binding, ticket, next)?;
        }
        assert_eq!(book.tickets.len(), CAPACITY);
        assert!(book.lookup(&binding, &second, next).is_none());
        let rejected = book.issue(&binding, ticket, next)?;
        book.discard(&binding, &rejected);
        assert!(book.lookup(&binding, &rejected, next).is_none());
        assert_eq!(book.issued.len(), CAPACITY - 1);
        assert_eq!(book.tickets.len(), CAPACITY - 1);
        book.prune(next + LIFETIME);
        assert!(book.tickets.is_empty() && book.issued.is_empty());
        Ok(())
    }
}
