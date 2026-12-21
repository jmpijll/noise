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

/// Unauthenticated `preview_invite` per-IP rate limit: 30 a minute (one every
/// 2 seconds) with a burst of 10, in its own bucket so invite previews never
/// lock out password sign-ins.
pub const PREVIEW_RATE_PER_MINUTE: u32 = 30;
pub const PREVIEW_REFILL: Duration = Duration::from_secs(60 / PREVIEW_RATE_PER_MINUTE as u64);
pub const PREVIEW_BURST: u32 = 10;

/// Unauthenticated `account.join` (invite redemption) per-IP rate limit:
/// 30 a minute (one every 2 seconds) with a burst of 30, in its own bucket so
/// invite floods cannot stall `writer_slot` or lock out password sign-ins.
pub const JOIN_RATE_PER_MINUTE: u32 = 30;
pub const JOIN_REFILL: Duration = Duration::from_secs(60 / JOIN_RATE_PER_MINUTE as u64);
pub const JOIN_BURST: u32 = 30;

/// Buckets IPv4 peers by address (normalizing IPv4-mapped IPv6) and IPv6 peers
/// by `/64` prefix so rotating IPv6 interface IDs cannot bypass per-origin rate
/// limits or fill the table.
pub(super) fn rate_limit_bucket(origin: IpAddr) -> IpAddr {
    match origin.to_canonical() {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => {
            let masked = u128::from(v6) & (!0u128 << 64);
            IpAddr::V6(std::net::Ipv6Addr::from(masked))
        }
    }
}

pub(super) struct IpRateLimit {
    refill: Duration,
    burst: u32,
    error: &'static str,
    replenished_at: Mutex<HashMap<IpAddr, Instant>>,
}

impl IpRateLimit {
    pub(super) fn new(refill: Duration, burst: u32, error: &'static str) -> Self {
        Self {
            refill,
            burst,
            error,
            replenished_at: Mutex::default(),
        }
    }

    pub(super) fn preview() -> Self {
        Self::new(PREVIEW_REFILL, PREVIEW_BURST, "preview rate limited")
    }

    pub(super) fn join() -> Self {
        Self::new(JOIN_REFILL, JOIN_BURST, "join rate limited")
    }

    pub(super) fn admit(&self, origin: IpAddr, now: Instant) -> Result<()> {
        let origin = rate_limit_bucket(origin);
        let mut clients = self.replenished_at.lock().unwrap();
        if clients.len() >= MAX_ORIGINS && !clients.contains_key(&origin) {
            clients.retain(|_, reset| *reset > now);
            if clients.len() >= MAX_ORIGINS
                && let Some(evict) = clients
                    .iter()
                    .min_by_key(|(_, reset)| **reset)
                    .map(|(k, _)| *k)
            {
                clients.remove(&evict);
            }
        }
        let reset = clients.entry(origin).or_insert(now);
        let next = (*reset).max(now) + self.refill;
        ensure!(next <= now + self.refill * self.burst, "{}", self.error);
        *reset = next;
        Ok(())
    }
}

pub(super) struct PasswordWork {
    slots: Arc<Semaphore>,
    limits: IpRateLimit,
    account_throttle: crate::accounts::SignInThrottle,
}

impl PasswordWork {
    pub(super) fn new() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(2)),
            limits: IpRateLimit::new(REFILL, BURST, "authentication rate limited"),
            account_throttle: crate::accounts::SignInThrottle::new(),
        }
    }

    pub(super) fn admit(&self, origin: IpAddr, now: Instant) -> Result<OwnedSemaphorePermit> {
        // Leave SQL workers available for normal requests during password hashing.
        let permit = self
            .slots
            .clone()
            .try_acquire_owned()
            .context("server busy")?;
        self.limits.admit(origin, now)?;
        Ok(permit)
    }

    pub(super) fn check_sign_in(&self, username: &str, origin: IpAddr, now: Instant) -> Result<()> {
        self.account_throttle
            .check(username, origin, now.into_std())
    }

    pub(super) fn record_sign_in_failure(&self, username: &str, origin: IpAddr, now: Instant) {
        self.account_throttle
            .record_failure(username, origin, now.into_std());
    }

    pub(super) fn record_sign_in_success(&self, username: &str, origin: IpAddr) {
        self.account_throttle.record_success(username, origin);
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

    #[test]
    fn preview_rate_limit_refills_and_is_independent_of_password_work() {
        let previews = IpRateLimit::preview();
        let passwords = PasswordWork::new();
        let now = Instant::now();
        let ip = "127.0.0.1".parse().unwrap();
        let mapped = "::ffff:127.0.0.1".parse().unwrap();
        assert_eq!(PREVIEW_RATE_PER_MINUTE, 30);
        assert_eq!(PREVIEW_REFILL, Duration::from_secs(2));
        assert_eq!(PREVIEW_BURST, 10);
        for i in 0..PREVIEW_BURST {
            let addr = if i % 2 == 0 { ip } else { mapped };
            previews.admit(addr, now).unwrap();
        }
        assert_eq!(
            previews.admit(ip, now).unwrap_err().to_string(),
            "preview rate limited"
        );
        // Exhausting previews leaves password attempts completely untouched.
        drop(passwords.admit(ip, now).unwrap());
        // Refills at 1 token every 2 seconds (30/min).
        assert!(previews.admit(ip, now + PREVIEW_REFILL - Duration::from_millis(1)).is_err());
        assert!(previews.admit(ip, now + PREVIEW_REFILL).is_ok());
        // Another IP has its own bucket.
        assert!(previews.admit("127.0.0.2".parse().unwrap(), now).is_ok());
    }

    #[test]
    fn ipv6_addresses_in_same_slash_64_share_bucket() {
        let limits = IpRateLimit::new(Duration::from_secs(5), 2, "limited");
        let now = Instant::now();
        let a: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let b: IpAddr = "2001:db8:1:2::dead:beef".parse().unwrap();
        let c: IpAddr = "2001:db8:1:2:ffff:ffff:ffff:ffff".parse().unwrap();
        let other: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        limits.admit(a, now).unwrap();
        limits.admit(b, now).unwrap();
        assert_eq!(limits.admit(c, now).unwrap_err().to_string(), "limited");
        assert!(limits.admit(other, now).is_ok());
    }

    #[test]
    fn full_table_evicts_instead_of_global_lockout() {
        let limits = IpRateLimit::new(Duration::from_secs(5), 2, "limited");
        let now = Instant::now();
        // Exhaust one attacker IP so it has the highest reset time.
        let attacker: IpAddr = "198.51.100.1".parse().unwrap();
        limits.admit(attacker, now).unwrap();
        limits.admit(attacker, now).unwrap();
        assert!(limits.admit(attacker, now).is_err());
        // Fill the remaining MAX_ORIGINS - 1 slots with 1-shot origins.
        for i in 1..MAX_ORIGINS {
            let ip = IpAddr::V4(std::net::Ipv4Addr::new(
                10,
                ((i >> 16) & 0xff) as u8,
                ((i >> 8) & 0xff) as u8,
                (i & 0xff) as u8,
            ));
            limits.admit(ip, now).unwrap();
        }
        // A new legitimate origin must still be admitted (evicting a low-penalty entry),
        // while the attacker remains rate-limited.
        let legit: IpAddr = "203.0.113.42".parse().unwrap();
        assert!(limits.admit(legit, now).is_ok());
        assert!(limits.admit(attacker, now).is_err());
    }

    #[test]
    fn join_rate_limit_is_independent_and_refills() {
        let joins = IpRateLimit::join();
        let now = Instant::now();
        let ip: IpAddr = "198.51.100.7".parse().unwrap();
        for _ in 0..JOIN_BURST {
            joins.admit(ip, now).unwrap();
        }
        assert_eq!(
            joins.admit(ip, now).unwrap_err().to_string(),
            "join rate limited"
        );
        assert!(joins.admit(ip, now + JOIN_REFILL).is_ok());
    }

    #[test]
    fn account_sign_in_throttle_scopes_by_origin_and_bounds_distributed_retries() {
        let work = PasswordWork::new();
        let now = Instant::now();
        let attacker: IpAddr = "198.51.100.1".parse().unwrap();
        let attacker_mapped: IpAddr = "::ffff:198.51.100.1".parse().unwrap();
        let legit: IpAddr = "203.0.113.55".parse().unwrap();

        // Single IP (including its IPv4-mapped form) arms scoped cooldown for `(alice, attacker)`
        // without blocking `legit` or affecting another username from `attacker`.
        for i in 0..crate::accounts::SIGN_IN_THROTTLE_GRACE_FAILURES {
            let ip = if i % 2 == 0 {
                attacker
            } else {
                attacker_mapped
            };
            let _permit = work.admit(ip, now).unwrap();
            work.check_sign_in("Alice", ip, now).unwrap();
            work.record_sign_in_failure("alice", ip, now);
        }
        let scoped_err = work
            .check_sign_in("ALICE", attacker, now)
            .expect_err("attacker IP must hit scoped cooldown");
        assert!(
            scoped_err
                .downcast_ref::<crate::accounts::RateLimited>()
                .is_some()
        );
        work.check_sign_in("bob", attacker, now).unwrap();
        work.check_sign_in("alice", legit, now).unwrap();

        // Distributed failures across many distinct IPs each pass the per-IP limit, yet
        // still arm the permissive username-wide cooldown with bounded retry_after_ms.
        for i in 0..crate::accounts::SIGN_IN_THROTTLE_DISTRIBUTED_GRACE_FAILURES {
            let ip = IpAddr::V4(std::net::Ipv4Addr::new(198, 51, 100, 10 + i as u8));
            let _permit = work.admit(ip, now).unwrap();
            work.check_sign_in("MalloryTarget", ip, now).unwrap();
            work.record_sign_in_failure("mallorytarget", ip, now);
        }
        let fresh_ip: IpAddr = "203.0.113.88".parse().unwrap();
        let _permit = work.admit(fresh_ip, now).unwrap();
        let dist_err = work
            .check_sign_in("MALLORYTARGET", fresh_ip, now)
            .expect_err("fresh IP must hit username-wide distributed cooldown");
        let rl = dist_err
            .downcast_ref::<crate::accounts::RateLimited>()
            .expect("accounts::RateLimited");
        assert!(
            rl.retry_after_ms
                <= crate::accounts::SIGN_IN_THROTTLE_DISTRIBUTED_MAX_BACKOFF.as_millis() as u64
        );
        // Another username from the same IP is unaffected.
        work.check_sign_in("bob", fresh_ip, now).unwrap();
        // Cooldown expires cleanly without prolonged lockout and clears on success.
        let after_cooldown = now + crate::accounts::SIGN_IN_THROTTLE_DISTRIBUTED_BASE_BACKOFF;
        work.check_sign_in("mallorytarget", fresh_ip, after_cooldown)
            .unwrap();
        work.record_sign_in_success("mallorytarget", fresh_ip);
        work.record_sign_in_failure("mallorytarget", fresh_ip, after_cooldown);
        work.check_sign_in("mallorytarget", fresh_ip, after_cooldown)
            .unwrap();
    }
}
