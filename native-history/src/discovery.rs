//! Where native history databases live under a Glitch workspace.
//!
//! File type checks deliberately reject symlinks at every directory
//! boundary and at the database file itself: a harness or a target could
//! otherwise point a reader at any SQLite file on the VM.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Child directories of `root` whose names are plain (ASCII letters,
/// digits, `-`, `_`, not starting with a dot). Symlinks are not
/// directories here.
pub fn directories(root: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                !name.starts_with('.')
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        })
        .map(|entry| entry.path())
        .collect()
}

/// True for a real directory, false for a symlink to one.
pub fn actual_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink())
}

/// One history database found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceDatabase {
    /// The directory that holds `.state/` (a run, a Strix run, or a scan).
    pub dir: PathBuf,
    /// `<dir>/.state/<name>`.
    pub db: PathBuf,
    /// The later of the database's and its WAL's modification times.
    pub stamp: SystemTime,
}

/// `<dir>/.state/<file>` when `.state` is a real directory and the file a
/// regular file (not a symlink).
fn state_database(dir: PathBuf, file: &str) -> Option<SourceDatabase> {
    let state = dir.join(".state");
    if !actual_dir(&state) {
        return None;
    }
    let db = state.join(file);
    let meta = std::fs::symlink_metadata(&db).ok()?;
    if !meta.is_file() || meta.file_type().is_symlink() {
        return None;
    }
    let stamp = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH).max(
        std::fs::metadata(state.join(format!("{file}-wal")))
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH),
    );
    Some(SourceDatabase { dir, db, stamp })
}

/// `kb/testing/<run>` directories, when `kb` and `kb/testing` are real.
fn testing_runs(workspace: &Path) -> Vec<PathBuf> {
    let testing = workspace.join("kb/testing");
    if actual_dir(&workspace.join("kb")) && actual_dir(&testing) {
        directories(&testing)
    } else {
        Vec::new()
    }
}

/// Strix histories: `<workspace>/strix_runs/<name>/.state/agents.db` and
/// `<workspace>/kb/testing/<run>/strix_runs/<name>/.state/agents.db`.
/// `dir` is the `strix_runs/<name>` directory.
pub fn strix_databases(workspace: &Path) -> Vec<SourceDatabase> {
    let mut roots = Vec::new();
    let direct = workspace.join("strix_runs");
    if actual_dir(&direct) {
        roots.push(direct);
    }
    for run in testing_runs(workspace) {
        let root = run.join("strix_runs");
        if actual_dir(&root) {
            roots.push(root);
        }
    }
    roots
        .into_iter()
        .flat_map(|root| directories(&root))
        .filter_map(|run| state_database(run, "agents.db"))
        .collect()
}

/// Mantis histories of Glitch runs: `<workspace>/.state/sessions.db` and
/// `<workspace>/kb/testing/<run>/.state/sessions.db`. Nested scans are
/// separate ([`nested_mantis_scans`]).
pub fn mantis_databases(workspace: &Path) -> Vec<SourceDatabase> {
    let mut runs = vec![workspace.to_path_buf()];
    runs.extend(testing_runs(workspace));
    runs.into_iter()
        .filter_map(|run| state_database(run, "sessions.db"))
        .collect()
}

/// A Mantis scan Strix started through `mantis-mcp`. It is not a Glitch
/// run: it has no `run.json` and no run ID, only the run it ran under and
/// its own scan ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NestedScan {
    /// `<workspace>/kb/testing/<run>`: the Glitch (Strix) run.
    pub run_dir: PathBuf,
    /// The `<scan-id>` directory name.
    pub scan_id: String,
    pub database: SourceDatabase,
}

/// Nested scans at
/// `<workspace>/kb/testing/<run>/mantis-scans/<scan-id>/.state/sessions.db`,
/// sorted by run and scan.
pub fn nested_mantis_scans(workspace: &Path) -> Vec<NestedScan> {
    let mut out = Vec::new();
    for run_dir in testing_runs(workspace) {
        let scans = run_dir.join("mantis-scans");
        if !actual_dir(&scans) {
            continue;
        }
        for scan in directories(&scans) {
            let Some(scan_id) = scan.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
                continue;
            };
            if let Some(database) = state_database(scan, "sessions.db") {
                out.push(NestedScan {
                    run_dir: run_dir.clone(),
                    scan_id,
                    database,
                });
            }
        }
    }
    out.sort_by(|a, b| (&a.run_dir, &a.scan_id).cmp(&(&b.run_dir, &b.scan_id)));
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn real_db(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }

    #[test]
    fn nested_scans_are_found_and_kept_apart_from_runs() {
        let ws = tempfile::tempdir().unwrap();
        let run = ws.path().join("kb/testing/run1");
        real_db(&run.join(".state/sessions.db"));
        real_db(&run.join("mantis-scans/0123456789ab/.state/sessions.db"));
        real_db(&run.join("mantis-scans/ba9876543210/.state/sessions.db"));
        // A scan directory without a database yet.
        std::fs::create_dir_all(run.join("mantis-scans/cccccccccccc/.state")).unwrap();
        // A Strix run's own history is not a scan.
        real_db(&run.join("strix_runs/s1/.state/agents.db"));

        let scans = nested_mantis_scans(ws.path());
        let ids: Vec<_> = scans.iter().map(|s| s.scan_id.as_str()).collect();
        assert_eq!(ids, ["0123456789ab", "ba9876543210"]);
        assert_eq!(scans[0].run_dir, run);
        assert_eq!(
            scans[0].database.db,
            run.join("mantis-scans/0123456789ab/.state/sessions.db")
        );
        // Run discovery is unchanged: it does not descend into scans.
        let runs = mantis_databases(ws.path());
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].dir, run);
        let strix = strix_databases(ws.path());
        assert_eq!(strix.len(), 1);
        assert_eq!(strix[0].dir, run.join("strix_runs/s1"));
    }

    #[test]
    fn nested_scan_discovery_refuses_symlinks_at_every_boundary() {
        let ws = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        real_db(&outside.path().join("scan/.state/sessions.db"));
        real_db(&outside.path().join("scans/aaaaaaaaaaaa/.state/sessions.db"));
        let testing = ws.path().join("kb/testing");

        // mantis-scans itself is a symlink.
        std::fs::create_dir_all(testing.join("run-a")).unwrap();
        symlink(
            outside.path().join("scans"),
            testing.join("run-a/mantis-scans"),
        )
        .unwrap();
        // A scan directory is a symlink.
        std::fs::create_dir_all(testing.join("run-b/mantis-scans")).unwrap();
        symlink(
            outside.path().join("scan"),
            testing.join("run-b/mantis-scans/bbbbbbbbbbbb"),
        )
        .unwrap();
        // `.state` is a symlink.
        std::fs::create_dir_all(testing.join("run-c/mantis-scans/cccccccccccc")).unwrap();
        symlink(
            outside.path().join("scan/.state"),
            testing.join("run-c/mantis-scans/cccccccccccc/.state"),
        )
        .unwrap();
        // The database file is a symlink.
        std::fs::create_dir_all(testing.join("run-d/mantis-scans/dddddddddddd/.state")).unwrap();
        symlink(
            outside.path().join("scan/.state/sessions.db"),
            testing.join("run-d/mantis-scans/dddddddddddd/.state/sessions.db"),
        )
        .unwrap();
        // The run itself is a symlink.
        symlink(outside.path(), testing.join("run-e")).unwrap();

        assert!(nested_mantis_scans(ws.path()).is_empty());

        // `kb/testing` as a symlink hides everything below it.
        let ws2 = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(ws2.path().join("kb")).unwrap();
        real_db(
            &outside
                .path()
                .join("t/run/mantis-scans/eeeeeeeeeeee/.state/sessions.db"),
        );
        symlink(outside.path().join("t"), ws2.path().join("kb/testing")).unwrap();
        assert!(nested_mantis_scans(ws2.path()).is_empty());
        assert!(mantis_databases(ws2.path()).is_empty());
    }
}
