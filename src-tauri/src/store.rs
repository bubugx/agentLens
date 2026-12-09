use crate::{collector::now, model::*, trajectory::*, usage};
use rusqlite::{params, Connection, Transaction, TransactionBehavior};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};
pub struct Store {
    conn: Connection,
}
impl Store {
    pub fn open(path: &Path) -> Result<Self, String> {
        fs::create_dir_all(path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        let conn = Connection::open(path.join("agentlens.sqlite")).map_err(|e| e.to_string())?;
        conn.busy_timeout(std::time::Duration::from_secs(3))
            .map_err(|e| e.to_string())?;
        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if version > 1 {
            return Err("History database was created by a newer AgentLens version; the file has been preserved".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                path.join("agentlens.sqlite"),
                fs::Permissions::from_mode(0o600),
            )
            .map_err(|e| e.to_string())?;
        }
        conn.execute_batch(
            r#"
                PRAGMA user_version=1;
                PRAGMA journal_mode=WAL;
                PRAGMA synchronous=FULL;
                CREATE TABLE IF NOT EXISTS config (
                    key TEXT PRIMARY KEY, value TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS history (
                    time INTEGER PRIMARY KEY, data TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS activity (
                    id TEXT PRIMARY KEY, time INTEGER NOT NULL, data TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS inventory_files (
                    path TEXT PRIMARY KEY,
                    root_id TEXT NOT NULL,
                    status TEXT NOT NULL,
                    size INTEGER NOT NULL,
                    data TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS inventory_status
                    ON inventory_files(status, root_id, size DESC, path);
                CREATE TABLE IF NOT EXISTS inventory_roots (
                    id TEXT PRIMARY KEY, data TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS operations (
                    id TEXT PRIMARY KEY, time INTEGER NOT NULL,
                    state TEXT NOT NULL, data TEXT NOT NULL
                );
            "#,
        )
        .map_err(|e| e.to_string())?;
        conn.execute_batch(
            r#"
                CREATE TABLE IF NOT EXISTS resource_samples (
                    time INTEGER NOT NULL,
                    scope TEXT NOT NULL,
                    scope_id TEXT NOT NULL,
                    memory INTEGER NOT NULL,
                    cpu REAL NOT NULL,
                    processes INTEGER NOT NULL,
                    PRIMARY KEY(scope, scope_id, time)
                );
                CREATE INDEX IF NOT EXISTS resource_samples_time ON resource_samples(time);
            "#,
        )
        .map_err(|e| e.to_string())?;
        // Trajectories hold structure and timing only: no tool arguments or results.
        conn.execute_batch(
            r#"
                CREATE TABLE IF NOT EXISTS trajectories (
                    session_id TEXT PRIMARY KEY,
                    identity TEXT NOT NULL,
                    parsed_at INTEGER NOT NULL,
                    summary TEXT NOT NULL,
                    loops TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS trajectory_nodes (
                    session_id TEXT NOT NULL,
                    id TEXT NOT NULL,
                    parent_id TEXT,
                    seq INTEGER NOT NULL,
                    kind TEXT NOT NULL,
                    name TEXT NOT NULL,
                    agent_label TEXT NOT NULL,
                    call_id TEXT,
                    start_ms INTEGER NOT NULL,
                    end_ms INTEGER,
                    duration_ms INTEGER NOT NULL,
                    input_len INTEGER NOT NULL,
                    input_hash TEXT NOT NULL,
                    output_len INTEGER NOT NULL,
                    status TEXT NOT NULL,
                    looping INTEGER NOT NULL,
                    PRIMARY KEY(session_id, id)
                );
                CREATE INDEX IF NOT EXISTS trajectory_nodes_seq
                    ON trajectory_nodes(session_id, seq);
                CREATE TABLE IF NOT EXISTS trajectory_edges (
                    session_id TEXT NOT NULL,
                    from_id TEXT NOT NULL,
                    to_id TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    gap_ms INTEGER NOT NULL,
                    PRIMARY KEY(session_id, from_id, to_id, kind)
                );
            "#,
        )
        .map_err(|e| e.to_string())?;
        // Earlier MCP builds cached individual calls. Remove both tables on
        // upgrade; MCP now aggregates in memory and has no persistent cache.
        // secure_delete overwrites deleted SQLite cells; checkpoint also tries
        // to retire old WAL frames. Filesystem snapshots/backups are outside
        // SQLite's control, and a concurrent reader can defer WAL truncation.
        let legacy_mcp: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name IN ('mcp_calls','mcp_sessions'))",
            [], |r| r.get(0),
        ).map_err(|e| e.to_string())?;
        if legacy_mcp {
            conn.execute_batch(
                "PRAGMA secure_delete=ON;
                 BEGIN IMMEDIATE;
                 INSERT OR REPLACE INTO config VALUES ('mcp_privacy_cleanup_pending', 'true');
                 DROP TABLE IF EXISTS mcp_calls;
                 DROP TABLE IF EXISTS mcp_sessions;
                 COMMIT;",
            )
            .map_err(|e| e.to_string())?;
        }
        let cleanup_pending: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM config WHERE key='mcp_privacy_cleanup_pending')",
                [],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if cleanup_pending {
            let busy: i64 = conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
                .map_err(|e| e.to_string())?;
            // Keep the marker and retry at next open if another reader holds
            // the old WAL snapshot. Never report that truncation succeeded then.
            if busy == 0 {
                conn.execute(
                    "DELETE FROM config WHERE key='mcp_privacy_cleanup_pending'",
                    [],
                )
                .map_err(|e| e.to_string())?;
            }
        }
        // Aggregate token counters only: no message content is ever stored.
        conn.execute_batch(
            r#"
                CREATE TABLE IF NOT EXISTS session_usage (
                    key TEXT PRIMARY KEY,
                    path TEXT NOT NULL,
                    agent TEXT NOT NULL,
                    session_id TEXT NOT NULL,
                    project TEXT NOT NULL,
                    identity TEXT NOT NULL,
                    byte_offset INTEGER NOT NULL,
                    input INTEGER NOT NULL,
                    output INTEGER NOT NULL,
                    cache_read INTEGER NOT NULL,
                    cache_write INTEGER NOT NULL,
                    last_key INTEGER NOT NULL,
                    last_input INTEGER NOT NULL,
                    last_output INTEGER NOT NULL,
                    last_cache_read INTEGER NOT NULL,
                    last_cache_write INTEGER NOT NULL,
                    updated INTEGER NOT NULL
                );
            "#,
        )
        .map_err(|e| e.to_string())?;
        let store = Self { conn };
        store.migrate_session_usage_owners()?;
        Ok(store)
    }
    fn migrate_session_usage_owners(&self) -> Result<(), String> {
        if self.get::<u32>("session_usage_owner_version") == Some(1) {
            return Ok(());
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)
            .map_err(|e| e.to_string())?;
        // Another process may have completed the migration while we waited.
        if self.get::<u32>("session_usage_owner_version") == Some(1) {
            return Ok(());
        }
        let mut rows: HashMap<String, usage::SessionUsage> = HashMap::new();
        let mut baseline: HashMap<String, u64> = self.get("token_baseline").unwrap_or_default();
        let mut corrected = false;
        for mut row in self.session_usage()? {
            if let Some(format) = usage::format(&row.agent, Path::new(&row.path)) {
                let agent = format.agent();
                if row.agent != agent {
                    baseline.remove(&row.agent);
                    baseline.remove(agent);
                    // A known but different owner selected the wrong parser and offset.
                    if usage::supported(&row.agent) {
                        row.state = usage::UsageState::default();
                    }
                    row.agent = agent.into();
                    row.key = usage::key(agent, Path::new(&row.path));
                    corrected = true;
                }
            }
            // Copies can converge on one key. Keep the newest valid parse, never sum them.
            let priority = |r: &usage::SessionUsage| (!r.state.identity.is_empty(), r.updated);
            if rows
                .get(&row.key)
                .is_none_or(|old| priority(&row) > priority(old))
            {
                rows.insert(row.key.clone(), row);
            }
        }
        if corrected {
            tx.execute("DELETE FROM session_usage", [])
                .map_err(|e| e.to_string())?;
            Self::write_session_usage(&tx, &rows.into_values().collect::<Vec<_>>())?;
            tx.execute(
                "INSERT OR REPLACE INTO config VALUES ('token_baseline', ?)",
                [serde_json::to_string(&baseline).map_err(|e| e.to_string())?],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO config VALUES ('session_usage_owner_version', '1')",
            [],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    }
    pub fn session_usage(&self) -> Result<Vec<crate::usage::SessionUsage>, String> {
        let mut query = self
            .conn
            .prepare("SELECT * FROM session_usage")
            .map_err(|e| e.to_string())?;
        let usage = |r: &rusqlite::Row, i: usize| -> rusqlite::Result<TokenUsage> {
            Ok(TokenUsage {
                input: r.get(i)?,
                output: r.get(i + 1)?,
                cache_read: r.get(i + 2)?,
                cache_write: r.get(i + 3)?,
            })
        };
        let rows = query
            .query_map([], |r| {
                Ok(crate::usage::SessionUsage {
                    key: r.get(0)?,
                    path: r.get(1)?,
                    agent: r.get(2)?,
                    session_id: r.get(3)?,
                    project: r.get(4)?,
                    state: crate::usage::UsageState {
                        identity: r.get(5)?,
                        offset: r.get(6)?,
                        usage: usage(r, 7)?,
                        last_key: r.get::<_, i64>(11)? as u64,
                        last: usage(r, 12)?,
                    },
                    updated: r.get(16)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }
    pub fn save_session_usage(
        &mut self,
        rows: &[crate::usage::SessionUsage],
    ) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        Self::write_session_usage(&tx, rows)?;
        tx.commit().map_err(|e| e.to_string())
    }
    fn write_session_usage(
        tx: &Transaction<'_>,
        rows: &[usage::SessionUsage],
    ) -> Result<(), String> {
        {
            let mut insert = tx
                .prepare(
                    "INSERT OR REPLACE INTO session_usage VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                )
                .map_err(|e| e.to_string())?;
            for row in rows {
                let (s, u, l) = (&row.state, &row.state.usage, &row.state.last);
                insert
                    .execute(params![
                        row.key,
                        row.path,
                        row.agent,
                        row.session_id,
                        row.project,
                        s.identity,
                        s.offset,
                        u.input,
                        u.output,
                        u.cache_read,
                        u.cache_write,
                        s.last_key as i64,
                        l.input,
                        l.output,
                        l.cache_read,
                        l.cache_write,
                        row.updated
                    ])
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }
    pub fn save_trajectory(&mut self, t: &Trajectory, identity: &str) -> Result<(), String> {
        let id = &t.summary.session_id;
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        for table in ["trajectory_nodes", "trajectory_edges"] {
            tx.execute(&format!("DELETE FROM {table} WHERE session_id=?"), [id])
                .map_err(|e| e.to_string())?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO trajectories VALUES (?,?,?,?,?)",
            params![
                id,
                identity,
                now(),
                serde_json::to_string(&t.summary).map_err(|e| e.to_string())?,
                serde_json::to_string(&t.loops).map_err(|e| e.to_string())?
            ],
        )
        .map_err(|e| e.to_string())?;
        {
            let mut insert = tx
                .prepare(
                    "INSERT OR REPLACE INTO trajectory_nodes VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
                )
                .map_err(|e| e.to_string())?;
            for n in &t.nodes {
                insert
                    .execute(params![
                        id,
                        n.id,
                        n.parent_id,
                        n.seq,
                        n.kind,
                        n.name,
                        n.agent_label,
                        n.call_id,
                        n.start,
                        n.end,
                        n.duration,
                        n.input_len,
                        n.input_hash,
                        n.output_len,
                        n.status,
                        n.looping
                    ])
                    .map_err(|e| e.to_string())?;
            }
            let mut insert = tx
                .prepare("INSERT OR REPLACE INTO trajectory_edges VALUES (?,?,?,?,?)")
                .map_err(|e| e.to_string())?;
            for e in &t.edges {
                insert
                    .execute(params![id, e.from, e.to, e.kind, e.gap])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }
    /// Returns the cached trajectory only when the session file identity still matches.
    pub fn trajectory(
        &self,
        session_id: &str,
        identity: &str,
    ) -> Result<Option<Trajectory>, String> {
        let row = self
            .conn
            .query_row(
                "SELECT summary, loops FROM trajectories WHERE session_id=? AND identity=?",
                [session_id, identity],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .ok();
        let Some((summary, loops)) = row else {
            return Ok(None);
        };
        let mut query = self
            .conn
            .prepare(
                r#"
                SELECT id, parent_id, seq, kind, name, agent_label, call_id, start_ms, end_ms,
                    duration_ms, input_len, input_hash, output_len, status, looping
                FROM trajectory_nodes WHERE session_id=? ORDER BY seq
            "#,
            )
            .map_err(|e| e.to_string())?;
        let nodes = query
            .query_map([session_id], |r| {
                Ok(TrajectoryNode {
                    id: r.get(0)?,
                    parent_id: r.get(1)?,
                    seq: r.get(2)?,
                    kind: r.get(3)?,
                    name: r.get(4)?,
                    agent_label: r.get(5)?,
                    call_id: r.get(6)?,
                    start: r.get(7)?,
                    end: r.get(8)?,
                    duration: r.get(9)?,
                    input_len: r.get(10)?,
                    input_hash: r.get(11)?,
                    output_len: r.get(12)?,
                    status: r.get(13)?,
                    looping: r.get(14)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        let mut query = self
            .conn
            .prepare(
                "SELECT from_id, to_id, kind, gap_ms FROM trajectory_edges WHERE session_id=? ORDER BY rowid",
            )
            .map_err(|e| e.to_string())?;
        let edges = query
            .query_map([session_id], |r| {
                Ok(TrajectoryEdge {
                    from: r.get(0)?,
                    to: r.get(1)?,
                    kind: r.get(2)?,
                    gap: r.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())?;
        Ok(Some(Trajectory {
            summary: serde_json::from_str(&summary).map_err(|e| e.to_string())?,
            nodes,
            edges,
            loops: serde_json::from_str(&loops).map_err(|e| e.to_string())?,
        }))
    }
    /// Cached summaries keyed by session id, with the file identity they were parsed from.
    pub fn trajectory_summaries(&self) -> HashMap<String, (String, TrajectorySummary)> {
        let Ok(mut q) = self
            .conn
            .prepare("SELECT session_id, identity, summary FROM trajectories")
        else {
            return HashMap::new();
        };
        let Ok(rows) = q.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        }) else {
            return HashMap::new();
        };
        rows.flatten()
            .filter_map(|(id, identity, s)| Some((id, (identity, serde_json::from_str(&s).ok()?))))
            .collect()
    }
    /// Drops cached trajectories whose sessions are no longer observed.
    pub fn prune_trajectories(&mut self, keep: &HashSet<String>) -> Result<(), String> {
        let stale: Vec<String> = self
            .trajectory_summaries()
            .into_keys()
            .filter(|id| !keep.contains(id))
            .collect();
        if stale.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        for id in &stale {
            for table in ["trajectories", "trajectory_nodes", "trajectory_edges"] {
                tx.execute(&format!("DELETE FROM {table} WHERE session_id=?"), [id])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.commit().map_err(|e| e.to_string())
    }
    pub fn get<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.conn
            .query_row("SELECT value FROM config WHERE key=?", [key], |r| {
                r.get::<_, String>(0)
            })
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
    }
    pub fn set<T: serde::Serialize>(&self, key: &str, value: &T) -> Result<(), String> {
        let json = serde_json::to_string(value).map_err(|e| e.to_string())?;
        self.conn
            .execute(
                "INSERT OR REPLACE INTO config VALUES (?,?)",
                params![key, json],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    /// Registry changes, bound roots and stale inventory removal commit together.
    pub fn save_registry(
        &mut self,
        definitions: &[crate::adoption::AgentDefinition],
        roots: &[Root],
    ) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        for (key, value) in [
            ("agent_definitions", serde_json::to_string(definitions)),
            (
                "roots",
                serde_json::to_string(&roots.iter().filter(|r| r.custom).collect::<Vec<_>>()),
            ),
        ] {
            tx.execute(
                "INSERT OR REPLACE INTO config VALUES (?,?)",
                params![key, value.map_err(|e| e.to_string())?],
            )
            .map_err(|e| e.to_string())?;
        }
        let ids: HashSet<_> = roots.iter().map(|r| r.id.as_str()).collect();
        let old = {
            let mut stmt = tx
                .prepare("SELECT id FROM inventory_roots")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?
        };
        for id in old.iter().filter(|id| !ids.contains(id.as_str())) {
            tx.execute("DELETE FROM inventory_files WHERE root_id=?", [id])
                .map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM inventory_roots WHERE id=?", [id])
                .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
    }
    #[cfg(test)]
    pub fn replace_inventory(&mut self, files: &[FileEntry], roots: &[Root]) -> Result<(), String> {
        self.replace_inventory_checked(files, roots, &|| false)
            .map(|_| ())
    }
    pub fn replace_inventory_checked(
        &mut self,
        files: &[FileEntry],
        roots: &[Root],
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, String> {
        let transaction = self.conn.transaction().map_err(|e| e.to_string())?;
        // Reconcile in one transaction; unchanged rows never rewrite the database
        // or its secondary index. Keep only paths in memory to find removed files.
        let mut removed: HashSet<String> = transaction
            .prepare("SELECT path FROM inventory_files")
            .map_err(|e| e.to_string())?
            .query_map([], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        let mut seen = HashSet::with_capacity(files.len());
        {
            let mut insert = transaction
                .prepare(
                    r#"
                INSERT INTO inventory_files VALUES (?, ?, ?, ?, ?)
                ON CONFLICT(path) DO UPDATE SET
                    root_id=excluded.root_id,
                    status=excluded.status,
                    size=excluded.size,
                    data=excluded.data
                WHERE inventory_files.data<>excluded.data
            "#,
                )
                .map_err(|e| e.to_string())?;
            for (index, file) in files.iter().enumerate() {
                if index % 256 == 0 && cancelled() {
                    return Ok(false);
                }
                if !seen.insert(&file.path) {
                    return Err("Duplicate inventory path".into());
                }
                removed.remove(&file.path);
                insert
                    .execute(params![
                        file.path,
                        file.root_id,
                        file.cleanup_status,
                        file.size,
                        serde_json::to_string(file).map_err(|e| e.to_string())?
                    ])
                    .map_err(|e| e.to_string())?;
            }
            let mut delete = transaction
                .prepare("DELETE FROM inventory_files WHERE path=?")
                .map_err(|e| e.to_string())?;
            for path in removed {
                if cancelled() {
                    return Ok(false);
                }
                delete.execute([path]).map_err(|e| e.to_string())?;
            }
            transaction
                .execute("DELETE FROM inventory_roots", [])
                .map_err(|e| e.to_string())?;
            let mut insert = transaction
                .prepare("INSERT INTO inventory_roots VALUES (?,?)")
                .map_err(|e| e.to_string())?;
            for root in roots {
                insert
                    .execute(params![
                        root.id,
                        serde_json::to_string(root).map_err(|e| e.to_string())?
                    ])
                    .map_err(|e| e.to_string())?;
            }
        }
        if cancelled() {
            return Ok(false);
        }
        transaction
            .commit()
            .map(|_| true)
            .map_err(|e| e.to_string())
    }
    pub fn inventory_details(
        &self,
        status: &str,
        root: Option<&str>,
        query: &str,
        offset: usize,
    ) -> Result<InventoryDetails, String> {
        let read = self
            .conn
            .unchecked_transaction()
            .map_err(|e| e.to_string())?;
        let pattern = format!(
            "%{}%",
            query
                .replace('!', "!!")
                .replace('%', "!%")
                .replace('_', "!_")
        );
        let filter = "status=?1 AND path LIKE ?2 ESCAPE '!'";
        let mut groups = Vec::new();
        let mut statement = read
            .prepare(&format!(
                r#"
                SELECT root_id, COUNT(*), SUM(size), r.data
                FROM inventory_files f
                LEFT JOIN inventory_roots r ON r.id=f.root_id
                WHERE {filter}
                GROUP BY root_id
                ORDER BY SUM(size) DESC, root_id
            "#
            ))
            .map_err(|e| e.to_string())?;
        let rows = statement
            .query_map(params![status, pattern], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, usize>(1)?,
                    r.get::<_, u64>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(|e| e.to_string())?;
        for row in rows {
            let (id, count, bytes, json) = row.map_err(|e| e.to_string())?;
            let r: Root = serde_json::from_str(&json).map_err(|e| e.to_string())?;
            groups.push(InventoryGroup {
                id,
                count,
                bytes,
                label: r.label,
                path: r.path,
                agent: r.agent,
                project: r.custom,
            });
        }
        let count = groups
            .iter()
            .filter(|g| root.is_none_or(|r| g.id == r))
            .map(|g| g.count)
            .sum();
        let bytes = groups
            .iter()
            .filter(|g| root.is_none_or(|r| g.id == r))
            .map(|g| g.bytes)
            .sum();
        let mut statement = read
            .prepare(&format!(
                r#"
                SELECT data FROM inventory_files
                WHERE {filter} AND (?3 IS NULL OR root_id=?3)
                ORDER BY size DESC, path
                LIMIT 50 OFFSET ?4
            "#
            ))
            .map_err(|e| e.to_string())?;
        let rows = statement
            .query_map(params![status, pattern, root, offset], |r| {
                r.get::<_, String>(0)
            })
            .map_err(|e| e.to_string())?;
        let files = rows
            .map(|r| {
                r.map_err(|e| e.to_string())
                    .and_then(|json| serde_json::from_str(&json).map_err(|e| e.to_string()))
            })
            .collect::<Result<Vec<FileEntry>, String>>()?;
        Ok(InventoryDetails {
            count,
            bytes,
            groups,
            files,
            offset,
            limit: 50,
        })
    }
    pub fn history(&self) -> Vec<HistoryPoint> {
        let Ok(mut q) = self.conn.prepare(
            r#"
                WITH ranked AS (
                    SELECT data, time,
                        ROW_NUMBER() OVER (ORDER BY time) AS n,
                        COUNT(*) OVER () AS total
                    FROM history
                )
                SELECT data FROM ranked
                WHERE n % MAX(1, (total-6+493)/494)=0 OR n>total-6
                ORDER BY time DESC
            "#,
        ) else {
            return vec![];
        };
        let Ok(rows) = q.query_map([], |r| r.get::<_, String>(0)) else {
            return vec![];
        };
        let mut out: Vec<_> = rows
            .flatten()
            .filter_map(|s| serde_json::from_str(&s).ok())
            .collect();
        out.reverse();
        out
    }
    pub fn resource_samples(
        &mut self,
        samples: &std::collections::HashMap<(String, String), crate::resources::ResourcePoint>,
    ) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut insert = tx
                .prepare("INSERT OR REPLACE INTO resource_samples VALUES (?,?,?,?,?,?)")
                .map_err(|e| e.to_string())?;
            for ((scope, id), p) in samples {
                insert
                    .execute(params![p.time, scope, id, p.memory, p.cpu, p.processes])
                    .map_err(|e| e.to_string())?;
            }
        }
        tx.execute(
            "DELETE FROM resource_samples WHERE time<?",
            [now().saturating_sub(86400)],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())
    }
    pub fn resource_history(
        &self,
        scope: &str,
        id: &str,
        since: u64,
    ) -> Result<Vec<crate::resources::ResourcePoint>, String> {
        let width = (now().saturating_sub(since) / 240).max(1);
        let mut query = self
            .conn
            .prepare(
                r#"
                WITH ranked AS (
                    SELECT time, memory, cpu, processes,
                        ROW_NUMBER() OVER (
                            PARTITION BY time/?4 ORDER BY time DESC
                        ) AS n
                    FROM resource_samples
                    WHERE scope=?1 AND scope_id=?2 AND time>=?3
                )
                SELECT time, memory, cpu, processes FROM ranked
                WHERE n=1
                ORDER BY time
            "#,
            )
            .map_err(|e| e.to_string())?;
        let rows = query
            .query_map(params![scope, id, since, width], |r| {
                Ok(crate::resources::ResourcePoint {
                    time: r.get(0)?,
                    memory: r.get(1)?,
                    cpu: r.get(2)?,
                    processes: r.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }
    pub fn activity(&self) -> Vec<Activity> {
        let Ok(mut q) = self
            .conn
            .prepare(r#"
                WITH ranked AS (
                    SELECT data, time, rowid,
                        ROW_NUMBER() OVER (
                            PARTITION BY CASE
                                WHEN json_extract(data,'$.kind') IN ('growth','decrease') THEN 'storage'
                                ELSE json_extract(data,'$.kind')
                            END
                            ORDER BY time DESC, rowid DESC
                        ) AS rank
                    FROM activity
                    WHERE time >= strftime('%s','now') - 30*86400
                )
                SELECT data FROM ranked
                WHERE rank<=400
                ORDER BY time DESC, rowid DESC
            "#)
        else {
            return vec![];
        };
        let Ok(rows) = q.query_map([], |r| r.get::<_, String>(0)) else {
            return vec![];
        };
        rows.flatten()
            .filter_map(|s| serde_json::from_str(&s).ok())
            .collect()
    }
    pub fn point(&self, p: &HistoryPoint, retention: u64) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO history VALUES (?,?)",
                params![p.time, serde_json::to_string(p).unwrap()],
            )
            .map_err(|e| e.to_string())?;
        self.conn
            .execute(
                "DELETE FROM history WHERE time < ?",
                [now().saturating_sub(retention * 86400)],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn event(&self, a: &Activity) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO activity VALUES (?,?,?)",
                params![a.id, a.time, serde_json::to_string(a).unwrap()],
            )
            .map_err(|e| e.to_string())?;
        self.conn
            .execute(
                "DELETE FROM activity WHERE time < ?",
                [now().saturating_sub(30 * 86400)],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    pub fn journal(&self, id: &str, state: &str, data: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT OR REPLACE INTO operations VALUES (?,?,?,?)",
                params![id, now(), state, data],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    pub fn interrupted(&self) -> bool {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM operations WHERE state='intent'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            > 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preferences_and_history_survive_restart_and_are_bounded() {
        let temp = tempfile::tempdir().unwrap();
        {
            let store = Store::open(temp.path()).unwrap();
            let settings = Settings {
                interval: 10,
                ..Settings::default()
            };
            store.set("settings", &settings).unwrap();
            for i in 0..620 {
                let p = HistoryPoint {
                    time: now() - 620 * 60 + i * 60,
                    storage: i,
                    memory: i,
                    cpu: 0.0,
                    agents: vec![],
                };
                store.point(&p, 7).unwrap();
            }
        }
        let reopened = Store::open(temp.path()).unwrap();
        assert_eq!(reopened.get::<Settings>("settings").unwrap().interval, 10);
        let points = reopened.history();
        assert!(points.len() <= 500);
        assert_eq!(points.last().unwrap().storage, 619);
        assert_eq!(points[points.len() - 6].storage, 614);
    }
    #[test]
    fn trajectories_round_trip_by_identity_and_prune() {
        let temp = tempfile::tempdir().unwrap();
        let mut store = Store::open(temp.path()).unwrap();
        let node = |id: &str, parent: Option<&str>| TrajectoryNode {
            id: id.into(),
            parent_id: parent.map(Into::into),
            seq: if parent.is_some() { 1 } else { 0 },
            kind: if parent.is_some() { "tool" } else { "session" }.into(),
            name: "Bash".into(),
            agent_label: "main".into(),
            call_id: parent.map(|_| id.into()),
            start: 1_000,
            end: Some(3_000),
            duration: 2_000,
            input_len: 12,
            input_hash: "00ff".into(),
            output_len: 40,
            status: "ok".into(),
            looping: true,
        };
        let t = Trajectory {
            summary: TrajectorySummary {
                session_id: "s1".into(),
                parsed: true,
                nodes: 2,
                ..Default::default()
            },
            nodes: vec![node("session", None), node("c1", Some("session"))],
            edges: vec![TrajectoryEdge {
                from: "session".into(),
                to: "c1".into(),
                kind: "call".into(),
                gap: 0,
            }],
            loops: vec![],
        };
        store.save_trajectory(&t, "id-1").unwrap();
        store.save_trajectory(&t, "id-1").unwrap();
        assert_eq!(store.trajectory("s1", "id-1").unwrap(), Some(t.clone()));
        assert_eq!(store.trajectory("s1", "id-2").unwrap(), None);
        assert_eq!(store.trajectory_summaries()["s1"].0, "id-1");
        store.prune_trajectories(&HashSet::new()).unwrap();
        assert!(store.trajectory_summaries().is_empty());
        let rows: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM trajectory_nodes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
    #[test]
    fn session_usage_round_trips_without_content_columns() {
        let temp = tempfile::tempdir().unwrap();
        let row = crate::usage::SessionUsage {
            key: "claude:a.jsonl".into(),
            path: "/x/a.jsonl".into(),
            agent: "claude".into(),
            session_id: "a".into(),
            project: "/repo".into(),
            state: crate::usage::UsageState {
                identity: "1:2:3".into(),
                offset: 42,
                usage: TokenUsage {
                    input: 1,
                    output: 2,
                    cache_read: 3,
                    cache_write: 4,
                },
                last_key: u64::MAX - 1,
                last: TokenUsage {
                    input: 5,
                    ..Default::default()
                },
            },
            updated: 9,
        };
        Store::open(temp.path())
            .unwrap()
            .save_session_usage(std::slice::from_ref(&row))
            .unwrap();
        let store = Store::open(temp.path()).unwrap();
        assert_eq!(store.session_usage().unwrap(), vec![row]);
        let columns: Vec<String> = store
            .conn
            .prepare("SELECT name FROM pragma_table_info('session_usage')")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(!columns
            .iter()
            .any(|c| c.contains("data") || c.contains("content")));
    }
    #[test]
    fn legacy_token_owners_migrate_without_duplicates_and_wrong_parsers_restart() {
        use crate::usage::{self, SessionUsage, UsageState};
        let temp = tempfile::tempdir().unwrap();
        let claude_path = temp.path().join("repo/.claude/projects/a.jsonl");
        let codex_path = temp.path().join("repo/.codex/sessions/rollout-b.jsonl");
        fs::create_dir_all(codex_path.parent().unwrap()).unwrap();
        fs::write(&codex_path, "{\"payload\":{\"type\":\"token_count\",\"info\":{\"total_token_usage\":{\"input_tokens\":10}}}}\n").unwrap();
        let row = |agent: &str, path: &Path, input: u64, updated: u64| SessionUsage {
            key: usage::key(agent, path),
            path: path.to_string_lossy().into(),
            agent: agent.into(),
            session_id: path.file_stem().unwrap().to_string_lossy().into(),
            project: "/repo".into(),
            state: UsageState {
                identity: "saved-identity".into(),
                usage: TokenUsage {
                    input,
                    ..Default::default()
                },
                ..Default::default()
            },
            updated,
        };
        let deleted = temp.path().join("repo/.claude/projects/deleted.jsonl");
        let mut wrong_parser = row("claude", &codex_path, 0, 3);
        wrong_parser.state = usage::update(&codex_path, usage::Format::Claude, None).unwrap();
        let mut store = Store::open(temp.path()).unwrap();
        store
            .save_session_usage(&[
                row("unknown", &claude_path, 7, 1),
                row("claude", &claude_path, 11, 2),
                row("unknown", &deleted, 9, 1),
                wrong_parser,
            ])
            .unwrap();
        let baseline = std::collections::HashMap::from([
            ("unknown".to_string(), 16u64),
            ("claude".to_string(), 11),
            ("codex".to_string(), 0),
            ("gemini".to_string(), 42),
        ]);
        store.set("token_baseline", &baseline).unwrap();
        // Simulate a database written before the ownership migration existed.
        store
            .conn
            .execute(
                "DELETE FROM config WHERE key='session_usage_owner_version'",
                [],
            )
            .unwrap();
        store
            .conn
            .execute_batch(
                "CREATE TRIGGER reject_owner_migration BEFORE INSERT ON session_usage
             WHEN NEW.agent='claude' BEGIN SELECT RAISE(ABORT, 'test migration failure'); END;",
            )
            .unwrap();
        assert!(store.migrate_session_usage_owners().is_err());
        assert_eq!(store.session_usage().unwrap().len(), 4);
        assert_eq!(
            store.get::<HashMap<String, u64>>("token_baseline"),
            Some(baseline.clone())
        );
        assert_eq!(store.get::<u32>("session_usage_owner_version"), None);
        store
            .conn
            .execute_batch("DROP TRIGGER reject_owner_migration")
            .unwrap();
        drop(store);

        let mut store = Store::open(temp.path()).unwrap();
        let mut rows: std::collections::HashMap<_, _> = store
            .session_usage()
            .unwrap()
            .into_iter()
            .map(|r| (r.key.clone(), r))
            .collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(usage::totals(rows.values())["claude"].total, 20);
        assert!(!usage::totals(rows.values()).contains_key("unknown"));
        assert_eq!(rows["codex:rollout-b.jsonl"].state, UsageState::default());
        assert_eq!(
            store.get::<std::collections::HashMap<String, u64>>("token_baseline"),
            Some(std::collections::HashMap::from([(
                "gemini".to_string(),
                42
            )]))
        );

        let mut sessions = vec![Session {
            id: "b".into(),
            agent: "claude".into(),
            project: "/repo".into(),
            path: codex_path.to_string_lossy().into(),
            size: 0,
            modified: 0,
            confidence: "metadata".into(),
            tokens: None,
        }];
        let changed = usage::refresh(&mut rows, &mut sessions, 4, &|| false);
        store.save_session_usage(&changed).unwrap();
        assert_eq!(sessions[0].agent, "codex");
        assert_eq!(sessions[0].tokens.unwrap().total(), 10);
        store.set("token_baseline", &baseline).unwrap();
        drop(store);

        let store = Store::open(temp.path()).unwrap();
        let persisted = store.session_usage().unwrap();
        assert_eq!(persisted.len(), 3);
        assert_eq!(usage::totals(persisted.iter())["claude"].total, 20);
        assert_eq!(usage::totals(persisted.iter())["codex"].total, 10);
        assert_eq!(
            store.get::<std::collections::HashMap<String, u64>>("token_baseline"),
            Some(baseline)
        );
    }
    #[test]
    fn newer_schema_is_preserved() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("agentlens.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA user_version=99").unwrap();
        drop(conn);
        assert!(Store::open(temp.path()).is_err());
        let conn = Connection::open(&path).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            99
        );
    }
    #[test]
    fn legacy_mcp_details_are_removed_without_touching_other_data() {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(temp.path()).unwrap();
        store.set("unrelated", &"keep-me").unwrap();
        // Simulate an earlier build, including details already in the main DB.
        store.conn.execute_batch(
            "CREATE TABLE mcp_sessions (session_id TEXT PRIMARY KEY, identity TEXT, parsed_at INTEGER);
             CREATE TABLE mcp_calls (session_id TEXT, call_id TEXT, start_ms INTEGER);
             INSERT INTO mcp_sessions VALUES ('private-session-marker', 'private-fingerprint-marker', 123);
             INSERT INTO mcp_calls VALUES ('private-session-marker', 'private-call-marker', 456);
             PRAGMA wal_checkpoint(TRUNCATE);",
        ).unwrap();
        // Also leave old detail frames in the WAL while the first connection is open.
        store.conn.execute_batch(
            "INSERT INTO mcp_calls VALUES ('private-session-marker', 'private-wal-marker', 789);",
        ).unwrap();
        let migrated = Store::open(temp.path()).unwrap();
        assert_eq!(
            migrated.get::<String>("unrelated").as_deref(),
            Some("keep-me")
        );
        let count: i64 = migrated
            .conn
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE name IN ('mcp_calls','mcp_sessions')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 0);
        for name in ["agentlens.sqlite", "agentlens.sqlite-wal"] {
            let bytes = fs::read(temp.path().join(name)).unwrap_or_default();
            for marker in [
                "private-session-marker",
                "private-fingerprint-marker",
                "private-call-marker",
                "private-wal-marker",
            ] {
                assert!(!bytes.windows(marker.len()).any(|w| w == marker.as_bytes()));
            }
        }
        drop(migrated);
        drop(store);
        let reopened = Store::open(temp.path()).unwrap();
        assert!(reopened.conn.prepare("SELECT * FROM mcp_calls").is_err());
    }
}

#[cfg(test)]
mod inventory_tests {
    use super::*;
    #[test]
    fn inventory_distribution_matches_full_totals_and_pages_across_restart() {
        let directory = tempfile::tempdir().unwrap();
        let roots: Vec<_> = (0..2)
            .map(|i| Root {
                id: i.to_string(),
                path: format!("/projects/{i}"),
                agent: "unknown".into(),
                label: format!("project-{i}"),
                custom: true,
                source: "scan".into(),
            })
            .collect();
        let files: Vec<_> = (0..132)
            .map(|i| FileEntry {
                id: format!("/projects/{}/file-{i}", i % 2),
                root_id: (i % 2).to_string(),
                path: format!("/projects/{}/file-{i}", i % 2),
                relative_path: format!("file-{i}"),
                agent: "unknown".into(),
                category: "project".into(),
                size: ((i + 1) * 10) as u64,
                modified: now(),
                identity: i.to_string(),
                eligible: false,
                reason: "Protected".into(),
                cleanup_status: if i < 130 { "protected" } else { "sessions" }.into(),
                session_id: None,
            })
            .collect();
        let mut store = Store::open(directory.path()).unwrap();
        store.replace_inventory(&files, &roots).unwrap();
        drop(store);
        let reopened = Store::open(directory.path()).unwrap();
        let all = reopened
            .inventory_details("protected", None, "", 0)
            .unwrap();
        assert_eq!(all.count, 130);
        assert_eq!(all.bytes, files[..130].iter().map(|f| f.size).sum::<u64>());
        assert_eq!(all.groups.iter().map(|g| g.bytes).sum::<u64>(), all.bytes);
        assert_eq!(all.groups.len(), 2);
        let second = reopened
            .inventory_details("protected", None, "", 50)
            .unwrap();
        let third = reopened
            .inventory_details("protected", None, "", 100)
            .unwrap();
        let ids: std::collections::HashSet<_> = all
            .files
            .iter()
            .chain(&second.files)
            .chain(&third.files)
            .map(|f| f.id.as_str())
            .collect();
        assert_eq!(ids.len(), 130);
        let project = reopened
            .inventory_details("protected", Some("1"), "", 0)
            .unwrap();
        assert_eq!(project.count, 65);
        assert!(project.files.iter().all(|f| f.root_id == "1"));
        assert!(reopened
            .inventory_details("protected", None, "%", 0)
            .unwrap()
            .files
            .is_empty());
        assert_eq!(
            reopened
                .inventory_details("protected", None, "file-129", 0)
                .unwrap()
                .count,
            1
        );
    }
    #[test]
    fn inventory_reconciliation_skips_unchanged_rows_and_removes_stale_files() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let root = Root {
            id: "p".into(),
            path: "/p".into(),
            label: "p".into(),
            agent: "codex".into(),
            custom: false,
            source: "global".into(),
        };
        let mut file = FileEntry {
            id: "/p/f".into(),
            root_id: "p".into(),
            path: "/p/f".into(),
            relative_path: "f".into(),
            agent: "codex".into(),
            category: "cache".into(),
            size: 10,
            modified: now(),
            identity: "1".into(),
            eligible: false,
            reason: "retained".into(),
            cleanup_status: "recent".into(),
            session_id: None,
        };
        let mut other = file.clone();
        other.id = "/p/g".into();
        other.path = other.id.clone();
        store
            .replace_inventory(&[file.clone(), other.clone()], std::slice::from_ref(&root))
            .unwrap();
        store
            .conn
            .execute_batch(
                r#"
                CREATE TEMP TABLE updates (n INTEGER);
                INSERT INTO updates VALUES (0);
                CREATE TEMP TRIGGER count_updates AFTER UPDATE ON inventory_files
                BEGIN
                    UPDATE updates SET n=n+1;
                END;
            "#,
            )
            .unwrap();
        store
            .replace_inventory(&[file.clone(), other], std::slice::from_ref(&root))
            .unwrap();
        assert_eq!(
            store
                .conn
                .query_row("SELECT n FROM updates", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            0
        );
        file.size = 99;
        store.replace_inventory(&[file], &[root]).unwrap();
        assert_eq!(
            store
                .conn
                .query_row("SELECT n FROM updates", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
        let details = store.inventory_details("recent", None, "", 0).unwrap();
        assert_eq!((details.count, details.bytes), (1, 99));
    }
    #[test]
    fn failed_inventory_transaction_keeps_previous_index() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let roots = vec![Root {
            id: "p".into(),
            path: "/p".into(),
            label: "p".into(),
            agent: "unknown".into(),
            custom: true,
            source: "scan".into(),
        }];
        let f = FileEntry {
            id: "/p/f".into(),
            root_id: "p".into(),
            path: "/p/f".into(),
            relative_path: "f".into(),
            agent: "unknown".into(),
            category: "project".into(),
            size: 10,
            modified: now(),
            identity: "1".into(),
            eligible: false,
            reason: "protected".into(),
            cleanup_status: "protected".into(),
            session_id: None,
        };
        store.replace_inventory(&[f.clone()], &roots).unwrap();
        assert!(store.replace_inventory(&[f.clone(), f], &roots).is_err());
        assert_eq!(
            store
                .inventory_details("protected", None, "", 0)
                .unwrap()
                .bytes,
            10
        );
    }
}

#[cfg(test)]
mod resource_activity_tests {
    use super::*;
    #[test]
    fn resource_history_persists_exact_scopes_and_bounds_retention() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::open(directory.path()).unwrap();
        let time = now();
        for (time, memory) in [(time - 90000, 900), (time - 720, 100), (time, 200)] {
            let points = std::collections::HashMap::from([(
                ("process".into(), "1:10".into()),
                crate::resources::ResourcePoint {
                    time,
                    memory,
                    cpu: 2.5,
                    processes: 1,
                },
            )]);
            store.resource_samples(&points).unwrap();
        }
        drop(store);
        let store = Store::open(directory.path()).unwrap();
        let history = store
            .resource_history("process", "1:10", time - 86400)
            .unwrap();
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].memory, 100);
        assert_eq!(history[1].memory, 200);
        assert_eq!(history[1].cpu, 2.5);
        assert!(store
            .resource_history("process", "1:20", time - 86400)
            .unwrap()
            .is_empty());
        assert_eq!(
            store
                .conn
                .query_row("SELECT COUNT(*) FROM resource_samples", [], |r| r
                    .get::<_, usize>(0))
                .unwrap(),
            2
        );
    }
    #[test]
    fn old_operations_remain_readable_when_storage_records_exceed_global_limit() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let time = now();
        for (kind, count) in [
            ("cleanup", 1),
            ("discovery", 1),
            ("process", 1),
            ("growth", 450),
        ] {
            for i in 0..count {
                store
                    .event(&Activity {
                        id: format!("{kind}-{i}"),
                        time: time - i,
                        kind: kind.into(),
                        agent: "codex".into(),
                        title: "fixture".into(),
                        detail: "fixture".into(),
                        bytes: 0,
                        context: None,
                    })
                    .unwrap();
            }
        }
        let events = store.activity();
        assert_eq!(events.len(), 403);
        for kind in ["cleanup", "discovery", "process"] {
            assert!(events.iter().any(|e| e.kind == kind));
        }
    }
}
