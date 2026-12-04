use crate::common::ExecRows;
use std::sync::Arc;
use turso_core::{ConnectOpts, Database, DatabaseOpts, OpenFlags, SessionRole, MemoryIO};
use turso_sqlite::SqliteDialect;

fn open(io: &Arc<MemoryIO>, passive: bool) -> Arc<Database> {
    Database::open_file_with_flags(io.clone(), "leak.db", OpenFlags::default(),
        DatabaseOpts::new().with_experimental_mvcc_passive_checkpoint(passive), None, Arc::new(SqliteDialect)).unwrap()
}

fn ic(c: &Arc<turso_core::Connection>) -> String {
    let r: Vec<(String,)> = c.exec_rows("PRAGMA integrity_check");
    r[0].0.replace('\n', " ")
}

#[test]
fn reopen_leak_probe() {
    for (ck, index, write_passive, reopen_passive) in [("TRUNCATE", true, false, false), ("TRUNCATE", false, false, false), ("TRUNCATE", true, true, true), ("TRUNCATE", true, true, false)] {
        let io = Arc::new(MemoryIO::new());
        let db = open(&io, write_passive);
        let w = db.connect(ConnectOpts::new(SessionRole::Superuser)).unwrap();
        w.execute("PRAGMA journal_mode = 'mvcc'").unwrap();
        w.disable_mvcc_auto_checkpoint().unwrap();
        w.execute("CREATE TABLE t(k INTEGER PRIMARY KEY, v INTEGER, p BLOB)").unwrap();
        if index {
            w.execute("CREATE INDEX tv ON t(v)").unwrap();
        }
        w.execute(format!("PRAGMA wal_checkpoint({})", if write_passive { "PASSIVE" } else { "TRUNCATE" })).unwrap();
        let w2 = db.connect(ConnectOpts::new(SessionRole::Superuser)).unwrap();
        w.execute("INSERT INTO t VALUES (2, 3, zeroblob(6000))").unwrap();
        w.execute(format!("PRAGMA wal_checkpoint({})", if write_passive { "PASSIVE" } else { "TRUNCATE" })).unwrap();
        w.execute("CREATE TABLE u1(a INTEGER PRIMARY KEY, b)").unwrap();
        w.execute("UPDATE t SET v = 11, p = zeroblob(8) WHERE k = 2").unwrap();
        w2.execute("BEGIN CONCURRENT").unwrap();
        w2.execute("INSERT INTO t VALUES (12, 12, zeroblob(16))").unwrap();
        let r = w.execute(format!("PRAGMA wal_checkpoint({ck})"));
        w2.execute("COMMIT").unwrap();
        w.execute("CREATE TABLE u2(a)").unwrap();
        let live = ic(&w);
        drop(w);
        drop(w2);
        drop(db);
        let db = open(&io, reopen_passive);
        let c = db.connect(ConnectOpts::new(SessionRole::Superuser)).unwrap();
        eprintln!("PROBE {ck} index={index} write_passive={write_passive} reopen_passive={reopen_passive}: checkpoint {r:?} live {live} after reopen {}", ic(&c));
    }
}
