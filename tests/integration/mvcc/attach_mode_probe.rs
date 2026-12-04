use crate::common::ExecRows;
use std::sync::Arc;
use turso_core::{ConnectOpts, Database, DatabaseOpts, OpenFlags, PlatformIO, SessionRole};
use turso_sqlite::SqliteDialect;

fn open(path: &str) -> Arc<Database> {
    Database::open_file_with_flags(Arc::new(PlatformIO::new().unwrap()), path, OpenFlags::default(),
        DatabaseOpts::new().with_attach(true), None, Arc::new(SqliteDialect)).unwrap()
}

#[test]
fn attach_mode_probe() {
    for (variant, ck, attach_first) in [("no checkpoint", "", false), ("attach first", "", true), ("attach first + truncate", "PRAGMA aux.wal_checkpoint(TRUNCATE)", true)] {
        let dir = tempfile::TempDir::new().unwrap();
        let main = dir.path().join("main.db");
        let aux = dir.path().join("aux.db");
        {
            let db = open(main.to_str().unwrap());
            let c = db.connect(ConnectOpts::new(SessionRole::Superuser)).unwrap();
            if attach_first {
                c.execute(format!("ATTACH '{}' AS aux", aux.display())).unwrap();
                c.execute("PRAGMA journal_mode = 'mvcc'").unwrap();
            } else {
                c.execute("PRAGMA journal_mode = 'mvcc'").unwrap();
                c.execute(format!("ATTACH '{}' AS aux", aux.display())).unwrap();
            }
            let m: Vec<(String,)> = c.exec_rows("PRAGMA aux.journal_mode = 'mvcc'");
            c.execute("CREATE TABLE aux.t(x)").unwrap();
            c.execute("INSERT INTO aux.t VALUES (1)").unwrap();
            if !ck.is_empty() {
                c.execute(ck).unwrap();
            }
            let m2: Vec<(String,)> = c.exec_rows("PRAGMA aux.journal_mode");
            eprintln!("PROBE {variant}: set -> {m:?}, now {m2:?}");
            c.close().unwrap();
        }
        let db = open(main.to_str().unwrap());
        let c = db.connect(ConnectOpts::new(SessionRole::Superuser)).unwrap();
        let r = c.execute(format!("ATTACH '{}' AS aux", aux.display()));
        let rows = if r.is_ok() { { let v: Vec<(i64,)> = c.exec_rows("SELECT x FROM aux.t"); format!("{v:?}") } } else { String::new() };
        let hdr = std::fs::read(&aux).unwrap();
        eprintln!("PROBE {variant}: reattach -> {r:?} {rows} aux header bytes 18,19 = {:?} size {}", hdr.get(18..20), hdr.len());
    }
}

#[test]
fn attach_mixed_mode_probe() {
    let dir = tempfile::TempDir::new().unwrap();
    let main = dir.path().join("main.db");
    let aux = dir.path().join("aux.db");
    {
        let db = open(main.to_str().unwrap());
        let c = db.connect(ConnectOpts::new(SessionRole::Superuser)).unwrap();
        c.execute(format!("ATTACH '{}' AS aux", aux.display())).unwrap();
        c.execute("PRAGMA journal_mode = 'mvcc'").unwrap();
        c.execute("CREATE TABLE m(x)").unwrap();
        c.execute("CREATE TABLE aux.t(x)").unwrap();
        let r1 = c.execute("BEGIN");
        let r2 = c.execute("INSERT INTO m VALUES (1)");
        let r3 = c.execute("INSERT INTO aux.t VALUES (1)");
        let r4 = c.execute("COMMIT");
        let r5 = c.execute("BEGIN CONCURRENT");
        let r6 = c.execute("INSERT INTO aux.t VALUES (2)");
        let r7 = c.execute("COMMIT");
        eprintln!("MIXED txn: {r1:?} {r2:?} {r3:?} {r4:?} concurrent: {r5:?} {r6:?} {r7:?}");
        let modes: Vec<(String,)> = c.exec_rows("PRAGMA aux.journal_mode");
        let rows: Vec<(i64,)> = c.exec_rows("SELECT x FROM aux.t");
        eprintln!("MIXED aux mode {modes:?} rows {rows:?}");
        c.close().unwrap();
    }
    let db = open(aux.to_str().unwrap());
    let c = db.connect(ConnectOpts::new(SessionRole::Superuser)).unwrap();
    let rows: Vec<(i64,)> = c.exec_rows("SELECT x FROM t");
    let ic: Vec<(String,)> = c.exec_rows("PRAGMA integrity_check");
    eprintln!("MIXED aux opened alone: rows {rows:?} ic {ic:?}");
}
