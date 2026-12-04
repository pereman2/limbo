use crate::common::ExecRows;
use crate::unreliable_io::UnreliableIo;
use std::sync::Arc;
use turso_core::{ConnectOpts, Database, DatabaseOpts, OpenFlags, SessionRole};
use turso_sqlite::SqliteDialect;

fn run(
    reader: bool,
    second_ddl: bool,
    image: &str,
    ck_sync: &str,
    ck_mode: &str,
) -> Vec<(String,)> {
    let db_path = format!("crash-min-{reader}-{second_ddl}-{image}-{ck_sync}-{ck_mode}.db");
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
    w.execute("CREATE TABLE t(k INTEGER PRIMARY KEY, v INTEGER)")
        .unwrap();
    w.execute("CREATE INDEX tv ON t(v)").unwrap();
    w.execute("PRAGMA wal_checkpoint(PASSIVE)").unwrap();
    io.mark_all_durable();
    let r = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    if reader {
        r.execute("BEGIN").unwrap();
        let _: Vec<(i64, i64)> = r.exec_rows("SELECT k, v FROM t");
    }
    w.execute("PRAGMA synchronous=FULL").unwrap();
    w.execute("CREATE TABLE u1(a INTEGER PRIMARY KEY, b)")
        .unwrap();
    w.execute("INSERT INTO u1 VALUES (1, 'x')").unwrap();
    w.execute(format!("PRAGMA synchronous={ck_sync}")).unwrap();
    let ck = w.execute(format!("PRAGMA wal_checkpoint({ck_mode})"));
    w.execute("PRAGMA synchronous=FULL").unwrap();
    eprintln!("truncate -> {ck:?}");
    if second_ddl {
        if image == "torn" {
            io.arm_crash_on_sync(&format!("{db_path}-log"));
        }
        w.execute("CREATE TABLE u2(a INTEGER PRIMARY KEY, b)")
            .unwrap();
        w.execute("INSERT INTO u2 VALUES (1, 'x')").unwrap();
    }
    let files = match image {
        "torn" => io.take_crash_snapshot().map(|s| s.files).unwrap(),
        "strict" => io.durable_files(),
        _ => io.files_all(),
    };
    let (_d, c) = crate::unreliable_io::recover_files(&db_path, &files).unwrap();
    let ic: Vec<(String,)> = c.exec_rows("PRAGMA integrity_check");
    let names: Vec<(String,)> = c.exec_rows("SELECT name FROM sqlite_schema ORDER BY name");
    eprintln!("reader={reader} second_ddl={second_ddl} image={image} ck={ck_sync} {ck_mode} -> {ck:?}: ic={ic:?}");
    ic
}

#[test]
fn crash_min() {
    for (s, m) in [
        ("NORMAL", "TRUNCATE"),
        ("FULL", "TRUNCATE"),
        ("NORMAL", "RESTART"),
        ("NORMAL", "PASSIVE"),
        ("NORMAL", "FULL"),
    ] {
        run(true, true, "strict", s, m);
    }
    run(true, false, "strict", "NORMAL", "TRUNCATE");
}
