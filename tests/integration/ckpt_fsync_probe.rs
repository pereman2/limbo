// Scratch probe: checkpoint fsync failures with dropped writes.
use crate::common::ExecRows;
use crate::unreliable_io::{SyncFailure, UnreliableIo};
use std::sync::Arc;
use turso_core::{ConnectOpts, Database, DatabaseOpts, OpenFlags, SessionRole};
use turso_sqlite::SqliteDialect;

const MODES: [SyncFailure; 4] = [
    SyncFailure::Completion,
    SyncFailure::Deferred,
    SyncFailure::Returned,
    SyncFailure::ReturnedByVfs,
];

fn run(mvcc: bool, target: &str, sync_before: &str, ck: &str, failure: SyncFailure) {
    let tag = format!("mvcc={mvcc} fail={target} {sync_before} {ck} {failure:?}");
    let db_path = format!("ckpt-probe-{mvcc}-{}-{sync_before}-{ck}-{failure:?}.db", target.replace('-', ""));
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
    let w = db.connect(ConnectOpts::new(SessionRole::Superuser)).unwrap();
    if mvcc {
        w.execute("PRAGMA journal_mode = 'mvcc'").unwrap();
        w.disable_mvcc_auto_checkpoint().unwrap();
    }
    w.execute("PRAGMA synchronous=FULL").unwrap();
    w.execute("CREATE TABLE t(x INTEGER PRIMARY KEY)").unwrap();
    w.execute("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    io.mark_all_durable();
    w.execute(format!("PRAGMA synchronous={sync_before}")).unwrap();
    for i in 1..=3 {
        w.execute(format!("INSERT INTO t VALUES ({i})")).unwrap();
    }
    w.execute("PRAGMA synchronous=FULL").unwrap();
    io.fail_next_sync(&format!("{db_path}{target}"), failure);
    let r1 = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        w.execute(format!("PRAGMA wal_checkpoint({ck})"))
    }));
    let r1s = match &r1 {
        Ok(r) => format!("{r:?}"),
        Err(_) => "PANIC".to_string(),
    };
    if r1.is_err() {
        eprintln!("{tag}: checkpoint -> PANIC");
        return;
    }
    let r4 = w.execute("INSERT INTO t VALUES (4)");
    let r2 = w.execute(format!("PRAGMA wal_checkpoint({ck})"));
    let r5 = w.execute("INSERT INTO t VALUES (5)");
    let live: Vec<(i64,)> = w.exec_rows("SELECT x FROM t ORDER BY x");
    let (_d, c) = io.crash_now_and_recover(&db_path).unwrap();
    let after: Vec<(i64,)> = c.exec_rows("SELECT x FROM t ORDER BY x");
    let ic: Vec<(String,)> = c.exec_rows("PRAGMA integrity_check");
    let after: Vec<i64> = after.into_iter().map(|r| r.0).collect();
    // FULL commits 4 and 5 must survive. Under FULL before, 1..3 must too.
    let ok = after.contains(&4)
        && after.contains(&5)
        && (sync_before != "FULL" || (1..=3).all(|i| after.contains(&i)))
        && ic == vec![("ok".to_string(),)];
    eprintln!(
        "{} {tag}: ck1 {r1s} ins4 {:?} ck2 {:?} ins5 {:?} live {:?} after {after:?} ic {:?}",
        if ok { "ok  " } else { "LOSS" },
        r4.is_ok(),
        r2,
        r5.is_ok(),
        live.len(),
        ic
    );
}

#[test]
fn ckpt_fsync_probe() {
    for mvcc in [false, true] {
        for target in ["", "-wal", "-log"] {
            if target == "-log" && !mvcc {
                continue;
            }
            for sync_before in ["FULL", "NORMAL"] {
                for ck in ["PASSIVE", "TRUNCATE"] {
                    for failure in MODES {
                        run(mvcc, target, sync_before, ck, failure);
                    }
                }
            }
        }
    }
}

#[test]
fn ckpt_fsync_probe_one() {
    for (target, failure) in [("", SyncFailure::Returned), ("-wal", SyncFailure::Returned), ("", SyncFailure::Completion)] {
        let db_path = format!("ckpt-one-{}-{failure:?}.db", target.replace('-', ""));
        let io = Arc::new(UnreliableIo::new());
        let db = Database::open_file_with_flags(io.clone(), &db_path, OpenFlags::default(), DatabaseOpts::new(), None, Arc::new(SqliteDialect)).unwrap();
        let w = db.connect(ConnectOpts::new(SessionRole::Superuser)).unwrap();
        w.execute("PRAGMA synchronous=NORMAL").unwrap();
        w.execute("CREATE TABLE t(x INTEGER PRIMARY KEY)").unwrap();
        for i in 1..=3 { w.execute(format!("INSERT INTO t VALUES ({i})")).unwrap(); }
        io.fail_next_sync(&format!("{db_path}{target}"), failure);
        let mut stmt = w.prepare("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        let mut rows = Vec::new();
        let r = stmt.run_with_row_callback(|row| { rows.push(format!("{:?}", row.get_values().collect::<Vec<_>>())); Ok(()) });
        eprintln!("ONE target={target:?} {failure:?}: result {r:?} rows {rows:?} wal_unsynced={} db_unsynced={}", io.has_unsynced_writes(&format!("{db_path}-wal")), io.has_unsynced_writes(&db_path));
    }
}
