// Scratch: variants of the minimized seed 26.
use crate::common::ExecRows;
use crate::unreliable_io::UnreliableIo;
use std::sync::Arc;
use turso_core::{ConnectOpts, Database, DatabaseOpts, OpenFlags, SessionRole};
use turso_sqlite::SqliteDialect;

fn ic(c: &Arc<turso_core::Connection>) -> String {
    let r: Vec<(String,)> = c.exec_rows("PRAGMA integrity_check");
    r[0].0.replace('\n', " ")
}

fn run(tag: &str, sync: &str, ck: &str, w2_writes: bool, big: bool, alter: &str) {
    let db_path = format!("crash-min3-{tag}.db");
    let io = Arc::new(UnreliableIo::new());
    let db = Database::open_file_with_flags(
        io.clone(),
        &db_path,
        OpenFlags::default(),
        DatabaseOpts::new().with_experimental_mvcc_passive_checkpoint(true),
        None,
        Arc::new(SqliteDialect),
    )
    .unwrap();
    let w = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    w.execute("PRAGMA journal_mode = 'mvcc'").unwrap();
    w.disable_mvcc_auto_checkpoint().unwrap();
    w.execute(format!("PRAGMA synchronous={sync}")).unwrap();
    w.execute("CREATE TABLE t(k INTEGER PRIMARY KEY, v INTEGER, p BLOB)")
        .unwrap();
    w.execute("CREATE INDEX tv ON t(v)").unwrap();
    w.execute("PRAGMA wal_checkpoint(PASSIVE)").unwrap();
    io.mark_all_durable();
    let w2 = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    let plen = if big { 6000 } else { 8 };
    w.execute(format!("INSERT INTO t VALUES (2, 3, zeroblob({plen}))"))
        .unwrap();
    w.execute("PRAGMA wal_checkpoint(PASSIVE)").unwrap();
    w.execute("CREATE TABLE u1(a INTEGER PRIMARY KEY, b)")
        .unwrap();
    w.execute("UPDATE t SET v = 11, p = zeroblob(8) WHERE k = 2")
        .unwrap();
    w2.execute("BEGIN CONCURRENT").unwrap();
    if w2_writes {
        w2.execute("INSERT INTO t VALUES (12, 12, zeroblob(16))")
            .unwrap();
    } else {
        let _: Vec<(i64,)> = w2.exec_rows("SELECT k FROM t");
    }
    let r = w.execute(format!("PRAGMA wal_checkpoint({ck})"));
    let live1 = ic(&w);
    w2.execute("COMMIT").unwrap();
    if !alter.is_empty() {
        w.execute(alter).unwrap();
    }
    let live2 = ic(&w);
    let (_d, c) = io.crash_now_and_recover(&db_path).unwrap();
    let strict = ic(&c);
    let (_d2, c2) = crate::unreliable_io::recover_files(&db_path, &io.files_all()).unwrap();
    let all = ic(&c2);
    eprintln!("{tag}: ck={r:?} live_after_ck={live1} live_end={live2} strict={strict} process_crash={all}");
}

#[test]
fn crash_min3() {
    let alter = "ALTER TABLE u1 ADD COLUMN c2 DEFAULT 2";
    run("base", "FULL", "TRUNCATE", true, true, alter);
    run("normal", "NORMAL", "TRUNCATE", true, true, alter);
    run("passive", "FULL", "PASSIVE", true, true, alter);
    run("restart", "FULL", "RESTART", true, true, alter);
    run("reader", "FULL", "TRUNCATE", false, true, alter);
    run("small", "FULL", "TRUNCATE", true, false, alter);
    run("noalter", "FULL", "TRUNCATE", true, true, "");
    run(
        "insert",
        "FULL",
        "TRUNCATE",
        true,
        true,
        "INSERT INTO u1 VALUES (5, 'z')",
    );
    run(
        "create",
        "FULL",
        "TRUNCATE",
        true,
        true,
        "CREATE TABLE u2(a)",
    );
    run(
        "upd",
        "FULL",
        "TRUNCATE",
        true,
        true,
        "UPDATE t SET v = 99 WHERE k = 2",
    );
}
