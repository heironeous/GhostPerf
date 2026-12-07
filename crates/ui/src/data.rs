//! Thin wrapper around `storage::Store` for the UI: mostly reads (list
//! sessions, fetch metrics/events for one), plus the handful of writes the
//! UI itself needs (rename, delete) — see TODO.md Phase 4.

use storage::{Event, MetricSample, Session, SessionSummary, Store};

pub struct SessionRow {
    pub session: Session,
    pub summary: SessionSummary,
}

pub struct Db {
    store: Store,
}

impl Db {
    pub fn open(path: impl AsRef<std::path::Path>) -> anyhow::Result<Self> {
        let path = path.as_ref();
        // Avoid DDL/WAL write locks when opening an existing DB (and allow
        // viewing read-only copies); create the DB only when it doesn't exist yet.
        let store = if path.exists() {
            Store::open_existing(path)?
        } else {
            Store::open(path)?
        };
        Ok(Self { store })
    }

    /// See `Store::data_version`.
    pub fn data_version(&self) -> anyhow::Result<i64> {
        Ok(self.store.data_version()?)
    }

    pub fn list_session_rows(&self) -> anyhow::Result<Vec<SessionRow>> {
        self.store
            .list_sessions()?
            .into_iter()
            .map(|session| {
                let summary = self.store.session_summary(session.id)?;
                Ok(SessionRow { session, summary })
            })
            .collect()
    }

    pub fn session(&self, id: i64) -> anyhow::Result<Option<Session>> {
        Ok(self.store.get_session(id)?)
    }

    pub fn metrics(&self, id: i64) -> anyhow::Result<Vec<MetricSample>> {
        Ok(self.store.metrics_for_session(id)?)
    }

    pub fn events(&self, id: i64) -> anyhow::Result<Vec<Event>> {
        Ok(self.store.events_for_session(id)?)
    }

    /// Samples newer than `after_ts`, for a live view (Phase 7).
    pub fn metrics_after(&self, id: i64, after_ts: i64) -> anyhow::Result<Vec<MetricSample>> {
        Ok(self.store.metrics_for_session_after(id, after_ts)?)
    }

    /// Events with an id above `after_id`, for a live view (Phase 7).
    pub fn events_after(&self, id: i64, after_id: i64) -> anyhow::Result<Vec<Event>> {
        Ok(self.store.events_for_session_after(id, after_id)?)
    }

    pub fn rename(&self, id: i64, label: Option<&str>) -> anyhow::Result<()> {
        Ok(self.store.rename_session(id, label)?)
    }

    pub fn delete(&self, id: i64) -> anyhow::Result<()> {
        Ok(self.store.delete_session(id)?)
    }
}
