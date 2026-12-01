use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

const REFILL: Duration = Duration::from_secs(5);
const BURST: u32 = 12;
const MAX_ORIGINS: usize = 1024;

pub(super) struct PasswordWork {
    slots: Arc<Semaphore>,
    replenished_at: Mutex<HashMap<IpAddr, Instant>>,
}

impl PasswordWork {
    pub(super) fn new() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(2)),
            replenished_at: Mutex::default(),
        }
    }

    pub(super) fn admit(&self, origin: IpAddr, now: Instant) -> Result<OwnedSemaphorePermit> {
        // Leave SQL workers available for normal requests during password hashing.
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .context("server busy")?;
        let origin = origin.to_canonical();
        let mut clients = self.replenished_at.lock().unwrap();
        if clients.len() >= MAX_ORIGINS && !clients.contains_key(&origin) {
            clients.retain(|_, reset| *reset > now);
            ensure!(clients.len() < MAX_ORIGINS, "authentication rate limited");
        }
        let reset = clients.entry(origin).or_insert(now);
        let next = (*reset).max(now) + REFILL;
        ensure!(next <= now + REFILL * BURST, "authentication rate limited");
        *reset = next;
        Ok(permit)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_capacity_refills_and_mapped_addresses_share_the_limit() {
        let work = PasswordWork::new();
        let now = Instant::now();
        let ip = "127.0.0.1".parse().unwrap();
        let mapped = "::ffff:127.0.0.1".parse().unwrap();
        let a = work.admit(ip, now).unwrap();
        let b = work.admit(mapped, now).unwrap();
        assert_eq!(work.admit(ip, now).unwrap_err().to_string(), "server busy");
        drop((a, b));
        for _ in 2..BURST {
            drop(work.admit(mapped, now).unwrap());
        }
        assert!(work.admit(ip, now).is_err());
        assert!(work.admit(ip, now + REFILL).is_ok());
        assert!(work.admit("127.0.0.2".parse().unwrap(), now).is_ok());
    }
}
