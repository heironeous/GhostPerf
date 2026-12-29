use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// How long SQLite waits for another connection's write lock (e.g. UI rename
/// or delete vs. agent batch flush or retention VACUUM) before failing with
/// `SQLITE_BUSY`.
const BUSY_TIMEOUT: Duration = Duration::from_millis(5000);

/// Columns added to `metrics` by `migrate` after the original schema.
const MIGRATED_METRICS_COLUMNS: &[&str] = &[
    "context_switches_per_sec",
    "page_faults_per_sec",
    "gpu_pct",
    "disk_queue_len",
    "temps_json",
    "cpu_freq_mhz",
    "cpu_perf_pct",
    "cpu_perf_limit_pct",
    "cpu_perf_limit_flags",
    "fps",
    "frametime_p99_ms",
];

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Sqlite(#[from] rusqlite::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: i64,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub label: Option<String>,
    pub host_info: Option<String>,
}

/// Cheap per-session aggregate stats for a list-view row — see
/// `Store::session_summary`. `None` fields mean the session has no samples
/// yet (e.g. started and stopped with nothing recorded in between).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub sample_count: i64,
    pub avg_cpu_pct: Option<f64>,
    pub peak_cpu_pct: Option<f64>,
    pub peak_mem_used_mb: Option<f64>,
    /// Highest memory-in-use percentage over the session, as defined by
    /// `MetricSample::mem_used_pct`.
    pub peak_mem_used_pct: Option<f64>,
    /// `(kind, count)`, one row per distinct `events.kind` for the session.
    pub event_counts: Vec<(String, i64)>,
    /// Hottest reading of each [`SensorKind`] over the session, in °C,
    /// hottest kind first. Empty for a session with no temperature readings
    /// (no readable sensor, or recorded before temperatures existed).
    pub peak_temps: Vec<(SensorKind, f64)>,
    /// `ts` of the newest sample on disk. For a recording session, where the
    /// agent's unflushed samples (its `tail`) pick up: the live session list
    /// (Phase 7) adds those newer than this to the summary.
    #[serde(default)]
    pub last_sample_ts: Option<i64>,
}

/// What a temperature sensor measures, for grouping (the overlay's one
/// number per kind, the session list's peaks) and per-kind thresholds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SensorKind {
    /// No Windows source yet (it needs a kernel driver; see TODO.md). The
    /// Linux dev build reports `x86_pkg_temp`-style zones as this.
    Cpu,
    Gpu,
    /// An ACPI thermal zone. Usually a motherboard or chassis sensor, never
    /// the CPU die, and on many desktops a fixed placeholder value from the
    /// firmware rather than a real sensor (see `TempReading`).
    Board,
    /// A kind written by a newer version, so this one can still load the
    /// rest of the sample instead of failing on it.
    #[serde(other)]
    Other,
}

impl SensorKind {
    /// The lowercase name used in JSON and in the agent's `live` reply.
    pub fn as_str(self) -> &'static str {
        match self {
            SensorKind::Cpu => "cpu",
            SensorKind::Gpu => "gpu",
            SensorKind::Board => "board",
            SensorKind::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "cpu" => SensorKind::Cpu,
            "gpu" => SensorKind::Gpu,
            "board" => SensorKind::Board,
            _ => SensorKind::Other,
        }
    }

    /// For people: chart legends, the session list, the overlay.
    pub fn label(self) -> &'static str {
        match self {
            SensorKind::Cpu => "CPU",
            SensorKind::Gpu => "GPU",
            SensorKind::Board => "Board",
            SensorKind::Other => "Other",
        }
    }
}

/// One temperature sensor's reading in one sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TempReading {
    /// Stable across samples (it names the chart line): the GPU's adapter
    /// name, or the ACPI zone's name. Two identical GPUs get distinct names.
    pub sensor: String,
    pub kind: SensorKind,
    pub celsius: f32,
}

/// CPU frequency and performance limiting, from the Windows `Processor
/// Information(_Total)` counters. Temperature itself isn't readable on
/// Windows without a kernel driver, but the CPU slowing itself down is: a
/// heat or power problem shows up here as `limit_pct` dropping below 100.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CpuPerf {
    /// Effective clock (`Actual Frequency`), base clock × `perf_pct` / 100.
    pub freq_mhz: f32,
    /// Performance relative to the base clock (`% Processor Performance`).
    /// Over 100 means turbo.
    pub perf_pct: f32,
    /// The highest performance currently allowed, as a percentage
    /// (`% Performance Limit`): 100 means not limited.
    pub limit_pct: f32,
    /// `Performance Limit Flags`, stored as is. Non-zero means some limit is
    /// active. Microsoft doesn't document which bit means what (thermal,
    /// power, current, …), so nothing here tells them apart.
    pub limit_flags: u32,
}

impl CpuPerf {
    /// Whether anything is holding the CPU below its full performance. 99.5,
    /// not 100: the counter is a formatted double.
    pub fn is_limited(&self) -> bool {
        self.limit_pct < 99.5 || self.limit_flags != 0
    }
}

fn is_zero_f64(v: &f64) -> bool {
    *v == 0.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessSample {
    pub pid: u32,
    pub name: String,
    pub cpu_pct: f32,
    pub mem_mb: f32,
    /// Per-process disk read bytes/sec over this sample interval. Defaults to
    /// `0.0` for samples recorded before per-process disk I/O was tracked.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub disk_read_bps: f64,
    /// Per-process disk write bytes/sec over this sample interval.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub disk_write_bps: f64,
    /// Windows HANDLE count (leak detection). `None` where unavailable (e.g.
    /// not sampled this tick, or unsupported on the platform). On the Linux
    /// dev build this is approximated with the open-fd count, which is not
    /// the same metric but exercises the same plumbing.
    #[serde(default)]
    pub handle_count: Option<u32>,
    #[serde(default)]
    pub thread_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricSample {
    pub ts: i64,
    pub cpu_pct: f32,
    pub cpu_per_core_pct: Vec<f32>,
    pub mem_used_mb: f32,
    pub mem_available_mb: f32,
    pub disk_read_bps: f64,
    pub disk_write_bps: f64,
    pub net_rx_bps: f64,
    pub net_tx_bps: f64,
    #[serde(default)]
    pub context_switches_per_sec: f64,
    #[serde(default)]
    pub page_faults_per_sec: f64,
    /// `None` when no GPU counter is available on this machine.
    #[serde(default)]
    pub gpu_pct: Option<f32>,
    /// Average number of disk requests outstanding (queued or in service)
    /// across all physical disks over the sample interval. `None` when the
    /// counter isn't available, and for samples recorded before it was
    /// added. Sustained values well above the number of disks mean I/O is
    /// backing up, which byte rates alone don't show: a stalled disk moves
    /// few bytes.
    #[serde(default)]
    pub disk_queue_len: Option<f32>,
    /// Every readable temperature sensor. Empty when none is readable, and
    /// for samples recorded before temperatures were added.
    #[serde(default)]
    pub temps: Vec<TempReading>,
    /// `None` where the counters aren't available, and for older samples.
    #[serde(default)]
    pub cpu_perf: Option<CpuPerf>,
    /// Live foreground FPS from passive ETW Present tracking (`None` when
    /// unavailable, disabled, or no active 3D app is presenting).
    #[serde(default)]
    pub fps: Option<f32>,
    /// 99th-percentile frametime (ms) over this sample interval ("1% low"
    /// frametime; `1000.0 / frametime_p99_ms` = 1% low FPS).
    #[serde(default)]
    pub frametime_p99_ms: Option<f32>,
    pub top_processes: Vec<ProcessSample>,
}

impl MetricSample {
    /// Total memory as seen by this sample: used + available. Not stored as
    /// its own column; this sum is constant across a session in practice
    /// (65 329 MB on the 64 GB test machine) and is the same total the
    /// agent's `mem_spike` threshold has always used.
    pub fn mem_total_mb(&self) -> f32 {
        self.mem_used_mb + self.mem_available_mb
    }

    /// Memory in use as a percentage of [`Self::mem_total_mb`]; `None` for a
    /// sample with no memory figures (total 0) rather than dividing by zero.
    /// The one definition shared by the agent's `mem_spike` threshold and the
    /// UI's memory chart, so a spike marker lines up with the curve that
    /// crosses the threshold. `Store::session_summary`'s SQL mirrors it.
    pub fn mem_used_pct(&self) -> Option<f32> {
        let total = self.mem_total_mb();
        (total > 0.0).then(|| self.mem_used_mb / total * 100.0)
    }

    /// The hottest sensor of `kind` in this sample: what the overlay shows
    /// for "GPU" when there are several GPUs.
    pub fn hottest(&self, kind: SensorKind) -> Option<f32> {
        self.temps
            .iter()
            .filter(|t| t.kind == kind)
            .map(|t| t.celsius)
            .reduce(f32::max)
    }
}

/// A point-in-time annotation alongside a session's metrics: a detected
/// stall, a threshold spike, or a correlated OS event-log entry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub session_id: i64,
    pub ts: i64,
    pub kind: String,
    pub value: f64,
    pub detail: Option<String>,
}

/// Event data not yet assigned an id, for batched inserts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewEvent {
    pub ts: i64,
    pub kind: String,
    pub value: f64,
    pub detail: Option<String>,
}

/// What the agent has recorded for the current session but not yet written
/// to the database: its reply to the `tail` control command (Phase 7).
///
/// The agent writes in batches (every `flush_batch_size` samples or
/// `flush_interval_ms`, 30 samples / 10 s by default) to keep disk writes
/// down, so a reader polling the database alone is up to a whole flush
/// behind. A live view reads both: the database for everything flushed,
/// this for the rest. Defined here because it's made of storage types and
/// both sides of the channel (agent and UI) already depend on this crate.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PendingData {
    /// The recording session these belong to; `None` when nothing is
    /// recording (then both lists are empty).
    pub session_id: Option<i64>,
    /// Buffered samples, oldest first.
    pub samples: Vec<MetricSample>,
    /// Buffered events, in the order they were detected (not always `ts`
    /// order: a stall is stamped when it ends).
    pub events: Vec<NewEvent>,
}

/// Owns the SQLite connection. Not `Sync` — callers that need the store from
/// multiple threads should own it on a single writer thread and talk to it
/// over a channel (see `agent`'s writer thread).
pub struct Store {
    conn: Connection,
    read_only: bool,
    has_summaries_table: bool,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        let mut store = Self {
            conn,
            read_only: false,
            has_summaries_table: false,
        };
        if !store.schema_is_current()? {
            store.migrate()?;
        }
        store.has_summaries_table = true;
        Ok(store)
    }

    /// Opens an existing database strictly read-only, without running
    /// `PRAGMA journal_mode` or DDL migrations. Safe to call while the agent
    /// holds a write lock or on a read-only copy of a database.
    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        let has_summaries_table = Self::table_exists(&conn, "session_summaries")?;
        Ok(Self {
            conn,
            read_only: true,
            has_summaries_table,
        })
    }

    /// Opens an existing database for the UI: read-write (so rename/delete
    /// still work) without acquiring DDL or WAL-setup locks when the schema
    /// is already current, and falling back to [`Self::open_read_only`] when
    /// the file cannot be opened writable.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        match Connection::open_with_flags(path, flags) {
            Ok(conn) => {
                conn.busy_timeout(BUSY_TIMEOUT)?;
                let mut store = Self {
                    conn,
                    read_only: false,
                    has_summaries_table: false,
                };
                if !store.schema_is_current()? {
                    store.migrate()?;
                }
                store.has_summaries_table = true;
                Ok(store)
            }
            Err(e) if path.exists() => Self::open_read_only(path).or(Err(e.into())),
            Err(e) => Err(e.into()),
        }
    }

    fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            params![name],
            |row| row.get(0),
        )?;
        Ok(exists > 0)
    }

    /// Overrides the connection's `busy_timeout` (defaults to 5 s).
    pub fn set_busy_timeout(&self, timeout: Duration) -> Result<()> {
        self.conn.busy_timeout(timeout)?;
        Ok(())
    }

    /// Read-only check for whether every table and migrated column already
    /// exists, so opening an up-to-date DB never takes a DDL write lock.
    fn schema_is_current(&self) -> Result<bool> {
        let tables: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master \
             WHERE type = 'table' AND name IN ('sessions', 'metrics', 'events', 'session_summaries')",
            [],
            |row| row.get(0),
        )?;
        if tables < 4 {
            return Ok(false);
        }
        let mut stmt = self.conn.prepare("PRAGMA table_info(metrics)")?;
        let columns: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(MIGRATED_METRICS_COLUMNS
            .iter()
            .all(|col| columns.iter().any(|existing| existing == col)))
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                started_at  INTEGER NOT NULL,
                ended_at    INTEGER,
                label       TEXT,
                host_info   TEXT
            );

            CREATE TABLE IF NOT EXISTS metrics (
                session_id          INTEGER NOT NULL REFERENCES sessions(id),
                ts                   INTEGER NOT NULL,
                cpu_pct              REAL NOT NULL,
                cpu_per_core_json   TEXT NOT NULL,
                mem_used_mb          REAL NOT NULL,
                mem_available_mb     REAL NOT NULL,
                disk_read_bps        REAL NOT NULL,
                disk_write_bps       REAL NOT NULL,
                net_rx_bps           REAL NOT NULL,
                net_tx_bps           REAL NOT NULL,
                top_processes_json  TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_metrics_session_ts
                ON metrics(session_id, ts);

            CREATE TABLE IF NOT EXISTS events (
                id          INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id  INTEGER NOT NULL REFERENCES sessions(id),
                ts          INTEGER NOT NULL,
                kind        TEXT NOT NULL,
                value       REAL NOT NULL,
                detail      TEXT
            );

            CREATE INDEX IF NOT EXISTS idx_events_session_ts
                ON events(session_id, ts);

            CREATE TABLE IF NOT EXISTS session_summaries (
                session_id        INTEGER PRIMARY KEY REFERENCES sessions(id),
                sample_count      INTEGER NOT NULL,
                avg_cpu_pct       REAL,
                peak_cpu_pct      REAL,
                peak_mem_used_mb  REAL,
                peak_mem_used_pct REAL,
                event_counts_json TEXT NOT NULL,
                peak_temps_json   TEXT NOT NULL,
                last_sample_ts    INTEGER
            );
            "#,
        )?;

        // `metrics` predates these columns; add them in place for existing
        // DBs rather than requiring a fresh file (sqlite can't add multiple
        // columns in one ALTER TABLE statement, so these run individually
        // and are each guarded by a column-existence check for idempotency).
        self.ensure_column(
            "metrics",
            "context_switches_per_sec",
            "REAL NOT NULL DEFAULT 0",
        )?;
        self.ensure_column("metrics", "page_faults_per_sec", "REAL NOT NULL DEFAULT 0")?;
        self.ensure_column("metrics", "gpu_pct", "REAL")?;
        self.ensure_column("metrics", "disk_queue_len", "REAL")?;
        // Phase 8. A JSON array like `cpu_per_core_json`, since the number of
        // sensors varies by machine (several GPUs, several ACPI zones).
        // NULL, not `[]`, for older rows; both read back as no readings.
        self.ensure_column("metrics", "temps_json", "TEXT")?;
        self.ensure_column("metrics", "cpu_freq_mhz", "REAL")?;
        self.ensure_column("metrics", "cpu_perf_pct", "REAL")?;
        self.ensure_column("metrics", "cpu_perf_limit_pct", "REAL")?;
        self.ensure_column("metrics", "cpu_perf_limit_flags", "INTEGER")?;
        self.ensure_column("metrics", "fps", "REAL")?;
        self.ensure_column("metrics", "frametime_p99_ms", "REAL")?;

        Ok(())
    }

    fn ensure_column(&self, table: &str, column: &str, decl: &str) -> Result<()> {
        let mut stmt = self.conn.prepare(&format!("PRAGMA table_info({table})"))?;
        let exists = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?
            .iter()
            .any(|name| name == column);
        if !exists {
            self.conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {decl}"),
                [],
            )?;
        }
        Ok(())
    }

    /// SQLite's `PRAGMA data_version`: a number that changes whenever
    /// *another* connection (the agent, seen from the UI) commits to the
    /// database, and stays the same otherwise. Commits made through this
    /// connection don't change it. Only meaningful compared with an earlier
    /// value from the same `Store`; it's a cheap way to ask "did anything
    /// change?" without re-running queries.
    pub fn data_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA data_version", [], |row| row.get(0))?)
    }

    pub fn start_session(
        &self,
        started_at: i64,
        label: Option<&str>,
        host_info: Option<&str>,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO sessions (started_at, label, host_info) VALUES (?1, ?2, ?3)",
            params![started_at, label, host_info],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn stop_session(&self, session_id: i64, ended_at: i64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE sessions SET ended_at = ?1 WHERE id = ?2",
            params![ended_at, session_id],
        )?;
        if self.has_summaries_table {
            let summary = Self::compute_session_summary(&tx, session_id)?;
            Self::write_cached_summary(&tx, session_id, &summary)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Re-opens a previously completed session (clears `ended_at` and drops
    /// its cached summary) so Flight Recorder can merge a follow-up trigger
    /// into the same session. Returns `false` if the session no longer exists
    /// (e.g. deleted by the user or pruned by retention).
    pub fn reopen_session(&self, session_id: i64) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        let updated = tx.execute(
            "UPDATE sessions SET ended_at = NULL WHERE id = ?1",
            params![session_id],
        )?;
        if updated > 0 && self.has_summaries_table {
            tx.execute(
                "DELETE FROM session_summaries WHERE session_id = ?1",
                params![session_id],
            )?;
        }
        tx.commit()?;
        Ok(updated > 0)
    }

    /// Closes any session left open (e.g. after an unclean shutdown), so the
    /// UI never shows a session that looks like it's still running when the
    /// agent isn't.
    ///
    /// The end is the last thing the session recorded (a sample or an event),
    /// or its start if nothing was flushed, not the time of this call. This
    /// runs when the agent next starts, which after a power loss or a crash
    /// of the whole machine can be hours later; stamping it then made the
    /// session's duration include all that downtime.
    pub fn close_orphaned_sessions(&self) -> Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        let open_ids: Vec<i64> = {
            let mut stmt = tx.prepare("SELECT id FROM sessions WHERE ended_at IS NULL")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        if open_ids.is_empty() {
            return Ok(0);
        }
        let n = tx.execute(
            "UPDATE sessions SET ended_at = MAX(
                 started_at,
                 COALESCE((SELECT MAX(ts) FROM metrics WHERE session_id = sessions.id), started_at),
                 COALESCE((SELECT MAX(ts) FROM events WHERE session_id = sessions.id), started_at)
             )
             WHERE ended_at IS NULL",
            [],
        )?;
        if self.has_summaries_table {
            for id in open_ids {
                let summary = Self::compute_session_summary(&tx, id)?;
                Self::write_cached_summary(&tx, id, &summary)?;
            }
        }
        tx.commit()?;
        Ok(n)
    }

    pub fn insert_metrics_batch(&self, session_id: i64, samples: &[MetricSample]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO metrics (
                    session_id, ts, cpu_pct, cpu_per_core_json, mem_used_mb, mem_available_mb,
                    disk_read_bps, disk_write_bps, net_rx_bps, net_tx_bps,
                    context_switches_per_sec, page_faults_per_sec, gpu_pct, disk_queue_len,
                    top_processes_json, temps_json, cpu_freq_mhz, cpu_perf_pct,
                    cpu_perf_limit_pct, cpu_perf_limit_flags, fps, frametime_p99_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15,
                           ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
            )?;
            for s in samples {
                let cpu_per_core_json = serde_json::to_string(&s.cpu_per_core_pct)?;
                let top_json = serde_json::to_string(&s.top_processes)?;
                let temps_json = serde_json::to_string(&s.temps)?;
                let perf = s.cpu_perf;
                stmt.execute(params![
                    session_id,
                    s.ts,
                    s.cpu_pct,
                    cpu_per_core_json,
                    s.mem_used_mb,
                    s.mem_available_mb,
                    s.disk_read_bps,
                    s.disk_write_bps,
                    s.net_rx_bps,
                    s.net_tx_bps,
                    s.context_switches_per_sec,
                    s.page_faults_per_sec,
                    s.gpu_pct,
                    s.disk_queue_len,
                    top_json,
                    temps_json,
                    perf.map(|p| p.freq_mhz),
                    perf.map(|p| p.perf_pct),
                    perf.map(|p| p.limit_pct),
                    perf.map(|p| p.limit_flags),
                    s.fps,
                    s.frametime_p99_ms,
                ])?;
            }
        }
        if self.has_summaries_table {
            tx.execute(
                "DELETE FROM session_summaries WHERE session_id = ?1",
                params![session_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn insert_events_batch(&self, session_id: i64, events: &[NewEvent]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO events (session_id, ts, kind, value, detail) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            for e in events {
                stmt.execute(params![session_id, e.ts, e.kind, e.value, e.detail])?;
            }
        }
        if self.has_summaries_table {
            tx.execute(
                "DELETE FROM session_summaries WHERE session_id = ?1",
                params![session_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn events_for_session(&self, session_id: i64) -> Result<Vec<Event>> {
        self.events_for_session_after(session_id, 0)
    }

    /// The session's events with an id above `after_id`, oldest first: what a
    /// live view hasn't seen yet, given the highest id it has. By id rather
    /// than by `ts` because events aren't written in `ts` order: Event Log
    /// entries are correlated over the whole session when it stops, and land
    /// with timestamps from anywhere in it.
    pub fn events_for_session_after(&self, session_id: i64, after_id: i64) -> Result<Vec<Event>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, ts, kind, value, detail FROM events \
             WHERE session_id = ?1 AND id > ?2 ORDER BY ts ASC, id ASC",
        )?;
        let rows = stmt.query_map(params![session_id, after_id], |row| {
            Ok(Event {
                id: row.get(0)?,
                session_id: row.get(1)?,
                ts: row.get(2)?,
                kind: row.get(3)?,
                value: row.get(4)?,
                detail: row.get(5)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn list_sessions(&self) -> Result<Vec<Session>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, started_at, ended_at, label, host_info FROM sessions ORDER BY started_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Session {
                id: row.get(0)?,
                started_at: row.get(1)?,
                ended_at: row.get(2)?,
                label: row.get(3)?,
                host_info: row.get(4)?,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(Into::into)
    }

    pub fn get_session(&self, session_id: i64) -> Result<Option<Session>> {
        self.conn
            .query_row(
                "SELECT id, started_at, ended_at, label, host_info FROM sessions WHERE id = ?1",
                params![session_id],
                |row| {
                    Ok(Session {
                        id: row.get(0)?,
                        started_at: row.get(1)?,
                        ended_at: row.get(2)?,
                        label: row.get(3)?,
                        host_info: row.get(4)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn metrics_for_session(&self, session_id: i64) -> Result<Vec<MetricSample>> {
        self.metrics_for_session_after(session_id, i64::MIN)
    }

    /// The session's samples with `ts` above `after_ts`, oldest first: what a
    /// live view hasn't seen yet, given the newest sample it has. Samples are
    /// written in `ts` order, unlike events, so the timestamp is enough.
    pub fn metrics_for_session_after(
        &self,
        session_id: i64,
        after_ts: i64,
    ) -> Result<Vec<MetricSample>> {
        let mut stmt = self.conn.prepare(
            "SELECT ts, cpu_pct, cpu_per_core_json, mem_used_mb, mem_available_mb, disk_read_bps,
                    disk_write_bps, net_rx_bps, net_tx_bps, context_switches_per_sec,
                    page_faults_per_sec, gpu_pct, disk_queue_len, top_processes_json,
                    temps_json, cpu_freq_mhz, cpu_perf_pct, cpu_perf_limit_pct,
                    cpu_perf_limit_flags, fps, frametime_p99_ms
             FROM metrics WHERE session_id = ?1 AND ts > ?2 ORDER BY ts ASC",
        )?;
        let rows = stmt.query_map(params![session_id, after_ts], |row| {
            let cpu_per_core_json: String = row.get(2)?;
            let top_json: String = row.get(13)?;
            let temps_json: Option<String> = row.get(14)?;
            // All four come from one PDH counter set, written together.
            let cpu_perf = match (row.get(15)?, row.get(16)?, row.get(17)?, row.get(18)?) {
                (Some(freq_mhz), Some(perf_pct), Some(limit_pct), Some(limit_flags)) => {
                    Some(CpuPerf {
                        freq_mhz,
                        perf_pct,
                        limit_pct,
                        limit_flags,
                    })
                }
                _ => None,
            };
            let fps: Option<f32> = row.get(19)?;
            let frametime_p99_ms: Option<f32> = row.get(20)?;
            Ok((
                MetricSample {
                    ts: row.get(0)?,
                    cpu_pct: row.get(1)?,
                    cpu_per_core_pct: Vec::new(),
                    mem_used_mb: row.get(3)?,
                    mem_available_mb: row.get(4)?,
                    disk_read_bps: row.get(5)?,
                    disk_write_bps: row.get(6)?,
                    net_rx_bps: row.get(7)?,
                    net_tx_bps: row.get(8)?,
                    context_switches_per_sec: row.get(9)?,
                    page_faults_per_sec: row.get(10)?,
                    gpu_pct: row.get(11)?,
                    disk_queue_len: row.get(12)?,
                    temps: Vec::new(),
                    cpu_perf,
                    fps,
                    frametime_p99_ms,
                    top_processes: Vec::new(),
                },
                cpu_per_core_json,
                top_json,
                temps_json,
            ))
        })?;

        let mut out = Vec::new();
        for row in rows {
            let (mut sample, cpu_per_core_json, top_json, temps_json) = row?;
            sample.cpu_per_core_pct = serde_json::from_str(&cpu_per_core_json)?;
            sample.top_processes = serde_json::from_str(&top_json)?;
            if let Some(temps_json) = temps_json {
                sample.temps = serde_json::from_str(&temps_json)?;
            }
            out.push(sample);
        }
        Ok(out)
    }

    pub fn rename_session(&self, session_id: i64, label: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET label = ?1 WHERE id = ?2",
            params![label, session_id],
        )?;
        Ok(())
    }

    /// Aggregate stats for a session's list-view row. Completed sessions read
    /// from the `session_summaries` cache (and lazily backfill once if missing);
    /// actively recording sessions (`ended_at IS NULL`) are computed live.
    pub fn session_summary(&self, session_id: i64) -> Result<SessionSummary> {
        let ended_at: Option<i64> = self
            .conn
            .query_row(
                "SELECT ended_at FROM sessions WHERE id = ?1",
                params![session_id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();

        if ended_at.is_some() && self.has_summaries_table {
            if let Some(cached) = self.read_cached_summary(session_id)? {
                return Ok(cached);
            }
        }

        let summary = Self::compute_session_summary(&self.conn, session_id)?;
        if ended_at.is_some() && self.has_summaries_table && !self.read_only {
            Self::write_cached_summary(&self.conn, session_id, &summary)?;
        }
        Ok(summary)
    }

    /// Lists all sessions (newest first) paired with their summaries in a
    /// single join against `session_summaries`, avoiding an `N+1` full-table
    /// `metrics` / `json_each(temps_json)` scan on every UI refresh. Completed
    /// sessions without a cached row (e.g. from before `session_summaries`
    /// existed) are lazily backfilled once; only still-recording sessions
    /// (`ended_at IS NULL`) are computed live.
    pub fn list_sessions_with_summaries(&self) -> Result<Vec<(Session, SessionSummary)>> {
        if !self.has_summaries_table {
            return self
                .list_sessions()?
                .into_iter()
                .map(|s| {
                    let summary = Self::compute_session_summary(&self.conn, s.id)?;
                    Ok((s, summary))
                })
                .collect();
        }

        let mut stmt = self.conn.prepare(
            "SELECT
                 s.id, s.started_at, s.ended_at, s.label, s.host_info,
                 ss.sample_count, ss.avg_cpu_pct, ss.peak_cpu_pct,
                 ss.peak_mem_used_mb, ss.peak_mem_used_pct,
                 ss.event_counts_json, ss.peak_temps_json, ss.last_sample_ts
             FROM sessions s
             LEFT JOIN session_summaries ss ON ss.session_id = s.id
             ORDER BY s.started_at DESC",
        )?;

        let raw_rows = stmt
            .query_map([], |row| {
                let session = Session {
                    id: row.get(0)?,
                    started_at: row.get(1)?,
                    ended_at: row.get(2)?,
                    label: row.get(3)?,
                    host_info: row.get(4)?,
                };
                let cached = match row.get::<_, Option<i64>>(5)? {
                    Some(sample_count) => Some((
                        sample_count,
                        row.get::<_, Option<f64>>(6)?,
                        row.get::<_, Option<f64>>(7)?,
                        row.get::<_, Option<f64>>(8)?,
                        row.get::<_, Option<f64>>(9)?,
                        row.get::<_, String>(10)?,
                        row.get::<_, String>(11)?,
                        row.get::<_, Option<i64>>(12)?,
                    )),
                    None => None,
                };
                Ok((session, cached))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(stmt);

        let mut out = Vec::with_capacity(raw_rows.len());
        let mut to_backfill: Vec<(i64, SessionSummary)> = Vec::new();
        for (session, cached) in raw_rows {
            let summary = match (session.ended_at.is_some(), cached) {
                (
                    true,
                    Some((
                        sample_count,
                        avg_cpu_pct,
                        peak_cpu_pct,
                        peak_mem_used_mb,
                        peak_mem_used_pct,
                        event_counts_json,
                        peak_temps_json,
                        last_sample_ts,
                    )),
                ) => SessionSummary {
                    sample_count,
                    avg_cpu_pct,
                    peak_cpu_pct,
                    peak_mem_used_mb,
                    peak_mem_used_pct,
                    event_counts: serde_json::from_str(&event_counts_json)?,
                    peak_temps: serde_json::from_str(&peak_temps_json)?,
                    last_sample_ts,
                },
                (completed, _) => {
                    let computed = Self::compute_session_summary(&self.conn, session.id)?;
                    if completed && !self.read_only {
                        to_backfill.push((session.id, computed.clone()));
                    }
                    computed
                }
            };
            out.push((session, summary));
        }

        if !to_backfill.is_empty() {
            let tx = self.conn.unchecked_transaction()?;
            for (id, summary) in &to_backfill {
                Self::write_cached_summary(&tx, *id, summary)?;
            }
            tx.commit()?;
        }

        Ok(out)
    }

    fn read_cached_summary(&self, session_id: i64) -> Result<Option<SessionSummary>> {
        let row = self
            .conn
            .query_row(
                "SELECT sample_count, avg_cpu_pct, peak_cpu_pct, peak_mem_used_mb, \
                        peak_mem_used_pct, event_counts_json, peak_temps_json, last_sample_ts \
                 FROM session_summaries WHERE session_id = ?1",
                params![session_id],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, Option<f64>>(1)?,
                        row.get::<_, Option<f64>>(2)?,
                        row.get::<_, Option<f64>>(3)?,
                        row.get::<_, Option<f64>>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<i64>>(7)?,
                    ))
                },
            )
            .optional()?;
        match row {
            Some((
                sample_count,
                avg_cpu_pct,
                peak_cpu_pct,
                peak_mem_used_mb,
                peak_mem_used_pct,
                event_counts_json,
                peak_temps_json,
                last_sample_ts,
            )) => Ok(Some(SessionSummary {
                sample_count,
                avg_cpu_pct,
                peak_cpu_pct,
                peak_mem_used_mb,
                peak_mem_used_pct,
                event_counts: serde_json::from_str(&event_counts_json)?,
                peak_temps: serde_json::from_str(&peak_temps_json)?,
                last_sample_ts,
            })),
            None => Ok(None),
        }
    }

    fn write_cached_summary(
        conn: &Connection,
        session_id: i64,
        summary: &SessionSummary,
    ) -> Result<()> {
        let event_counts_json = serde_json::to_string(&summary.event_counts)?;
        let peak_temps_json = serde_json::to_string(&summary.peak_temps)?;
        conn.execute(
            "INSERT OR REPLACE INTO session_summaries (
                 session_id, sample_count, avg_cpu_pct, peak_cpu_pct,
                 peak_mem_used_mb, peak_mem_used_pct, event_counts_json,
                 peak_temps_json, last_sample_ts
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                session_id,
                summary.sample_count,
                summary.avg_cpu_pct,
                summary.peak_cpu_pct,
                summary.peak_mem_used_mb,
                summary.peak_mem_used_pct,
                event_counts_json,
                peak_temps_json,
                summary.last_sample_ts,
            ],
        )?;
        Ok(())
    }

    fn compute_session_summary(conn: &Connection, session_id: i64) -> Result<SessionSummary> {
        // The percentage mirrors `MetricSample::mem_used_pct`; NULLIF turns a
        // zero total into NULL (ignored by MAX) instead of a division by zero.
        let (
            sample_count,
            avg_cpu_pct,
            peak_cpu_pct,
            peak_mem_used_mb,
            peak_mem_used_pct,
            last_sample_ts,
        ) = conn.query_row(
            "SELECT COUNT(*), AVG(cpu_pct), MAX(cpu_pct), MAX(mem_used_mb), \
             MAX(mem_used_mb * 100.0 / NULLIF(mem_used_mb + mem_available_mb, 0)), MAX(ts) \
             FROM metrics WHERE session_id = ?1",
            params![session_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<f64>>(1)?,
                    row.get::<_, Option<f64>>(2)?,
                    row.get::<_, Option<f64>>(3)?,
                    row.get::<_, Option<f64>>(4)?,
                    row.get::<_, Option<i64>>(5)?,
                ))
            },
        )?;

        let mut stmt =
            conn.prepare("SELECT kind, COUNT(*) FROM events WHERE session_id = ?1 GROUP BY kind")?;
        let event_counts = stmt
            .query_map(params![session_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        // In SQL, like the rest of the summary, so the list doesn't load
        // every sample: `json_each` expands each row's array of readings.
        let mut stmt = conn.prepare(
            "SELECT json_extract(t.value, '$.kind') AS kind, \
                    MAX(json_extract(t.value, '$.celsius')) AS peak \
             FROM metrics, json_each(metrics.temps_json) AS t \
             WHERE metrics.session_id = ?1 AND metrics.temps_json IS NOT NULL \
             GROUP BY kind ORDER BY peak DESC",
        )?;
        let peak_temps = stmt
            .query_map(params![session_id], |row| {
                Ok((
                    SensorKind::parse(&row.get::<_, String>(0)?),
                    row.get::<_, f64>(1)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        Ok(SessionSummary {
            sample_count,
            avg_cpu_pct,
            peak_cpu_pct,
            peak_mem_used_mb,
            peak_mem_used_pct,
            event_counts,
            peak_temps,
            last_sample_ts,
        })
    }

    pub fn delete_session(&self, session_id: i64) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM metrics WHERE session_id = ?1",
            params![session_id],
        )?;
        tx.execute(
            "DELETE FROM events WHERE session_id = ?1",
            params![session_id],
        )?;
        if self.has_summaries_table {
            tx.execute(
                "DELETE FROM session_summaries WHERE session_id = ?1",
                params![session_id],
            )?;
        }
        tx.execute("DELETE FROM sessions WHERE id = ?1", params![session_id])?;
        tx.commit()?;
        Ok(())
    }

    /// Deletes completed sessions older than `cutoff_ts`, then — if
    /// `max_db_bytes` is given and the database is still over that size —
    /// keeps deleting the oldest remaining completed session until it's
    /// under the cap or none are left. A session still recording
    /// (`ended_at IS NULL`) is never pruned by either rule, however old or
    /// however far over a size cap the database is. Returns the number of
    /// sessions deleted by either rule.
    pub fn prune(&self, cutoff_ts: i64, max_db_bytes: Option<u64>) -> Result<usize> {
        let mut deleted = self.prune_older_than(cutoff_ts)?;
        if let Some(max_bytes) = max_db_bytes {
            deleted += self.prune_to_max_size(max_bytes)?;
        }
        Ok(deleted)
    }

    pub fn prune_older_than(&self, cutoff_ts: i64) -> Result<usize> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM metrics WHERE session_id IN \
             (SELECT id FROM sessions WHERE started_at < ?1 AND ended_at IS NOT NULL)",
            params![cutoff_ts],
        )?;
        tx.execute(
            "DELETE FROM events WHERE session_id IN \
             (SELECT id FROM sessions WHERE started_at < ?1 AND ended_at IS NOT NULL)",
            params![cutoff_ts],
        )?;
        if self.has_summaries_table {
            tx.execute(
                "DELETE FROM session_summaries WHERE session_id IN \
                 (SELECT id FROM sessions WHERE started_at < ?1 AND ended_at IS NOT NULL)",
                params![cutoff_ts],
            )?;
        }
        let n = tx.execute(
            "DELETE FROM sessions WHERE started_at < ?1 AND ended_at IS NOT NULL",
            params![cutoff_ts],
        )?;
        tx.commit()?;
        Ok(n)
    }

    /// Deletes the oldest completed sessions, one at a time, until
    /// [`Self::db_size_bytes`] reports at or under `max_bytes` or there are
    /// no more completed sessions to delete. `VACUUM`s once at the end if
    /// anything was deleted, so the file on disk actually shrinks to match
    /// rather than just freeing pages for SQLite to reuse internally.
    pub fn prune_to_max_size(&self, max_bytes: u64) -> Result<usize> {
        let mut deleted = 0usize;
        while self.db_size_bytes()? > max_bytes {
            let oldest: Option<i64> = self
                .conn
                .query_row(
                    "SELECT id FROM sessions WHERE ended_at IS NOT NULL \
                     ORDER BY started_at ASC LIMIT 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(id) = oldest else { break };
            self.delete_session(id)?;
            deleted += 1;
        }
        if deleted > 0 {
            self.conn.execute_batch("VACUUM")?;
            // In WAL mode VACUUM's result lands in the -wal file, and the
            // main file only shrinks at the next checkpoint. Left to SQLite
            // that's the agent's exit or ~4 MB of further writes, so on
            // Windows a 4.5 MB file stayed 4.5 MB on disk until the user
            // quit. TRUNCATE also empties the -wal file. If a reader (the UI)
            // holds an old snapshot, the checkpoint stops early and SQLite
            // reports that as a result row, not an error; the next one
            // finishes the job.
            self.conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        }
        Ok(deleted)
    }

    /// Approximate on-disk database size: `(total pages − free pages) ×
    /// page size`, not just `page_count × page_size` — without a `VACUUM`
    /// (which `prune_to_max_size` only does once it's finished deleting,
    /// not after every single delete), pages freed by `DELETE` sit on
    /// SQLite's internal freelist and still count toward `page_count` even
    /// though they hold no data, which would make size-cap pruning delete
    /// every session before ever observing a smaller size.
    pub fn db_size_bytes(&self) -> Result<u64> {
        let page_count: i64 = self
            .conn
            .query_row("PRAGMA page_count", [], |row| row.get(0))?;
        let freelist_count: i64 = self
            .conn
            .query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
        let page_size: i64 = self
            .conn
            .query_row("PRAGMA page_size", [], |row| row.get(0))?;
        Ok(((page_count - freelist_count).max(0) * page_size) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_stop_and_roundtrip_metrics() {
        let store = Store::open(":memory:").unwrap();
        let id = store
            .start_session(1000, Some("test"), Some("host"))
            .unwrap();

        let sample = MetricSample {
            ts: 1001,
            cpu_pct: 12.5,
            cpu_per_core_pct: vec![10.0, 15.0],
            mem_used_mb: 2048.0,
            mem_available_mb: 4096.0,
            disk_read_bps: 100.0,
            disk_write_bps: 50.0,
            net_rx_bps: 10.0,
            net_tx_bps: 5.0,
            context_switches_per_sec: 2500.0,
            page_faults_per_sec: 75.0,
            gpu_pct: Some(33.0),
            disk_queue_len: Some(1.5),
            temps: Vec::new(),
            cpu_perf: None,
            fps: None,
            frametime_p99_ms: None,
            top_processes: vec![ProcessSample {
                pid: 42,
                name: "example.exe".into(),
                cpu_pct: 9.0,
                mem_mb: 128.0,
                disk_read_bps: 4096.0,
                disk_write_bps: 1024.0,
                handle_count: Some(200),
                thread_count: Some(12),
            }],
        };
        store.insert_metrics_batch(id, &[sample]).unwrap();
        store.stop_session(id, 2000).unwrap();

        let sessions = store.list_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].ended_at, Some(2000));

        let metrics = store.metrics_for_session(id).unwrap();
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].top_processes[0].name, "example.exe");
        assert_eq!(metrics[0].top_processes[0].disk_read_bps, 4096.0);
        assert_eq!(metrics[0].top_processes[0].disk_write_bps, 1024.0);
        assert_eq!(metrics[0].top_processes[0].handle_count, Some(200));
        assert_eq!(metrics[0].context_switches_per_sec, 2500.0);
        assert_eq!(metrics[0].gpu_pct, Some(33.0));
        assert_eq!(metrics[0].disk_queue_len, Some(1.5));
    }

    #[test]
    fn close_orphaned_sessions_closes_only_still_open_ones() {
        let store = Store::open(":memory:").unwrap();
        let clean = store.start_session(1000, None, None).unwrap();
        store.stop_session(clean, 2000).unwrap();
        // Simulates what a crash/unclean-shutdown leaves behind: a session
        // row with no `ended_at`, exactly what `Store::open` on the next
        // agent start must find and close (see crates/agent/src/main.rs).
        let orphaned = store.start_session(3000, None, None).unwrap();
        store
            .insert_metrics_batch(orphaned, &[minimal_sample(4000), minimal_sample(5000)])
            .unwrap();

        let closed = store.close_orphaned_sessions().unwrap();
        assert_eq!(closed, 1, "only the orphaned session should be touched");

        assert_eq!(
            store.get_session(clean).unwrap().unwrap().ended_at,
            Some(2000),
            "an already-closed session's end time must not be overwritten"
        );
        assert_eq!(
            store.get_session(orphaned).unwrap().unwrap().ended_at,
            Some(5000),
            "ends at its last sample, not whenever the agent came back"
        );

        // Idempotent: running it again (e.g. a second restart) with
        // nothing left open closes nothing.
        assert_eq!(store.close_orphaned_sessions().unwrap(), 0);
    }

    #[test]
    fn an_orphaned_session_ends_at_its_latest_sample_or_event_else_its_start() {
        let store = Store::open(":memory:").unwrap();
        let event = |ts| NewEvent {
            ts,
            kind: "stall".into(),
            value: 120.0,
            detail: None,
        };
        // A stall flushed after the last sample (the machine froze, then died).
        let froze = store.start_session(1000, None, None).unwrap();
        store
            .insert_metrics_batch(froze, &[minimal_sample(2000)])
            .unwrap();
        store.insert_events_batch(froze, &[event(2500)]).unwrap();
        // Crashed before anything was flushed.
        let empty = store.start_session(3000, None, None).unwrap();

        assert_eq!(store.close_orphaned_sessions().unwrap(), 2);
        assert_eq!(
            store.get_session(froze).unwrap().unwrap().ended_at,
            Some(2500)
        );
        assert_eq!(
            store.get_session(empty).unwrap().unwrap().ended_at,
            Some(3000)
        );
    }

    #[test]
    fn rename_session_updates_label() {
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(1000, Some("first"), None).unwrap();

        store.rename_session(id, Some("renamed")).unwrap();
        assert_eq!(
            store.get_session(id).unwrap().unwrap().label.as_deref(),
            Some("renamed")
        );

        store.rename_session(id, None).unwrap();
        assert_eq!(store.get_session(id).unwrap().unwrap().label, None);
    }

    #[test]
    fn session_summary_aggregates_metrics_and_events() {
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(1000, None, None).unwrap();

        let sample = |ts: i64, cpu: f32, mem: f32| MetricSample {
            ts,
            cpu_pct: cpu,
            cpu_per_core_pct: vec![cpu],
            mem_used_mb: mem,
            mem_available_mb: 1024.0,
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            net_rx_bps: 0.0,
            net_tx_bps: 0.0,
            context_switches_per_sec: 0.0,
            page_faults_per_sec: 0.0,
            gpu_pct: None,
            disk_queue_len: None,
            temps: Vec::new(),
            cpu_perf: None,
            fps: None,
            frametime_p99_ms: None,
            top_processes: Vec::new(),
        };
        store
            .insert_metrics_batch(id, &[sample(1001, 10.0, 100.0), sample(1002, 90.0, 300.0)])
            .unwrap();
        store
            .insert_events_batch(
                id,
                &[
                    NewEvent {
                        ts: 1002,
                        kind: "cpu_spike".into(),
                        value: 90.0,
                        detail: None,
                    },
                    NewEvent {
                        ts: 1003,
                        kind: "cpu_spike".into(),
                        value: 95.0,
                        detail: None,
                    },
                    NewEvent {
                        ts: 1004,
                        kind: "stall".into(),
                        value: 60.0,
                        detail: None,
                    },
                ],
            )
            .unwrap();

        let summary = store.session_summary(id).unwrap();
        assert_eq!(summary.sample_count, 2);
        assert_eq!(summary.last_sample_ts, Some(1002));
        assert_eq!(summary.avg_cpu_pct, Some(50.0));
        assert_eq!(summary.peak_cpu_pct, Some(90.0));
        assert_eq!(summary.peak_mem_used_mb, Some(300.0));
        // The SQL percentage must agree with `MetricSample::mem_used_pct`.
        let expected = sample(1002, 90.0, 300.0).mem_used_pct().unwrap() as f64;
        let got = summary.peak_mem_used_pct.unwrap();
        assert!((got - expected).abs() < 1e-3, "{got} vs {expected}");
        let mut counts = summary.event_counts.clone();
        counts.sort();
        assert_eq!(
            counts,
            vec![("cpu_spike".to_string(), 2), ("stall".to_string(), 1)]
        );
    }

    #[test]
    fn session_summary_of_empty_session_has_none_stats() {
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(1000, None, None).unwrap();
        let summary = store.session_summary(id).unwrap();
        assert_eq!(summary.sample_count, 0);
        assert_eq!(summary.last_sample_ts, None);
        assert_eq!(summary.avg_cpu_pct, None);
        assert_eq!(summary.peak_cpu_pct, None);
        assert_eq!(summary.peak_mem_used_mb, None);
        assert_eq!(summary.peak_mem_used_pct, None);
        assert!(summary.event_counts.is_empty());
    }

    #[test]
    fn mem_used_pct_is_used_over_used_plus_available() {
        let mut s = MetricSample {
            ts: 0,
            cpu_pct: 0.0,
            cpu_per_core_pct: Vec::new(),
            mem_used_mb: 16_000.0,
            mem_available_mb: 48_000.0,
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            net_rx_bps: 0.0,
            net_tx_bps: 0.0,
            context_switches_per_sec: 0.0,
            page_faults_per_sec: 0.0,
            gpu_pct: None,
            disk_queue_len: None,
            temps: Vec::new(),
            cpu_perf: None,
            fps: None,
            frametime_p99_ms: None,
            top_processes: Vec::new(),
        };
        assert_eq!(s.mem_total_mb(), 64_000.0);
        assert_eq!(s.mem_used_pct(), Some(25.0));
        // No memory figures at all: no percentage, and no division by zero,
        // in Rust or in the summary SQL.
        s.mem_used_mb = 0.0;
        s.mem_available_mb = 0.0;
        assert_eq!(s.mem_used_pct(), None);
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(0, None, None).unwrap();
        store.insert_metrics_batch(id, &[s]).unwrap();
        assert_eq!(store.session_summary(id).unwrap().peak_mem_used_pct, None);
    }

    fn temp(sensor: &str, kind: SensorKind, celsius: f32) -> TempReading {
        TempReading {
            sensor: sensor.into(),
            kind,
            celsius,
        }
    }

    #[test]
    fn temps_and_cpu_perf_roundtrip() {
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(0, None, None).unwrap();
        let mut s = minimal_sample(1);
        s.temps = vec![
            temp("NVIDIA GeForce RTX 3060 Ti", SensorKind::Gpu, 61.5),
            temp(r"ACPI \_TZ.TZ00", SensorKind::Board, 27.85),
        ];
        s.cpu_perf = Some(CpuPerf {
            freq_mhz: 4397.6,
            perf_pct: 122.2,
            limit_pct: 87.0,
            limit_flags: 2,
        });
        store.insert_metrics_batch(id, &[s.clone()]).unwrap();

        let back = &store.metrics_for_session(id).unwrap()[0];
        assert_eq!(back.temps, s.temps);
        assert_eq!(back.cpu_perf, s.cpu_perf);
        assert!(back.cpu_perf.unwrap().is_limited());
        assert_eq!(back.hottest(SensorKind::Gpu), Some(61.5));
        assert_eq!(back.hottest(SensorKind::Cpu), None);
    }

    #[test]
    fn cpu_perf_is_limited_only_below_full_or_with_flags() {
        let perf = |limit_pct, limit_flags| CpuPerf {
            freq_mhz: 3600.0,
            perf_pct: 100.0,
            limit_pct,
            limit_flags,
        };
        assert!(!perf(100.0, 0).is_limited());
        assert!(!perf(99.8, 0).is_limited(), "formatting noise, not a limit");
        assert!(perf(95.0, 0).is_limited());
        assert!(perf(100.0, 1).is_limited());
    }

    #[test]
    fn session_summary_has_the_peak_of_each_sensor_kind() {
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(0, None, None).unwrap();
        let with = |ts, gpu0: f32, gpu1: f32, board: f32| {
            let mut s = minimal_sample(ts);
            s.temps = vec![
                temp("GPU 0", SensorKind::Gpu, gpu0),
                temp("GPU 1", SensorKind::Gpu, gpu1),
                temp("TZ00", SensorKind::Board, board),
            ];
            s
        };
        // A sample from before temperatures existed (NULL column) in between.
        store
            .insert_metrics_batch(
                id,
                &[
                    with(1, 40.0, 70.5, 30.0),
                    minimal_sample(2),
                    with(3, 82.0, 50.0, 31.0),
                ],
            )
            .unwrap();
        assert_eq!(
            store.session_summary(id).unwrap().peak_temps,
            vec![(SensorKind::Gpu, 82.0), (SensorKind::Board, 31.0)]
        );

        let empty = store.start_session(10, None, None).unwrap();
        store
            .insert_metrics_batch(empty, &[minimal_sample(11)])
            .unwrap();
        assert!(store.session_summary(empty).unwrap().peak_temps.is_empty());
    }

    #[test]
    fn a_sensor_kind_from_a_newer_version_still_loads() {
        let t: TempReading =
            serde_json::from_str(r#"{"sensor":"x","kind":"nvme","celsius":40.0}"#).unwrap();
        assert_eq!(t.kind, SensorKind::Other);
        assert_eq!(SensorKind::parse("gpu"), SensorKind::Gpu);
        assert_eq!(
            SensorKind::parse(SensorKind::Board.as_str()),
            SensorKind::Board
        );
    }

    fn minimal_sample(ts: i64) -> MetricSample {
        MetricSample {
            ts,
            cpu_pct: 1.0,
            cpu_per_core_pct: vec![1.0],
            mem_used_mb: 1.0,
            mem_available_mb: 1.0,
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            net_rx_bps: 0.0,
            net_tx_bps: 0.0,
            context_switches_per_sec: 0.0,
            page_faults_per_sec: 0.0,
            gpu_pct: None,
            disk_queue_len: None,
            temps: Vec::new(),
            cpu_perf: None,
            fps: None,
            frametime_p99_ms: None,
            top_processes: Vec::new(),
        }
    }

    #[test]
    fn prune_older_than_deletes_old_completed_sessions_but_keeps_recent_and_recording() {
        let store = Store::open(":memory:").unwrap();

        let old = store.start_session(1_000, None, None).unwrap();
        store
            .insert_metrics_batch(old, &[minimal_sample(1_000)])
            .unwrap();
        store.stop_session(old, 1_500).unwrap();

        let recent = store.start_session(50_000, None, None).unwrap();
        store.stop_session(recent, 50_500).unwrap();

        let still_recording = store.start_session(500, None, None).unwrap();

        let deleted = store.prune_older_than(10_000).unwrap();
        assert_eq!(deleted, 1);

        let remaining: Vec<i64> = store
            .list_sessions()
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
        assert!(
            !remaining.contains(&old),
            "old completed session should be pruned"
        );
        assert!(remaining.contains(&recent), "recent session must survive");
        assert!(
            remaining.contains(&still_recording),
            "a recording session must never be pruned, however old its started_at is"
        );
        assert!(
            store.metrics_for_session(old).unwrap().is_empty(),
            "pruning a session must also remove its metrics"
        );
    }

    #[test]
    fn prune_to_max_size_deletes_oldest_completed_sessions_first() {
        let store = Store::open(":memory:").unwrap();
        let mut ids = Vec::new();
        for i in 0..20 {
            let id = store.start_session(i * 1000, None, None).unwrap();
            let samples: Vec<_> = (0..50).map(|j| minimal_sample(i * 1000 + j)).collect();
            store.insert_metrics_batch(id, &samples).unwrap();
            store.stop_session(id, i * 1000 + 999).unwrap();
            ids.push(id);
        }

        let before = store.db_size_bytes().unwrap();
        assert!(before > 0);

        // A cap smaller than the current size must shrink it, by deleting
        // the oldest sessions (lowest `started_at`) first.
        let cap = before / 2;
        let deleted = store.prune_to_max_size(cap).unwrap();
        assert!(deleted > 0, "some sessions should have been deleted");
        assert!(store.db_size_bytes().unwrap() <= cap);

        // Oldest-first, not just "some were deleted": no surviving session
        // may be older than any deleted one. (Not asserting an exact
        // deleted-count/size-fraction relationship — SQLite pages can hold
        // rows from more than one session, so freed space per session
        // isn't perfectly uniform.)
        let remaining: Vec<i64> = store
            .list_sessions()
            .unwrap()
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(remaining.len(), ids.len() - deleted);
        let max_deleted_start = ids
            .iter()
            .enumerate()
            .filter(|(_, id)| !remaining.contains(id))
            .map(|(i, _)| i as i64 * 1000)
            .max()
            .unwrap();
        let min_remaining_start = ids
            .iter()
            .enumerate()
            .filter(|(_, id)| remaining.contains(id))
            .map(|(i, _)| i as i64 * 1000)
            .min()
            .unwrap();
        assert!(
            max_deleted_start < min_remaining_start,
            "every deleted session must be older than every surviving one"
        );
    }

    #[test]
    fn prune_to_max_size_shrinks_the_file_on_disk_while_the_store_stays_open() {
        let path = std::env::temp_dir().join(format!(
            "ghostperf-prune-shrink-test-{}.db",
            std::process::id()
        ));
        let cleanup = || {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
            }
        };
        cleanup();
        let store = Store::open(&path).unwrap();
        for i in 0..10 {
            let id = store.start_session(i * 10_000, None, None).unwrap();
            let samples: Vec<_> = (0..500).map(|j| minimal_sample(i * 10_000 + j)).collect();
            store.insert_metrics_batch(id, &samples).unwrap();
            store.stop_session(id, i * 10_000 + 9_999).unwrap();
        }
        store
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .unwrap();
        let file_len = || std::fs::metadata(&path).unwrap().len();
        let before = file_len();

        assert!(store.prune_to_max_size(before / 4).unwrap() > 0);

        // Checked with the store still open: closing it would checkpoint
        // anyway and hide the bug.
        assert!(
            file_len() <= before / 4,
            "file is {} bytes, cap {}",
            file_len(),
            before / 4
        );
        drop(store);
        cleanup();
    }

    #[test]
    fn prune_to_max_size_never_deletes_a_recording_session() {
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(0, None, None).unwrap();
        let samples: Vec<_> = (0..200).map(minimal_sample).collect();
        store.insert_metrics_batch(id, &samples).unwrap();
        // Never stopped: still "recording".

        let deleted = store.prune_to_max_size(1).unwrap();
        assert_eq!(deleted, 0);
        assert!(store.get_session(id).unwrap().is_some());
    }

    #[test]
    fn prune_combines_age_and_size_rules() {
        let store = Store::open(":memory:").unwrap();
        let old = store.start_session(0, None, None).unwrap();
        store
            .insert_metrics_batch(old, &[minimal_sample(0)])
            .unwrap();
        store.stop_session(old, 100).unwrap();

        let newer = store.start_session(100_000, None, None).unwrap();
        let samples: Vec<_> = (0..200).map(|i| minimal_sample(100_000 + i)).collect();
        store.insert_metrics_batch(newer, &samples).unwrap();
        store.stop_session(newer, 200_000).unwrap();

        let deleted = store.prune(50_000, Some(1)).unwrap();
        // `old` is pruned by age, `newer` by the size cap (it's the only
        // one left once `old` is gone, and 1 byte is smaller than anything).
        assert_eq!(deleted, 2);
        assert!(store.list_sessions().unwrap().is_empty());
    }

    #[test]
    fn events_roundtrip() {
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(1000, None, None).unwrap();

        store
            .insert_events_batch(
                id,
                &[
                    NewEvent {
                        ts: 1010,
                        kind: "stall".into(),
                        value: 120.0,
                        detail: None,
                    },
                    NewEvent {
                        ts: 1020,
                        kind: "cpu_spike".into(),
                        value: 97.5,
                        detail: Some("exceeded 90%".into()),
                    },
                ],
            )
            .unwrap();

        let events = store.events_for_session(id).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].kind, "stall");
        assert_eq!(events[1].detail.as_deref(), Some("exceeded 90%"));
    }

    /// What the live detail view (Phase 7) polls with: only rows it doesn't
    /// have yet, and Event Log entries written at stop with timestamps from
    /// the middle of the session still count as new.
    #[test]
    fn reads_after_a_point_return_only_newer_rows() {
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(0, None, None).unwrap();
        let other = store.start_session(0, None, None).unwrap();
        store
            .insert_metrics_batch(id, &[minimal_sample(10), minimal_sample(20)])
            .unwrap();
        store
            .insert_metrics_batch(other, &[minimal_sample(30)])
            .unwrap();
        let ts = |v: Vec<MetricSample>| v.iter().map(|s| s.ts).collect::<Vec<_>>();
        assert_eq!(ts(store.metrics_for_session_after(id, 10).unwrap()), [20]);
        assert_eq!(
            ts(store.metrics_for_session_after(id, 20).unwrap()),
            [0i64; 0]
        );
        assert_eq!(ts(store.metrics_for_session(id).unwrap()), [10, 20]);

        let event = |ts| NewEvent {
            ts,
            kind: "stall".into(),
            value: 1.0,
            detail: None,
        };
        store.insert_events_batch(id, &[event(15)]).unwrap();
        let seen = store.events_for_session(id).unwrap();
        let last_id = seen.last().unwrap().id;
        // Written later, but stamped earlier than what was already seen.
        store.insert_events_batch(id, &[event(5)]).unwrap();
        let new = store.events_for_session_after(id, last_id).unwrap();
        assert_eq!(new.iter().map(|e| e.ts).collect::<Vec<_>>(), [5]);
        assert_eq!(store.events_for_session(id).unwrap().len(), 2);
    }

    #[test]
    fn pending_data_roundtrips_through_json_on_one_line() {
        let pending = PendingData {
            session_id: Some(7),
            samples: vec![minimal_sample(1)],
            events: vec![NewEvent {
                ts: 1,
                kind: "stall".into(),
                value: 80.0,
                detail: Some("line one\nline two".into()),
            }],
        };
        let json = serde_json::to_string(&pending).unwrap();
        assert!(!json.contains('\n'), "the control channel is line-based");
        let back: PendingData = serde_json::from_str(&json).unwrap();
        assert_eq!(back.session_id, Some(7));
        assert_eq!(back.events, pending.events);
        assert_eq!(back.samples[0].ts, 1);
    }

    /// What the UI's session list relies on to notice the agent's writes.
    #[test]
    fn data_version_changes_only_when_another_connection_commits() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-storage-data-version-test-{}.db",
            std::process::id()
        ));
        let reader = Store::open(&db_path).unwrap();
        let writer = Store::open(&db_path).unwrap();

        let before = reader.data_version().unwrap();
        assert_eq!(
            reader.data_version().unwrap(),
            before,
            "unchanged without writes"
        );

        writer.start_session(1, None, None).unwrap();
        let after_other = reader.data_version().unwrap();
        assert_ne!(after_other, before, "another connection's commit must show");

        // The reader's own writes don't count: the UI refreshes itself after
        // its own renames and deletes.
        reader.start_session(2, None, None).unwrap();
        assert_eq!(reader.data_version().unwrap(), after_other);

        drop((reader, writer));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    #[test]
    fn migrate_adds_missing_columns_to_existing_metrics_table() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-storage-migrate-test-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        {
            // Simulate a pre-Phase-2 DB: only the original columns exist.
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE sessions (
                    id INTEGER PRIMARY KEY AUTOINCREMENT, started_at INTEGER NOT NULL,
                    ended_at INTEGER, label TEXT, host_info TEXT
                );
                CREATE TABLE metrics (
                    session_id INTEGER NOT NULL, ts INTEGER NOT NULL, cpu_pct REAL NOT NULL,
                    cpu_per_core_json TEXT NOT NULL, mem_used_mb REAL NOT NULL,
                    mem_available_mb REAL NOT NULL, disk_read_bps REAL NOT NULL,
                    disk_write_bps REAL NOT NULL, net_rx_bps REAL NOT NULL,
                    net_tx_bps REAL NOT NULL, top_processes_json TEXT NOT NULL
                );
                "#,
            )
            .unwrap();
        }

        // Opening via `Store::open` should migrate the old table in place.
        let store = Store::open(&db_path).unwrap();
        let id = store.start_session(1, None, None).unwrap();
        let sample = MetricSample {
            ts: 2,
            cpu_pct: 1.0,
            cpu_per_core_pct: vec![1.0],
            mem_used_mb: 1.0,
            mem_available_mb: 1.0,
            disk_read_bps: 0.0,
            disk_write_bps: 0.0,
            net_rx_bps: 0.0,
            net_tx_bps: 0.0,
            context_switches_per_sec: 9.0,
            page_faults_per_sec: 3.0,
            gpu_pct: None,
            disk_queue_len: None,
            temps: Vec::new(),
            cpu_perf: None,
            fps: None,
            frametime_p99_ms: None,
            top_processes: Vec::new(),
        };
        store.insert_metrics_batch(id, &[sample]).unwrap();
        let metrics = store.metrics_for_session(id).unwrap();
        assert_eq!(metrics[0].context_switches_per_sec, 9.0);
        assert_eq!(metrics[0].disk_queue_len, None);

        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    #[test]
    fn busy_timeout_is_configured_and_waits_out_a_brief_write_lock() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-busy-timeout-test-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        let store = Store::open(&db_path).unwrap();
        let timeout: i64 = store
            .conn
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(timeout, BUSY_TIMEOUT.as_millis() as i64);

        // Hold an IMMEDIATE write transaction on a second connection briefly;
        // `start_session` should wait for it rather than failing with SQLITE_BUSY.
        let lock_path = db_path.clone();
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let blocker = std::thread::spawn(move || {
            let conn = Connection::open(&lock_path).unwrap();
            conn.execute_batch("BEGIN IMMEDIATE").unwrap();
            locked_tx.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(120));
            conn.execute_batch("COMMIT").unwrap();
        });
        locked_rx.recv().unwrap();

        let id = store.start_session(100, Some("after-lock"), None).unwrap();
        assert!(store.get_session(id).unwrap().is_some());
        blocker.join().unwrap();

        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    #[test]
    fn open_read_only_and_open_existing_read_a_readonly_db_without_migrating() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-readonly-test-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        let id = {
            let store = Store::open(&db_path).unwrap();
            let id = store.start_session(1000, Some("archived"), None).unwrap();
            store.stop_session(id, 2000).unwrap();
            // Flush WAL into the main DB file so opening read-only works
            // without touching -wal.
            store
                .conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
            id
        };

        let mut perms = std::fs::metadata(&db_path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&db_path, perms).unwrap();

        let ro = Store::open_read_only(&db_path).unwrap();
        assert_eq!(
            ro.get_session(id).unwrap().unwrap().label.as_deref(),
            Some("archived")
        );
        assert!(ro.rename_session(id, Some("nope")).is_err());
        drop(ro);

        let viewer = Store::open_existing(&db_path).unwrap();
        assert_eq!(viewer.list_sessions().unwrap().len(), 1);
        drop(viewer);

        let mut perms = std::fs::metadata(&db_path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&db_path, perms).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    #[test]
    fn delete_session_removes_metrics_events_and_session_together() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-delete-tx-test-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = Store::open(&db_path).unwrap();
        let id = store.start_session(1, None, None).unwrap();
        store
            .insert_events_batch(
                id,
                &[NewEvent {
                    ts: 2,
                    kind: "stall".into(),
                    value: 55.0,
                    detail: None,
                }],
            )
            .unwrap();
        store.delete_session(id).unwrap();
        assert!(store.get_session(id).unwrap().is_none());
        assert!(store.events_for_session(id).unwrap().is_empty());
        let cached: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM session_summaries WHERE session_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cached, 0);

        drop(store);
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    #[test]
    fn stop_session_caches_summary_and_list_uses_cached_rows() {
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(1000, Some("done"), None).unwrap();
        let mut s = minimal_sample(1500);
        s.cpu_pct = 77.5;
        s.temps = vec![temp("GPU 0", SensorKind::Gpu, 68.0)];
        store.insert_metrics_batch(id, &[s]).unwrap();
        store
            .insert_events_batch(
                id,
                &[NewEvent {
                    ts: 1500,
                    kind: "stall".into(),
                    value: 90.0,
                    detail: None,
                }],
            )
            .unwrap();
        store.stop_session(id, 2000).unwrap();

        let cached_rows: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM session_summaries WHERE session_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cached_rows, 1);

        // Delete raw metrics directly behind Store's back to prove
        // `list_sessions_with_summaries` and `session_summary` serve from the
        // cached summary rather than re-scanning `metrics`.
        store
            .conn
            .execute("DELETE FROM metrics WHERE session_id = ?1", params![id])
            .unwrap();

        let rows = store.list_sessions_with_summaries().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1.sample_count, 1);
        assert_eq!(rows[0].1.peak_cpu_pct, Some(77.5));
        assert_eq!(rows[0].1.peak_temps, vec![(SensorKind::Gpu, 68.0)]);
        assert_eq!(rows[0].1.event_counts, vec![("stall".to_string(), 1)]);

        let single = store.session_summary(id).unwrap();
        assert_eq!(single.peak_cpu_pct, Some(77.5));
    }

    #[test]
    fn list_sessions_with_summaries_backfills_completed_sessions_and_keeps_active_live() {
        let store = Store::open(":memory:").unwrap();

        let done = store.start_session(1000, Some("legacy"), None).unwrap();
        let mut s1 = minimal_sample(1500);
        s1.cpu_pct = 42.0;
        store.insert_metrics_batch(done, &[s1]).unwrap();
        store.stop_session(done, 2000).unwrap();
        // Simulate a legacy completed session created before `session_summaries`.
        store
            .conn
            .execute(
                "DELETE FROM session_summaries WHERE session_id = ?1",
                params![done],
            )
            .unwrap();

        let active = store.start_session(3000, Some("live"), None).unwrap();
        let mut s2 = minimal_sample(3500);
        s2.cpu_pct = 15.0;
        store.insert_metrics_batch(active, &[s2]).unwrap();

        let first = store.list_sessions_with_summaries().unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].0.id, active);
        assert_eq!(first[0].1.peak_cpu_pct, Some(15.0));
        assert_eq!(first[1].0.id, done);
        assert_eq!(first[1].1.peak_cpu_pct, Some(42.0));

        // Legacy completed session is now cached; active session is NOT cached.
        let cached_ids: Vec<i64> = {
            let mut stmt = store
                .conn
                .prepare("SELECT session_id FROM session_summaries ORDER BY session_id")
                .unwrap();
            stmt.query_map([], |row| row.get(0))
                .unwrap()
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap()
        };
        assert_eq!(cached_ids, vec![done]);

        // Active session reflects new samples immediately on next refresh.
        let mut s3 = minimal_sample(4000);
        s3.cpu_pct = 88.0;
        store.insert_metrics_batch(active, &[s3]).unwrap();
        let second = store.list_sessions_with_summaries().unwrap();
        assert_eq!(second[0].1.peak_cpu_pct, Some(88.0));
        assert_eq!(second[0].1.sample_count, 2);
    }

    #[test]
    fn close_orphaned_sessions_and_prune_keep_summary_cache_consistent() {
        let store = Store::open(":memory:").unwrap();
        let orphan = store.start_session(1000, None, None).unwrap();
        let mut s = minimal_sample(1500);
        s.cpu_pct = 64.0;
        store.insert_metrics_batch(orphan, &[s]).unwrap();

        assert_eq!(store.close_orphaned_sessions().unwrap(), 1);
        let cached: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM session_summaries WHERE session_id = ?1",
                params![orphan],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cached, 1);
        assert_eq!(
            store.session_summary(orphan).unwrap().peak_cpu_pct,
            Some(64.0)
        );

        assert_eq!(store.prune_older_than(5000).unwrap(), 1);
        let remaining: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM session_summaries", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(remaining, 0);
    }

    #[test]
    fn open_read_only_reads_legacy_db_without_session_summaries_table() {
        let db_path = std::env::temp_dir().join(format!(
            "ghostperf-legacy-ro-test-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        let id = {
            let store = Store::open(&db_path).unwrap();
            let id = store.start_session(1000, Some("old"), None).unwrap();
            let mut s = minimal_sample(1200);
            s.cpu_pct = 33.0;
            store.insert_metrics_batch(id, &[s]).unwrap();
            store.stop_session(id, 2000).unwrap();
            store
                .conn
                .execute_batch("DROP TABLE session_summaries;")
                .unwrap();
            store
                .conn
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
            id
        };

        let mut perms = std::fs::metadata(&db_path).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&db_path, perms).unwrap();

        let ro = Store::open_read_only(&db_path).unwrap();
        let rows = ro.list_sessions_with_summaries().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0.id, id);
        assert_eq!(rows[0].1.peak_cpu_pct, Some(33.0));
        assert_eq!(ro.session_summary(id).unwrap().peak_cpu_pct, Some(33.0));
        drop(ro);

        let mut perms = std::fs::metadata(&db_path).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(&db_path, perms).unwrap();
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", db_path.display()));
        }
    }

    #[test]
    fn reopen_session_clears_ended_at_and_cached_summary_or_returns_false_if_deleted() {
        let store = Store::open(":memory:").unwrap();
        let id = store.start_session(1000, Some("flight"), None).unwrap();
        let mut s1 = minimal_sample(1000);
        s1.cpu_pct = 20.0;
        store.insert_metrics_batch(id, &[s1]).unwrap();
        store.stop_session(id, 2000).unwrap();
        assert_eq!(store.get_session(id).unwrap().unwrap().ended_at, Some(2000));

        assert!(store.reopen_session(id).unwrap());
        assert_eq!(store.get_session(id).unwrap().unwrap().ended_at, None);
        let cached: i64 = store
            .conn
            .query_row(
                "SELECT COUNT(*) FROM session_summaries WHERE session_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cached, 0);

        let mut s2 = minimal_sample(3000);
        s2.cpu_pct = 80.0;
        store.insert_metrics_batch(id, &[s2]).unwrap();
        store.stop_session(id, 3000).unwrap();
        assert_eq!(store.session_summary(id).unwrap().sample_count, 2);
        assert_eq!(store.session_summary(id).unwrap().peak_cpu_pct, Some(80.0));

        store.delete_session(id).unwrap();
        assert!(!store.reopen_session(id).unwrap());
    }
}
