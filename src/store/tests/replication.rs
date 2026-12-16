//! Two stores kept in step.

use super::*;

#[test]
fn a_session_that_already_exists_queues_nothing_to_replicate() {
    // `create_session` is an ensure: it inserts or ignores, and the ordinary
    // caller is every `mem_save` that names no session — they all land in one
    // stable per-project session. The insert did nothing on the second call and
    // every call queued a mutation regardless, so the journal collected one
    // identical copy of that session per memory saved.
    //
    // Measured on a real store before this was fixed: 4,954 session rows for
    // 460 distinct sessions, one of them repeated 657 times, in a journal of
    // 15 MB against 11 MB of actual memories.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let after_the_first = store.pending_sync_mutation_count("cloud").unwrap();
    assert_eq!(
        after_the_first, 1,
        "the session that was created is owed one"
    );

    for _ in 0..5 {
        store.create_session("s1", "leteo", "C:/repo").unwrap();
    }
    assert_eq!(
        store.pending_sync_mutation_count("cloud").unwrap(),
        after_the_first,
        "a row nothing changed about was queued to be replicated"
    );

    // Ending it is a real change and is still owed a mutation, or a peer would
    // never learn the session had closed.
    store.end_session("s1", Some("what it was for")).unwrap();
    assert_eq!(
        store.pending_sync_mutation_count("cloud").unwrap(),
        after_the_first + 1
    );
}

/// A peer still running the build that recorded `.` sends it on; the pull must
/// not put the relative directory back into a store that refuses to write one.
#[test]
fn a_pulled_session_never_records_a_relative_directory() {
    let (_temp, mut store) = store();
    let mutation = SyncMutation {
        seq: 1,
        target_key: "cloud".to_owned(),
        entity: "session".to_owned(),
        entity_key: "remote-session".to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "id": "remote-session",
            "project": "unknown",
            "directory": ".",
            "started_at": "2026-07-27T12:00:00Z"
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "unknown".to_owned(),
        occurred_at: "2026-07-27T12:00:00Z".to_owned(),
        acked_at: None,
    };
    assert!(store.apply_pulled(&mutation).unwrap());
    assert_eq!(store.get_session("remote-session").unwrap().directory, "");
}

/// A pulled name this store cannot hold is adopted, never refused.
///
/// `apply_pulled_sync_mutation` fails the whole pull on any error and does not
/// advance the cursor, so refusing a peer's legacy blank project, long project
/// or long session id retries the same mutation for ever and stops everything
/// behind it. The session's project and the memory's project go through the
/// same lossy door as an import and an adoption; the id is the row key a
/// peer's memories already point at, and no hook on this machine names it.
#[test]
fn a_pulled_name_past_the_bound_is_adopted_rather_than_refused() {
    let (_temp, mut store) = store();
    let long_project = "p".repeat(normalize::PROJECT_MAX_BYTES + 500);
    let bounded = "p".repeat(normalize::PROJECT_MAX_BYTES);
    let long_id = "s".repeat(normalize::SESSION_ID_MAX_BYTES + 500);

    let mut seq: i64 = 0;
    let pull_session = |store: &mut Store, seq: &mut i64, id: &str, project: &str| {
        *seq += 1;
        let mutation = SyncMutation {
            seq: *seq,
            target_key: "cloud".to_owned(),
            entity: "session".to_owned(),
            entity_key: id.to_owned(),
            op: crate::sync::OP_UPSERT.to_owned(),
            payload: serde_json::json!({
                "id": id,
                "project": project,
                "directory": "/tmp/repo",
                "started_at": "2026-07-27T12:00:00Z"
            })
            .to_string(),
            source: "remote".to_owned(),
            project: "leteo".to_owned(),
            occurred_at: "2026-07-27T12:00:00Z".to_owned(),
            acked_at: None,
        };
        store.apply_pulled(&mutation).unwrap()
    };

    assert!(pull_session(&mut store, &mut seq, "blank", ""));
    assert!(pull_session(&mut store, &mut seq, "long", &long_project));
    assert!(pull_session(&mut store, &mut seq, "control", "a\0b"));
    assert!(pull_session(&mut store, &mut seq, &long_id, "leteo"));

    assert_eq!(store.get_session("blank").unwrap().project, "");
    assert_eq!(store.get_session("long").unwrap().project, bounded);
    assert_eq!(store.get_session("control").unwrap().project, "ab");
    assert_eq!(store.get_session(&long_id).unwrap().project, "leteo");

    // The memory a peer sends carries its own project, and it is the same cut.
    seq += 1;
    let mutation = SyncMutation {
        seq,
        target_key: "cloud".to_owned(),
        entity: "observation".to_owned(),
        entity_key: "obs-long".to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "sync_id": "obs-long",
            "session_id": "long",
            "type": "decision",
            "title": "Filed far out",
            "content": "body",
            "project": long_project,
            "scope": "project",
            "created_at": "2026-07-27T12:00:00Z",
            "updated_at": "2026-07-27T12:00:00Z",
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: "2026-07-27T12:00:00Z".to_owned(),
        acked_at: None,
    };
    assert!(store.apply_pulled(&mutation).unwrap());
    let stored = store
        .connection()
        .query_row(
            "SELECT project FROM observations WHERE sync_id = 'obs-long'",
            [],
            |row| row.get::<_, Option<String>>(0),
        )
        .unwrap();
    assert_eq!(stored.as_deref(), Some(bounded.as_str()));
}

/// A session the sender recorded without a directory is applied on the peer as
/// one without a directory, not as a placeholder.
///
/// `recordable_directory` blanks a relative path and `release_directory_to`
/// blanks a session that moved to another project, so the local store queues a
/// session upsert whose `directory` is empty on purpose. The codec refused every
/// one of them, and the refusal headed every batch — pending mutations are
/// listed by `seq` and pushed before the pull — so the peer stopped in both
/// directions. Each of these rows had been accepted by the store that wrote it.
#[test]
fn a_session_upsert_without_a_directory_reaches_the_peer_without_one() {
    let (_source_temp, mut source) = store();
    source
        .create_session("manual-save-other", "leteo", ".")
        .unwrap();
    assert_eq!(
        source.get_session("manual-save-other").unwrap().directory,
        ""
    );
    let queued = source
        .list_pending_sync_mutations("cloud", &["leteo".to_owned()], 10)
        .unwrap();
    let sent = queued
        .iter()
        .find(|mutation| mutation.entity == "session")
        .expect("the new session is queued for replication");

    let canonical = crate::sync::canonicalize_for_project(
        &serde_json::to_vec(&serde_json::json!({ "mutations": [sent] })).unwrap(),
        "leteo",
    )
    .expect("a session the store records without a directory is valid on the wire");
    let chunk = crate::sync::decode_chunk(&canonical).unwrap();
    let sent = &chunk.mutations[0];

    let (_peer_temp, mut peer) = store();
    assert!(
        peer.apply_pulled(&SyncMutation {
            seq: 1,
            target_key: "cloud".to_owned(),
            entity: sent.entity.clone(),
            entity_key: sent.entity_key.clone(),
            op: sent.op.clone(),
            payload: sent.payload.clone(),
            source: "remote".to_owned(),
            project: sent.project.clone(),
            occurred_at: "2026-08-02T10:00:00Z".to_owned(),
            acked_at: None,
        })
        .unwrap()
    );
    assert_eq!(
        peer.get_session("manual-save-other").unwrap().directory,
        "",
        "the peer invented a directory the sender never recorded"
    );
}

#[test]
fn replication_cannot_put_back_a_synonym_the_migration_removed() {
    let (_temp, mut store) = store();
    store.create_session("s1", "Leteo", "C:/repo").unwrap();
    let saved = store
        .add_observation(observation("s1", "Fixed the leak", "the pool leaked"))
        .unwrap()
        .observation;

    // What a peer still on the older schema sends: the same memory, typed
    // the way that peer types it.
    let mutation = SyncMutation {
        seq: 7,
        target_key: "cloud".to_owned(),
        entity: "observation".to_owned(),
        entity_key: saved.sync_id.clone(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "id": saved.id,
            "sync_id": saved.sync_id,
            "session_id": "s1",
            "type": "bug",
            "title": "Fixed the leak",
            "content": "the pool leaked, again",
            "project": "leteo",
            "scope": "project",
            "created_at": saved.created_at,
            "updated_at": saved.updated_at,
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: saved.updated_at.clone(),
        acked_at: None,
    };
    assert!(store.apply_pulled(&mutation).unwrap());

    let stored = store.get_observation(saved.id).unwrap();
    assert_eq!(stored.content, "the pool leaked, again", "the pull landed");
    assert_eq!(
        stored.kind, "bugfix",
        "and it did not undo what the migration folded"
    );
}

#[test]
fn opens_earliest_legacy_schema_preserving_data_and_sync_chunks() {
    let (_temp, config) = legacy_database(EARLY_ENGRAM_SCHEMA);
    let store = Store::open(config.clone()).unwrap();

    let before_reopen = observation_rows(&store.connection);
    assert_eq!(before_reopen.len(), 3);
    assert_eq!(
        before_reopen
            .iter()
            .map(|(_, _, content)| content.as_str())
            .collect::<Vec<_>>(),
        [
            "legacy null content",
            "legacy fixed content",
            "legacy duplicate content"
        ]
    );
    assert!(
        before_reopen
            .iter()
            .all(|(id, sync_id, _)| *id > 0 && sync_id.starts_with("obs-"))
    );
    assert_eq!(
        before_reopen
            .iter()
            .map(|(id, _, _)| *id)
            .collect::<BTreeSet<_>>()
            .len(),
        3
    );
    assert!(before_reopen.iter().any(|(id, _, _)| *id == 7));

    let found = store
        .search("legacy duplicate", SearchOptions::default())
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].observation.content, "legacy duplicate content");

    let chunk: (String, String) = store
        .connection
        .query_row(
            "SELECT target_key, imported_at FROM sync_chunks WHERE chunk_id = 'chunk-legacy'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(
        chunk,
        ("local".to_owned(), "2024-02-01 00:00:00".to_owned())
    );
    let mutation_project: String = store
        .connection
        .query_row(
            "SELECT project FROM sync_mutations WHERE entity_key = 'obs-old'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mutation_project, "engram");
    let prompt: (String, String) = store
        .connection
        .query_row("SELECT sync_id, project FROM prompts", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .unwrap();
    assert!(prompt.0.starts_with("prompt-"));
    assert_eq!(prompt.1, "");

    drop(store);
    let reopened = Store::open(config).unwrap();
    assert_eq!(observation_rows(&reopened.connection), before_reopen);
    assert_eq!(
        reopened
            .search("legacy fixed", SearchOptions::default())
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn the_index_stems_so_a_plural_finds_its_singular_and_writes_stay_in_sync() {
    let (_temp, mut store) = store();
    store.create_session("s1", "Leteo", "C:/repo").unwrap();
    for (title, content) in [
        ("Ran the evaluations", "the portfolio evaluations regressed"),
        ("Borradas las sesiones", "se borraron las sesiones antiguas"),
    ] {
        store
            .add_observation(observation("s1", title, content))
            .unwrap();
    }

    // Written after the index was built, through the triggers: a rebuild
    // that leaves later writes unindexed would pass every other test here.
    let found = |query: &str| {
        store
            .search(
                query,
                SearchOptions {
                    project: Some("leteo".to_owned()),
                    ..SearchOptions::default()
                },
            )
            .unwrap()
            .len()
    };

    // English, which is what Porter is for.
    assert_eq!(found("evaluation"), 1);
    assert_eq!(found("evaluations"), 1);
    // And Spanish, which it is not — but its first step strips a trailing
    // `s`, so the plural a user actually types still lands.
    assert_eq!(found("sesion"), 1);
    assert_eq!(found("sesiones"), 1);
    assert_eq!(found("borrada"), 1);

    assert_eq!(found("kubernetes"), 0);
}

#[test]
fn acknowledged_journal_rows_are_pruned_once_they_age_out() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for index in 0..3 {
        store
            .add_observation(observation(
                "s1",
                &format!("Journalled {index}"),
                &format!("body {index}"),
            ))
            .unwrap();
    }
    let queued = store
        .list_pending_sync_mutations("cloud", &["leteo".to_owned()], 100)
        .unwrap();
    assert!(queued.len() >= 3);
    let sequences = queued
        .iter()
        .map(|mutation| mutation.seq)
        .collect::<Vec<_>>();

    // Freshly acknowledged rows stay: a few days of history is useful when
    // debugging a sync problem.
    store.ack_sync_mutation_seqs("cloud", &sequences).unwrap();
    let remaining: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM sync_mutations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(remaining, sequences.len() as i64);
    assert_eq!(store.pending_sync_mutation_count("cloud").unwrap(), 0);

    store
        .connection
        .execute(
            "UPDATE sync_mutations SET acked_at = datetime('now', '-30 days')",
            [],
        )
        .unwrap();
    store
        .add_observation(observation("s1", "Fresh after pruning", "body"))
        .unwrap();
    let fresh = store
        .list_pending_sync_mutations("cloud", &["leteo".to_owned()], 100)
        .unwrap()
        .iter()
        .map(|mutation| mutation.seq)
        .collect::<Vec<_>>();
    store.ack_sync_mutation_seqs("cloud", &fresh).unwrap();

    let remaining: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM sync_mutations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        remaining,
        fresh.len() as i64,
        "only the recently acknowledged rows survive"
    );
    // Sequences never restart, so a pruned journal cannot replay old rows.
    assert!(fresh.iter().all(|seq| *seq > sequences[0]));
}

#[test]
fn pending_mutation_counts_track_a_sync_target() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Pending", "pending body"))
        .unwrap();

    // Local writes are journaled for the cloud target; the file-sync target
    // only records what an export actually shipped.
    let pending = store.pending_sync_mutation_count("cloud").unwrap();
    assert!(
        pending >= 2,
        "session and observation are queued: {pending}"
    );
    assert_eq!(
        store
            .pending_sync_mutation_count(LOCAL_SYNC_TARGET)
            .unwrap(),
        0
    );
    assert!(store.pending_sync_mutation_count("  ").is_err());
}

#[test]
fn deferred_rows_are_listed_and_inspected_by_sync_identifier() {
    let (_temp, store) = store();
    store
            .connection
            .execute(
                "INSERT INTO sync_deferred_mutations
                 (sync_id, entity, payload, apply_status, retry_count, first_seen_at, last_attempted_at)
                 VALUES ('rel_1', 'relation', '{\"source_id\":\"obs_1\"}', 'deferred', 2,
                         '2026-01-01 00:00:00', '2026-01-02 00:00:00')",
                [],
            )
            .unwrap();
    store
        .connection
        .execute(
            "INSERT INTO sync_deferred_mutations
                 (sync_id, entity, payload, apply_status, retry_count, first_seen_at)
                 VALUES ('rel_2', 'relation', 'not json', 'dead', 9, '2026-01-03 00:00:00')",
            [],
        )
        .unwrap();

    let all = store.list_deferred(ListDeferredOptions::default()).unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].sync_id, "rel_1");
    assert!(all[0].payload_valid);
    assert!(!all[1].payload_valid);

    let dead = store
        .list_deferred(ListDeferredOptions {
            status: Some("dead".to_owned()),
            ..ListDeferredOptions::default()
        })
        .unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].sync_id, "rel_2");
    assert_eq!(dead[0].retry_count, 9);

    let row = store.get_deferred("rel_1").unwrap();
    assert_eq!(row.entity, "relation");
    assert_eq!(
        row.last_attempted_at.as_deref(),
        Some("2026-01-02 00:00:00")
    );
    assert!(store.get_deferred("missing").is_err());
}

#[test]
fn cloud_sync_lease_is_exclusive_and_owner_guarded() {
    let (_temp, mut store) = store();
    let now = chrono::DateTime::parse_from_rfc3339("2026-07-27T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    assert!(
        store
            .acquire_sync_lease("cloud", "worker-a", Duration::from_secs(60), now)
            .unwrap()
    );
    assert!(
        !store
            .acquire_sync_lease(
                "cloud",
                "worker-b",
                Duration::from_secs(60),
                now + chrono::Duration::seconds(30),
            )
            .unwrap()
    );
    assert!(
        store
            .acquire_sync_lease(
                "cloud",
                "worker-b",
                Duration::from_secs(60),
                now + chrono::Duration::seconds(61),
            )
            .unwrap()
    );
    store.release_sync_lease("cloud", "worker-a").unwrap();
    assert_eq!(
        store
            .get_sync_state("cloud")
            .unwrap()
            .lease_owner
            .as_deref(),
        Some("worker-b")
    );
    store.release_sync_lease("cloud", "worker-b").unwrap();
    assert!(store.get_sync_state("cloud").unwrap().lease_owner.is_none());
}

#[test]
fn cloud_sync_pending_filter_and_exact_ack_preserve_unaccepted_rows() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Cloud sync", "pending payload"))
        .unwrap();

    assert!(
        store
            .list_pending_sync_mutations("cloud", &["other".to_owned()], 100)
            .unwrap()
            .is_empty()
    );
    let pending = store
        .list_pending_sync_mutations("cloud", &["leteo".to_owned()], 100)
        .unwrap();
    assert!(pending.len() >= 2);
    store
        .ack_sync_mutation_seqs("cloud", &[pending[0].seq])
        .unwrap();
    let remaining = store
        .list_pending_sync_mutations("cloud", &["leteo".to_owned()], 100)
        .unwrap();
    assert_eq!(remaining.len(), pending.len() - 1);
    assert!(remaining.iter().all(|item| item.seq != pending[0].seq));
    assert!(remaining.iter().any(|item| item.seq == pending[1].seq));
}

#[test]
fn pulled_mutation_applies_once_and_advances_cursor_atomically() {
    let (_temp, mut store) = store();
    let mutation = SyncMutation {
        seq: 42,
        target_key: "cloud".to_owned(),
        entity: "session".to_owned(),
        entity_key: "remote-session".to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "id": "remote-session",
            "project": "leteo",
            "directory": "C:/remote",
            "started_at": "2026-07-27T12:00:00Z"
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: "2026-07-27T12:00:00Z".to_owned(),
        acked_at: None,
    };

    assert!(store.apply_pulled(&mutation).unwrap());
    assert!(!store.apply_pulled(&mutation).unwrap());
    assert_eq!(
        store.get_session("remote-session").unwrap().project,
        "leteo"
    );
    assert_eq!(store.get_sync_state("cloud").unwrap().last_pulled_seq, 42);
}

#[test]
fn a_backfilled_project_arrives_at_a_peer_in_an_order_it_can_apply() {
    // Enrolling a project that already holds memories is the ordinary first
    // run of cloud sync, and it is the only path that queues a session and its
    // observations in one go. The backfill used to queue every observation
    // before any session, so the first memory a peer tried to apply failed
    // with `FOREIGN KEY constraint failed` — and so did every one after it.
    // The pull errors, backs off, refetches the same page and fails
    // identically, so the sync never recovers.
    // Nothing enrolled to begin with, because enrolment is what triggers the
    // backfill and a store already enrolled journals as it goes instead.
    let (_temp, mut store) = bare_store();
    store.create_session("s1", "leteo", "/tmp/leteo").unwrap();
    for n in 0..3 {
        store
            .add_observation(observation("s1", &format!("memory {n}"), "body"))
            .unwrap();
    }
    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "a question that was asked".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();

    // Everything above predates enrolment, so all of it is backfilled at once.
    assert!(store.enroll_project("leteo").unwrap());
    let pending = store
        .list_pending_sync_mutations("cloud", &["leteo".to_owned()], 100)
        .unwrap();
    assert!(pending.len() >= 5, "{pending:?}");

    // The session comes before anything that points at it. Stated as the rule
    // rather than as one expected order, because what matters is the
    // dependency, not which of observations or prompts follows first.
    let first_session = pending.iter().position(|m| m.entity == "session");
    let first_dependent = pending
        .iter()
        .position(|m| m.entity == "observation" || m.entity == "prompt");
    assert!(
        first_session < first_dependent,
        "the session has to be queued before the rows that reference it: {:?}",
        pending
            .iter()
            .map(|m| (m.seq, m.entity.as_str()))
            .collect::<Vec<_>>()
    );

    // And the proof that this is about more than tidiness: a peer applies the
    // page in order, and every single one has to land.
    let peer_temp = tempfile::TempDir::new().unwrap();
    let mut peer = Store::open(StoreConfig::new(peer_temp.path().join("peer.db"))).unwrap();
    for mutation in &pending {
        peer.apply_pulled(mutation).unwrap_or_else(|error| {
            panic!(
                "seq {} ({}) could not be applied at the peer: {error}",
                mutation.seq, mutation.entity
            )
        });
    }
    assert_eq!(
        peer.recent_observations(Some("leteo"), Some(10), true)
            .unwrap()
            .len(),
        3,
        "every backfilled memory reaches the peer"
    );
}

#[test]
fn a_peer_cannot_send_a_memory_that_belongs_to_nobody() {
    // `sync_id` is how a memory is recognised again — by the dedupe, by a
    // later update, by the next peer to receive it — and `session_id` ties it
    // to the conversation it came from. A row arriving without either is not a
    // memory, it is a hole: nothing can match it, nothing can revise it, and
    // every other row missing the same field looks like the same memory to
    // anything comparing them.
    //
    // Identity may come from **either** side, which is the part worth pinning:
    // `apply_sync_mutation_tx` fills an empty payload `sync_id` from the
    // mutation's `entity_key`, because the key is the identity and the payload
    // echoing it is redundant. So the row that must be refused is the one with
    // neither, and a payload that carries only the key has to still land.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();

    // Distinct, increasing sequences: `apply_pulled_sync_mutation` skips
    // anything at or behind the cursor, so reusing one would silently drop the
    // second success rather than apply it.
    let mut next_seq = 0;
    let mut mutation = |entity: &str, key: &str, payload: serde_json::Value| {
        next_seq += 1;
        SyncMutation {
            seq: next_seq,
            target_key: "cloud".to_owned(),
            entity: entity.to_owned(),
            entity_key: key.to_owned(),
            op: crate::sync::OP_UPSERT.to_owned(),
            payload: payload.to_string(),
            source: "remote".to_owned(),
            project: "leteo".to_owned(),
            occurred_at: "2026-08-02T10:00:00Z".to_owned(),
            acked_at: None,
        }
    };
    let observation = |sync_id: &str, session: &str| {
        serde_json::json!({
            "sync_id": sync_id, "session_id": session, "type": "decision",
            "title": "a title", "content": "a body",
            "project": "leteo", "scope": "project",
        })
    };
    let prompt = |sync_id: &str, session: &str| {
        serde_json::json!({
            "sync_id": sync_id, "session_id": session,
            "content": "a question", "project": "leteo",
        })
    };

    // Neither the payload nor the key names it, or it belongs to no session.
    for (entity, key, body) in [
        ("observation", "", observation("", "s1")),
        ("observation", "   ", observation("   ", "s1")),
        ("observation", "obs-1", observation("obs-1", "")),
        ("prompt", "", prompt("", "s1")),
        ("prompt", "   ", prompt("   ", "s1")),
        ("prompt", "prompt-1", prompt("prompt-1", "")),
    ] {
        assert!(
            store
                .apply_pulled(&mutation(entity, key, body.clone()))
                .is_err(),
            "a {entity} with no identity was written: key={key:?} {body}"
        );
    }

    assert!(
        store
            .apply_pulled(&mutation(
                "observation",
                "obs-from-key",
                observation("", "s1")
            ))
            .is_ok(),
        "the mutation key is an identity even when the payload omits one"
    );
    assert!(
        store
            .apply_pulled(&mutation(
                "observation",
                "obs-ok",
                observation("obs-ok", "s1")
            ))
            .is_ok()
    );
    assert_eq!(
        store
            .recent_observations(Some("leteo"), Some(10), true)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn enrolling_a_project_again_does_not_send_its_history_twice() {
    // Enrolling queues everything the project already holds, "as though it had
    // just been saved" — that is what lets the journal skip a project nobody
    // replicates without losing history. The same sentence makes whatever is
    // already queued for that project redundant: the backfill covers every row
    // it covered, in its current state.
    //
    // Left there, a project enrolled a second time sends its stale journal
    // first and then a full copy of itself. A real store carries 9,527 such
    // mutations across six unenrolled projects — 19 MB, more than every memory
    // in it — and every one would go over the wire before the backfill that
    // supersedes it.
    let (_temp, mut store) = bare_store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store.enroll_project("leteo").unwrap();
    for index in 0..3 {
        store
            .add_observation(observation(
                "s1",
                &format!("Journalled while enrolled {index}"),
                "body",
            ))
            .unwrap();
    }
    let while_enrolled = store.pending_sync_mutation_count("cloud").unwrap();
    assert!(while_enrolled >= 3, "{while_enrolled}");

    // Off, and more work happens that nothing journals.
    store.unenroll_project("leteo").unwrap();
    store
        .add_observation(observation("s1", "Saved while nobody replicated", "body"))
        .unwrap();
    assert_eq!(
        store.pending_sync_mutation_count("cloud").unwrap(),
        while_enrolled,
        "an unenrolled project must journal nothing"
    );

    // On again: the backfill is the whole truth, so what it supersedes goes.
    store.enroll_project("leteo").unwrap();
    let after = store.pending_sync_mutation_count("cloud").unwrap();
    let rows: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations WHERE entity = 'observation' AND acked_at IS NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        rows, 4,
        "one queued mutation per memory, not one per memory per enrolment"
    );
    assert!(after < while_enrolled + 4 + 4, "{after} is two copies");
}

/// A journal nobody can send is not a backlog.
///
/// On a real store this was 9,527 unacknowledged mutations and 15.2 MB — 29%
/// of a 51.7 MB database — for a cloud that was never configured: no
/// `cloud.json`, nothing enrolled, and 4,954 of the rows sessions queued again
/// on every memory saved. `mem_doctor` reported it as a pending queue, which
/// reads as work waiting to go somewhere.
///
/// They cannot go anywhere. Journalling is gated on enrolment so nothing new
/// joins them, and `enroll_project` deletes a project's unacknowledged
/// mutations and backfills every row it holds — so enrolling discards them too.
/// Whichever way a store goes, they are thrown away.
#[test]
fn the_journal_of_a_project_nobody_replicates_is_dropped_on_upgrade() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    {
        let mut store = Store::open(StoreConfig::new(path.clone())).unwrap();
        store.enroll_project("replicado").unwrap();
        store
            .connection
            .execute_batch(
                "INSERT INTO sync_mutations (target_key, entity, entity_key, op, payload, project)
                 VALUES ('cloud','observation','obs-huerfana','upsert','{}','olvidado'),
                        ('cloud','session','ses-huerfana','upsert','{}','olvidado'),
                        ('cloud','observation','obs-enrolada','upsert','{}','replicado'),
                        ('cloud','observation','obs-acusada','upsert','{}','olvidado');
                 UPDATE sync_mutations SET acked_at = datetime('now')
                  WHERE entity_key = 'obs-acusada';
                 PRAGMA user_version = 0;",
            )
            .unwrap();
    }

    let store = Store::open(StoreConfig::new(path)).unwrap();
    let queued = |key: &str| -> i64 {
        store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sync_mutations WHERE entity_key = ?1",
                [key],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(queued("obs-huerfana"), 0, "a project nobody replicates");
    assert_eq!(queued("ses-huerfana"), 0, "whatever the entity is");
    assert_eq!(
        queued("obs-enrolada"),
        1,
        "an enrolled project keeps its queue; this is the one that can still be sent"
    );
    assert_eq!(
        queued("obs-acusada"),
        1,
        "an acknowledged row is the record of what a peer already has, and the \
         retention window is what removes it"
    );
}

/// A pin is written down and not sent, and those are two different questions.
///
/// `#[serde(skip)]` on the field answered neither: it kept pinning out of the
/// wire — which is right, and what Engram settled on with a test of its own —
/// and out of `leteo export`, which is not. An export is this store written
/// down, the import statement has always had a column ready for the pin, and a
/// backup that quietly drops what somebody chose to keep in front is a lossy
/// backup.
///
/// Both halves are asserted here, because each alone invites undoing the
/// other: put the pin on the wire and one machine's shelf rearranges every
/// other machine's; take it out of the export and a restore loses it again.
#[test]
fn a_pin_survives_an_export_and_stays_off_the_wire() {
    let (temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let saved = store
        .add_observation(observation("s1", "Una memoria que se ancla", "Cuerpo."))
        .unwrap()
        .observation;
    store.pin_observation(saved.id, None).unwrap();
    // Edited *after* pinning, which is the only way a payload could carry the
    // pin: pinning itself queues nothing, so without this the wire half of
    // this test passes however the wire behaves — checked by letting the pin
    // through and watching it stay green.
    store
        .update_observation(
            saved.id,
            None,
            UpdateObservation {
                content: Some("Cuerpo cambiado después de anclarla.".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();

    // Nothing a peer receives says it is pinned.
    let payloads: Vec<String> = store
        .connection
        .prepare("SELECT payload FROM sync_mutations WHERE entity = 'observation'")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        !payloads.is_empty(),
        "the fixture enrols its project, so the save is journalled"
    );
    for payload in &payloads {
        assert!(
            !payload.contains("\"pinned\""),
            "pinning is where this store looks, not what the memory is: {payload}"
        );
    }

    // And the export carries it, into a store that had never heard of it.
    let exported = store.export_json(None).unwrap();
    assert!(
        exported.contains("\"pinned\""),
        "an export is this store written down"
    );

    let elsewhere = TempDir::new().unwrap();
    let mut restored = Store::open(StoreConfig::new(elsewhere.path().join("leteo.db"))).unwrap();
    restored.import_json(&exported).unwrap();
    let there = restored
        .search("ancla", SearchOptions::default())
        .unwrap()
        .into_iter()
        .find(|found| found.observation.title.contains("se ancla"))
        .expect("the memory arrived");
    assert!(
        there.observation.pinned,
        "and it arrived still pinned, which is what the import column was always for"
    );
    drop(temp);
}

/// Enrolling a project sends its judged graph, not only its memories.
///
/// The backfill queued sessions, observations and prompts — and not a single
/// relation. So a project enrolled after any of it had been curated arrived at
/// the peer as bare memories: every *this supersedes that* and every *not a
/// conflict* verdict stayed on the machine that made them. On the other side
/// the superseded decisions read as current, and the same pairs come back up
/// for judgement to be answered a second time.
///
/// The same omission an export had, and was fixed there, one pipe at a time.
#[test]
fn enrolling_a_project_queues_the_verdicts_it_already_holds() {
    let (_temp, mut store) = bare_store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let old = store
        .add_observation(observation("s1", "Decisión vieja", "El método antiguo."))
        .unwrap()
        .observation;
    let new = store
        .add_observation(observation("s1", "Decisión nueva", "El método nuevo."))
        .unwrap()
        .observation;
    let proposed = store
        .save_relation(crate::memory::model::SaveRelationParams {
            sync_id: "rel-antes-de-enrolar".to_owned(),
            source_id: new.sync_id.clone(),
            target_id: old.sync_id.clone(),
        })
        .unwrap();
    store
        .judge_relation(crate::memory::model::JudgeRelationParams {
            judgment_id: proposed.sync_id.clone(),
            relation: "supersedes".to_owned(),
            reason: Some("la nueva manda".to_owned()),
            superseding_id: Some(new.id),
            ..Default::default()
        })
        .unwrap();
    // Nothing is journalled for a project nobody replicates, so all of that is
    // waiting to be caught up rather than already queued.
    assert_eq!(queued_entities(&store), Vec::<String>::new());

    store.enroll_project("leteo").unwrap();

    let queued = queued_entities(&store);
    assert!(
        queued.contains(&"relation".to_owned()),
        "a verdict already made is part of what the project holds: {queued:?}"
    );
    // And last: a relation names two memories by sync_id, and a peer applies
    // mutations in the order they were queued.
    let first_relation = queued.iter().position(|entity| entity == "relation");
    let last_observation = queued.iter().rposition(|entity| entity == "observation");
    assert!(
        first_relation > last_observation,
        "a relation cannot arrive before the memories it names: {queued:?}"
    );
}

/// The entities of the journal, in the order they were queued.
fn queued_entities(store: &Store) -> Vec<String> {
    store
        .connection
        .prepare("SELECT entity FROM sync_mutations ORDER BY seq")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// A verdict that arrives before the memories it names is kept, not dropped.
///
/// A peer sends mutations in the order it queued them, but a store can join
/// mid-stream, and a relation names two memories by `sync_id`. Applied
/// eagerly it would fail; discarded it would be lost, and the pair would be
/// judged again on this side. So it waits in `sync_deferred_mutations` and is
/// replayed after every mutation that lands, which is the moment the second
/// memory could have arrived.
///
/// Only the listing of deferred rows was tested, against rows written by hand.
/// The cycle — deferred, replayed, cleared — was not.
#[test]
fn a_relation_that_arrives_first_waits_for_its_memories() {
    let (_temp, mut store) = bare_store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();

    let relation = SyncMutation {
        seq: 1,
        target_key: "cloud".to_owned(),
        entity: "relation".to_owned(),
        entity_key: "rel-adelantada".to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "sync_id": "rel-adelantada",
            "source_id": "obs-nueva",
            "target_id": "obs-vieja",
            "relation": "supersedes",
            "judgment_status": "judged",
            "created_at": "2026-01-01 00:00:00",
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: "2026-01-01 00:00:00".to_owned(),
        acked_at: None,
    };
    assert!(store.apply_pulled(&relation).unwrap());
    assert_eq!(
        store
            .count_relations(ListRelationsOptions::default())
            .unwrap(),
        0,
        "there is nothing to relate yet"
    );
    let waiting = store.get_deferred("rel-adelantada").unwrap();
    assert_eq!(
        waiting.apply_status, "deferred",
        "and it is kept, not dropped"
    );

    // The memories, one at a time: the first is not enough.
    let memory = |seq: i64, sync_id: &str, title: &str| SyncMutation {
        seq,
        target_key: "cloud".to_owned(),
        entity: "observation".to_owned(),
        entity_key: sync_id.to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "sync_id": sync_id,
            "session_id": "s1",
            "type": "decision",
            "title": title,
            "content": "Cuerpo.",
            "project": "leteo",
            "scope": "project",
            "created_at": "2026-01-01 00:00:00",
            "updated_at": "2026-01-01 00:00:00",
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: "2026-01-01 00:00:00".to_owned(),
        acked_at: None,
    };
    store
        .apply_pulled(&memory(2, "obs-vieja", "Decisión vieja"))
        .unwrap();
    assert_eq!(
        store
            .count_relations(ListRelationsOptions::default())
            .unwrap(),
        0,
        "one of the two is still missing"
    );

    store
        .apply_pulled(&memory(3, "obs-nueva", "Decisión nueva"))
        .unwrap();
    assert_eq!(
        store
            .count_relations(ListRelationsOptions::default())
            .unwrap(),
        1,
        "the verdict lands the moment both memories exist"
    );
    assert!(
        store.get_deferred("rel-adelantada").is_err(),
        "and it stops waiting, or it would be replayed on every sync for ever"
    );
}

/// Everything a memory is worth sending survives the trip out and back.
///
/// The two halves of replication are written apart: `enqueue_observation`
/// serialises an `Observation`, and `apply_observation_upsert_tx` reads a
/// `SyncObservationPayload`. Nothing holds their field names together, and the
/// payload is `#[serde(default)]` — so a field renamed on one side arrives as
/// a default on the other, with no error anywhere. Both structs would still
/// compile, both tests of each half would still pass, and memories would
/// quietly cross the wire with a piece missing.
///
/// So this drives the real serialisation and reads it back the way the far end
/// does. Two fields are expected not to survive and both are deliberate:
/// `pinned`, which says where *this* store looks rather than what the memory
/// is, and `review_after`, which no payload carries — a peer recomputes it
/// from the type, which is what `Store::reschedule_review` is for.
#[test]
fn everything_a_memory_carries_is_the_same_on_both_sides_of_the_wire() {
    let original = Observation {
        id: 7,
        sync_id: "obs-round-trip".to_owned(),
        session_id: "s1".to_owned(),
        kind: "bugfix".to_owned(),
        title: "The pool leaked".to_owned(),
        content: "it was never returned on the error path".to_owned(),
        tool_name: Some("Explore".to_owned()),
        project: Some("leteo".to_owned()),
        scope: "project".to_owned(),
        topic_key: Some("bug/pool-leak".to_owned()),
        revision_count: 3,
        duplicate_count: 2,
        last_seen_at: Some("2026-08-05 04:00:00".to_owned()),
        review_after: Some("2027-02-05 04:00:00".to_owned()),
        prompt_sync_id: Some("prompt-abc".to_owned()),
        directory: Some("C:/repo/leteo".to_owned()),
        pinned: true,
        created_at: "2026-08-01 10:00:00".to_owned(),
        updated_at: "2026-08-05 04:00:00".to_owned(),
        deleted_at: None,
    };
    let mut travelling = original.clone();
    // What `enqueue_observation` does before it writes the payload.
    travelling.pinned = false;

    let json = serde_json::to_string(&travelling).unwrap();
    let arrived: crate::store::wire::SyncObservationPayload = serde_json::from_str(&json).unwrap();

    assert_eq!(arrived.sync_id, original.sync_id);
    assert_eq!(arrived.session_id, original.session_id);
    assert_eq!(
        arrived.kind, original.kind,
        "the type is renamed on both sides"
    );
    assert_eq!(arrived.title, original.title);
    assert_eq!(arrived.content, original.content);
    assert_eq!(arrived.tool_name, original.tool_name);
    assert_eq!(arrived.project, original.project);
    assert_eq!(arrived.scope, original.scope);
    assert_eq!(arrived.topic_key, original.topic_key);
    assert_eq!(arrived.prompt_sync_id, original.prompt_sync_id);
    assert_eq!(arrived.directory, original.directory);
    assert_eq!(arrived.revision_count, original.revision_count);
    assert_eq!(arrived.duplicate_count, original.duplicate_count);
    assert_eq!(arrived.last_seen_at, original.last_seen_at);
    assert_eq!(arrived.created_at, original.created_at);
    assert_eq!(arrived.updated_at, original.updated_at);
    assert_eq!(arrived.deleted_at, original.deleted_at);
    assert!(!arrived.deleted, "a live memory does not arrive deleted");
    assert!(!arrived.hard_delete);

    // And the two that do not travel, named so that removing either from the
    // struct is a decision somebody makes rather than an accident.
    let sent: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert!(
        sent.get("pinned").is_none(),
        "pinning is where this store looks, not what the memory is"
    );
    assert!(
        sent.get("review_after").is_some(),
        "review_after is serialised by the model even though no payload reads \
         it - a peer recomputes it from the type, and if that ever changes this \
         is the line that has to change with it"
    );
}

/// The two ways in agree about what they store, given the same ugly input.
///
/// Three defects of exactly this shape turned up in one day: a replicated
/// prompt kept its `<private>` spans and ignored the length cap, a replicated
/// session kept whatever spelling of the project name it was sent, and a
/// replicated relation took any number as a confidence. Each was found by
/// reading one path and then the other, which is a method that works and does
/// not scale.
///
/// So this states the rule once and checks it: hand both paths the same
/// hostile input and the rows they leave have to match. It is deliberately
/// about the *rules* rather than the field names — the round trip above covers
/// those — because the rules are what drifted.
#[test]
fn a_replicated_write_and_a_typed_one_leave_the_same_row() {
    let (_temp, mut store) = store();
    let ugly_project = "  Leteo--Cloud  ";
    let ugly_content = "¿por qué? <private>ghp_secreto</private> y algo más después";

    store
        .create_session("typed", ugly_project, "C:/repo")
        .unwrap();
    store
        .add_prompt(AddPrompt {
            session_id: "typed".to_owned(),
            content: ugly_content.to_owned(),
            project: Some(ugly_project.to_owned()),
        })
        .unwrap();

    // Sent. Same words, same spelling, arriving from somewhere else.
    let session = SyncMutation {
        seq: 10,
        target_key: "cloud".to_owned(),
        entity: "session".to_owned(),
        entity_key: "sent".to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "id": "sent", "project": ugly_project, "directory": "C:/repo",
            "started_at": "2026-08-05 04:00:00",
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo-cloud".to_owned(),
        occurred_at: "2026-08-05 04:00:00".to_owned(),
        acked_at: None,
    };
    let prompt = SyncMutation {
        seq: 11,
        entity: "prompt".to_owned(),
        entity_key: "prompt-sent".to_owned(),
        payload: serde_json::json!({
            "sync_id": "prompt-sent", "session_id": "sent",
            "content": ugly_content, "project": ugly_project,
            "created_at": "2026-08-05 04:00:00",
        })
        .to_string(),
        ..session.clone()
    };
    for mutation in [&session, &prompt] {
        store.apply_pulled(mutation).unwrap();
    }

    let project_of_session = |id: &str| store.get_session(id).unwrap().project;
    assert_eq!(
        project_of_session("typed"),
        project_of_session("sent"),
        "a session's project is spelled one way in this store, whoever sent it"
    );

    let stored_prompt = |session_id: &str| -> (String, String) {
        store
            .connection
            .query_row(
                "SELECT content, project FROM prompts WHERE session_id = ?1",
                params![session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    };
    assert_eq!(
        stored_prompt("typed"),
        stored_prompt("sent"),
        "and a prompt is redacted and filed the same way, whoever sent it"
    );
}

/// A pulled prompt whose timestamp is a zone-less `T` is compared as the
/// instant it names, not as text.
///
/// `2026-11-24T22:05:00` sorts after `2026-11-24 22:06:00` as text on the same
/// day, because `T` is above the space every timestamp this store writes uses.
/// The tombstone check read that as a newer prompt and put back the prompt
/// somebody had deleted (#469).
#[test]
fn a_zone_less_timestamp_does_not_beat_its_tombstone() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .connection
        .execute(
            "INSERT INTO prompt_deletions (sync_id, deleted_at)
             VALUES ('pulled', '2026-11-24 22:06:00')",
            [],
        )
        .unwrap();

    let pulled = |seq: i64, created_at: &str| SyncMutation {
        seq,
        target_key: "cloud".to_owned(),
        entity: "prompt".to_owned(),
        entity_key: "pulled".to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "sync_id": "pulled",
            "session_id": "s1",
            "content": "la pregunta que se borro",
            "project": "leteo",
            "created_at": created_at,
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: "2026-11-24T22:05:00".to_owned(),
        acked_at: None,
    };
    let stored = |store: &Store| -> i64 {
        store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM prompts WHERE sync_id = 'pulled'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };

    assert!(
        store
            .apply_pulled(&pulled(1, "2026-11-24T22:05:00"))
            .unwrap()
    );
    assert_eq!(stored(&store), 0, "an older prompt stays deleted");

    assert!(
        store
            .apply_pulled(&pulled(2, "2026-11-24T22:07:00"))
            .unwrap()
    );
    assert_eq!(stored(&store), 1, "a newer one clears the tombstone");
}

/// What a peer receives is the memory, minus exactly what is meant to stay home.
///
/// The export guard compares the two memories whole because counting rows is
/// what let pinning disappear. This is that question asked of the other route:
/// the payload a peer actually receives, applied by the code that receives it,
/// compared against what was sent.
///
/// Both ends can lose a field for different reasons. The sending end serialises
/// the model, so a new field travels by itself; the receiving end writes an
/// `INSERT` with a hand-written list of column names, which is the same shape
/// as the import statement that dropped the pin.
#[test]
fn a_memory_crossing_the_wire_arrives_whole_except_what_stays_home() {
    let (_source_temp, mut source) = store();
    source.enroll_project("leteo").unwrap();
    source.create_session("s1", "leteo", "C:/repo").unwrap();
    source
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "la pregunta que motivo la memoria".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();
    let asked = source.recent_prompts(Some("leteo"), Some(1)).unwrap()[0]
        .sync_id
        .clone();

    let mut input = observation("s1", "Una decision", "el cuerpo de la decision");
    input.kind = "decision".to_owned();
    input.tool_name = Some("una-herramienta".to_owned());
    input.topic_key = Some("decision/replicada".to_owned());
    input.prompt_sync_id = Some(asked.clone());
    let origin = std::env::temp_dir()
        .join("where-it-was-written")
        .to_string_lossy()
        .into_owned();
    let saved = source
        .add_observation_from(input.clone(), Some(&origin))
        .unwrap()
        .observation;
    source.add_observation_from(input, Some(&origin)).unwrap();
    source.pin_observation(saved.id, None).unwrap();
    // Something for the session to lose on the way, or comparing two empty
    // summaries proves nothing.
    source
        .end_session("s1", Some("lo que hizo esta sesion"))
        .unwrap();
    let sent = source.get_observation(saved.id).unwrap();
    assert!(
        sent.pinned,
        "the fixture has to pin it or nothing is proven"
    );
    assert_eq!(sent.prompt_sync_id.as_deref(), Some(asked.as_str()));
    assert_eq!(sent.directory.as_deref(), Some(origin.as_str()));
    assert!(sent.revision_count > 1, "{sent:?}");

    // And a judged relation, the fourth entity that crosses and the fourth
    // hand-written column list at the far end.
    let other = source
        .add_observation(observation("s1", "Otra decision", "que la primera supera"))
        .unwrap()
        .observation;
    let judged = source
        .judge_by_semantic(crate::memory::model::JudgeBySemanticParams {
            source_id: saved.sync_id.clone(),
            target_id: other.sync_id.clone(),
            relation: "supersedes".to_owned(),
            confidence: Some(0.9),
            reasoning: Some("porque la primera la deja atras".to_owned()),
            ..Default::default()
        })
        .unwrap();

    // The payloads the store actually queued, applied by the code that applies
    // them — sessions first, because a memory references one.
    let queued = source
        .list_pending_sync_mutations("cloud", &["*".to_owned()], 100)
        .unwrap();
    let (_destination_temp, mut destination) = store();
    let mut applied = 0;
    for mutation in &queued {
        if destination.apply_pulled(mutation).unwrap_or(false) {
            applied += 1;
        }
    }
    assert!(
        applied >= 3,
        "only {applied} of {} mutations applied",
        queued.len()
    );

    let arrived = destination
        .search("decision", SearchOptions::default())
        .unwrap()
        .into_iter()
        .map(|result| result.observation)
        .find(|observation| observation.sync_id == sent.sync_id)
        .expect("the memory did not cross");

    // Pinning is where this store looks, not what the memory is, so it stays
    // home on purpose — see `enqueue_observation`.
    assert!(
        !arrived.pinned,
        "a pin should not rearrange another machine"
    );
    // Everything else is the memory and has to arrive.
    assert_eq!(
        crate::memory::model::Observation {
            id: 0,
            pinned: false,
            ..sent.clone()
        },
        crate::memory::model::Observation {
            id: 0,
            pinned: false,
            ..arrived
        },
        "a field went missing between one store and the next"
    );

    // The session and the prompt crossed in the same batch and have their own
    // hand-written column lists at the far end, so they are compared too. A
    // memory that arrives whole into a session that lost its summary is still
    // a lossy replication.
    let session_here = source.get_session("s1").unwrap();
    let session_there = destination.get_session("s1").unwrap();
    assert_eq!(
        session_here, session_there,
        "the session did not cross whole"
    );
    assert!(
        session_here.summary.is_some() || session_here.ended_at.is_some(),
        "the fixture has to give the session something to lose: {session_here:?}"
    );

    let prompt_here = source.recent_prompts(Some("leteo"), Some(1)).unwrap();
    let prompt_there = destination.recent_prompts(Some("leteo"), Some(1)).unwrap();
    assert_eq!(prompt_here.len(), 1, "the fixture saved one prompt");
    assert_eq!(
        crate::memory::model::Prompt {
            id: 0,
            ..prompt_here[0].clone()
        },
        crate::memory::model::Prompt {
            id: 0,
            ..prompt_there
                .first()
                .cloned()
                .expect("the prompt did not cross")
        },
        "the prompt did not cross whole"
    );

    let judged = judged.expect("a verdict files a relation");
    let relation_here = source.get_relation(&judged).unwrap();
    let relation_there = destination.get_relation(&judged).unwrap();
    assert_eq!(
        crate::memory::model::Relation {
            id: 0,
            ..relation_here.clone()
        },
        crate::memory::model::Relation {
            id: 0,
            ..relation_there
        },
        "the relation did not cross whole"
    );
    assert_eq!(relation_here.relation, "supersedes");
    assert!(relation_here.confidence.is_some(), "{relation_here:?}");
    assert!(relation_here.reason.is_some(), "{relation_here:?}");
}

/// A decision is due six months after it was decided, on every machine.
///
/// The review clock was counted from `now()`, which is the same thing as the
/// memory's own date for a local save and a different thing entirely for one
/// arriving over the wire — the path the function that sets it was written for.
/// The payload carries no `review_after`, so the receiving store started the
/// window again from the moment it heard about the memory.
///
/// Found by a guard comparing two stores, where the two dates differed by one
/// second and would have gone on differing by one second only for as long as
/// both ran inside the same one.
#[test]
fn a_review_clock_is_counted_from_the_memory_rather_than_from_the_hearing() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let mut input = observation("s1", "Una decision antigua", "tomada hace mucho");
    input.kind = "decision".to_owned();
    let saved = store.add_observation(input).unwrap().observation;

    // Backdated by five months, as a memory replicated late would be, and the
    // clock recomputed the way the wire recomputes it.
    store
        .connection()
        .execute(
            "UPDATE observations SET created_at = datetime('now', '-5 months'), review_after = NULL
             WHERE id = ?1",
            rusqlite::params![saved.id],
        )
        .unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    crate::store::observations::reschedule_review(&tx, saved.id, "decision", None).unwrap();
    tx.commit().unwrap();

    let due: String = store
        .connection()
        .query_row(
            "SELECT review_after FROM observations WHERE id = ?1",
            rusqlite::params![saved.id],
            |row| row.get(0),
        )
        .unwrap();
    let due = crate::timestamp::parse(&due).expect("a decision carries a clock");
    let now = chrono::Utc::now().naive_utc();
    let months = (due - now).num_days() / 30;
    assert!(
        (0..=2).contains(&months),
        "a decision five months old is due in about one month, not {months}: {due}"
    );
}

#[test]
fn a_waiting_queue_says_since_when_and_not_only_how_many() {
    // `cloud status` answered with a count, and a count cannot tell a busy peer
    // from a dead one. The queue drains on nothing but an acknowledgement — the
    // prune deletes rows that were acked and have aged out — so an unreachable
    // peer keeps every row it ever took, and "pending: 100" reads the same on
    // the first morning and in the third month.
    let (_temp, mut store) = store();
    store.enroll_project("leteo").unwrap();

    // Before any write at all: enrolling names a project, it does not enqueue
    // anything, so there is no date because there is no queue.
    assert_eq!(
        store
            .oldest_pending_mutation(crate::cloud::CLOUD_SYNC_TARGET)
            .unwrap(),
        None,
        "nothing waiting is not a date"
    );

    // A session is itself a replicated write, which is why this comes after.
    store.create_session("s1", "leteo", "C:/repo").unwrap();

    for index in 0..3 {
        store
            .add_observation(observation(
                "s1",
                &format!("Memory {index}"),
                "a body worth replicating",
            ))
            .unwrap();
    }
    let pending = store
        .pending_sync_mutation_count(crate::cloud::CLOUD_SYNC_TARGET)
        .unwrap();
    assert!(pending >= 3, "three writes are three mutations: {pending}");

    // Backdated by hand, because the answer has to be the *oldest* one rather
    // than whichever row is convenient to read. Two months apart, so a query
    // that returned the newest, or the first inserted, or any single row, gives
    // a different answer from this one.
    store
        .connection()
        .execute(
            "UPDATE sync_mutations SET occurred_at = datetime('now', '-60 days')
             WHERE seq = (SELECT MIN(seq) FROM sync_mutations WHERE acked_at IS NULL)",
            [],
        )
        .unwrap();
    store
        .connection()
        .execute(
            "UPDATE sync_mutations SET occurred_at = datetime('now', '-1 day')
             WHERE seq = (SELECT MAX(seq) FROM sync_mutations WHERE acked_at IS NULL)",
            [],
        )
        .unwrap();
    let since = store
        .oldest_pending_mutation(crate::cloud::CLOUD_SYNC_TARGET)
        .unwrap()
        .expect("something is waiting, so there is a date");
    let sixty_days_ago =
        crate::timestamp::format(chrono::Utc::now().naive_utc() - chrono::Duration::days(60));
    assert_eq!(
        since[..10],
        sixty_days_ago[..10],
        "the age of the queue is its oldest row, not its newest: {since}"
    );

    // And an acknowledged row stops counting, which is the only way this
    // number ever goes down.
    store
        .connection()
        .execute(
            "UPDATE sync_mutations SET acked_at = datetime('now')
             WHERE occurred_at < datetime('now', '-30 days')",
            [],
        )
        .unwrap();
    let since = store
        .oldest_pending_mutation(crate::cloud::CLOUD_SYNC_TARGET)
        .unwrap()
        .expect("two are still waiting");
    assert_ne!(
        since[..10],
        sixty_days_ago[..10],
        "an acked row is not a waiting one"
    );
}

/// A reread somebody did is not undone by the next thing a peer sends.
///
/// The clock is derived and never travels: no payload carries `review_after`,
/// and the receiving store works it out from the memory's own date and type,
/// which is what makes both machines agree that a decision made in January is
/// due in July. `mark_reviewed` is the one act that moves it away from that
/// derivation — "I read this today, ask me in six months" — and it is local,
/// because there is nothing on the wire to carry it.
///
/// Local is fine. Local *and undone* is not, and that is the difference between
/// this and a pin: a pin survives because nothing overwrites it, while a clock
/// is recomputed on every arrival. Without the one condition that holds this,
/// an old decision somebody reread would fall due again the moment any peer
/// touched that memory, and again the time after that.
///
/// The suite had nothing on it: removing that condition broke no test.
#[test]
fn an_arriving_memory_does_not_undo_a_reread() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let mut input = observation("s1", "Una decision antigua", "tomada hace mucho tiempo");
    input.kind = "decision".to_owned();
    let saved = store.add_observation(input).unwrap().observation;

    // Old enough that the derived clock is in the past: this is the memory the
    // queue would keep offering.
    store
        .connection()
        .execute(
            "UPDATE observations SET created_at = datetime('now', '-13 months') WHERE id = ?1",
            rusqlite::params![saved.id],
        )
        .unwrap();
    // Read back, because the arriving payload carries `created_at` and a stale
    // copy of it would put the memory's date back to today — which makes the
    // recomputation land on almost the same answer and the assertion below
    // prove nothing. It did: with the original date in the payload, removing
    // the protection this guards changed the clock by under a second.
    let created_at = store.get_observation(saved.id).unwrap().created_at;
    store.mark_reviewed(saved.id, None).unwrap();
    let after_reading = store
        .get_observation(saved.id)
        .unwrap()
        .review_after
        .expect("a decision reread today is due again later");
    assert_eq!(
        store.count_review_due(Some("leteo")).unwrap(),
        0,
        "nothing is due, because it was just read"
    );

    let arriving = |kind: &str, seq: i64, updated_at: &str| SyncMutation {
        seq,
        target_key: "cloud".to_owned(),
        entity: "observation".to_owned(),
        entity_key: saved.sync_id.clone(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "id": saved.id,
            "sync_id": saved.sync_id,
            "session_id": "s1",
            "type": kind,
            "title": "Una decision antigua",
            "content": "tomada hace mucho tiempo, y editada en el otro lado",
            "project": "leteo",
            "scope": "project",
            "created_at": created_at,
            "updated_at": updated_at,
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: updated_at.to_owned(),
        acked_at: None,
    };

    assert!(
        store
            .apply_pulled(&arriving("decision", 1, "2027-01-01 00:00:00"))
            .unwrap()
    );
    let stored = store.get_observation(saved.id).unwrap();
    assert!(
        stored.content.contains("editada en el otro lado"),
        "the edit landed, so this is about what came with it"
    );
    assert_eq!(
        stored.review_after.as_deref(),
        Some(after_reading.as_str()),
        "an arriving edit must not wind back a clock somebody moved"
    );
    assert_eq!(
        store.count_review_due(Some("leteo")).unwrap(),
        0,
        "and the queue does not offer it again"
    );

    // The positive control, without which "never recompute" would pass: a type
    // that changes on the other side is a different window, and that one is
    // worked out afresh.
    assert!(
        store
            .apply_pulled(&arriving("policy", 2, "2027-01-02 00:00:00"))
            .unwrap()
    );
    let after_kind_change = store
        .get_observation(saved.id)
        .unwrap()
        .review_after
        .expect("a policy has a window too");
    assert_ne!(
        after_kind_change, after_reading,
        "a different type is a different window, and is recomputed"
    );
}

/// A memory that leaves a replicated project tells the peer it is gone.
///
/// The queue writes under the project a row is in *now*, and drops anything
/// whose project nobody replicates — so moving a memory out of an enrolled
/// project into an unenrolled one queued nothing at all, and the peer went on
/// holding it under the old name, with the old body, for ever. Nothing said so.
///
/// That is the silence `merge_projects` was fixed for, and it needs a different
/// answer here. There the canonical project takes over the source's enrolment,
/// because the memories are the same set under a new name; here enrolling the
/// destination would start replicating a project nobody asked to replicate. So
/// what travels is the only thing true from where the peer stands: it is gone
/// from the project you are watching.
#[test]
fn a_memory_that_leaves_a_replicated_project_is_deleted_at_the_peer() {
    let (_temp, mut store) = super::store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store.create_session("s2", "otro", "C:/repo").unwrap();
    store
        .connection()
        .execute(
            "INSERT OR IGNORE INTO sync_enrolled_projects (project) VALUES ('leteo')",
            [],
        )
        .unwrap();
    let saved = store
        .add_observation(crate::memory::model::AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: "Una memoria replicada que se muda".to_owned(),
            content: "Un cuerpo cualquiera.".to_owned(),
            tool_name: None,
            project: Some("leteo".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap()
        .observation;
    let cola = |store: &Store| -> Vec<(String, String)> {
        store
            .connection()
            .prepare(
                "SELECT op, project FROM sync_mutations
                  WHERE entity = 'observation' ORDER BY seq",
            )
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_eq!(
        cola(&store),
        vec![("upsert".to_owned(), "leteo".to_owned())],
        "guardada en un proyecto inscrito, viaja"
    );

    // Out, into a project nobody replicates: the peer has to be told.
    store
        .update_observation(
            saved.id,
            None,
            crate::memory::model::UpdateObservation {
                project: Some("otro".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        cola(&store).last().cloned(),
        Some(("delete".to_owned(), "leteo".to_owned())),
        "se le dice al peer que ya no está donde miraba: {:?}",
        cola(&store)
    );

    let antes = cola(&store).len();
    store
        .update_observation(
            saved.id,
            None,
            crate::memory::model::UpdateObservation {
                title: Some("Editada estando fuera".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cola(&store).len(), antes, "fuera no se replica nada");

    store
        .connection()
        .execute(
            "INSERT OR IGNORE INTO sync_enrolled_projects (project) VALUES ('otro')",
            [],
        )
        .unwrap();
    store
        .update_observation(
            saved.id,
            None,
            crate::memory::model::UpdateObservation {
                project: Some("leteo".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
    let ultima = cola(&store).last().cloned();
    assert_eq!(
        ultima,
        Some(("upsert".to_owned(), "leteo".to_owned())),
        "entre inscritos viaja la fila, no una lápida: {:?}",
        cola(&store)
    );
}

/// And the peer can apply what it is sent, which the queue's shape does not say.
///
/// The guard above asserts what goes into the journal. A payload built by hand
/// beside the one the deletion path builds is exactly the kind that passes that
/// assertion and then fails at the far end, where a missing field defers the
/// mutation for ever and the memory the peer was told to drop stays.
///
/// So both mutations are carried across to a second store and applied by the
/// code that applies them: the upsert puts the memory there, and the tombstone
/// takes it away.
#[test]
fn the_tombstone_a_move_queues_is_one_a_peer_can_apply() {
    let (_origen_temp, mut origen) = super::store();
    origen.create_session("s1", "leteo", "C:/repo").unwrap();
    origen.create_session("s2", "otro", "C:/repo").unwrap();
    origen
        .connection()
        .execute(
            "INSERT OR IGNORE INTO sync_enrolled_projects (project) VALUES ('leteo')",
            [],
        )
        .unwrap();
    let saved = origen
        .add_observation(observation(
            "s1",
            "Una memoria que se muda de proyecto",
            "un cuerpo cualquiera",
        ))
        .unwrap()
        .observation;
    origen
        .update_observation(
            saved.id,
            None,
            crate::memory::model::UpdateObservation {
                project: Some("otro".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();

    let mutaciones: Vec<crate::memory::model::SyncMutation> = origen
        .connection()
        .prepare(
            "SELECT seq, target_key, entity, entity_key, op, payload, source,
                    ifnull(project, '') AS project, occurred_at, acked_at
               FROM sync_mutations WHERE entity = 'observation' ORDER BY seq",
        )
        .unwrap()
        .query_map([], crate::store::rows::map_sync_mutation)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        mutaciones.iter().map(|m| m.op.as_str()).collect::<Vec<_>>(),
        vec!["upsert", "delete"],
        "el upsert y la lápida, en ese orden"
    );

    let (_destino_temp, mut destino) = super::store();
    destino.create_session("s1", "leteo", "C:/repo").unwrap();
    let vivas = |store: &Store| -> i64 {
        store
            .connection()
            .query_row(
                "SELECT COUNT(*) FROM observations WHERE deleted_at IS NULL",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert!(
        destino.apply_pulled(&mutaciones[0]).unwrap(),
        "el peer acepta el upsert"
    );
    assert_eq!(vivas(&destino), 1, "y la memoria está allí");
    assert!(
        destino.apply_pulled(&mutaciones[1]).unwrap(),
        "y acepta la lápida en vez de diferirla"
    );
    assert_eq!(
        vivas(&destino),
        0,
        "which is what takes it out of where it was looking"
    );
}

/// A pull returns this machine's own pushes, so the tombstone a move queues
/// comes back to the machine that only meant to move the memory.
///
/// The tombstone says "gone from `leteo`". Applied by `sync_id` alone, it took
/// the row out of `otro` as well, where the memory had just been put on
/// purpose, and the only machine that lost it was the one that moved it.
#[test]
fn a_tombstone_that_returns_to_its_origin_does_not_delete_the_moved_memory() {
    let (_temp, mut store) = super::store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store.create_session("s2", "otro", "C:/repo").unwrap();
    let saved = store
        .add_observation(observation("s1", "A memory that moves out", "a body"))
        .unwrap()
        .observation;
    store
        .update_observation(
            saved.id,
            None,
            crate::memory::model::UpdateObservation {
                project: Some("otro".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();

    let queued: Vec<crate::memory::model::SyncMutation> = store
        .connection()
        .prepare(
            "SELECT seq, target_key, entity, entity_key, op, payload, source,
                    ifnull(project, '') AS project, occurred_at, acked_at
               FROM sync_mutations WHERE entity = 'observation' AND op = 'delete'
              ORDER BY seq",
        )
        .unwrap()
        .query_map([], crate::store::rows::map_sync_mutation)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(queued.len(), 1, "the move queued its tombstone");

    assert!(store.apply_pulled(&queued[0]).unwrap());
    let kept = store.get_observation(saved.id).unwrap();
    assert!(
        kept.deleted_at.is_none(),
        "a delete filed under leteo reached a memory that lives in otro"
    );
    assert_eq!(kept.project.as_deref(), Some("otro"));

    // The same tombstone at a peer that still holds the memory where it was
    // filed is the case it exists for.
    let (_peer_temp, mut peer) = super::store();
    peer.create_session("s1", "leteo", "C:/repo").unwrap();
    let held = peer
        .add_observation(observation("s1", "A memory that moves out", "a body"))
        .unwrap()
        .observation;
    let mut tombstone = queued[0].clone();
    tombstone.entity_key = held.sync_id.clone();
    tombstone.payload = tombstone.payload.replace(&saved.sync_id, &held.sync_id);
    assert!(peer.apply_pulled(&tombstone).unwrap());
    assert!(
        peer.get_observation(held.id).unwrap().deleted_at.is_some(),
        "a delete for a row still in the project it was filed under is applied"
    );
}

/// A delete that names no project is "gone from the memories filed under none",
/// which is the comparison every other delete makes, so it takes out a memory
/// that has no project and leaves one that has.
#[test]
fn a_delete_that_names_no_project_applies_only_to_a_memory_filed_under_none() {
    let (_temp, mut store) = super::store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let filed = store
        .add_observation(observation("s1", "Filed under a project", "a body"))
        .unwrap()
        .observation;
    let unfiled = store
        .add_observation(observation("s1", "Filed under none", "another body"))
        .unwrap()
        .observation;
    store
        .connection()
        .execute(
            "UPDATE observations SET project = NULL WHERE id = ?1",
            [unfiled.id],
        )
        .unwrap();
    let delete = |seq: i64, sync_id: &str| crate::memory::model::SyncMutation {
        seq,
        target_key: "cloud".to_owned(),
        entity: "observation".to_owned(),
        entity_key: sync_id.to_owned(),
        op: crate::sync::OP_DELETE.to_owned(),
        payload: serde_json::json!({
            "sync_id": sync_id,
            "deleted": true,
            "deleted_at": "2026-01-01 00:00:00",
        })
        .to_string(),
        source: "cloud".to_owned(),
        project: String::new(),
        occurred_at: "2026-01-01 00:00:00".to_owned(),
        acked_at: None,
    };

    store.apply_pulled(&delete(1, &filed.sync_id)).unwrap();
    store.apply_pulled(&delete(2, &unfiled.sync_id)).unwrap();

    assert!(
        store
            .get_observation(filed.id)
            .unwrap()
            .deleted_at
            .is_none(),
        "a delete naming no project reached a memory filed under one"
    );
    assert!(
        store
            .get_observation(unfiled.id)
            .unwrap()
            .deleted_at
            .is_some(),
        "a delete naming no project did not reach a memory filed under none"
    );
}

/// The journal's own vocabulary: what is asked for, what is enrolled, and what
/// a queued mutation infers.
///
/// Thirteen functions in `wire.rs` had no test naming any of them. They are
/// reached through the paths above, which is why nothing was obviously broken —
/// and it is also why a change to one of them shows up as a failure somewhere
/// else, in a test about something quite different, with the journal's own
/// rules never stated anywhere.
#[test]
fn the_journal_says_which_project_a_mutation_belongs_to() {
    // Nothing enrolled, because half of what this says is what enrolment
    // changes. `store()` enrols `leteo` for the tests that are about something
    // else.
    let (_temp, mut store) = bare_store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();

    // A target key is a name, and a blank one is a caller mistake rather than a
    // default.
    assert_eq!(
        crate::store::wire::require_sync_target("  peer-a  ").unwrap(),
        "peer-a"
    );
    let refusal =
        crate::store::wire::require_sync_target("   ").expect_err("a blank target is not a target");
    assert!(refusal.to_string().contains("required"), "{refusal}");

    let tx = store.connection().unchecked_transaction().unwrap();
    // Nothing is enrolled yet, and an empty project answers `true` so a write
    // with no project at all is never silently dropped from the journal.
    assert!(!crate::store::wire::is_enrolled_tx(&tx, "leteo").unwrap());
    assert!(crate::store::wire::is_enrolled_tx(&tx, "").unwrap());

    // And a mutation for a project nobody replicates is not queued. Enrolling
    // one queues what it already holds, so this loses no history.
    crate::store::wire::enqueue_mutation(
        &tx,
        "session",
        "s1",
        crate::sync::OP_UPSERT,
        &serde_json::json!({ "id": "s1", "project": "leteo" }),
        "leteo",
    )
    .unwrap();
    let queued: i64 = tx
        .query_row("SELECT COUNT(*) FROM sync_mutations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        queued, 0,
        "nothing is journalled for a project nobody syncs"
    );

    tx.execute(
        "INSERT INTO sync_enrolled_projects (project) VALUES ('leteo')",
        [],
    )
    .unwrap();
    assert!(crate::store::wire::is_enrolled_tx(&tx, "leteo").unwrap());

    // The project comes from the payload when the caller does not name one …
    crate::store::wire::enqueue_mutation(
        &tx,
        "session",
        "from-payload",
        crate::sync::OP_UPSERT,
        &serde_json::json!({ "id": "from-payload", "project": "Leteo" }),
        "",
    )
    .unwrap();
    // … and from the session when the payload has none either.
    crate::store::wire::enqueue_mutation(
        &tx,
        "prompt",
        "from-session",
        crate::sync::OP_UPSERT,
        &serde_json::json!({ "sync_id": "from-session", "session_id": "s1" }),
        "",
    )
    .unwrap();
    let projects: Vec<String> = tx
        .prepare("SELECT project FROM sync_mutations ORDER BY seq")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        projects,
        vec!["leteo".to_owned(), "leteo".to_owned()],
        "a mutation with no project of its own takes the one its payload or its session names"
    );
    tx.commit().unwrap();
}

/// Enrolling a project queues its sessions before anything that references
/// them.
///
/// The order is the whole correctness of the backfill: a peer applies mutations
/// in sequence, and both observations and prompts carry a foreign key to
/// `sessions`. Queued the other way round, the first memory a peer tries to
/// apply fails with `FOREIGN KEY constraint failed` — and so does every one
/// after it, on every retry, for ever.
#[test]
fn a_backfill_queues_a_session_before_what_points_at_it() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Something worth keeping", "a body"))
        .unwrap();
    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "a question worth keeping".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();

    let tx = store.connection().unchecked_transaction().unwrap();
    crate::store::wire::backfill_project_tx(&tx, "leteo").unwrap();
    let order: Vec<String> = tx
        .prepare("SELECT entity FROM sync_mutations ORDER BY seq")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    tx.commit().unwrap();

    assert_eq!(
        order.first().map(String::as_str),
        Some("session"),
        "{order:?}"
    );
    let session_at = order.iter().position(|entity| entity == "session").unwrap();
    for entity in ["observation", "prompt"] {
        let at = order
            .iter()
            .position(|queued| queued == entity)
            .unwrap_or_else(|| panic!("the backfill queued no {entity}: {order:?}"));
        assert!(
            at > session_at,
            "{entity} is queued before the session it points at: {order:?}"
        );
    }
}

#[test]
fn a_backfill_queues_only_a_relation_somebody_judged() {
    // `find_candidates` files a pair as `pending` so an agent can rule on it,
    // and the live path journals a relation only where a verdict is recorded.
    // The backfill selected everything but `orphaned`, so enrolling a store
    // that held any unjudged pair queued a payload the server refuses for want
    // of `marked_by_actor` and `marked_by_kind`; a refused mutation heads every
    // batch and push precedes pull, so that peer stopped replicating.
    let (_temp, mut store) = bare_store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let source = store
        .add_observation(observation(
            "s1",
            "JWT auth session architecture",
            "first auth decision",
        ))
        .unwrap()
        .observation;
    let target = store
        .add_observation(observation(
            "s1",
            "JWT auth token architecture",
            "second auth decision",
        ))
        .unwrap()
        .observation;
    let candidates = store
        .find_candidates(
            target.id,
            CandidateOptions {
                limit: Some(1),
                bm25_floor: Some(0.0),
                ..CandidateOptions::default()
            },
        )
        .unwrap();
    assert!(
        !candidates.is_empty(),
        "the pair under test was never proposed"
    );
    let pending = candidates[0].judgment_id.clone();

    let relation_mutations = |store: &Store| -> i64 {
        store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM sync_mutations WHERE entity = 'relation'",
                [],
                |row| row.get(0),
            )
            .unwrap()
    };

    store.enroll_project("leteo").unwrap();
    assert_eq!(
        relation_mutations(&store),
        0,
        "a candidate pair is local-only, so enrolling it queues nothing"
    );

    store
        .judge_relation(JudgeRelationParams {
            judgment_id: pending,
            relation: RELATION_RELATED.to_owned(),
            marked_by_actor: "agent".to_owned(),
            marked_by_kind: "agent".to_owned(),
            ..JudgeRelationParams::default()
        })
        .unwrap();
    assert_eq!(
        relation_mutations(&store),
        1,
        "the same pair, once judged, is what the journal carries"
    );

    // And the journal reads the same list, so a future caller that reaches it
    // with a candidate cannot reintroduce the payload the backfill used to
    // queue.
    let candidate = store
        .save_relation(SaveRelationParams {
            sync_id: normalize::sync_id("rel"),
            source_id: source.sync_id.clone(),
            target_id: target.sync_id.clone(),
        })
        .unwrap();
    let tx = store.connection().unchecked_transaction().unwrap();
    crate::store::wire::enqueue_relation_if_enrolled(&tx, &candidate, "leteo", "leteo").unwrap();
    tx.commit().unwrap();
    assert_eq!(
        relation_mutations(&store),
        1,
        "a candidate stays local even when something asks the journal for it"
    );
}

/// A deletion is queued as a deletion, and an acknowledged mutation is only
/// pruned once it is old.
#[test]
fn deletions_are_journalled_and_acknowledged_mutations_age_out() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let saved = store
        .add_observation(observation("s1", "Something worth keeping", "a body"))
        .unwrap()
        .observation;
    let tx = store.connection().unchecked_transaction().unwrap();
    crate::store::wire::enqueue_observation(&tx, &saved).unwrap();
    let prompt = Prompt {
        sync_id: "prompt-gone".to_owned(),
        session_id: "s1".to_owned(),
        project: "leteo".to_owned(),
        content: "a question that was withdrawn".to_owned(),
        id: 0,
        created_at: "2026-01-01 00:00:00".to_owned(),
    };
    crate::store::wire::enqueue_prompt_delete_tx(&tx, &prompt).unwrap();
    crate::store::wire::enqueue_session_delete_tx(&tx, "s1", "leteo").unwrap();
    // The last three, because the session and the memory above queued their own
    // on the way in — which is the ordinary case and not what this is about.
    let queued: Vec<(String, String)> = tx
        .prepare("SELECT entity, op FROM sync_mutations ORDER BY seq DESC LIMIT 3")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .map(|mut rows| {
            rows.reverse();
            rows
        })
        .unwrap();
    assert_eq!(
        queued,
        vec![
            ("observation".to_owned(), crate::sync::OP_UPSERT.to_owned()),
            ("prompt".to_owned(), crate::sync::OP_DELETE.to_owned()),
            ("session".to_owned(), crate::sync::OP_DELETE.to_owned()),
        ]
    );

    // A target has to exist before a mutation can be addressed to it:
    // `sync_mutations.target_key` references `sync_state`.
    tx.execute("INSERT INTO sync_state (target_key) VALUES ('peer-a')", [])
        .unwrap();

    // Acknowledged long ago, acknowledged just now, and never acknowledged.
    tx.execute(
        "UPDATE sync_mutations SET target_key = 'peer-a',
             acked_at = datetime('now', '-90 days') WHERE entity = 'observation'",
        [],
    )
    .unwrap();
    tx.execute(
        "UPDATE sync_mutations SET target_key = 'peer-a', acked_at = datetime('now')
         WHERE entity = 'prompt'",
        [],
    )
    .unwrap();
    tx.execute(
        "UPDATE sync_mutations SET target_key = 'peer-a' WHERE entity = 'session'",
        [],
    )
    .unwrap();
    let pruned = crate::store::wire::prune_acked_mutations_tx(&tx, "peer-a").unwrap();
    assert_eq!(
        pruned, 2,
        "only what a peer has had for long enough goes, and the two observations above were \
         acknowledged together"
    );
    let left: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations WHERE acked_at IS NOT NULL",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(left, 1, "the one acknowledged a moment ago is still here");
    tx.commit().unwrap();
}

/// A relation is journalled against the project that owns its ends, and one
/// whose ends had not arrived is replayed when they have.
#[test]
fn a_relation_waits_for_both_ends_and_is_replayed_when_they_arrive() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let source = store
        .add_observation(observation("s1", "The newer way", "a body"))
        .unwrap()
        .observation;
    let target = store
        .add_observation(observation("s1", "The older way", "a body"))
        .unwrap()
        .observation;
    let tx = store.connection().unchecked_transaction().unwrap();
    let relation = Relation {
        id: 0,
        sync_id: normalize::sync_id("rel"),
        source_id: source.sync_id.clone(),
        target_id: target.sync_id.clone(),
        relation: RELATION_SUPERSEDES.to_owned(),
        reason: None,
        evidence: None,
        confidence: None,
        judgment_status: "judged".to_owned(),
        marked_by_actor: None,
        marked_by_kind: None,
        marked_by_model: None,
        session_id: None,
        created_at: "2026-01-01 00:00:00".to_owned(),
        updated_at: "2026-01-01 00:00:00".to_owned(),
    };
    // The source's project decides, and an empty one falls back to the target's
    // — a relation belongs to the memories it is about, not to whoever judged.
    crate::store::wire::enqueue_relation_if_enrolled(&tx, &relation, "", "leteo").unwrap();
    let queued: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations WHERE entity = 'relation'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        queued, 1,
        "the target's project stands in for a blank source"
    );

    // A relation whose ends are not here yet is deferred rather than lost, and
    // an attempt against it is recorded with what went wrong.
    let deferred = normalize::sync_id("rel");
    let payload = serde_json::json!({
        "sync_id": deferred,
        "source_id": source.sync_id,
        "target_id": target.sync_id,
        "relation": RELATION_SUPERSEDES,
        "judgment_status": "judged",
    })
    .to_string();
    tx.execute(
        "INSERT INTO sync_deferred_mutations
             (sync_id, entity, payload, apply_status, retry_count, first_seen_at)
         VALUES (?1, 'relation', ?2, 'deferred', 0, datetime('now'))",
        rusqlite::params![deferred, payload],
    )
    .unwrap();
    crate::store::wire::record_deferred_attempt_tx(&tx, &deferred, 2, false, "both ends missing")
        .unwrap();
    let (status, retries, error): (String, i64, String) = tx
        .query_row(
            "SELECT apply_status, retry_count, last_error FROM sync_deferred_mutations
             WHERE sync_id = ?1",
            [&deferred],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!((status.as_str(), retries), ("deferred", 2));
    assert_eq!(error, "both ends missing");
    // And one that has run out of tries is retired rather than retried for ever.
    crate::store::wire::record_deferred_attempt_tx(&tx, &deferred, 9, true, "gave up").unwrap();
    let status: String = tx
        .query_row(
            "SELECT apply_status FROM sync_deferred_mutations WHERE sync_id = ?1",
            [&deferred],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(status, "dead");

    // Both ends are here, so a replay of what is still deferred applies it.
    tx.execute(
        "UPDATE sync_deferred_mutations SET apply_status = 'deferred' WHERE sync_id = ?1",
        [&deferred],
    )
    .unwrap();
    crate::store::wire::replay_deferred_relations_tx(&tx, 50_000).unwrap();
    let applied: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM memory_relations WHERE sync_id = ?1",
            [&deferred],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(applied, 1, "the relation is stored once its ends exist");
    tx.commit().unwrap();
}

/// What a peer sent is applied by the same door, whatever it is about.
#[test]
fn what_a_peer_sent_is_applied_by_entity() {
    let (_temp, store) = store();
    let tx = store.connection().unchecked_transaction().unwrap();
    for (entity, key, payload) in [
        (
            "session",
            "peer-session",
            serde_json::json!({
                "id": "peer-session", "project": "leteo", "directory": "C:/peer",
                "started_at": "2026-01-01 00:00:00",
            }),
        ),
        (
            "observation",
            "obs-from-a-peer",
            serde_json::json!({
                "sync_id": "obs-from-a-peer", "session_id": "peer-session",
                "type": "decision", "title": "Written somewhere else",
                "content": "and carried here", "project": "leteo", "scope": "project",
            }),
        ),
    ] {
        crate::store::wire::apply_sync_mutation_tx(
            &tx,
            &SyncMutation {
                entity: entity.to_owned(),
                entity_key: key.to_owned(),
                op: crate::sync::OP_UPSERT.to_owned(),
                payload: payload.to_string(),
                source: "remote".to_owned(),
                ..SyncMutation::default()
            },
            50_000,
        )
        .unwrap();
    }
    let sessions: i64 = tx
        .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))
        .unwrap();
    let memories: i64 = tx
        .query_row("SELECT COUNT(*) FROM observations", [], |row| row.get(0))
        .unwrap();
    assert_eq!((sessions, memories), (1, 1));

    // A second memory, because a relation needs two ends and one from a memory
    // to itself is not a claim the store keeps.
    crate::store::wire::apply_sync_mutation_tx(
        &tx,
        &SyncMutation {
            entity: "observation".to_owned(),
            entity_key: "obs-the-other-end".to_owned(),
            op: crate::sync::OP_UPSERT.to_owned(),
            payload: serde_json::json!({
                "sync_id": "obs-the-other-end", "session_id": "peer-session",
                "type": "decision", "title": "And the one it is about",
                "content": "also carried here", "project": "leteo", "scope": "project",
            })
            .to_string(),
            source: "remote".to_owned(),
            ..SyncMutation::default()
        },
        50_000,
    )
    .unwrap();

    let ends: Vec<String> = tx
        .prepare("SELECT sync_id FROM observations")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    crate::store::wire::apply_relation_upsert_tx(
        &tx,
        &SyncMutation {
            entity: "relation".to_owned(),
            entity_key: "rel-from-a-peer".to_owned(),
            op: crate::sync::OP_UPSERT.to_owned(),
            payload: serde_json::json!({
                "sync_id": "rel-from-a-peer",
                "source_id": ends[0], "target_id": ends[1],
                "relation": RELATION_RELATED, "judgment_status": "judged",
            })
            .to_string(),
            source: "remote".to_owned(),
            ..SyncMutation::default()
        },
        50_000,
    )
    .unwrap();
    let relations: i64 = tx
        .query_row("SELECT COUNT(*) FROM memory_relations", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(relations, 1);
    tx.commit().unwrap();
}

/// Recovering has to put back every field the failures set, not just the
/// counter. `sync_state` keeps five of them — the lifecycle, the count, the
/// backoff, the reason and the last error — and a recovery that clears four
/// leaves a target that reports itself healthy while still showing the message
/// from the outage that ended. This drives a run of failures and then the
/// recovery, and reads all five back.
#[test]
fn failures_accumulate_and_recovering_clears_every_mark_they_left() {
    let (_temp, mut store) = store();
    let until = chrono::Utc::now() + chrono::Duration::minutes(5);

    // A store that has never synced is `idle`, which the schema puts there —
    // not `healthy`, which is a thing only a completed round trip may claim.
    let fresh = store.sync_state_if_any("cloud").unwrap().unwrap();
    assert_eq!(fresh.lifecycle, "idle");
    assert_eq!(fresh.consecutive_failures, 0);
    assert_eq!(fresh.last_error, None);

    // The message is trimmed on the way in: what a transport hands over ends in
    // a newline more often than not.
    store
        .mark_sync_failure("cloud", "  connection refused\n", until)
        .unwrap();
    let after_one = store.sync_state_if_any("cloud").unwrap().unwrap();
    assert_eq!(after_one.lifecycle, "backoff");
    assert_eq!(after_one.consecutive_failures, 1);
    assert_eq!(after_one.last_error.as_deref(), Some("connection refused"));
    assert!(after_one.backoff_until.is_some());

    // The second failure counts on top of the first rather than replacing it —
    // the count is what a backoff is computed from, so one that resets to 1
    // every time is a backoff that never grows.
    store
        .mark_sync_failure("cloud", "connection refused", until)
        .unwrap();
    store
        .mark_sync_failure("cloud", "gateway timeout", until)
        .unwrap();
    let after_three = store.sync_state_if_any("cloud").unwrap().unwrap();
    assert_eq!(after_three.consecutive_failures, 3);
    assert_eq!(after_three.last_error.as_deref(), Some("gateway timeout"));

    store.mark_sync_healthy("cloud").unwrap();
    let healthy = store.sync_state_if_any("cloud").unwrap().unwrap();
    assert_eq!(healthy.lifecycle, "healthy");
    assert_eq!(healthy.consecutive_failures, 0);
    assert_eq!(healthy.backoff_until, None);
    assert_eq!(healthy.last_error, None);
    assert_eq!(healthy.reason_code, None);
    assert_eq!(healthy.reason_message, None);

    // And what the journal was doing is untouched by either: the sequence
    // numbers are the sync's place in the queue, not its health.
    assert_eq!(healthy.last_acked_seq, after_three.last_acked_seq);
    assert_eq!(healthy.last_enqueued_seq, after_three.last_enqueued_seq);

    // A blank target is refused by both doors, not silently written to "".
    assert!(store.mark_sync_failure("  ", "x", until).is_err());
    assert!(store.mark_sync_healthy("").is_err());
}

/// The push walks one project at a time, because the cloud refuses a whole
/// batch on the first entry it will not take.
#[test]
fn the_push_queue_can_be_walked_one_project_at_a_time() {
    let (_temp, mut store) = store();
    store.enroll_project("otro").unwrap();
    store.create_session("s1", "leteo", "C:/leteo").unwrap();
    store.create_session("s2", "otro", "C:/otro").unwrap();
    let mut other = observation("s2", "A memory of otro", "body");
    other.project = Some("otro".to_owned());
    store.add_observation(other).unwrap();

    let allowed = vec!["leteo".to_owned(), "otro".to_owned()];
    assert_eq!(
        store.pending_sync_projects("cloud", &allowed).unwrap(),
        ["leteo", "otro"],
        "both projects have writes waiting, oldest queue first"
    );

    for project in ["leteo", "otro"] {
        let page = store
            .list_pending_sync_mutations_for_project("cloud", &allowed, project, 100)
            .unwrap();
        assert!(!page.is_empty(), "{project} has writes waiting");
        assert!(
            page.iter().all(|mutation| mutation.project == project),
            "a page for {project} carries another project's row"
        );
    }

    let excluded = store
        .list_pending_sync_mutations_for_project("cloud", &["leteo".to_owned()], "otro", 100)
        .unwrap();
    assert!(
        excluded.is_empty(),
        "the per-project page still obeys the enrolment filter"
    );
}

/// A refusal belongs to the project it named: the target keeps its own state,
/// the other project keeps moving, and a new local write does not erase the
/// verdict.
#[test]
fn a_refusal_is_recorded_against_one_project_and_cleared_by_a_batch() {
    let (_temp, mut store) = store();
    store.enroll_project("otro").unwrap();
    store.create_session("s1", "leteo", "C:/leteo").unwrap();
    store.create_session("s2", "otro", "C:/otro").unwrap();
    let mut other = observation("s2", "A memory of otro", "body");
    other.project = Some("otro".to_owned());
    store.add_observation(other).unwrap();
    let allowed = vec!["leteo".to_owned(), "otro".to_owned()];

    store
        .mark_project_sync_refused(
            "cloud",
            "leteo",
            "sync-paused",
            "sync is paused for project \"leteo\"",
            chrono::Utc::now() + chrono::Duration::minutes(5),
        )
        .unwrap();

    let target = store.sync_state_if_any("cloud").unwrap().unwrap();
    assert_ne!(
        target.lifecycle, PROJECT_SYNC_REFUSED,
        "a project's refusal is not the target's"
    );
    assert_eq!(target.reason_code, None);

    let statuses = store.project_sync_statuses("cloud", &allowed).unwrap();
    let leteo = statuses
        .iter()
        .find(|status| status.project == "leteo")
        .unwrap();
    let otro = statuses
        .iter()
        .find(|status| status.project == "otro")
        .unwrap();
    assert_eq!(leteo.lifecycle, PROJECT_SYNC_REFUSED);
    assert_eq!(leteo.reason_code.as_deref(), Some("sync-paused"));
    assert!(
        leteo
            .reason_message
            .as_deref()
            .is_some_and(|message| message.contains("paused")),
        "{leteo:?}"
    );
    assert_eq!(otro.lifecycle, PROJECT_SYNC_PENDING);
    assert!(otro.pending_mutations > 0);

    // Acknowledging one project drains its queue without touching the other.
    let pending = store
        .list_pending_sync_mutations_for_project("cloud", &allowed, "otro", 100)
        .unwrap();
    let sequences = pending
        .iter()
        .map(|mutation| mutation.seq)
        .collect::<Vec<_>>();
    store.ack_sync_mutation_seqs("cloud", &sequences).unwrap();

    // A new local write is not news about the cloud's answer.
    store
        .add_observation(observation("s1", "A memory after the pause", "body"))
        .unwrap();
    let statuses = store.project_sync_statuses("cloud", &allowed).unwrap();
    let leteo = statuses
        .iter()
        .find(|status| status.project == "leteo")
        .unwrap();
    let otro = statuses
        .iter()
        .find(|status| status.project == "otro")
        .unwrap();
    assert_eq!(
        leteo.lifecycle, PROJECT_SYNC_REFUSED,
        "a new local write erased the standing refusal"
    );
    assert_eq!(otro.lifecycle, PROJECT_SYNC_CURRENT);
    assert_eq!(otro.pending_mutations, 0);

    // Only a batch the cloud takes clears it. The queue itself has a write in
    // it, so the project is pending rather than current — but no longer
    // refused.
    store.mark_project_sync_current("cloud", "leteo").unwrap();
    let statuses = store.project_sync_statuses("cloud", &allowed).unwrap();
    let leteo = statuses
        .iter()
        .find(|status| status.project == "leteo")
        .unwrap();
    assert_eq!(leteo.lifecycle, PROJECT_SYNC_PENDING);
    assert_eq!(leteo.reason_code, None);
    assert_eq!(leteo.reason_message, None);
    assert_eq!(leteo.refused_until, None);

    // And once that write is acknowledged the project is current.
    let pending = store
        .list_pending_sync_mutations_for_project("cloud", &allowed, "leteo", 100)
        .unwrap();
    let sequences = pending
        .iter()
        .map(|mutation| mutation.seq)
        .collect::<Vec<_>>();
    store.ack_sync_mutation_seqs("cloud", &sequences).unwrap();
    let statuses = store.project_sync_statuses("cloud", &allowed).unwrap();
    let leteo = statuses
        .iter()
        .find(|status| status.project == "leteo")
        .unwrap();
    assert_eq!(leteo.lifecycle, PROJECT_SYNC_CURRENT);
    assert_eq!(leteo.pending_mutations, 0);
}

/// Applies a project's queue to a store that has never seen it, in order, and
/// returns that store. A foreign-key failure is the point of the callers.
fn peer_after_applying(store: &Store, project: &str) -> (TempDir, Store) {
    let pending = store
        .list_pending_sync_mutations("cloud", &[project.to_owned()], 100)
        .unwrap();
    let peer_temp = TempDir::new().unwrap();
    let mut peer = Store::open(StoreConfig::new(peer_temp.path().join("peer.db"))).unwrap();
    for mutation in &pending {
        peer.apply_pulled(mutation).unwrap_or_else(|error| {
            panic!(
                "seq {} ({}) could not be applied at the peer: {error}",
                mutation.seq, mutation.entity
            )
        });
    }
    (peer_temp, peer)
}

#[test]
fn enrolling_a_project_sends_the_session_of_a_memory_that_sits_in_another_project() {
    // A memory is filed under its own project and its session under the
    // session's, and nothing makes them the same: `consolidate` run from another
    // directory puts the merged memory in a `manual-save-<cwd>` session beside
    // sources of a different project. The catch-up took `sessions WHERE project
    // = ?`, so enrolling the memory's project queued the memory without the
    // session it points at, and the peer failed the foreign key on every pull.
    let (_temp, mut store) = bare_store();
    store.create_session("s1", "elsewhere", "/tmp/x").unwrap();
    store
        .add_observation(observation("s1", "Filed away from its session", "a body"))
        .unwrap();

    assert!(store.enroll_project("leteo").unwrap());
    let (_peer_temp, peer) = peer_after_applying(&store, "leteo");
    assert_eq!(
        peer.recent_observations(Some("leteo"), Some(10), true)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_memory_saved_into_another_projects_session_takes_the_session_with_it() {
    // The live write of the same mix: the session was created under a project
    // nobody enrolled, so its mutation was dropped then, and the memory saved
    // into it afterwards was queued alone.
    let (_temp, mut store) = store();
    store.create_session("s1", "elsewhere", "/tmp/x").unwrap();
    store
        .add_observation(observation("s1", "Filed away from its session", "a body"))
        .unwrap();
    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "asked in the other project's session".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();

    let (_peer_temp, peer) = peer_after_applying(&store, "leteo");
    assert_eq!(
        peer.recent_observations(Some("leteo"), Some(10), true)
            .unwrap()
            .len(),
        1
    );

    // Said once per project, not once per memory: a second memory in the same
    // session adds no further copy of it.
    store
        .add_observation(observation("s1", "A second one", "another body"))
        .unwrap();
    let sessions = store
        .list_pending_sync_mutations("cloud", &["leteo".to_owned()], 100)
        .unwrap()
        .iter()
        .filter(|m| m.entity == "session")
        .count();
    assert_eq!(sessions, 1);
}

/// The test above saves a memory first, and the memory queues the session before
/// the prompt does, so it cannot say whether the prompt would have.
#[test]
fn a_prompt_asked_in_another_projects_session_takes_the_session_with_it() {
    let (_temp, mut store) = store();
    store.create_session("s1", "elsewhere", "/tmp/x").unwrap();
    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "asked in the other project's session".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();

    let (_peer_temp, peer) = peer_after_applying(&store, "leteo");

    assert_eq!(
        peer.recent_prompts(Some("leteo"), Some(10)).unwrap().len(),
        1
    );
}

#[test]
fn deleting_a_session_files_each_memorys_delete_under_the_memorys_project() {
    // The delete of a memory in an enrolled project was filed under the project
    // of the session around it, which nobody enrolled, so it was dropped and the
    // peer kept a memory the owner had destroyed.
    let (_temp, mut store) = store();
    store.create_session("s1", "elsewhere", "/tmp/x").unwrap();
    let saved = store
        .add_observation(observation("s1", "Filed away from its session", "a body"))
        .unwrap()
        .observation;

    store.delete_session_and_contents("s1", true).unwrap();

    let pending = store
        .list_pending_sync_mutations("cloud", &["leteo".to_owned()], 100)
        .unwrap();
    assert!(
        pending.iter().any(|m| m.entity == "observation"
            && m.op == crate::sync::OP_DELETE
            && m.entity_key == saved.sync_id),
        "{pending:?}"
    );
}

/// Two machines that judge one pair mint two `sync_id`s, and the second can
/// say the opposite of the first about which memory supersedes.
#[test]
fn a_reversed_relation_under_another_sync_id_is_one_row_for_the_pair() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let first = store
        .add_observation(observation("s1", "First decision", "the first body"))
        .unwrap()
        .observation;
    let second = store
        .add_observation(observation("s1", "Second decision", "the second body"))
        .unwrap()
        .observation;
    let here = store
        .judge_by_semantic(crate::memory::model::JudgeBySemanticParams {
            source_id: second.sync_id.clone(),
            target_id: first.sync_id.clone(),
            relation: "supersedes".to_owned(),
            ..Default::default()
        })
        .unwrap();

    let arriving = |seq: i64, sync_id: &str, updated_at: &str, relation: &str| SyncMutation {
        seq,
        target_key: "cloud".to_owned(),
        entity: "relation".to_owned(),
        entity_key: sync_id.to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "sync_id": sync_id,
            "source_id": first.sync_id,
            "target_id": second.sync_id,
            "relation": relation,
            "judgment_status": "judged",
            "created_at": updated_at,
            "updated_at": updated_at,
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: updated_at.to_owned(),
        acked_at: None,
    };
    let rows = |store: &Store| -> i64 {
        store
            .connection
            .query_row("SELECT COUNT(*) FROM memory_relations", [], |row| {
                row.get(0)
            })
            .unwrap()
    };

    store
        .apply_pulled(&arriving(
            1,
            "rel-from-a-peer",
            "2000-01-01 00:00:00",
            "supersedes",
        ))
        .unwrap();
    assert_eq!(rows(&store), 1, "an older word on the pair is dropped");
    let kept = store
        .get_relation(here.as_deref().expect("a verdict files a relation"))
        .unwrap();
    assert_eq!(kept.source_id, second.sync_id, "{kept:?}");

    store
        .apply_pulled(&arriving(
            2,
            "rel-from-a-peer",
            "2999-01-01 00:00:00",
            "supersedes",
        ))
        .unwrap();
    assert_eq!(rows(&store), 1, "a newer one updates the row, not a second");
    let turned = store
        .get_relation(here.as_deref().expect("a verdict files a relation"))
        .unwrap();
    assert_eq!(
        (turned.source_id.as_str(), turned.target_id.as_str()),
        (first.sync_id.as_str(), second.sync_id.as_str()),
        "the newer verdict is the one that stands: {turned:?}"
    );
}

fn memory_arriving(sync_id: &str, extra: serde_json::Value) -> SyncMutation {
    let mut payload = serde_json::json!({
        "sync_id": sync_id,
        "session_id": "s1",
        "type": "discovery",
        "title": "Arrives",
        "content": "from a peer",
        "project": "leteo",
        "scope": "project",
        "created_at": "2026-08-01 10:00:00",
        "updated_at": "2026-08-01 10:00:00",
    });
    payload
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    SyncMutation {
        seq: 1,
        target_key: "cloud".to_owned(),
        entity: "observation".to_owned(),
        entity_key: sync_id.to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: payload.to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: "2026-08-01 10:00:00".to_owned(),
        acked_at: None,
    }
}

#[test]
fn a_memory_replicated_to_another_store_keeps_its_directory_or_the_absence_of_one() {
    let root = TempDir::new().unwrap();
    let placed = root.path().join("placed").to_string_lossy().into_owned();
    let (_source_temp, mut source) = store();
    source.create_session("s1", "leteo", &placed).unwrap();
    let with = source
        .add_observation_from(
            observation("s1", "Placed", "has a directory"),
            Some(&placed),
        )
        .unwrap()
        .observation;
    let without = source
        .add_observation(observation("s1", "Unplaced", "has none"))
        .unwrap()
        .observation;

    let (_peer_temp, peer) = peer_after_applying(&source, "leteo");

    assert_eq!(
        peer.get_observation(peer_id(&peer, &with.sync_id))
            .unwrap()
            .directory,
        Some(placed)
    );
    assert_eq!(
        peer.get_observation(peer_id(&peer, &without.sync_id))
            .unwrap()
            .directory,
        None
    );
}

fn peer_id(store: &Store, sync_id: &str) -> i64 {
    store
        .connection
        .query_row(
            "SELECT id FROM observations WHERE sync_id = ?1",
            [sync_id],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn a_peer_silent_about_the_directory_does_not_erase_it_and_a_relative_one_is_dropped() {
    let root = TempDir::new().unwrap();
    let placed = root.path().join("placed").to_string_lossy().into_owned();
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", &placed).unwrap();

    store
        .apply_pulled(&memory_arriving(
            "obs-peer-a",
            serde_json::json!({ "directory": placed }),
        ))
        .unwrap();
    let mut later = memory_arriving("obs-peer-a", serde_json::json!({ "title": "Edited" }));
    later.seq = 2;
    store.apply_pulled(&later).unwrap();
    let id = peer_id(&store, "obs-peer-a");
    let kept = store.get_observation(id).unwrap();
    assert_eq!(kept.title, "Edited", "the second payload did apply");
    assert_eq!(
        kept.directory.as_deref(),
        Some(placed.as_str()),
        "an older peer does not send the field, and that is not a statement"
    );

    let mut relative = memory_arriving(
        "obs-peer-b",
        serde_json::json!({ "directory": "../somewhere/else" }),
    );
    relative.seq = 3;
    store.apply_pulled(&relative).unwrap();
    assert_eq!(
        store
            .get_observation(peer_id(&store, "obs-peer-b"))
            .unwrap()
            .directory,
        None
    );
}

#[test]
fn a_hard_delete_takes_the_directory_out_of_the_journal_with_the_text() {
    let root = TempDir::new().unwrap();
    let placed = root.path().join("secret-client-checkout");
    let placed = placed.to_string_lossy().into_owned();
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", &placed).unwrap();
    let saved = store
        .add_observation_from(observation("s1", "Doomed", "to be erased"), Some(&placed))
        .unwrap()
        .observation;
    assert!(
        journal_of(&store, &saved.sync_id)
            .iter()
            .any(|payload| payload.contains("secret-client-checkout")),
        "the fixture has to put the directory in the journal first"
    );

    store.delete_observation(saved.id, None, true).unwrap();

    let after = journal_of(&store, &saved.sync_id);
    assert!(
        after
            .iter()
            .all(|payload| !payload.contains("secret-client-checkout")),
        "{after:?}"
    );
}

fn journal_of(store: &Store, sync_id: &str) -> Vec<String> {
    let mut statement = store
        .connection
        .prepare("SELECT payload FROM sync_mutations WHERE entity_key = ?1 ORDER BY seq")
        .unwrap();
    statement
        .query_map([sync_id], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// The pull's second line of defence: the server answers a page, and the peer
/// writes only the projects it asked to replicate.
///
/// The cursor is the half that has to be got right. A refused mutation is not
/// retried — the server was never asked to send it again and the row is not
/// wanted — so it must be walked past, or the next pull asks for the same
/// sequence, refuses it again, and never reaches the project the peer does
/// replicate.
#[test]
fn a_pull_refuses_an_unenrolled_project_and_still_walks_the_cursor_past_it() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "/tmp/leteo").unwrap();
    store.create_session("s2", "otro", "/tmp/otro").unwrap();
    let pulled = |seq: i64, project: &str| SyncMutation {
        seq,
        target_key: "cloud".to_owned(),
        entity: "observation".to_owned(),
        entity_key: format!("obs-{seq}"),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "sync_id": format!("obs-{seq}"),
            "session_id": if project == "leteo" { "s1" } else { "s2" },
            "type": "decision",
            "title": format!("memory {seq}"),
            "content": "body",
            "project": project,
            "scope": "project",
        })
        .to_string(),
        source: "remote".to_owned(),
        project: project.to_owned(),
        occurred_at: "2026-08-02T10:00:00Z".to_owned(),
        acked_at: None,
    };
    let enrolled = vec!["leteo".to_owned()];

    // A server that ignored the projects asked for sends another project's
    // memory first.
    assert!(
        !store
            .apply_pulled_sync_mutation("cloud", &pulled(1, "otro"), &enrolled)
            .unwrap(),
        "a refused mutation is not applied"
    );
    assert_eq!(
        store.get_sync_state("cloud").unwrap().last_pulled_seq,
        1,
        "and the cursor advances past it"
    );
    assert_eq!(
        store
            .recent_observations(Some("otro"), Some(10), true)
            .unwrap()
            .len(),
        0,
        "nothing of the refused project is written"
    );

    // The page after it is still reached.
    assert!(
        store
            .apply_pulled_sync_mutation("cloud", &pulled(2, "leteo"), &enrolled)
            .unwrap()
    );
    assert_eq!(
        store
            .recent_observations(Some("leteo"), Some(10), true)
            .unwrap()
            .len(),
        1
    );
}

/// The wildcard is one rule for both directions, and this is the direction it
/// was missing from.
///
/// `list_pending_sync_mutations` sends every project when the enrolment list
/// holds `*`. A door that compared `*` to a project name the way it compares
/// real names would refuse every arriving row, so a wildcard peer would push
/// everything and receive nothing — the failure would be silent, because the
/// cursor walks past each refusal.
#[test]
fn a_wildcard_enrolment_applies_a_pull_of_any_project() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "/tmp/leteo").unwrap();
    store.create_session("s2", "otro", "/tmp/otro").unwrap();
    let pulled = pulled_memory(1, "otro", "s2");
    assert!(
        store
            .apply_pulled_sync_mutation("cloud", &pulled, &["*".to_owned()])
            .unwrap(),
        "a peer enrolled in * replicates every project"
    );
    assert_eq!(
        store
            .recent_observations(Some("otro"), Some(10), true)
            .unwrap()
            .len(),
        1
    );
}

fn pulled_memory(seq: i64, project: &str, session: &str) -> SyncMutation {
    SyncMutation {
        seq,
        target_key: "cloud".to_owned(),
        entity: "observation".to_owned(),
        entity_key: format!("obs-{seq}"),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "sync_id": format!("obs-{seq}"),
            "session_id": session,
            "type": "decision",
            "title": format!("memory {seq}"),
            "content": "body",
            "project": project,
            "scope": "project",
        })
        .to_string(),
        source: "remote".to_owned(),
        project: project.to_owned(),
        occurred_at: "2026-08-02T10:00:00Z".to_owned(),
        acked_at: None,
    }
}

/// A peer's relation between a memory and itself is dropped, not deferred.
///
/// It is the one payload this store will never accept, so keeping it would
/// replay it on every sync for ever, and failing the pull would back the
/// stream off over a row that is a bug on the other side rather than a memory
/// arriving out of order.
#[test]
fn a_pulled_relation_that_joins_a_memory_to_itself_is_dropped() {
    let (_temp, mut store) = bare_store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = SyncMutation {
        seq: 1,
        target_key: "cloud".to_owned(),
        entity: "observation".to_owned(),
        entity_key: "obs-sola".to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "sync_id": "obs-sola",
            "session_id": "s1",
            "type": "decision",
            "title": "One memory",
            "content": "Its own body.",
            "project": "leteo",
            "scope": "project",
            "created_at": "2026-01-01 00:00:00",
            "updated_at": "2026-01-01 00:00:00",
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: "2026-01-01 00:00:00".to_owned(),
        acked_at: None,
    };
    store.apply_pulled(&memory).unwrap();
    let relation = SyncMutation {
        seq: 2,
        entity: "relation".to_owned(),
        entity_key: "rel-self".to_owned(),
        payload: serde_json::json!({
            "sync_id": "rel-self",
            "source_id": "obs-sola",
            "target_id": "obs-sola",
            "relation": "supersedes",
            "judgment_status": "judged",
            "created_at": "2026-01-01 00:00:00",
        })
        .to_string(),
        ..memory
    };

    assert!(
        store.apply_pulled(&relation).unwrap(),
        "a refused payload is handled rather than failing the pull"
    );
    assert_eq!(
        store
            .count_relations(ListRelationsOptions::default())
            .unwrap(),
        0
    );
    assert!(
        store.get_deferred("rel-self").is_err(),
        "and it is not left waiting for a second memory that will never come"
    );
    assert_eq!(
        store
            .recent_observations(Some("leteo"), None, false)
            .unwrap()
            .len(),
        1,
        "the memory is still reachable"
    );
}

#[test]
fn a_personal_memory_is_not_journalled_for_replication() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let mut input = observation("s1", "Prefers dark mode", "keep the terminal dark");
    input.kind = "preference".to_owned();
    input.scope = "personal".to_owned();
    let saved = store.add_observation(input).unwrap().observation;
    let mutations: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations
              WHERE entity = 'observation' AND entity_key = ?1",
            [&saved.sync_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(mutations, 0, "a personal memory was queued for the cloud");

    store
        .update_observation(
            saved.id,
            None,
            crate::memory::model::UpdateObservation {
                project: Some("unreplicated".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
    let mutations_after_move: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations
              WHERE entity = 'observation' AND entity_key = ?1",
            [&saved.sync_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        mutations_after_move, 0,
        "moving a personal memory queued a cloud mutation"
    );

    store.delete_observation(saved.id, None, true).unwrap();
    let mutations_after_delete: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations
              WHERE entity = 'observation' AND entity_key = ?1",
            [&saved.sync_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        mutations_after_delete, 0,
        "deleting a personal memory queued a cloud mutation"
    );
}

#[test]
fn enrolling_a_project_does_not_backfill_its_personal_memories() {
    let (_temp, mut store) = bare_store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let mut personal = observation("s1", "Prefers dark mode", "keep the terminal dark");
    personal.kind = "preference".to_owned();
    personal.scope = "personal".to_owned();
    let personal = store.add_observation(personal).unwrap().observation;
    let shared = store
        .add_observation(observation(
            "s1",
            "Shared decision",
            "the team chose sqlite",
        ))
        .unwrap()
        .observation;

    store.enroll_project("leteo").unwrap();
    let queued = store
        .list_pending_sync_mutations("cloud", &["leteo".to_owned()], 100)
        .unwrap();
    assert!(
        !queued
            .iter()
            .any(|mutation| mutation.entity_key == personal.sync_id),
        "enrolling queued a personal memory: {queued:?}"
    );
    assert!(
        queued
            .iter()
            .any(|mutation| mutation.entity_key == shared.sync_id),
        "the shared decision was not backfilled: {queued:?}"
    );
}

#[test]
fn a_relation_to_a_personal_memory_is_not_sent_to_the_cloud() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let mut first = observation("s1", "Prefers dark mode", "keep the terminal dark");
    first.kind = "preference".to_owned();
    first.scope = "personal".to_owned();
    let first = store.add_observation(first).unwrap().observation;
    let mut second = observation("s1", "Prefers light mode", "keep the terminal light");
    second.kind = "preference".to_owned();
    second.scope = "personal".to_owned();
    let second = store.add_observation(second).unwrap().observation;
    let relation = store
        .save_relation(crate::memory::model::SaveRelationParams {
            sync_id: crate::memory::normalize::sync_id("rel"),
            source_id: second.sync_id.clone(),
            target_id: first.sync_id.clone(),
        })
        .unwrap();
    store
        .judge_relation(crate::memory::model::JudgeRelationParams {
            judgment_id: relation.sync_id.clone(),
            relation: crate::store::RELATION_CONFLICTS_WITH.to_owned(),
            marked_by_actor: "agent".to_owned(),
            marked_by_kind: "agent".to_owned(),
            ..Default::default()
        })
        .unwrap();
    let queued: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations
              WHERE entity = 'relation' AND entity_key = ?1",
            [&relation.sync_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(queued, 0, "a relation about personal memories was queued");
}

fn insert_legacy_observation_upsert(store: &Store, sync_id: &str) {
    store
        .connection
        .execute(
            "INSERT INTO sync_mutations
             (target_key, entity, entity_key, op, payload, source, project)
             VALUES ('cloud', 'observation', ?1, 'upsert', ?2, 'local', 'leteo')",
            rusqlite::params![
                sync_id,
                serde_json::json!({
                    "sync_id": sync_id,
                    "title": "A personal memory that reached the cloud",
                    "content": "private body that must not be sent again",
                })
                .to_string()
            ],
        )
        .unwrap();
}

fn delete_payloads_for(store: &Store, sync_id: &str) -> Vec<serde_json::Value> {
    let mut statement = store
        .connection
        .prepare(
            "SELECT payload FROM sync_mutations
              WHERE entity = 'observation' AND entity_key = ?1 AND op = 'delete'
              ORDER BY seq",
        )
        .unwrap();
    let rows = statement
        .query_map([sync_id], |row| row.get::<_, String>(0))
        .unwrap();
    rows.map(|row| serde_json::from_str(&row.unwrap()).unwrap())
        .collect()
}

fn personal_observation_for_replication(id: &str) -> crate::memory::model::AddObservation {
    AddObservation {
        session_id: id.to_owned(),
        kind: "preference".to_owned(),
        title: "Prefers a private terminal".to_owned(),
        content: "private body".to_owned(),
        tool_name: None,
        project: Some("leteo".to_owned()),
        scope: "personal".to_owned(),
        topic_key: None,
        prompt_sync_id: None,
    }
}

#[test]
fn deleting_a_personal_memory_that_was_already_replicated_sends_a_hard_tombstone() {
    for hard_delete in [false, true] {
        let (_temp, mut store) = store();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let saved = store
            .add_observation(personal_observation_for_replication("s1"))
            .unwrap()
            .observation;
        insert_legacy_observation_upsert(&store, &saved.sync_id);
        store
            .delete_observation(saved.id, None, hard_delete)
            .unwrap();
        let payloads = delete_payloads_for(&store, &saved.sync_id);
        assert_eq!(payloads.len(), 1, "hard_delete={hard_delete}");
        assert_eq!(payloads[0]["hard_delete"], serde_json::json!(true));
        assert!(payloads[0].get("title").is_none());
        assert!(payloads[0].get("content").is_none());
    }
}

#[test]
fn deleting_a_project_or_session_sends_a_tombstone_for_a_replicated_personal_memory() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let saved = store
        .add_observation(personal_observation_for_replication("s1"))
        .unwrap()
        .observation;
    insert_legacy_observation_upsert(&store, &saved.sync_id);
    store.delete_session_and_contents("s1", false).unwrap();
    let payloads = delete_payloads_for(&store, &saved.sync_id);
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0]["hard_delete"], serde_json::json!(true));

    let (_temp2, mut second) = super::store();
    second.create_session("s1", "leteo", "C:/repo").unwrap();
    let saved = second
        .add_observation(personal_observation_for_replication("s1"))
        .unwrap()
        .observation;
    insert_legacy_observation_upsert(&second, &saved.sync_id);
    second.delete_project("leteo", false).unwrap();
    let payloads = delete_payloads_for(&second, &saved.sync_id);
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0]["hard_delete"], serde_json::json!(true));
}
