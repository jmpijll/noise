//! Helpers shared by the host integration targets (product, rtc, streaming,
//! voice_preview). The including target supplies its own `TEST_LIMIT`.
use std::future::Future;

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::rand::{SecureRandom, SystemRandom};
use tokio::time::timeout;

use super::TEST_LIMIT;

pub async fn bounded<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    timeout(TEST_LIMIT, work)
        .await
        .context("test exceeded its time limit")?
}

pub fn random_secret() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new().fill(&mut bytes).unwrap();
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn hour_from_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 3600
}
