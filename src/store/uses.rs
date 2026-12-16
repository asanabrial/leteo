//! Which memories a session went on to use, kept as ids on this machine.
//!
//! A measurement and not the product: every write here is best-effort and says
//! so at `debug` rather than failing the tool or the hook that made it. The
//! table holds ids and never text, is not replicated, and is bounded by
//! [`MEMORY_USE_RETENTION_DAYS`].

use chrono::{Duration, Utc};
use rusqlite::{Transaction, params};

use super::{Store, StoreError, sqlite_now};

/// How long a use is kept, and the one place the window lives.
pub const MEMORY_USE_RETENTION_DAYS: i64 = 90;

/// What counts as using a memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryUseKind {
    /// An id on a `mem_search` reply page.
    Search,
    /// The id `mem_get_observation` returned.
    Fetch,
    /// An id the prompt hook named.
    Hint,
}

impl MemoryUseKind {
    /// The value the `kind` column holds, and the one its `CHECK` accepts.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Fetch => "fetch",
            Self::Hint => "hint",
        }
    }
}

impl Store {
    /// Notes that a session used these memories, without ever failing its caller.
    ///
    /// The session id is the one the call already resolved, and empty where a
    /// read resolved none. A failure is logged and dropped, because the row is a
    /// measurement of the work and not part of it.
    pub fn record_memory_uses(&mut self, session_id: &str, ids: &[i64], kind: MemoryUseKind) {
        if ids.is_empty() {
            return;
        }
        if let Err(error) = self.try_record_memory_uses(session_id, ids, kind) {
            tracing::debug!(%error, kind = kind.as_str(), "a memory use could not be recorded");
        }
    }

    pub(super) fn try_record_memory_uses(
        &mut self,
        session_id: &str,
        ids: &[i64],
        kind: MemoryUseKind,
    ) -> Result<(), StoreError> {
        let used_at = sqlite_now();
        let tx = self.write_transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO memory_uses (session_id, observation_id, kind, used_at)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for id in ids {
                insert.execute(params![session_id, id, kind.as_str(), used_at])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Deletes the uses older than [`MEMORY_USE_RETENTION_DAYS`], logging rather
    /// than failing when it cannot.
    pub fn prune_memory_uses(&mut self) {
        let cutoff = crate::timestamp::format(
            (Utc::now() - Duration::days(MEMORY_USE_RETENTION_DAYS)).naive_utc(),
        );
        if let Err(error) = self.prune_memory_uses_before(&cutoff) {
            tracing::debug!(%error, "the old memory uses could not be pruned");
        }
    }

    /// The memory ids this session fetched, once each, oldest first.
    ///
    /// Read by the review checkpoint: it asks the agent to check what it used,
    /// and the ids are the ones `mem_get_observation` recorded under the
    /// conversation's own session.
    pub fn session_fetched_ids(&self, session_id: &str) -> Result<Vec<i64>, StoreError> {
        if session_id.trim().is_empty() {
            return Ok(Vec::new());
        }
        let mut statement = self.connection.prepare(
            "SELECT observation_id FROM memory_uses
              WHERE session_id = ?1 AND kind = 'fetch'
              GROUP BY observation_id
              ORDER BY MIN(id)",
        )?;
        let rows = statement.query_map([session_id], |row| row.get::<_, i64>(0))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// Every recorded use as `(session, memory, kind)`, oldest first.
    #[cfg(test)]
    pub(crate) fn memory_use_rows(&self) -> Vec<(String, i64, String)> {
        let mut statement = self
            .connection
            .prepare("SELECT session_id, observation_id, kind FROM memory_uses ORDER BY id")
            .unwrap();
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    pub(super) fn prune_memory_uses_before(&mut self, cutoff: &str) -> Result<usize, StoreError> {
        let tx = self.write_transaction()?;
        let removed = tx.execute("DELETE FROM memory_uses WHERE used_at < ?1", [cutoff])?;
        tx.commit()?;
        Ok(removed)
    }
}

/// Removes the uses of one memory, for each path that hard-deletes its row.
///
/// The table has no foreign key, so a memory forgotten on purpose would
/// otherwise leave its id behind and a trace of having been used.
pub(super) fn delete_memory_uses_tx(tx: &Transaction<'_>, id: i64) -> Result<usize, StoreError> {
    Ok(tx.execute("DELETE FROM memory_uses WHERE observation_id = ?1", [id])?)
}

/// Removes the uses of every memory a project holds, ahead of the delete that
/// takes the memories themselves.
pub(super) fn delete_project_memory_uses_tx(
    tx: &Transaction<'_>,
    project: &str,
) -> Result<usize, StoreError> {
    Ok(tx.execute(
        "DELETE FROM memory_uses
          WHERE observation_id IN (
              SELECT id FROM observations WHERE ifnull(project, '') = ?1
          )",
        [project],
    )?)
}

/// Removes the uses of every memory a session holds, ahead of the delete that
/// takes the memories themselves.
pub(super) fn delete_session_memory_uses_tx(
    tx: &Transaction<'_>,
    session_id: &str,
) -> Result<usize, StoreError> {
    Ok(tx.execute(
        "DELETE FROM memory_uses
          WHERE observation_id IN (
              SELECT id FROM observations WHERE session_id = ?1
          )",
        [session_id],
    )?)
}
