// Scratch: minimize sweep seed 26.
use crate::common::ExecRows;
use crate::unreliable_io::UnreliableIo;
use std::sync::Arc;
use turso_core::{ConnectOpts, Database, DatabaseOpts, OpenFlags, SessionRole};
use turso_sqlite::SqliteDialect;

fn run(tag: &str, steps: &[&str]) -> bool {
    let db_path = format!("crash-min2-{tag}.db");
    let mut io = Arc::new(UnreliableIo::new());
    let mut db = Database::open_file_with_flags(
        io.clone(),
        &db_path,
        OpenFlags::default(),
        DatabaseOpts::new().with_experimental_mvcc_passive_checkpoint(true),
        None,
        Arc::new(SqliteDialect),
    )
    .unwrap();
    let mut w = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    w.execute("PRAGMA journal_mode = 'mvcc'").unwrap();
    w.disable_mvcc_auto_checkpoint().unwrap();
    w.execute("CREATE TABLE t(k INTEGER PRIMARY KEY, v INTEGER, p BLOB)")
        .unwrap();
    w.execute("CREATE INDEX tv ON t(v)").unwrap();
    w.execute("PRAGMA wal_checkpoint(PASSIVE)").unwrap();
    io.mark_all_durable();
    let mut w2 = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    let mut out = Vec::new();
    for s in steps {
        if *s == "REOPEN" {
            let image = io.image_keeping(&[".db"]);
            drop(w);
            drop(w2);
            drop(db);
            io = Arc::new(UnreliableIo::seeded(&image));
            db = Database::open_file_with_flags(
                io.clone(),
                &db_path,
                OpenFlags::default(),
                DatabaseOpts::new().with_experimental_mvcc_passive_checkpoint(true),
                None,
                Arc::new(SqliteDialect),
            )
            .unwrap();
            w = db
                .connect(ConnectOpts::new(SessionRole::Superuser))
                .unwrap();
            w.disable_mvcc_auto_checkpoint().unwrap();
            w2 = db
                .connect(ConnectOpts::new(SessionRole::Superuser))
                .unwrap();
            out.push("REOPEN".into());
            continue;
        }
        let (conn, sql) = match s.strip_prefix("w2:") {
            Some(sql) => (&w2, sql),
            None => (&w, *s),
        };
        let res = conn.execute(sql);
        out.push(format!(
            "{sql} -> {:?}",
            res.is_ok().then_some("ok").ok_or(res.err())
        ));
    }
    let (_d, c) = io.crash_now_and_recover(&db_path).unwrap();
    let ic: Vec<(String,)> = c.exec_rows("PRAGMA integrity_check");
    if std::env::var("MIN_VERBOSE").is_ok() {
        eprintln!("{tag}: ic={ic:?}\n   {}", out.join("\n   "));
    }
    ic != vec![("ok".to_string(),)]
}

#[test]
fn crash_min2() {
    let full = [
        "REOPEN",
        "w2:BEGIN CONCURRENT",
        "w2:INSERT INTO t VALUES (7, 1, zeroblob(16)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "w2:PRAGMA synchronous=NORMAL",
        "w2:COMMIT",
        "w2:BEGIN CONCURRENT",
        "w2:INSERT INTO t VALUES (12, 2, zeroblob(16)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "PRAGMA synchronous=NORMAL",
        "INSERT INTO t VALUES (2, 3, zeroblob(6000)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "w2:PRAGMA synchronous=NORMAL",
        "w2:COMMIT",
        "PRAGMA synchronous=FULL",
        "PRAGMA wal_checkpoint(PASSIVE)",
        "PRAGMA synchronous=NORMAL",
        "INSERT INTO t VALUES (1, 4, zeroblob(8)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "INSERT INTO t VALUES (3, 5, zeroblob(8)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "INSERT INTO t VALUES (6, 6, zeroblob(8)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "PRAGMA synchronous=FULL",
        "INSERT INTO t VALUES (6, 7, zeroblob(8)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "INSERT INTO t VALUES (3, 8, zeroblob(8)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "w2:BEGIN CONCURRENT",
        "w2:INSERT INTO t VALUES (7, 9, zeroblob(16)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "INSERT INTO t VALUES (3, 10, zeroblob(8)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "PRAGMA synchronous=NORMAL",
        "DELETE FROM t WHERE k = 5",
        "w2:PRAGMA synchronous=FULL",
        "w2:COMMIT",
        "CREATE TABLE u1(a INTEGER PRIMARY KEY, b)",
        "INSERT INTO u1 VALUES (1, 'x')",
        "INSERT INTO t VALUES (2, 11, zeroblob(8)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "w2:BEGIN CONCURRENT",
        "w2:INSERT INTO t VALUES (12, 12, zeroblob(16)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "PRAGMA synchronous=FULL",
        "PRAGMA wal_checkpoint(TRUNCATE)",
        "PRAGMA synchronous=NORMAL",
        "INSERT INTO t VALUES (4, 13, zeroblob(6000)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p",
        "w2:PRAGMA synchronous=NORMAL",
        "w2:COMMIT",
        "PRAGMA synchronous=FULL",
        "ALTER TABLE u1 ADD COLUMN c2 DEFAULT 2",
        "INSERT INTO u1(a, b) VALUES (102, 'y')",
    ];
    assert!(run("full", &full));
    let mut cur: Vec<&str> = full.to_vec();
    let mut changed = true;
    while changed {
        changed = false;
        let mut i = cur.len();
        while i > 0 {
            i -= 1;
            let mut cand = cur.clone();
            cand.remove(i);
            if run(&format!("try{}", cand.len()), &cand) {
                cur = cand;
                changed = true;
            }
        }
    }
    std::env::set_var("MIN_VERBOSE", "1");
    run("minimal", &cur);
}
