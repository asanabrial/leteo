//! Finding and removing the credentials a store already holds.
//!
//! A write redacts them since #811, and that reaches nothing written before. A
//! memory deleted softly keeps its text, and the version history keeps what an
//! update replaced, so neither correcting nor retiring the memory removed the
//! credential: the one this was written for sat in a deleted memory.

use std::collections::BTreeMap;

use rusqlite::{Connection, params, types::ValueRef};

use super::{Store, StoreError};
use crate::memory::{model::StoredCredentials, normalize, secrets};

/// Every column that holds text somebody wrote, by table.
///
/// One list, read by the check and by the repair, so the check cannot pass over
/// a place the repair does not clean. The journal is in it because a mutation
/// keeps the whole of what it carries, sent or not. The stems and the full-text
/// indexes are not: they are derived, and the repair rebuilds them.
const TEXTS: &[(&str, &str)] = &[
    ("observations", "title"),
    ("observations", "content"),
    ("observation_versions", "title"),
    ("observation_versions", "content"),
    ("prompts", "content"),
    ("sessions", "summary"),
    ("memory_relations", "reason"),
    ("memory_relations", "evidence"),
    ("sync_mutations", "payload"),
    ("sync_deferred_mutations", "payload"),
];

/// One stored text with a credential in it.
struct Found {
    table: &'static str,
    column: &'static str,
    row: i64,
    kinds: Vec<&'static str>,
    redacted: String,
}

impl Store {
    /// How many stored texts hold a known credential, of which kinds, and in
    /// which memories. Never a value.
    pub fn stored_credentials(&self) -> Result<StoredCredentials, StoreError> {
        describe(&self.connection, &find(&self.connection)?)
    }

    /// Redacts them, the way a write does, and nothing else in the row: no
    /// revision, no new version and no later `updated_at`, because a version
    /// would keep the very text this removes.
    ///
    /// Then the file. An update leaves the old bytes in pages SQLite counts as
    /// free and in the write-ahead log, and a full-text index keeps the words of
    /// a row it has been told to forget until its segments are merged. So the
    /// indexes are rebuilt and the file is written again without its free pages.
    /// That needs the store to itself: when it cannot be done the rows are
    /// redacted all the same, and the answer says what is missing.
    pub fn redact_stored_credentials(&mut self) -> Result<StoredCredentials, StoreError> {
        // Nothing to clean is the ordinary answer, and it takes no write lock.
        if find(&self.connection)?.is_empty() {
            return Ok(StoredCredentials::default());
        }
        // Read again under the lock: what is written back is the whole text, and
        // one read before it could undo an edit made in between.
        let tx = self.write_transaction()?;
        let found = find(&tx)?;
        let mut report = describe(&tx, &found)?;
        for text in &found {
            let Found {
                table, column, row, ..
            } = text;
            tx.execute(
                &format!("UPDATE {table} SET {column} = ?1 WHERE rowid = ?2"),
                params![text.redacted, row],
            )?;
            if (*table, *column) == ("observations", "content") {
                tx.execute(
                    "UPDATE observations SET normalized_hash = ?1 WHERE rowid = ?2",
                    params![normalize::normalized_hash(&text.redacted), row],
                )?;
            }
        }
        tx.commit()?;
        report.left_in_file = self
            .rewrite_without_remains()
            .err()
            .map(|error| error.to_string());
        Ok(report)
    }

    fn rewrite_without_remains(&self) -> Result<(), StoreError> {
        super::schema::rebuild_present_indexes(&self.connection)?;
        self.connection.execute_batch("VACUUM")?;
        let busy: i64 =
            self.connection
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        if busy != 0 {
            return Err(StoreError::from(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                Some("another process is reading the store".to_owned()),
            )));
        }
        Ok(())
    }
}

fn find(connection: &Connection) -> Result<Vec<Found>, StoreError> {
    let mut found = Vec::new();
    for (table, column) in TEXTS {
        let mut statement = connection.prepare(&format!(
            "SELECT rowid, {column} FROM {table} WHERE {column} IS NOT NULL"
        ))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            // Borrowed, because nearly every row is read and let go. One
            // that is not text is for the integrity checks to report.
            let ValueRef::Text(bytes) = row.get_ref(1)? else {
                continue;
            };
            let text = String::from_utf8_lossy(bytes);
            let kinds = secrets::kinds_in(&text);
            if !kinds.is_empty() {
                found.push(Found {
                    table,
                    column,
                    row: row.get(0)?,
                    redacted: secrets::redact(&text).into_owned(),
                    kinds,
                });
            }
        }
    }
    Ok(found)
}

fn describe(connection: &Connection, found: &[Found]) -> Result<StoredCredentials, StoreError> {
    let mut kinds = BTreeMap::new();
    let mut memories = std::collections::BTreeSet::new();
    for text in found {
        for kind in &text.kinds {
            *kinds.entry((*kind).to_owned()).or_insert(0) += 1;
        }
        match text.table {
            "observations" => {
                memories.insert(text.row);
            }
            "observation_versions" => {
                let mut owner = connection.prepare_cached(
                    "SELECT o.id FROM observations o
                           JOIN observation_versions v ON v.observation_sync_id = o.sync_id
                          WHERE v.rowid = ?1",
                )?;
                for id in owner.query_map([text.row], |row| row.get(0))? {
                    memories.insert(id?);
                }
            }
            _ => {}
        }
    }
    Ok(StoredCredentials {
        texts: found.len() as i64,
        kinds,
        memories: memories.into_iter().collect(),
        left_in_file: None,
    })
}
