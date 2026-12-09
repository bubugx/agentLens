//! Session counters for agents that keep sessions in SQLite instead of JSONL
//! files. Only aggregate counts are read; message content columns
//! (chat_message, prompt_history, ...) are never selected.
use rusqlite::{Connection, OpenFlags};
use std::{collections::HashMap, path::Path};

fn count_sessions(path: &Path) -> Option<usize> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(std::time::Duration::from_secs(2)).ok()?;
    // `hidden` marks deleted sessions in current Devin CLI builds; older
    // schemas may lack the column, so fall back to an unfiltered count.
    conn.query_row("SELECT COUNT(*) FROM sessions WHERE hidden=0", [], |r| {
        r.get::<_, i64>(0)
    })
    .or_else(|_| conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0)))
    .ok()
    .and_then(|n| usize::try_from(n).ok())
}

/// Agent id -> session count, for agents whose sessions are not files.
pub fn session_counts() -> HashMap<String, usize> {
    let mut counts = HashMap::new();
    let Some(home) = dirs::home_dir() else {
        return counts;
    };
    let db = home.join(".local/share/devin/cli/sessions.db");
    if db.is_file() {
        if let Some(n) = count_sessions(&db) {
            counts.insert("devin".into(), n);
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn counts_non_hidden_sessions_and_tolerates_missing_column() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("sessions.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, hidden INTEGER NOT NULL DEFAULT 0);
                 INSERT INTO sessions VALUES ('a',0),('b',0),('c',1);",
            )
            .unwrap();
        }
        assert_eq!(count_sessions(&db), Some(2));
        let plain = dir.path().join("plain.db");
        {
            let conn = Connection::open(&plain).unwrap();
            conn.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY);
                 INSERT INTO sessions VALUES ('a'),('b');",
            )
            .unwrap();
        }
        assert_eq!(count_sessions(&plain), Some(2));
        assert_eq!(count_sessions(&dir.path().join("missing.db")), None);
    }
}
