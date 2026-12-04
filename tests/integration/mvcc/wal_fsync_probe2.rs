// Scratch probe: a failed WAL fsync that drops its writes, then a FULL commit.
use crate::common::ExecRows;
use crate::unreliable_io::UnreliableIo;
use std::sync::Arc;
use turso_core::{ConnectOpts, Database, DatabaseOpts, OpenFlags, SessionRole};
use turso_sqlite::SqliteDialect;

fn run(name: &str, returned: bool, truncate_first: bool, normal_before: bool) {
    let db_path = format!("wal-fsync-probe2-{name}-{returned}.db");
    let io = Arc::new(UnreliableIo::new());
    let db = Database::open_file_with_flags(
        io.clone(),
        &db_path,
        OpenFlags::default(),
        DatabaseOpts::new(),
        None,
        Arc::new(SqliteDialect),
    )
    .unwrap();
    let w = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    w.execute("CREATE TABLE t(x INTEGER PRIMARY KEY)").unwrap();
    w.execute("INSERT INTO t VALUES (0)").unwrap();
    w.execute("PRAGMA synchronous=FULL").unwrap();
    if truncate_first {
        w.execute("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    }
    io.mark_all_durable();
    if normal_before {
        w.execute("PRAGMA synchronous=NORMAL").unwrap();
        w.execute("INSERT INTO t VALUES (1)").unwrap();
        w.execute("PRAGMA synchronous=FULL").unwrap();
    }
    let wal = format!("{db_path}-wal");
    if returned {
        io.fail_next_sync_returned(&wal);
    } else {
        io.fail_next_sync(&wal);
    }
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        w.execute("INSERT INTO t VALUES (2)")
    }));
    eprintln!(
        "{name} returned={returned}: failing commit -> {:?}",
        res.as_ref().map(|r| format!("{r:?}")).map_err(|_| "PANIC")
    );
    if res.is_err() {
        return;
    }
    let r3 = w.execute("INSERT INTO t VALUES (3)");
    eprintln!("  FULL insert 3 -> {r3:?}");
    let seen: Vec<(i64,)> = w.exec_rows("SELECT x FROM t ORDER BY x");
    eprintln!("  live {seen:?}");
    let (_d, c) = io.crash_now_and_recover(&db_path).unwrap();
    let after: Vec<(i64,)> = c.exec_rows("SELECT x FROM t ORDER BY x");
    let ic: Vec<(String,)> = c.exec_rows("PRAGMA integrity_check");
    eprintln!("  after power loss {after:?} integrity {ic:?}");
}

#[test]
fn wal_fsync_probe2() {
    for returned in [false, true] {
        run("header", returned, true, false);
        run("normal-then-full", returned, false, true);
    }
}
