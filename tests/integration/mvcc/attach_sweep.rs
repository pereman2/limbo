// Scratch probe, not for commit: power-loss images of a main and an attached
// MVCC database after each step of a random workload on the attached one.
use crate::common::ExecRows;
use crate::unreliable_io::UnreliableIo;
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use std::collections::HashMap;
use std::sync::Arc;
use turso_core::{ConnectOpts, Database, DatabaseOpts, OpenFlags, PlatformIO, SessionRole};
use turso_sqlite::SqliteDialect;

type Rows = (Vec<(i64, i64, i64)>, Vec<(String,)>);

fn opts() -> DatabaseOpts {
    DatabaseOpts::new()
        .with_attach(true)
        .with_experimental_mvcc_passive_checkpoint(true)
}

fn rows(c: &Arc<turso_core::Connection>) -> Rows {
    (
        c.exec_rows("SELECT k, v, length(p) FROM aux.t ORDER BY k"),
        c.exec_rows(
            "SELECT name FROM aux.sqlite_schema WHERE name NOT LIKE 'sqlite_%' ORDER BY name",
        ),
    )
}

fn check(c: &Arc<turso_core::Connection>) -> Result<Rows, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let a: Vec<(String,)> = c.exec_rows("PRAGMA main.integrity_check");
        let b: Vec<(String,)> = c.exec_rows("PRAGMA aux.integrity_check");
        (a, b, rows(c))
    }))
    .map_err(|_| "read panicked".to_string())
    .and_then(|(a, b, r)| {
        let ok = vec![("ok".to_string(),)];
        if a == ok && b == ok {
            Ok(r)
        } else {
            Err(format!("integrity main {a:?} aux {b:?}"))
        }
    })
}

fn recover(main: &str, aux: &str, files: &HashMap<String, Vec<u8>>) -> Result<Rows, String> {
    let dir = tempfile::TempDir::new().unwrap();
    for (path, bytes) in files {
        std::fs::write(dir.path().join(path), bytes).unwrap();
    }
    let main_p = dir.path().join(main);
    let aux_p = dir.path().join(aux);
    let db = Database::open_file_with_flags(
        Arc::new(PlatformIO::new().unwrap()),
        main_p.to_str().unwrap(),
        OpenFlags::default(),
        opts(),
        None,
        Arc::new(SqliteDialect),
    )
    .map_err(|e| format!("open main: {e}"))?;
    let c = db
        .connect(ConnectOpts::new(SessionRole::Superuser))
        .unwrap();
    c.execute(format!("ATTACH '{}' AS aux", aux_p.display()))
        .map_err(|e| format!("attach: {e}"))?;
    check(&c)
}

fn run_seed(seed: u64, n_ops: usize) -> Result<(), String> {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let main = format!("att-{seed}.db");
    let aux = format!("att-{seed}-aux.db");
    let io = Arc::new(UnreliableIo::new());
    let open = |first: bool| {
        let db = Database::open_file_with_flags(
            io.clone(),
            &main,
            OpenFlags::default(),
            opts(),
            None,
            Arc::new(SqliteDialect),
        )
        .unwrap();
        let c = db
            .connect(ConnectOpts::new(SessionRole::Superuser))
            .unwrap();
        if first {
            // An attached database takes the journal mode of main when it is new.
            c.execute("PRAGMA journal_mode = 'mvcc'").unwrap();
        }
        c.execute(format!("ATTACH '{aux}' AS aux")).unwrap();
        let _ = c.disable_mvcc_auto_checkpoint();
        (db, c)
    };
    let (mut db, mut w) = open(true);
    w.disable_mvcc_auto_checkpoint().unwrap();
    w.execute("CREATE TABLE m(k INTEGER PRIMARY KEY, v)")
        .unwrap();
    w.execute("CREATE TABLE aux.t(k INTEGER PRIMARY KEY, v INTEGER, p BLOB)")
        .unwrap();
    w.execute("CREATE INDEX aux.tv ON t(v)").unwrap();
    w.execute("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    w.execute("PRAGMA aux.wal_checkpoint(TRUNCATE)").unwrap();
    io.mark_all_durable();
    let mut history = vec![rows(&w)];
    let mut floor = 0;
    let mut log = Vec::new();
    let mut next_v = 1;
    for step in 0..n_ops {
        let choice = rng.random_range(0..100);
        let sync = if rng.random_bool(0.5) {
            "FULL"
        } else {
            "NORMAL"
        };
        let k = rng.random_range(1..7);
        let mut full_commit = false;
        let op: String;
        w.execute(format!("PRAGMA aux.synchronous={sync}")).unwrap();
        w.execute(format!("PRAGMA main.synchronous={sync}"))
            .unwrap();
        if choice < 40 {
            let v = next_v;
            next_v += 1;
            let plen = if rng.random_bool(0.2) { 6000 } else { 8 };
            w.execute(format!("INSERT INTO aux.t VALUES ({k}, {v}, zeroblob({plen})) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p")).unwrap();
            op = format!("{sync} aux upsert k={k} v={v} plen={plen}");
            full_commit = sync == "FULL";
        } else if choice < 50 {
            w.execute(format!("DELETE FROM aux.t WHERE k = {k}"))
                .unwrap();
            op = format!("{sync} aux delete k={k}");
            full_commit = sync == "FULL";
        } else if choice < 60 {
            let v = next_v;
            next_v += 1;
            w.execute("BEGIN").unwrap();
            w.execute(format!(
                "INSERT INTO m VALUES ({k}, {v}) ON CONFLICT(k) DO UPDATE SET v = excluded.v"
            ))
            .unwrap();
            w.execute(format!("INSERT INTO aux.t VALUES ({k}, {v}, zeroblob(8)) ON CONFLICT(k) DO UPDATE SET v = excluded.v, p = excluded.p")).unwrap();
            w.execute("COMMIT").unwrap();
            op = format!("{sync} main+aux txn k={k} v={v}");
            full_commit = sync == "FULL";
        } else if choice < 75 {
            let res = w.execute("PRAGMA aux.wal_checkpoint(PASSIVE)");
            op = format!("{sync} aux checkpoint passive -> {res:?}");
        } else if choice < 82 {
            let res = w.execute("PRAGMA aux.wal_checkpoint(TRUNCATE)");
            op = format!("{sync} aux checkpoint truncate -> {res:?}");
        } else if choice < 88 {
            let res = w.execute("PRAGMA wal_checkpoint(TRUNCATE)");
            op = format!("{sync} main checkpoint truncate -> {res:?}");
        } else if choice < 93 {
            let n = step;
            w.execute(format!("CREATE TABLE aux.u{n}(a INTEGER PRIMARY KEY, b)"))
                .unwrap();
            op = format!("{sync} aux create u{n}");
        } else {
            drop(w);
            drop(db);
            (db, w) = open(false);
            op = "process crash and reopen".into();
        }
        let live = rows(&w);
        if history.last() != Some(&live) {
            history.push(live.clone());
            if full_commit {
                floor = history.len() - 1;
            }
        }
        log.push(format!("{step}: {op} live={live:?}"));
        let names = [
            main.clone(),
            format!("{main}-wal"),
            format!("{main}-log"),
            aux.clone(),
            format!("{aux}-wal"),
            format!("{aux}-log"),
        ];
        let mut masks: Vec<u32> = vec![0, 0b111111];
        for _ in 0..6 {
            masks.push(rng.random_range(0..64));
        }
        for mask in masks {
            let kept: Vec<&str> = names
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, s)| s.as_str())
                .collect();
            let image = io.image_keeping_exact(&kept);
            match recover(&main, &aux, &image) {
                Ok(r) if history[floor..].contains(&r) => {}
                other => {
                    return Err(format!(
                        "seed {seed}: kept {kept:?}: {other:?}, allowed {:?}\n{}",
                        &history[floor..],
                        log.join("\n")
                    ));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn attach_sweep() {
    let seeds: u64 = std::env::var("SWEEP_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let ops: usize = std::env::var("SWEEP_OPS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(30);
    let mut fails = Vec::new();
    for seed in 0..seeds {
        if let Err(e) = run_seed(seed, ops) {
            eprintln!("{e}\n");
            fails.push(seed);
        }
    }
    assert!(fails.is_empty(), "failing seeds: {fails:?}");
}
