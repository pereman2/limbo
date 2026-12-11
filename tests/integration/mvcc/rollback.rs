use super::checkpoint::{assert_integrity_ok, get_rows};
use super::test_db::MvccTestDbNoConn;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use turso_core::mvcc::database::{CommitYieldPoint, RollbackYieldPoint};
use turso_core::mvcc::yield_hooks::YieldPointMarker;
use turso_core::mvcc::yield_points::{YieldInjector, YieldPoint};
use turso_core::{Connection, StepResult, Value};

#[test]
fn rollback_keeps_the_row_that_another_commit_inserts() {
    insert_while_rollback_reaches_key(0);
}

#[test]
fn rollback_keeps_the_index_entry_that_another_commit_inserts() {
    insert_while_rollback_reaches_key(1);
}

/// One transaction rolls back an INSERT of row 7. Another commits the same INSERT when the
/// rollback comes to key number `nth_key`: 0 is the row, and 1 is its index entry. If the
/// rollback takes the dirty mark of that commit away for a moment, a checkpoint runs then.
fn insert_while_rollback_reaches_key(nth_key: usize) {
    let mut db = MvccTestDbNoConn::new_with_random_db_passive();
    {
        let conn = db.connect();
        conn.execute("PRAGMA mvcc_checkpoint_threshold = -1")
            .unwrap();
        conn.execute("CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT)")
            .unwrap();
        conn.execute("CREATE INDEX t_v ON t(v)").unwrap();
        // The first checkpoint reads every row. The next one reads only the marked rows.
        conn.execute("PRAGMA wal_checkpoint(PASSIVE)").unwrap();
        conn.execute("INSERT INTO t VALUES (1, 'a')").unwrap();

        let rolled_back = db.connect();
        rolled_back.execute("BEGIN CONCURRENT").unwrap();
        rolled_back
            .execute("INSERT INTO t VALUES (7, 'b')")
            .unwrap();
        let race = Arc::new(RollbackRace {
            writer: db.connect(),
            checkpointer: db.connect(),
            keys_to_skip: AtomicUsize::new(nth_key),
            threads: Mutex::new(vec![]),
        });
        rolled_back.set_yield_injector(Some(race.clone()));
        let mut commit = rolled_back.prepare("COMMIT").unwrap();
        assert!(matches!(commit.step().unwrap(), StepResult::Yield));
        drop(commit);
        rolled_back.set_yield_injector(None);

        let threads = std::mem::take(&mut *race.threads.lock().unwrap());
        assert!(!threads.is_empty(), "the rollback did not reach the key");
        for thread in threads {
            thread.join().unwrap();
        }
        conn.execute("PRAGMA wal_checkpoint(PASSIVE)").unwrap();
    }
    db.restart();

    let conn = db.connect();
    let ids = vec![vec![Value::from_i64(1)], vec![Value::from_i64(7)]];
    assert_eq!(
        get_rows(&conn, "SELECT id FROM t NOT INDEXED ORDER BY id"),
        ids
    );
    assert_eq!(
        get_rows(
            &conn,
            "SELECT id FROM t INDEXED BY t_v WHERE v > '' ORDER BY id"
        ),
        ids
    );
    assert_integrity_ok(&conn);
}

/// Stops a commit before it writes the log, so that the test can drop it. Then it runs two
/// other connections inside the rollback of that commit.
struct RollbackRace {
    writer: Arc<Connection>,
    checkpointer: Arc<Connection>,
    keys_to_skip: AtomicUsize,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl RollbackRace {
    /// Runs `sql` on another thread. The rollback waits for it, but not for long, because the
    /// statement can need a lock that the rollback holds.
    fn run(&self, conn: &Arc<Connection>, sql: &'static str) {
        let conn = conn.clone();
        let (done, wait) = mpsc::channel();
        self.threads
            .lock()
            .unwrap()
            .push(std::thread::spawn(move || {
                conn.execute(sql).unwrap();
                let _ = done.send(());
            }));
        let _ = wait.recv_timeout(Duration::from_secs(1));
    }
}

impl YieldInjector for RollbackRace {
    fn should_yield(&self, _instance_id: u64, _selection_key: u64, point: YieldPoint) -> bool {
        if point == RollbackYieldPoint::BeforeUnmarkDirtyKey.point() {
            let skip = self
                .keys_to_skip
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
            if skip.is_err() && self.threads.lock().unwrap().is_empty() {
                self.run(&self.writer, "INSERT INTO t VALUES (7, 'b')");
            }
        } else if point == RollbackYieldPoint::BeforeRemarkDirtyKey.point() {
            self.run(&self.checkpointer, "PRAGMA wal_checkpoint(PASSIVE)");
        }
        point == CommitYieldPoint::LogRecordPrepared.point()
    }
}

impl std::fmt::Debug for RollbackRace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RollbackRace").finish_non_exhaustive()
    }
}
