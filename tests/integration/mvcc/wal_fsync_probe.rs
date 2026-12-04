// Scratch probe: WAL commit whose fsync fails, in both failure modes.
use crate::common::ExecRows;
use crate::unreliable_io::UnreliableIo;
use std::sync::Arc;
use turso_core::{ConnectOpts, Database, DatabaseOpts, OpenFlags, SessionRole};
use turso_sqlite::SqliteDialect;

fn run(returned: bool, mvcc: bool) {
    let db_path = format!("wal-fsync-probe-{returned}-{mvcc}.db");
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
    if mvcc {
        w.execute("PRAGMA journal_mode = 'mvcc'").unwrap();
    }
    w.execute("CREATE TABLE t(x INTEGER PRIMARY KEY)").unwrap();
    w.execute("PRAGMA synchronous=FULL").unwrap();
    if mvcc {
        w.execute("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    }
    io.mark_all_durable();
    let wal = format!("{db_path}-wal");
    if returned {
        io.fail_next_sync_returned(&wal);
    } else {
        io.fail_next_sync(&wal);
    }
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if mvcc {
            w.execute("INSERT INTO t VALUES (1)").unwrap();
            w.execute("PRAGMA wal_checkpoint(TRUNCATE)")
        } else {
            w.execute("INSERT INTO t VALUES (1)")
        }
    }));
    eprintln!(
        "returned={returned} mvcc={mvcc}: failing commit -> {:?}",
        res.as_ref().map(|r| format!("{r:?}")).map_err(|_| "PANIC")
    );
    if res.is_err() {
        return;
    }
    let r2 = w.execute("INSERT INTO t VALUES (2)");
    eprintln!("  next insert -> {r2:?}");
    if mvcc {
        let ck = w.execute("PRAGMA wal_checkpoint(TRUNCATE)");
        eprintln!("  next checkpoint -> {ck:?}");
        let ic: Vec<(String,)> = w.exec_rows("PRAGMA integrity_check");
        eprintln!("  integrity {ic:?}");
    }
    let r = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    let seen: Vec<(i64,)> = r.exec_rows("SELECT x FROM t ORDER BY x");
    eprintln!("  new reader sees {seen:?}");
    let (_d, c) = io.crash_now_and_recover(&db_path).unwrap();
    let after: Vec<(i64,)> = c.exec_rows("SELECT x FROM t ORDER BY x");
    eprintln!("  after power loss {after:?}");
    let ic: Vec<(String,)> = c.exec_rows("PRAGMA integrity_check");
    eprintln!("  after power loss integrity {ic:?}");
    let (_d2, c2) = crate::unreliable_io::recover_files(&db_path, &io.files_all()).unwrap();
    let pc: Vec<(i64,)> = c2.exec_rows("SELECT x FROM t ORDER BY x");
    eprintln!("  after process crash {pc:?}");
}

#[test]
fn wal_fsync_probe() {
    for mvcc in [false, true] {
        for returned in [false, true] {
            run(returned, mvcc);
        }
    }
}
