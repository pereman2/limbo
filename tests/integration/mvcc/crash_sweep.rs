// Scratch probe, not for commit: after each operation of a random workload,
// recover every power-loss image that keeps all or none of the unsynced
// writes of each file, and check that the result is a state of the history
// at or after the last FULL acknowledged commit.
use crate::common::ExecRows;
use crate::unreliable_io::UnreliableIo;
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::sync::Arc;
use turso_core::{ConnectOpts, Database, DatabaseOpts, OpenFlags, SessionRole};
use turso_sqlite::SqliteDialect;

type Rows = (
    Vec<(i64, i64, i64)>,
    Vec<(String, String)>,
    Vec<(i64, i64)>,
    Vec<(String, i64, i64)>,
    Vec<(i64, i64)>,
    Vec<(String, i64)>,
);

fn rows(conn: &Arc<turso_core::Connection>) -> Rows {
    (
        conn.exec_rows("SELECT k, v, length(p) FROM t ORDER BY k"),
        conn.exec_rows(
            "SELECT name, sql FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY name",
        ),
        conn.exec_rows("SELECT v, k FROM t INDEXED BY tv ORDER BY v, k"),
        {
            let tables: Vec<(String,)> = conn.exec_rows(
                "SELECT name FROM sqlite_schema WHERE type = 'table' AND name LIKE 'u%' ORDER BY name",
            );
            tables
                .into_iter()
                .map(|(name,)| {
                    let (n, sum): (i64, i64) = conn
                        .exec_rows(&format!("SELECT count(*), coalesce(sum(a), 0) FROM {name}"))
                        .into_iter()
                        .next()
                        .unwrap();
                    (name, n, sum)
                })
                .collect()
        },
        conn.exec_rows("SELECT id, x FROM a ORDER BY id"),
        conn.exec_rows("SELECT name, seq FROM sqlite_sequence ORDER BY name"),
    )
}

/// The next value of sequence `s` on a recovered database. It must be above
/// every value that `nextval` returned under FULL before the crash.
fn next_seq(conn: &Arc<turso_core::Connection>) -> i64 {
    let v: Vec<(i64,)> = conn.exec_rows("SELECT nextval('s')");
    v[0].0
}

fn integrity(conn: &Arc<turso_core::Connection>) -> Vec<(String,)> {
    conn.exec_rows("PRAGMA integrity_check")
}

fn run_seed(seed: u64, n_ops: usize) -> Result<(), String> {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let db_path = format!("crash-sweep-{seed}.db");
    let mut io = Arc::new(UnreliableIo::new());
    let auto_ck = seed % 2 == 1;
    let open = |io: &Arc<UnreliableIo>| {
        Database::open_file_with_flags(
            io.clone(),
            &db_path,
            OpenFlags::default(),
            DatabaseOpts::new().with_experimental_mvcc_passive_checkpoint(true),
            None,
            Arc::new(SqliteDialect),
        )
        .unwrap()
    };
    let mut db = open(&io);
    let mut w = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    w.execute("PRAGMA journal_mode = 'mvcc'").unwrap();
    let set_ck = |w: &Arc<turso_core::Connection>| {
        if auto_ck {
            w.execute("PRAGMA mvcc_checkpoint_threshold = 1").unwrap();
        } else {
            w.disable_mvcc_auto_checkpoint().unwrap();
        }
    };
    set_ck(&w);
    w.execute("CREATE TABLE t(k INTEGER PRIMARY KEY, v INTEGER, p BLOB)")
        .unwrap();
    w.execute("CREATE INDEX tv ON t(v)").unwrap();
    w.execute("CREATE TABLE a(id INTEGER PRIMARY KEY AUTOINCREMENT, x)")
        .unwrap();
    w.execute("CREATE SEQUENCE s").unwrap();
    let mut max_full_seq = 0i64;
    let mut max_full_seq_prev = 0i64;
    w.execute("PRAGMA wal_checkpoint(PASSIVE)").unwrap();
    io.mark_all_durable();
    let mut ddl_n = 0;
    let mut r = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    let mut reader_open = false;
    let mut w2 = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    let mut w2_open = false;
    let mut history: Vec<Rows> = vec![rows(&w)];
    let mut floor = 0usize;
    let mut log = Vec::new();
    let mut next_v = 1i64;
    for step in 0..n_ops {
        let choice = rng.random_range(0..100);
        let choice = if rng.random_bool(0.2) { 99 } else { choice };
        let armed = ["-log", "-wal", ""][rng.random_range(0..3)];
        let armed_path = format!("{db_path}{armed}");
        io.arm_crash_on_sync(&armed_path);
        let sync = if rng.random_bool(0.5) {
            "FULL"
        } else {
            "NORMAL"
        };
        let k = rng.random_range(1..7);
        let op: String;
        let seq_op = rng.random_bool(0.15);
        if seq_op {
            w.execute(format!("PRAGMA synchronous={sync}")).unwrap();
            match rng.random_range(0..3) {
                0 => {
                    let v: Vec<(i64,)> = w.exec_rows("SELECT nextval('s')");
                    let v = v[0].0;
                    if sync == "FULL" {
                        max_full_seq = max_full_seq.max(v);
                    }
                    op = format!("{sync} nextval -> {v}");
                }
                1 => {
                    w.execute(format!("INSERT INTO a(x) VALUES ({k})")).unwrap();
                    op = format!("{sync} autoincrement insert x={k}");
                }
                _ => {
                    w.execute("DELETE FROM a WHERE id = (SELECT max(id) FROM a)")
                        .unwrap();
                    op = format!("{sync} autoincrement delete max");
                }
            }
        } else if choice < 45 {
            w.execute(format!("PRAGMA synchronous={sync}")).unwrap();
            let v = next_v;
            next_v += 1;
            let plen = if rng.random_bool(0.2) { 6000 } else { 8 };
            op = format!("{sync} upsert k={k} v={v} plen={plen}");
            w.execute(format!(
                "INSERT INTO t VALUES ({k}, {v}, zeroblob({plen})) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p"
            ))
            .unwrap();
        } else if choice < 55 {
            w.execute(format!("PRAGMA synchronous={sync}")).unwrap();
            op = format!("{sync} delete k={k}");
            w.execute(format!("DELETE FROM t WHERE k = {k}")).unwrap();
        } else if choice < 60 {
            w.execute(format!("PRAGMA synchronous={sync}")).unwrap();
            ddl_n += 1;
            let tables: Vec<(String,)> = w.exec_rows(
                "SELECT name FROM sqlite_schema WHERE type = 'table' AND name LIKE 'u%' ORDER BY name",
            );
            let indexes: Vec<(String,)> = w.exec_rows(
                "SELECT name FROM sqlite_schema WHERE type = 'index' AND name LIKE 'ui%' ORDER BY name",
            );
            let pick = rng.random_range(0..5);
            if !tables.is_empty() && pick == 0 {
                let name = &tables[rng.random_range(0..tables.len())].0;
                w.execute(format!("DROP TABLE {name}")).unwrap();
                op = format!("{sync} drop {name}");
            } else if !tables.is_empty() && pick == 1 {
                let name = &tables[rng.random_range(0..tables.len())].0;
                w.execute(format!("CREATE INDEX ui{ddl_n} ON {name}(b)"))
                    .unwrap();
                op = format!("{sync} create index ui{ddl_n} on {name}");
            } else if !indexes.is_empty() && pick == 2 {
                let name = &indexes[rng.random_range(0..indexes.len())].0;
                w.execute(format!("DROP INDEX {name}")).unwrap();
                op = format!("{sync} drop index {name}");
            } else if !tables.is_empty() && pick == 3 {
                let name = &tables[rng.random_range(0..tables.len())].0;
                w.execute(format!(
                    "ALTER TABLE {name} ADD COLUMN c{ddl_n} DEFAULT {ddl_n}"
                ))
                .unwrap();
                // A crash can land between the two commits of this step.
                history.push(rows(&w));
                w.execute(format!(
                    "INSERT INTO {name}(a, b) VALUES ({}, 'y')",
                    100 + ddl_n
                ))
                .unwrap();
                op = format!("{sync} alter {name} add c{ddl_n} and insert");
            } else {
                w.execute(format!("CREATE TABLE u{ddl_n}(a INTEGER PRIMARY KEY, b)"))
                    .unwrap();
                // A crash can land between the two commits of this step.
                history.push(rows(&w));
                w.execute(format!("INSERT INTO u{ddl_n} VALUES (1, 'x')"))
                    .unwrap();
                op = format!("{sync} create u{ddl_n} and insert");
            }
        } else if choice < 75 {
            w.execute(format!("PRAGMA synchronous={sync}")).unwrap();
            let res = w.execute("PRAGMA wal_checkpoint(PASSIVE)");
            op = format!("{sync} checkpoint passive -> {:?}", res.is_ok());
        } else if choice < 80 {
            w.execute(format!("PRAGMA synchronous={sync}")).unwrap();
            let res = w.execute("PRAGMA wal_checkpoint(TRUNCATE)");
            op = format!("{sync} checkpoint truncate -> {res:?}");
        } else if choice < 86 {
            // Process crash: the page cache survives, so every write stays.
            drop(w);
            drop(r);
            drop(w2);
            drop(db);
            reader_open = false;
            w2_open = false;
            db = open(&io);
            w = db
                .connect(ConnectOpts::new(SessionRole::Superuser))
                .unwrap();
            set_ck(&w);
            r = db
                .connect(ConnectOpts::new(SessionRole::Superuser))
                .unwrap();
            w2 = db
                .connect(ConnectOpts::new(SessionRole::Superuser))
                .unwrap();
            op = "process crash and reopen".into();
        } else if choice < 89 {
            // Power loss, then keep working on the recovered image.
            let mask = rng.random_range(0..8u32);
            let kept: Vec<&str> = [".db", "-wal", "-log"]
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, s)| *s)
                .collect();
            let image = io.image_keeping(&kept);
            drop(w);
            drop(r);
            drop(w2);
            drop(db);
            reader_open = false;
            w2_open = false;
            io = Arc::new(UnreliableIo::seeded(&image));
            // A second power loss at the first fsync of recovery's own writes.
            let rec_armed = ["-log", "-wal", ""][rng.random_range(0..3)];
            io.arm_crash_on_sync(&format!("{db_path}{rec_armed}"));
            db = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open(&io))) {
                Ok(db) => db,
                Err(_) => {
                    return Err(format!(
                        "seed {seed}: power loss and continue, kept {kept:?}: open panicked\n{}",
                        log.join("\n")
                    ))
                }
            };
            w = db
                .connect(ConnectOpts::new(SessionRole::Superuser))
                .unwrap();
            set_ck(&w);
            r = db
                .connect(ConnectOpts::new(SessionRole::Superuser))
                .unwrap();
            w2 = db
                .connect(ConnectOpts::new(SessionRole::Superuser))
                .unwrap();
            let ic = integrity(&w);
            let recovered = rows(&w);
            if ic != vec![("ok".to_string(),)] || !history[floor..].contains(&recovered) {
                return Err(format!(
                    "seed {seed}: power loss and continue, kept {kept:?}: integrity {ic:?} recovered {recovered:?}, allowed {:?}\n{}",
                    &history[floor..],
                    log.join("\n")
                ));
            }
            if let Some(snap) = io.take_crash_snapshot() {
                eprintln!("RECOVERY FSYNC seed {seed} step {step} armed {rec_armed:?}");
                let again = crate::unreliable_io::recover_files(&db_path, &snap.files)
                    .map_err(|e| e.to_string())
                    .and_then(|(_dir, conn)| {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            (integrity(&conn), rows(&conn))
                        }))
                        .map_err(|_| "read panicked".to_string())
                    });
                match again {
                    Ok((ic, again)) if ic == vec![("ok".to_string(),)] && history[floor..].contains(&again) => {}
                    other => {
                        return Err(format!(
                            "seed {seed}: crash during recovery at fsync of {rec_armed:?}, kept {kept:?}: {other:?}, allowed {:?}\n{}",
                            &history[floor..],
                            log.join("\n")
                        ))
                    }
                }
            }
            io.disarm_crash();
            history = vec![recovered];
            floor = 0;
            op = format!("power loss keeping {kept:?} and continue");
        } else if choice < 92 {
            if reader_open {
                r.execute("COMMIT").unwrap();
                op = "reader end".into();
            } else {
                r.execute("BEGIN").unwrap();
                let _ = rows(&r);
                op = "reader begin".into();
            }
            reader_open = !reader_open;
        } else if choice >= 96 {
            // A second writer whose transaction stays open across steps.
            if !w2_open {
                let v = next_v;
                next_v += 1;
                w2.execute("BEGIN CONCURRENT").unwrap();
                // Keys 7 to 9 belong to this writer, so it has no conflict with `w`.
                let k = k + 6;
                let res = w2.execute(format!(
                    "INSERT INTO t VALUES ({k}, {v}, zeroblob(16)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p"
                ));
                op = format!("w2 begin upsert k={k} v={v} -> {res:?}");
                w2_open = true;
            } else {
                w2.execute(format!("PRAGMA synchronous={sync}")).unwrap();
                let res = w2.execute("COMMIT");
                if res.is_err() {
                    let _ = w2.execute("ROLLBACK");
                }
                op = format!(
                    "{sync} w2 commit -> {}",
                    if res.is_ok() {
                        "Ok".to_string()
                    } else {
                        format!("{res:?}")
                    }
                );
                if std::env::var("SWEEP_VERBOSE").is_ok() {
                    eprintln!("W2 {op}");
                }
                w2_open = false;
            }
        } else {
            w.execute(format!("PRAGMA synchronous={sync}")).unwrap();
            let k2 = rng.random_range(1..7);
            let v = next_v;
            next_v += 1;
            w.execute("BEGIN CONCURRENT").unwrap();
            w.execute(format!(
                "INSERT INTO t VALUES ({k}, {v}, zeroblob(8)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p"
            ))
            .unwrap();
            w.execute(format!("DELETE FROM t WHERE k = {k2} AND k != {k}"))
                .unwrap();
            w.execute("COMMIT").unwrap();
            op = format!("{sync} txn upsert k={k} v={v} delete k={k2}");
        }
        let floor_before = floor;
        let seq_floor_before = max_full_seq_prev;
        max_full_seq_prev = max_full_seq;
        let live = rows(&w);
        let changed = history.last() != Some(&live);
        if changed {
            history.push(live.clone());
        }
        // A FULL commit that changed rows fsyncs the log, which makes every
        // earlier record durable too. A FULL commit with no change writes nothing.
        if changed
            && (op.starts_with("FULL upsert")
                || op.starts_with("FULL delete")
                || op.starts_with("FULL txn")
                || op.starts_with("FULL w2 commit -> Ok")
                || op.starts_with("FULL autoincrement"))
        {
            floor = history.len() - 1;
        }
        log.push(format!("{step}: {op} live={live:?}"));
        if let Some(snap) = io.take_crash_snapshot() {
            let recovered = match crate::unreliable_io::recover_files(&db_path, &snap.files) {
                Ok((_dir, conn)) => {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let ic = integrity(&conn);
                        assert_eq!(ic, vec![("ok".to_string(),)], "integrity_check");
                        let rows = rows(&conn);
                        let next = next_seq(&conn);
                        assert!(
                            next > seq_floor_before,
                            "nextval {next} repeats a FULL value <= {seq_floor_before}"
                        );
                        rows
                    })) {
                        Ok(rows) => rows,
                        Err(_) => {
                            return Err(format!(
                                "seed {seed}: torn {armed:?}: read panicked\n{}",
                                log.join("\n")
                            ))
                        }
                    }
                }
                Err(e) => {
                    return Err(format!(
                        "seed {seed}: torn {armed:?}: open failed: {e}\n{}",
                        log.join("\n")
                    ))
                }
            };
            // The snapshot is taken at the start of an fsync inside this step,
            // so the step itself may or may not be in it.
            let lo = floor_before;
            if !history[lo..].contains(&recovered) {
                return Err(format!(
                    "seed {seed}: torn crash at fsync of {armed:?} recovered {recovered:?}, allowed {:?}\n{}",
                    &history[lo..],
                    log.join("\n")
                ));
            }
        }
        io.disarm_crash();
        for mask in 0..8u32 {
            let kept: Vec<&str> = [".db", "-wal", "-log"]
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, s)| *s)
                .collect();
            let recovered = match io.crash_keeping_unsynced_and_recover(&db_path, &kept) {
                Ok((_dir, conn)) => {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let ic = integrity(&conn);
                        assert_eq!(ic, vec![("ok".to_string(),)], "integrity_check");
                        let rows = rows(&conn);
                        let next = next_seq(&conn);
                        assert!(
                            next > max_full_seq,
                            "nextval {next} repeats a FULL value <= {max_full_seq}"
                        );
                        rows
                    })) {
                        Ok(rows) => rows,
                        Err(_) => {
                            return Err(format!(
                                "seed {seed}: read after recovery panicked, kept {kept:?}\n{}",
                                log.join("\n")
                            ))
                        }
                    }
                }
                Err(e) => {
                    return Err(format!(
                        "seed {seed}: open failed, kept {kept:?}: {e}\n{}",
                        log.join("\n")
                    ))
                }
            };
            if !history[floor..].contains(&recovered) {
                return Err(format!(
                    "seed {seed}: kept {kept:?} recovered {recovered:?}, allowed {:?}\n{}",
                    &history[floor..],
                    log.join("\n")
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn crash_sweep() {
    let seeds: u64 = std::env::var("SWEEP_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(50);
    let start: u64 = std::env::var("SWEEP_START")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut fails = Vec::new();
    for seed in start..start + seeds {
        if let Err(e) = run_seed(
            seed,
            std::env::var("SWEEP_OPS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(30),
        ) {
            eprintln!("{e}\n");
            fails.push(seed);
        }
    }
    assert!(fails.is_empty(), "failing seeds: {fails:?}");
}
