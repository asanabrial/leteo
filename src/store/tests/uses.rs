//! Memory uses: the ids a session's tools returned, kept locally.

use super::*;
use crate::store::{MEMORY_USE_RETENTION_DAYS, MemoryUseKind};

fn saved(store: &mut Store, title: &str) -> crate::memory::model::Observation {
    store
        .add_observation(observation("s1", title, "a body"))
        .unwrap()
        .observation
}

fn use_count(store: &Store) -> i64 {
    store
        .connection
        .query_row("SELECT COUNT(*) FROM memory_uses", [], |row| row.get(0))
        .unwrap()
}

fn mutation_count(store: &Store) -> i64 {
    store
        .connection
        .query_row("SELECT COUNT(*) FROM sync_mutations", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn a_recorded_use_keeps_its_session_its_ids_and_its_kind() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let first = saved(&mut store, "First");
    let second = saved(&mut store, "Second");

    store.record_memory_uses("s1", &[first.id, second.id], MemoryUseKind::Search);
    store.record_memory_uses("", &[second.id], MemoryUseKind::Fetch);
    store.record_memory_uses("s1", &[], MemoryUseKind::Hint);

    assert_eq!(
        store.memory_use_rows(),
        vec![
            ("s1".to_owned(), first.id, "search".to_owned()),
            ("s1".to_owned(), second.id, "search".to_owned()),
            (String::new(), second.id, "fetch".to_owned()),
        ]
    );
}

#[test]
fn every_kind_the_code_writes_is_one_the_table_accepts() {
    let (_temp, mut store) = store();
    for kind in [
        MemoryUseKind::Search,
        MemoryUseKind::Fetch,
        MemoryUseKind::Hint,
    ] {
        store
            .try_record_memory_uses("s1", &[1], kind)
            .unwrap_or_else(|error| panic!("{kind:?} is refused by the CHECK: {error}"));
    }
    assert_eq!(use_count(&store), 3);
}

/// A use is a measurement, so a write that cannot happen is dropped and the
/// caller carries on.
#[test]
fn a_use_that_cannot_be_written_does_not_fail_its_caller() {
    let (_temp, mut store) = store();
    store
        .connection
        .execute_batch("DROP TABLE memory_uses")
        .unwrap();

    store.record_memory_uses("s1", &[1], MemoryUseKind::Search);
    store.prune_memory_uses();
}

/// The table is local: recording a use queues nothing for a peer, and the
/// delete that removes a use's memory carries no trace of the use either.
#[test]
fn a_use_is_never_journalled_for_replication() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = saved(&mut store, "Replicated memory");
    let before = mutation_count(&store);

    store.record_memory_uses("s1", &[memory.id], MemoryUseKind::Hint);
    assert_eq!(
        mutation_count(&store),
        before,
        "recording a use queued a mutation"
    );

    store.delete_observation(memory.id, None, true).unwrap();
    let carrying: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations
              WHERE payload LIKE '%memory_uses%' OR entity LIKE '%use%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(carrying, 0);
}

#[test]
fn old_uses_are_pruned_and_newer_ones_kept() {
    let (_temp, mut store) = store();
    let ago = |days: i64| {
        crate::timestamp::format((chrono::Utc::now() - chrono::Duration::days(days)).naive_utc())
    };
    for (id, used_at) in [
        (1, ago(MEMORY_USE_RETENTION_DAYS + 1)),
        (2, ago(MEMORY_USE_RETENTION_DAYS - 1)),
        (3, ago(0)),
    ] {
        store
            .connection
            .execute(
                "INSERT INTO memory_uses (session_id, observation_id, kind, used_at)
                 VALUES ('s1', ?1, 'search', ?2)",
                rusqlite::params![id, used_at],
            )
            .unwrap();
    }

    store.prune_memory_uses();

    let kept: Vec<i64> = store
        .memory_use_rows()
        .into_iter()
        .map(|(_, id, _)| id)
        .collect();
    assert_eq!(kept, vec![2, 3]);
}

#[test]
fn a_hard_delete_of_a_memory_removes_its_uses_and_only_its_uses() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let gone = saved(&mut store, "Forgotten");
    let kept = saved(&mut store, "Remembered");
    for kind in [MemoryUseKind::Search, MemoryUseKind::Fetch] {
        store.record_memory_uses("s1", &[gone.id, kept.id], kind);
    }

    store.delete_observation(gone.id, None, false).unwrap();
    assert_eq!(use_count(&store), 4, "a soft delete keeps the memory's row");

    store.delete_observation(gone.id, None, true).unwrap();
    let rows = store.memory_use_rows();
    assert!(rows.iter().all(|(_, id, _)| *id == kept.id), "{rows:?}");
    assert_eq!(rows.len(), 2);
}

#[test]
fn a_hard_delete_of_a_project_removes_the_uses_of_its_memories() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store.create_session("s2", "other", "C:/other").unwrap();
    let ours = saved(&mut store, "Ours");
    let theirs = store
        .add_observation(AddObservation {
            project: Some("other".to_owned()),
            ..observation("s2", "Theirs", "a body")
        })
        .unwrap()
        .observation;
    store.record_memory_uses("s1", &[ours.id, theirs.id], MemoryUseKind::Search);

    store.delete_project("leteo", true).unwrap();

    let rows = store.memory_use_rows();
    assert!(rows.iter().all(|(_, id, _)| *id == theirs.id), "{rows:?}");
    assert_eq!(rows.len(), 1);
}

#[test]
fn a_hard_delete_of_a_session_removes_the_uses_of_its_memories() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = saved(&mut store, "In the session");
    store.record_memory_uses("s1", &[memory.id], MemoryUseKind::Fetch);

    store.delete_session_and_contents("s1", true).unwrap();

    assert_eq!(use_count(&store), 0);
}

#[test]
fn a_hard_delete_pulled_from_a_peer_removes_the_uses_of_its_memory() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = saved(&mut store, "Deleted elsewhere");
    store.record_memory_uses("s1", &[memory.id], MemoryUseKind::Search);

    let delete = SyncMutation {
        seq: 1,
        target_key: "cloud".to_owned(),
        entity: crate::sync::ENTITY_OBSERVATION.to_owned(),
        entity_key: memory.sync_id.clone(),
        op: crate::sync::OP_DELETE.to_owned(),
        payload: serde_json::json!({
            "sync_id": memory.sync_id,
            "session_id": "s1",
            "project": "leteo",
            "deleted": true,
            "hard_delete": true,
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: "2026-08-05 04:00:00".to_owned(),
        acked_at: None,
    };
    store.apply_pulled(&delete).unwrap();

    assert_eq!(use_count(&store), 0);
}
