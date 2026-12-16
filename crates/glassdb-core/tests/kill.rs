//! Kills a process while it is writing to a database file and checks that
//! nothing it had confirmed is lost.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use glassdb_core::FileBTree;

const PATH_VAR: &str = "GLASSDB_KILL_TEST_PATH";

fn open(path: &PathBuf) -> FileBTree<i32, String> {
    let mut db = FileBTree::open_file(path, 4, 8).unwrap();
    db.set_auto_checkpoint(Some(2000)); // also die during checkpoints
    db
}

/// The process to be killed. Does nothing when run as a normal test.
#[test]
fn writer() {
    let Some(path) = std::env::var_os(PATH_VAR) else {
        return;
    };
    let mut db = open(&path.into());
    for key in db.len() as i32..=i32::MAX {
        db.insert(key, format!("row {key}")).unwrap();
        // Not `println!`, which the test harness captures.
        writeln!(std::io::stdout(), "\nconfirmed {key}").unwrap();
    }
}

#[test]
fn a_killed_process_loses_nothing_it_confirmed() {
    let path = std::env::temp_dir().join(format!("glassdb-kill-{}.db", std::process::id()));
    for round in 1..=5 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "writer", "--nocapture"])
            .env(PATH_VAR, &path)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let confirmed = |line: String| line.strip_prefix("confirmed ")?.parse::<i32>().ok();
        let mut last = lines
            .by_ref()
            .map_while(Result::ok)
            .filter_map(confirmed)
            .nth(20 + round)
            .expect("the writer stopped early");
        child.kill().unwrap();
        child.wait().unwrap();
        // It may have confirmed a few more before it died.
        if let Some(key) = lines.map_while(Result::ok).filter_map(confirmed).last() {
            last = key;
        }

        let mut db = open(&path);
        db.check_invariants().unwrap();
        let entries = db.entries().unwrap();
        assert!(entries.len() as i32 > last, "lost a confirmed row");
        for (i, (key, value)) in entries.into_iter().enumerate() {
            assert_eq!((key, value), (i as i32, format!("row {i}")));
        }
    }
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_file(format!("{}-wal", path.display())).unwrap();
}
