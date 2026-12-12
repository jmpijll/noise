//! In-memory accounts database helpers shared by the accounts integration targets.
use noise_relay::accounts::{self, Command, Denied};
use rusqlite::Connection;
use serde_json::Value;

pub fn open() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    accounts::schema(&db).unwrap();
    db
}

pub fn far_future() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        + 86_400
}

pub fn run(db: &mut Connection, session: Option<&str>, body: Value) -> anyhow::Result<Value> {
    let cmd: Command = serde_json::from_value(body)?;
    accounts::execute(db, session, cmd)
}

#[allow(dead_code)] // not every including target checks denials
pub fn denied(res: anyhow::Result<Value>) -> Denied {
    res.expect_err("expected denial")
        .downcast::<Denied>()
        .expect("expected accounts::Denied")
}
