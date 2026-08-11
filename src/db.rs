use crate::model::{
    EventRecord, HandoffSnapshot, ProjectRecord, SearchHit, SessionRecord, TaskRecord,
    TransferManifestV1,
};
use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let db = Self { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        let version: u32 = self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > crate::DATABASE_SCHEMA_VERSION {
            anyhow::bail!(
                "database schema {version} is newer than supported schema {}",
                crate::DATABASE_SCHEMA_VERSION
            );
        }
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY, root TEXT NOT NULL, json TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS tasks (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, status TEXT NOT NULL,
                objective TEXT NOT NULL, json TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_tasks_project ON tasks(project_id, updated_at DESC);
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT,
                provider TEXT NOT NULL, native_session_id TEXT NOT NULL, json TEXT NOT NULL,
                UNIQUE(provider, native_session_id)
            );
            CREATE TABLE IF NOT EXISTS events (
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, project_id TEXT NOT NULL,
                task_id TEXT, provider TEXT NOT NULL, role TEXT NOT NULL, kind TEXT NOT NULL,
                prose TEXT, source_hash TEXT NOT NULL UNIQUE, timestamp TEXT, json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_events_scope ON events(project_id, task_id, timestamp);
            CREATE VIRTUAL TABLE IF NOT EXISTS event_fts USING fts5(
                event_id UNINDEXED, project_id UNINDEXED, task_id UNINDEXED,
                provider UNINDEXED, role UNINDEXED, prose, tokenize='unicode61'
            );
            CREATE TABLE IF NOT EXISTS handoffs (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT NOT NULL,
                created_at TEXT NOT NULL, git_digest TEXT NOT NULL, json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_handoffs_task ON handoffs(task_id, created_at DESC);
            CREATE TABLE IF NOT EXISTS handoff_parents (
                handoff_id TEXT NOT NULL, parent_id TEXT NOT NULL,
                PRIMARY KEY(handoff_id, parent_id)
            );
            CREATE TABLE IF NOT EXISTS objects (
                object_id TEXT PRIMARY KEY, project_id TEXT NOT NULL, object_type TEXT NOT NULL,
                local_path TEXT, imported_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS redaction_audit (
                id INTEGER PRIMARY KEY, created_at TEXT NOT NULL, project_id TEXT,
                content_hash TEXT NOT NULL, outcome TEXT NOT NULL, reasons TEXT NOT NULL, bytes INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS embeddings (
                event_id TEXT NOT NULL, model TEXT NOT NULL, project_id TEXT NOT NULL,
                task_id TEXT, provider TEXT NOT NULL, vector_json TEXT NOT NULL,
                PRIMARY KEY(event_id, model)
            );
            CREATE TABLE IF NOT EXISTS revoked_devices (
                project_id TEXT NOT NULL, device_id TEXT NOT NULL, revoked_at TEXT NOT NULL,
                PRIMARY KEY(project_id, device_id)
            );
            CREATE TABLE IF NOT EXISTS transfers (
                id TEXT PRIMARY KEY, project_id TEXT NOT NULL, task_id TEXT NOT NULL,
                source_provider TEXT NOT NULL, source_session_id TEXT NOT NULL,
                target_provider TEXT NOT NULL, target_session_id TEXT NOT NULL,
                parent_transfer_id TEXT, status TEXT NOT NULL, created_at TEXT NOT NULL,
                json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_transfers_task ON transfers(task_id, created_at DESC);
            CREATE UNIQUE INDEX IF NOT EXISTS idx_transfers_target ON transfers(target_provider, target_session_id);
            CREATE TABLE IF NOT EXISTS transfer_event_map (
                transfer_id TEXT NOT NULL, canonical_event_id TEXT NOT NULL,
                source_ordinal INTEGER NOT NULL, target_ordinal INTEGER NOT NULL,
                canonical_hash TEXT NOT NULL,
                PRIMARY KEY(transfer_id, canonical_event_id)
            );
            "#,
        )?;
        self.conn
            .pragma_update(None, "user_version", crate::DATABASE_SCHEMA_VERSION)?;
        Ok(())
    }

    pub fn upsert_project(&self, project: &ProjectRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO projects(id,root,json,updated_at) VALUES(?1,?2,?3,?4)\
             ON CONFLICT(id) DO UPDATE SET root=excluded.root,json=excluded.json,updated_at=excluded.updated_at",
            params![project.id, project.root, serde_json::to_string(project)?, crate::util::now()],
        )?;
        Ok(())
    }

    pub fn projects(&self) -> Result<Vec<ProjectRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT json FROM projects ORDER BY updated_at DESC")?;
        stmt.query_map([], |row| row.get::<_, String>(0))?
            .map(|value| Ok(serde_json::from_str(&value?)?))
            .collect()
    }

    pub fn project(&self, id: &str) -> Result<Option<ProjectRecord>> {
        let json = self
            .conn
            .query_row("SELECT json FROM projects WHERE id=?1", [id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        json.map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    pub fn upsert_task(&self, task: &TaskRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO tasks(id,project_id,status,objective,json,updated_at) VALUES(?1,?2,?3,?4,?5,?6)\
             ON CONFLICT(id) DO UPDATE SET status=excluded.status,objective=excluded.objective,json=excluded.json,updated_at=excluded.updated_at",
            params![task.id, task.project_id, task.status, task.objective, serde_json::to_string(task)?, task.updated_at],
        )?;
        Ok(())
    }

    pub fn tasks(&self, project_id: &str) -> Result<Vec<TaskRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT json FROM tasks WHERE project_id=?1 ORDER BY updated_at DESC")?;
        stmt.query_map([project_id], |row| row.get::<_, String>(0))?
            .map(|value| Ok(serde_json::from_str(&value?)?))
            .collect()
    }

    pub fn task(&self, id: &str) -> Result<Option<TaskRecord>> {
        let json = self
            .conn
            .query_row("SELECT json FROM tasks WHERE id=?1", [id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        json.map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    pub fn set_active_task(&self, project_id: &str, task_id: &str) -> Result<()> {
        self.meta_set(&format!("active-task:{project_id}"), task_id)
    }

    pub fn active_task(&self, project_id: &str) -> Result<Option<String>> {
        self.meta_get(&format!("active-task:{project_id}"))
    }

    pub fn upsert_session(&self, session: &SessionRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sessions(id,project_id,task_id,provider,native_session_id,json) VALUES(?1,?2,?3,?4,?5,?6)\
             ON CONFLICT(provider,native_session_id) DO UPDATE SET task_id=excluded.task_id,json=excluded.json",
            params![session.id, session.project_id, session.task_id, session.provider, session.native_session_id, serde_json::to_string(session)?],
        )?;
        Ok(())
    }

    pub fn session_id(&self, provider: &str, native_id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM sessions WHERE provider=?1 AND native_session_id=?2",
                params![provider, native_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn insert_event(&self, event: &EventRecord) -> Result<bool> {
        let changed = self.conn.execute(
            "INSERT OR IGNORE INTO events(id,session_id,project_id,task_id,provider,role,kind,prose,source_hash,timestamp,json)\
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![event.id, event.session_id, event.project_id, event.task_id, event.provider, event.role, event.kind,
                event.prose, event.source_hash, event.timestamp, serde_json::to_string(event)?],
        )?;
        if changed > 0
            && let Some(prose) = event.prose.as_deref().filter(|v| !v.trim().is_empty())
        {
            self.conn.execute(
                    "INSERT INTO event_fts(event_id,project_id,task_id,provider,role,prose) VALUES(?1,?2,?3,?4,?5,?6)",
                    params![event.id, event.project_id, event.task_id, event.provider, event.role, prose],
                )?;
        }
        Ok(changed > 0)
    }

    pub fn insert_handoff(&self, handoff: &HandoffSnapshot) -> Result<()> {
        self.conn.execute(
            "INSERT OR IGNORE INTO handoffs(id,project_id,task_id,created_at,git_digest,json) VALUES(?1,?2,?3,?4,?5,?6)",
            params![handoff.id, handoff.project_id, handoff.task_id, handoff.created_at,
                handoff.git.state_digest, serde_json::to_string(handoff)?],
        )?;
        for parent in &handoff.parent_ids {
            self.conn.execute(
                "INSERT OR IGNORE INTO handoff_parents(handoff_id,parent_id) VALUES(?1,?2)",
                params![handoff.id, parent],
            )?;
        }
        Ok(())
    }

    pub fn latest_handoff(&self, task_id: &str) -> Result<Option<HandoffSnapshot>> {
        let json = self
            .conn
            .query_row(
                "SELECT json FROM handoffs WHERE task_id=?1 ORDER BY created_at DESC LIMIT 1",
                [task_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        json.map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    pub fn handoff_heads(&self, task_id: &str) -> Result<Vec<HandoffSnapshot>> {
        let mut stmt = self.conn.prepare(
            "SELECT h.json FROM handoffs h WHERE h.task_id=?1 AND NOT EXISTS(SELECT 1 FROM handoff_parents p WHERE p.parent_id=h.id) ORDER BY h.created_at DESC"
        )?;
        stmt.query_map([task_id], |row| row.get::<_, String>(0))?
            .map(|value| Ok(serde_json::from_str(&value?)?))
            .collect()
    }

    pub fn sessions_for_task(&self, task_id: &str) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT native_session_id FROM sessions WHERE task_id=?1 ORDER BY rowid")?;
        stmt.query_map([task_id], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn transfer_source_sessions(
        &self,
        task_id: &str,
        target_provider: &str,
    ) -> Result<Vec<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT json FROM sessions WHERE task_id=?1 AND provider<>?2 ORDER BY rowid DESC",
        )?;
        let mut sessions = stmt
            .query_map(params![task_id, target_provider], |row| {
                row.get::<_, String>(0)
            })?
            .map(|value| Ok(serde_json::from_str(&value?)?))
            .collect::<Result<Vec<SessionRecord>>>()?;
        sessions.sort_by(|a, b| b.captured_at.cmp(&a.captured_at));
        Ok(sessions)
    }

    pub fn transfer_source_session(
        &self,
        task_id: &str,
        target_provider: &str,
        requested: Option<&str>,
    ) -> Result<Option<SessionRecord>> {
        let sessions = self.transfer_source_sessions(task_id, target_provider)?;
        Ok(match requested {
            Some(id) => sessions
                .into_iter()
                .find(|session| session.id == id || session.native_session_id == id),
            None => sessions.into_iter().next(),
        })
    }

    pub fn latest_session_for_provider(&self, provider: &str) -> Result<Option<SessionRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT json FROM sessions WHERE provider=?1")?;
        let mut sessions = stmt
            .query_map([provider], |row| row.get::<_, String>(0))?
            .map(|value| Ok(serde_json::from_str(&value?)?))
            .collect::<Result<Vec<SessionRecord>>>()?;
        sessions.sort_by(|a, b| b.captured_at.cmp(&a.captured_at));
        Ok(sessions.into_iter().next())
    }

    pub fn insert_transfer(&self, transfer: &TransferManifestV1) -> Result<()> {
        if let Some(existing) = self.transfer(&transfer.id)? {
            if serde_json::to_vec(&existing)? == serde_json::to_vec(transfer)? {
                return Ok(());
            }
            anyhow::bail!("transfer {} is immutable and already exists", transfer.id);
        }
        self.conn.execute(
            "INSERT INTO transfers(id,project_id,task_id,source_provider,source_session_id,target_provider,target_session_id,parent_transfer_id,status,created_at,json)\
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                transfer.id,
                transfer.project_id,
                transfer.task_id,
                transfer.source_provider,
                transfer.source_session_id,
                transfer.target_provider,
                transfer.target_session_id,
                transfer.parent_transfer_id,
                transfer.status,
                transfer.created_at,
                serde_json::to_string(transfer)?
            ],
        )?;
        for mapping in &transfer.event_map {
            self.conn.execute(
                "INSERT INTO transfer_event_map(transfer_id,canonical_event_id,source_ordinal,target_ordinal,canonical_hash) VALUES(?1,?2,?3,?4,?5)",
                params![transfer.id, mapping.canonical_event_id, mapping.source_ordinal as i64, mapping.target_ordinal as i64, mapping.canonical_hash],
            )?;
        }
        Ok(())
    }

    pub fn delete_unpublished_transfer(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM transfer_event_map WHERE transfer_id=?1", [id])?;
        self.conn
            .execute("DELETE FROM transfers WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn transfer(&self, id: &str) -> Result<Option<TransferManifestV1>> {
        let json = self
            .conn
            .query_row("SELECT json FROM transfers WHERE id=?1", [id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        json.map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    pub fn parent_transfer_for_session(
        &self,
        provider: &str,
        session_id: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM transfers WHERE target_provider=?1 AND target_session_id=?2 AND status='verified' ORDER BY created_at DESC LIMIT 1",
                params![provider, session_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn latest_transfer(&self) -> Result<Option<TransferManifestV1>> {
        let json = self
            .conn
            .query_row(
                "SELECT json FROM transfers ORDER BY created_at DESC LIMIT 1",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        json.map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    pub fn transfer_heads(&self, task_id: &str, provider: &str) -> Result<Vec<TransferManifestV1>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.json FROM transfers t WHERE t.task_id=?1 AND t.target_provider=?2 AND t.status='verified'\
             AND NOT EXISTS(SELECT 1 FROM transfers child WHERE child.parent_transfer_id=t.id AND child.status='verified')\
             ORDER BY t.created_at DESC",
        )?;
        stmt.query_map(params![task_id, provider], |row| row.get::<_, String>(0))?
            .map(|value| Ok(serde_json::from_str(&value?)?))
            .collect()
    }

    pub fn recent_prose(&self, task_id: &str, limit: usize) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT prose FROM events WHERE task_id=?1 AND prose IS NOT NULL AND role IN ('user','assistant') ORDER BY rowid DESC LIMIT ?2"
        )?;
        let mut values = stmt
            .query_map(params![task_id, limit as i64], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        values.reverse();
        Ok(values)
    }

    pub fn events_for_task(&self, task_id: &str) -> Result<Vec<EventRecord>> {
        let mut stmt = self
            .conn
            .prepare("SELECT json FROM events WHERE task_id=?1 ORDER BY rowid")?;
        stmt.query_map([task_id], |row| row.get::<_, String>(0))?
            .map(|value| Ok(serde_json::from_str(&value?)?))
            .collect()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn search(
        &self,
        query: &str,
        project_id: Option<&str>,
        task_id: Option<&str>,
        provider: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        let sql = "SELECT f.event_id,e.session_id,f.provider,f.role,e.timestamp,snippet(event_fts,5,'[',']','…',24),bm25(event_fts)\
             FROM event_fts f JOIN events e ON e.id=f.event_id WHERE event_fts MATCH ?1\
             AND (?2 IS NULL OR f.project_id=?2) AND (?3 IS NULL OR f.task_id=?3) AND (?4 IS NULL OR f.provider=?4)\
             AND (?5 IS NULL OR e.timestamp>=?5) AND (?6 IS NULL OR e.timestamp<=?6) ORDER BY bm25(event_fts) LIMIT ?7";
        let mut stmt = self.conn.prepare(sql)?;
        let mut rows = stmt.query(rusqlite::params![
            query,
            project_id,
            task_id,
            provider,
            from,
            to,
            limit as i64
        ])?;
        let mut hits = Vec::new();
        while let Some(row) = rows.next()? {
            hits.push(SearchHit {
                event_id: row.get(0)?,
                session_id: row.get(1)?,
                provider: row.get(2)?,
                role: row.get(3)?,
                timestamp: row.get(4)?,
                text: row.get(5)?,
                score: row.get(6)?,
            });
        }
        Ok(hits)
    }

    pub fn event(&self, event_id: &str) -> Result<Option<EventRecord>> {
        let json = self
            .conn
            .query_row("SELECT json FROM events WHERE id=?1", [event_id], |row| {
                row.get::<_, String>(0)
            })
            .optional()?;
        json.map(|value| serde_json::from_str(&value).map_err(Into::into))
            .transpose()
    }

    pub fn upsert_embedding(&self, event: &EventRecord, model: &str, vector: &[f32]) -> Result<()> {
        self.conn.execute(
            "INSERT INTO embeddings(event_id,model,project_id,task_id,provider,vector_json) VALUES(?1,?2,?3,?4,?5,?6)\
             ON CONFLICT(event_id,model) DO UPDATE SET vector_json=excluded.vector_json",
            params![event.id, model, event.project_id, event.task_id, event.provider, serde_json::to_string(vector)?],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn semantic_search(
        &self,
        query: &[f32],
        model: &str,
        project_id: Option<&str>,
        task_id: Option<&str>,
        provider: Option<&str>,
        from: Option<&str>,
        to: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>> {
        let mut stmt = self.conn.prepare(
            "SELECT e.id,e.session_id,e.provider,e.role,e.timestamp,e.prose,v.vector_json\
             FROM embeddings v JOIN events e ON e.id=v.event_id\
             WHERE v.model=?1 AND (?2 IS NULL OR v.project_id=?2) AND (?3 IS NULL OR v.task_id=?3) AND (?4 IS NULL OR v.provider=?4)\
             AND (?5 IS NULL OR e.timestamp>=?5) AND (?6 IS NULL OR e.timestamp<=?6)"
        )?;
        let rows = stmt.query_map(
            params![model, project_id, task_id, provider, from, to],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, String>(6)?,
                ))
            },
        )?;
        let mut hits = Vec::new();
        for row in rows {
            let (event_id, session_id, provider, role, timestamp, text, vector) = row?;
            let vector: Vec<f32> = serde_json::from_str(&vector)?;
            if vector.len() != query.len() {
                continue;
            }
            let score = cosine(query, &vector);
            hits.push(SearchHit {
                event_id,
                session_id,
                provider,
                role,
                timestamp,
                text: text.unwrap_or_default(),
                score: -(score as f64),
            });
        }
        hits.sort_by(|a, b| {
            a.score
                .partial_cmp(&b.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(limit);
        Ok(hits)
    }

    pub fn object_known(&self, object_id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM objects WHERE object_id=?1",
                [object_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn revoke_device(&self, project_id: &str, device_id: &str, revoked_at: &str) -> Result<()> {
        self.conn.execute("INSERT INTO revoked_devices(project_id,device_id,revoked_at) VALUES(?1,?2,?3) ON CONFLICT(project_id,device_id) DO UPDATE SET revoked_at=excluded.revoked_at",
            params![project_id, device_id, revoked_at])?;
        Ok(())
    }

    pub fn device_revoked(&self, project_id: &str, device_id: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM revoked_devices WHERE project_id=?1 AND device_id=?2",
                params![project_id, device_id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn mark_object(
        &self,
        object_id: &str,
        project_id: &str,
        object_type: &str,
        path: Option<&str>,
    ) -> Result<()> {
        self.conn.execute("INSERT OR IGNORE INTO objects(object_id,project_id,object_type,local_path,imported_at) VALUES(?1,?2,?3,?4,?5)",
            params![object_id, project_id, object_type, path, crate::util::now()])?;
        Ok(())
    }

    pub fn audit_redaction(
        &self,
        project_id: Option<&str>,
        hash: &str,
        outcome: &str,
        reasons: &[String],
        bytes: usize,
    ) -> Result<()> {
        self.conn.execute("INSERT INTO redaction_audit(created_at,project_id,content_hash,outcome,reasons,bytes) VALUES(?1,?2,?3,?4,?5,?6)",
            params![crate::util::now(), project_id, hash, outcome, serde_json::to_string(reasons)?, bytes as i64])?;
        Ok(())
    }

    pub fn counts(&self) -> Result<(i64, i64, i64, i64)> {
        Ok((
            self.conn
                .query_row("SELECT count(*) FROM projects", [], |r| r.get(0))?,
            self.conn
                .query_row("SELECT count(*) FROM tasks", [], |r| r.get(0))?,
            self.conn
                .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))?,
            self.conn
                .query_row("SELECT count(*) FROM events", [], |r| r.get(0))?,
        ))
    }

    pub fn meta_get(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT value FROM metadata WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()?)
    }

    pub fn meta_set(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute("INSERT INTO metadata(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key,value])?;
        Ok(())
    }

    pub fn meta_increment(&self, key: &str, delta: u64) -> Result<u64> {
        let value = self
            .meta_get(key)?
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
            .saturating_add(delta);
        self.meta_set(key, &value.to_string())?;
        Ok(value)
    }

    pub fn redaction_counts(&self) -> Result<(i64, i64)> {
        Ok((
            self.conn.query_row(
                "SELECT count(*) FROM redaction_audit WHERE outcome='allowed'",
                [],
                |r| r.get(0),
            )?,
            self.conn.query_row(
                "SELECT count(*) FROM redaction_audit WHERE outcome='blocked'",
                [],
                |r| r.get(0),
            )?,
        ))
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}

fn cosine(a: &[f32], b: &[f32]) -> f32 {
    let dot = a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
    let an = a.iter().map(|v| v * v).sum::<f32>().sqrt();
    let bn = b.iter().map(|v| v * v).sum::<f32>().sqrt();
    if an == 0.0 || bn == 0.0 {
        0.0
    } else {
        dot / (an * bn)
    }
}

pub fn open_default() -> Result<(crate::config::Paths, Database)> {
    let paths = crate::config::Paths::discover()?;
    paths.ensure()?;
    let db = Database::open(&paths.database()).context("open One Memory index")?;
    Ok((paths, db))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_v1_database_to_transfer_schema_v2() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("index.sqlite");
        {
            let connection = Connection::open(&path)?;
            connection.pragma_update(None, "user_version", 1)?;
            connection.execute_batch(
                "CREATE TABLE metadata (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
            )?;
        }
        let db = Database::open(&path)?;
        let version: u32 = db
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?;
        assert_eq!(version, crate::DATABASE_SCHEMA_VERSION);
        let table: String = db.conn.query_row(
            "SELECT name FROM sqlite_master WHERE type='table' AND name='transfers'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(table, "transfers");
        Ok(())
    }
}
