//! Counting and checking the store as a whole.

use super::*;

#[test]
fn an_export_written_by_go_imports_despite_its_null_lists() {
    // Go marshals an empty slice as `null`, so an Engram export with no
    // prompts writes `"prompts": null`. This is the exact shape the
    // upstream binary produced; it used to fail the whole import with
    // "invalid type: null, expected a sequence".
    let (_temp, mut store) = store();
    let engram_export = r#"{
          "version": "0.1.0",
          "exported_at": "2026-07-28 17:00:39",
          "sessions": [
            {
              "id": "manual-save-interop",
              "project": "interop",
              "directory": "H:\\REPO\\leteo",
              "started_at": "2026-07-28 17:00:39"
            }
          ],
          "observations": [
            {
              "id": 1,
              "sync_id": "obs-d68e66f5cda65b1e",
              "session_id": "manual-save-interop",
              "type": "manual",
              "title": "Chose Postgres over MySQL",
              "content": "**What**: picked Postgres",
              "project": "interop",
              "scope": "project",
              "revision_count": 1,
              "duplicate_count": 1,
              "last_seen_at": "2026-07-28 17:00:39",
              "created_at": "2026-07-28 17:00:39",
              "updated_at": "2026-07-28 17:00:39"
            }
          ],
          "prompts": null
        }"#;

    let imported = store.import_json(engram_export).unwrap();
    assert_eq!(imported.sessions_imported, 1);
    assert_eq!(imported.observations_imported, 1);
    assert_eq!(imported.prompts_imported, 0);
    assert_eq!(
        store
            .search("Postgres", SearchOptions::default())
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_dry_run_counts_the_rows_it_would_write_and_keeps_none() {
    // The same export twice: once previewed, once imported. The preview
    // answers with the counts somebody asked for, and the store still holds no
    // session, no memory and no vector for either.
    let (_temp, mut store) = store();
    let exported = r#"{
          "version": "0.1.0",
          "exported_at": "2026-07-28 17:00:39",
          "sessions": [
            {
              "id": "dry-run-session",
              "project": "interop",
              "directory": "C:/repo",
              "started_at": "2026-07-28 17:00:39"
            }
          ],
          "observations": [
            {
              "id": 1,
              "sync_id": "obs-dry-run-000000000001",
              "session_id": "dry-run-session",
              "type": "manual",
              "title": "A memory the preview must not keep",
              "content": "The preview marker is dryrunneedle",
              "project": "interop",
              "scope": "project",
              "revision_count": 1,
              "duplicate_count": 1,
              "last_seen_at": "2026-07-28 17:00:39",
              "created_at": "2026-07-28 17:00:39",
              "updated_at": "2026-07-28 17:00:39"
            }
          ],
          "prompts": null
        }"#;

    let before = store.export().unwrap();
    let preview = store.import_json_with(exported, true).unwrap();
    assert_eq!(preview.sessions_imported, 1);
    assert_eq!(preview.observations_imported, 1);

    let after = store.export().unwrap();
    assert_eq!(after.sessions.len(), before.sessions.len());
    assert_eq!(after.observations.len(), before.observations.len());
    assert!(
        store
            .search("dryrunneedle", SearchOptions::default())
            .unwrap()
            .is_empty(),
        "the preview wrote the row it was reporting"
    );

    // The same bytes still import for real: the preview refused nothing.
    let imported = store.import_json(exported).unwrap();
    assert_eq!(imported.observations_imported, 1);
    assert_eq!(
        store
            .search("dryrunneedle", SearchOptions::default())
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn an_engram_0_2_0_export_imports_and_re_imports_as_a_no_op() {
    // Engram moved its direct backup to 0.2.0 in v3.0.0: relations lost their
    // local `id` and name their supersession chain by `sync_id` instead, prompts
    // gained an inbox identity, and a `prompt_tombstones` list appeared. This is
    // the shape an Engram v3 export writes. Before this it failed the whole
    // import with "unsupported export format 0.2.0"; with the version check
    // passed it failed on the relation's missing `id`.
    let (_temp, mut store) = store();
    let engram_export = r#"{
      "version": "0.2.0",
      "exported_at": "2026-10-02 12:00:00",
      "sessions": [
        {
          "id": "s1",
          "project": "interop",
          "ownership_mode": "shared",
          "directory": "C:/repo",
          "started_at": "2026-10-02 12:00:00"
        }
      ],
      "observations": [
        {
          "id": 1,
          "sync_id": "obs-a",
          "session_id": "s1",
          "type": "decision",
          "title": "Chose Postgres over MySQL",
          "content": "picked Postgres",
          "project": "interop",
          "scope": "project",
          "revision_count": 1,
          "duplicate_count": 1,
          "review_after": "2027-04-02 12:00:00",
          "pinned": true,
          "created_at": "2026-10-02 12:00:00",
          "updated_at": "2026-10-02 12:00:00"
        },
        {
          "id": 2,
          "sync_id": "obs-b",
          "session_id": "s1",
          "type": "discovery",
          "title": "Postgres has jsonb",
          "content": "jsonb is good",
          "project": "interop",
          "scope": "project",
          "revision_count": 1,
          "duplicate_count": 1,
          "created_at": "2026-10-02 12:00:01",
          "updated_at": "2026-10-02 12:00:01"
        }
      ],
      "prompts": [
        {
          "source_inbox_id": "inbox-1",
          "id": 1,
          "sync_id": "prompt-a",
          "session_id": "s1",
          "content": "why postgres",
          "project": "interop",
          "created_at": "2026-10-02 12:00:02"
        }
      ],
      "relations": [
        {
          "sync_id": "rel-a",
          "source_id": "obs-b",
          "target_id": "obs-a",
          "relation": "related",
          "judgment_status": "judged",
          "superseded_at": null,
          "created_at": "2026-10-02 12:00:03",
          "updated_at": "2026-10-02 12:00:03"
        }
      ],
      "prompt_tombstones": [
        {
          "sync_id": "prompt-deleted",
          "session_id": "s1",
          "project": "interop",
          "source_inbox_id": "inbox-2",
          "deleted_at": "2026-10-02 12:00:04"
        }
      ]
    }"#;

    let imported = store.import_json(engram_export).unwrap();
    assert_eq!(imported.sessions_imported, 1);
    assert_eq!(imported.observations_imported, 2);
    assert_eq!(imported.prompts_imported, 1);
    assert_eq!(imported.relations_imported, 1);
    assert_eq!(imported.relations_skipped, 0);
    assert_eq!(imported.prompt_tombstones_imported, 1);

    // The relation carried no `id` and still came through, pointing at both
    // ends; the pinned flag and review window 0.2.0 carries came through too.
    let relations: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM memory_relations WHERE sync_id = 'rel-a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(relations, 1, "a relation with no id still imports");
    let pinned: i64 = store
        .connection
        .query_row(
            "SELECT pinned FROM observations WHERE sync_id = 'obs-a'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pinned, 1, "0.2.0's pinned state comes through");

    // The tombstone landed where a deletion lives, so a prompt the source had
    // deleted is not resurrected by a later import.
    let deleted: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM prompt_deletions WHERE sync_id = 'prompt-deleted'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        deleted, 1,
        "the tombstone is a deletion, not a dropped field"
    );

    // Re-importing the same bytes changes nothing.
    let again = store.import_json(engram_export).unwrap();
    assert_eq!(again.sessions_imported, 0);
    assert_eq!(again.observations_imported, 0);
    assert_eq!(again.prompts_imported, 0);
    assert_eq!(again.relations_imported, 0);
    assert_eq!(
        again.prompt_tombstones_imported, 0,
        "a tombstone is idempotent"
    );
}

#[test]
fn a_validation_failure_reads_as_the_callers_mistake() {
    let (_temp, store) = store();
    let message = store
        .doctor_scoped(Some("bogus"), None)
        .unwrap_err()
        .to_string();
    // The message used to be wrapped twice, as "database error: Invalid
    // parameter name: ...", which named the wrong culprit.
    assert!(
        !message.contains("database error") && !message.contains("Invalid parameter name"),
        "a caller's mistake should not be dressed up as a SQLite failure: {message}"
    );
    assert!(message.starts_with("unknown check"), "{message}");
}

#[test]
fn a_doctor_check_selects_one_diagnostic_and_refuses_a_typo() {
    let (_temp, store) = store();

    let (full, stats) = store.doctor_scoped(None, None).unwrap();
    assert_eq!(
        full.checks.len(),
        DoctorCheck::CODES.len() - DoctorCheck::OPT_IN.len(),
        "the unfiltered report carries every code that is not opt-in"
    );
    assert!(stats.is_none());

    let (one, _) = store.doctor_scoped(Some("journal_mode"), None).unwrap();
    assert_eq!(one.checks.len(), 1);
    assert_eq!(one.checks[0].code, "journal_mode");
    assert!(one.checks[0].ok, "a fresh store is in WAL");

    // A code nobody reports must say so rather than answer "all clear",
    // which is what an inert parameter used to do.
    let error = store.doctor_scoped(Some("not_a_check"), None).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("unknown check") && message.contains("journal_mode"),
        "the error should list the valid codes: {message}"
    );
}

/// A store whose pages are damaged is reported on rather than refused.
///
/// The old order opened the store — which runs the schema pass — before the
/// report, so a malformed page ended the command with an empty stdout and a
/// line of SQLite's text: the one command that exists to say what is wrong said
/// nothing (#513).
#[test]
fn doctor_reports_a_malformed_store_instead_of_failing_to_open_it() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    let mut store = Store::open(StoreConfig::new(path.clone())).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Backups", "how to take a backup"))
        .unwrap();
    drop(store);
    // A copy that went through a bad sector or a half-finished copy: the header
    // is intact, so SQLite opens the file, and every page after it is rubble.
    let sidecars = ["leteo.db-wal", "leteo.db-shm"];
    for name in sidecars {
        let _ = std::fs::remove_file(temp.path().join(name));
    }
    let mut bytes = std::fs::read(&path).unwrap();
    for byte in &mut bytes[4096..] {
        *byte = 0xff;
    }
    std::fs::write(&path, &bytes).unwrap();
    let before = std::fs::metadata(&path).unwrap().len();

    let store = Store::open_diagnostic(StoreConfig::new(path.clone())).unwrap();
    let report = store.doctor().unwrap();
    assert!(!report.healthy, "{report:?}");
    let detail = |code: &str| {
        report
            .checks
            .iter()
            .find(|check| check.code == code)
            .unwrap_or_else(|| panic!("no {code} in {:?}", report.checks))
            .detail
            .clone()
            .unwrap_or_default()
    };
    assert!(
        detail("store_readable").contains("malformed"),
        "the report has to name the damage: {}",
        detail("store_readable")
    );
    assert!(
        detail("sqlite_integrity").contains("malformed"),
        "the whole-file check has to answer, not stop the report: {}",
        detail("sqlite_integrity")
    );
    assert_eq!(
        report.observations, -1,
        "a store whose rows nobody could count is not a store with none"
    );
    drop(store);
    assert_eq!(
        std::fs::metadata(&path).unwrap().len(),
        before,
        "the diagnostic wrote to the store it was asked about"
    );
}

/// A file with no Leteo schema is not a store, and no open builds one in it.
#[test]
fn opening_without_creating_refuses_an_absent_store_and_a_file_with_no_schema() {
    let temp = TempDir::new().unwrap();
    let absent = temp.path().join("mistyped").join("leteo.db");
    for error in [
        Store::open_existing(StoreConfig::new(absent.clone())).err(),
        Store::open_diagnostic(StoreConfig::new(absent.clone())).err(),
    ] {
        let error = error.expect("an absent store has to be refused");
        assert!(matches!(error, StoreError::NoStore { .. }), "{error}");
    }
    assert!(
        !absent.parent().unwrap().exists(),
        "opening a path created the directory the path named"
    );

    // An emptied store: SQLite accepts the file, and nothing in it is Leteo's.
    let empty = temp.path().join("empty.db");
    std::fs::write(&empty, b"").unwrap();
    let error = Store::open_existing(StoreConfig::new(empty.clone()))
        .err()
        .expect("a file with no schema has to be refused");
    assert!(matches!(error, StoreError::NoStore { .. }), "{error}");

    let store = Store::open_diagnostic(StoreConfig::new(empty.clone())).unwrap();
    let report = store.doctor().unwrap();
    let readable = report
        .checks
        .iter()
        .find(|check| check.code == "store_readable")
        .expect("the report says the store could not be read");
    assert!(!readable.ok);
    assert!(
        readable
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("holds no Leteo schema"),
        "{readable:?}"
    );
    drop(store);
    assert_eq!(
        std::fs::metadata(&empty).unwrap().len(),
        0,
        "the diagnostic wrote a schema into an empty file"
    );
}

/// A read-only file is reported as that, not as four broken indexes.
#[cfg(unix)]
#[test]
fn doctor_names_a_read_only_file_as_read_only() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    let mut store = Store::open(StoreConfig::new(path.clone())).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    drop(store);
    for name in ["leteo.db-wal", "leteo.db-shm"] {
        let _ = std::fs::remove_file(temp.path().join(name));
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();

    let store = Store::open_diagnostic(StoreConfig::new(path.clone())).unwrap();
    let (report, _) = store.doctor_scoped(Some("store_writable"), None).unwrap();
    let check = &report.checks[0];
    assert!(!check.ok, "{check:?}");
    let detail = check.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("read-only") && detail.contains(&path.display().to_string()),
        "the sentence has to name the file and what is wrong with it: {detail}"
    );

    // The sentence says every check that writes was skipped, so no index check
    // may report a verdict beside it. Each now says it could not be checked
    // instead of vanishing from the report: one that is simply absent is a check
    // nobody can tell from a pass, and a scoped request for one of them came
    // back empty (#687).
    let (report, _) = store.doctor_scoped(None, None).unwrap();
    assert!(
        !report.healthy,
        "a store that could not be inspected did not pass"
    );
    let codes: Vec<&str> = report
        .checks
        .iter()
        .map(|check| check.code.as_str())
        .collect();
    assert!(codes.contains(&"store_writable"), "{codes:?}");
    for skipped in [
        "observation_fts_integrity",
        "prompt_fts_integrity",
        "observation_exact_fts_integrity",
        "observation_stems_fts_integrity",
    ] {
        let check = report
            .checks
            .iter()
            .find(|check| check.code == skipped)
            .unwrap_or_else(|| {
                panic!("`{skipped}` writes, and the report has to say it did not run: {codes:?}")
            });
        assert!(!check.ok, "`{skipped}` cannot have passed: {check:?}");
        let detail = check.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains("could not be checked") && detail.contains(&path.display().to_string()),
            "`{skipped}` says why it did not run, naming the file rather than SQLite's message: \
             {detail}"
        );
    }

    // A request for one index check and not for `store_writable` still says why
    // the check did not run, and the report it comes in is not a pass. It used to
    // answer with an empty report, which reads as a pass for a check nobody made
    // (#687); each of the four has its own branch, so each is asked for alone
    // (#697).
    for scoped_code in [
        "observation_fts_integrity",
        "prompt_fts_integrity",
        "observation_exact_fts_integrity",
        "observation_stems_fts_integrity",
    ] {
        let (scoped, _) = store.doctor_scoped(Some(scoped_code), None).unwrap();
        assert_eq!(scoped.checks.len(), 1, "{scoped_code}: {:?}", scoped.checks);
        let check = &scoped.checks[0];
        assert_eq!(check.code, scoped_code);
        assert!(!check.ok, "{scoped_code}: {check:?}");
        let detail = check.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains("could not be checked") && detail.contains(&path.display().to_string()),
            "{scoped_code} names the file and what stopped it: {detail}"
        );
        assert!(
            !scoped.healthy,
            "a check that did not run is not a pass, and a report of one cannot be healthy: \
             {scoped_code}"
        );
    }

    drop(store);
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
}

/// The report a missing store gets names the path and claims no counts.
#[test]
fn a_report_without_a_store_names_the_path_and_claims_no_counts() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("not-there").join("leteo.db");
    let config = StoreConfig::new(path.clone());
    let report = report_without_store(&config, None, &StoreError::NoStore { path: path.clone() });
    // A machine nobody has saved a memory on is a fresh install, not a broken
    // one: the absence is a note, and the checks that need no store answer.
    assert!(report.healthy, "{report:?}");
    assert_eq!(report.observations, -1);
    let check = &report.checks[0];
    assert_eq!(check.code, "store_readable");
    assert!(check.ok, "{check:?}");
    let detail = check.detail.as_deref().unwrap_or_default();
    assert!(detail.contains(&path.display().to_string()), "{detail}");
    assert!(detail.contains("nothing was created"), "{detail}");
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.code == "semantic_model"),
        "the model is a fact about the installation, not about the store: {:?}",
        report.checks
    );
    assert!(report.issues.is_empty(), "{report:?}");
}

#[test]
fn an_export_never_captures_half_of_a_concurrent_write() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // An export reads sessions and observations as two separate statements,
    // so it can land between a writer's session insert and the observation
    // that belongs to it: no session row yet, observation row already
    // there. The resulting chunk references a session it does not carry,
    // and the cloud rejects the whole push.
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    let mut writer = Store::open(StoreConfig::new(path.clone())).unwrap();
    let exporter = Store::open(StoreConfig::new(path)).unwrap();

    // Enough existing rows that reading them takes long enough for a writer
    // to commit in between.
    for index in 0..1_200 {
        let session = format!("seeded-session-{index}");
        writer.create_session(&session, "Leteo", "C:/repo").unwrap();
        writer
            .add_observation(observation(&session, "seeded", "existing history"))
            .unwrap();
    }

    let stop = Arc::new(AtomicBool::new(false));
    let writer_stop = Arc::clone(&stop);
    let writing = std::thread::spawn(move || {
        let mut index = 0_u32;
        while !writer_stop.load(Ordering::Relaxed) {
            let session = format!("concurrent-session-{index}");
            writer.create_session(&session, "Leteo", "C:/repo").unwrap();
            writer
                .add_observation(observation(
                    &session,
                    "concurrent",
                    "written while exporting",
                ))
                .unwrap();
            index += 1;
        }
        index
    });

    let mut checked = 0_u32;
    for _ in 0..150 {
        let data = exporter.export().unwrap();
        let sessions = data
            .sessions
            .iter()
            .map(|session| session.id.as_str())
            .collect::<std::collections::HashSet<_>>();
        for observation in &data.observations {
            assert!(
                sessions.contains(observation.session_id.as_str()),
                "the export carried observation {} without its session {:?}",
                observation.id,
                observation.session_id
            );
        }
        checked += 1;
    }

    stop.store(true, Ordering::Relaxed);
    let written = writing.join().unwrap();
    assert!(
        written > 0 && checked == 150,
        "the writer and exporter must have actually raced ({written} writes, {checked} exports)"
    );
}

#[test]
fn every_declared_code_is_one_the_doctor_actually_reports() {
    // `CODES` is what `--check` validates against, and the report is what the
    // filter matches on. Nothing holds the two together: rename a code in one
    // place and the count stays right, `--check` accepts the name, and the
    // filter matches nothing — an empty report that reads as "all clear",
    // which is the failure `doctor_scoped` was written to prevent.
    let (_temp, store) = store();

    let (report, _) = store.doctor_scoped(None, None).unwrap();
    let reported: BTreeSet<&str> = report
        .checks
        .iter()
        .map(|check| check.code.as_str())
        .collect();
    let declared: BTreeSet<&str> = DoctorCheck::CODES
        .iter()
        .copied()
        .filter(|code| !DoctorCheck::OPT_IN.contains(code))
        .collect();

    assert_eq!(
        reported, declared,
        "a code the doctor reports must be one --check accepts, and the other way round"
    );

    // An opt-in check is selectable only with what it needs to run, and asked
    // for without it says so instead of answering with an empty report.
    for code in DoctorCheck::OPT_IN {
        assert!(DoctorCheck::CODES.contains(code));
        let message = store
            .doctor_scoped(Some(code), None)
            .unwrap_err()
            .to_string();
        assert!(message.contains("runs git"), "{message}");
    }

    for code in DoctorCheck::CODES
        .iter()
        .filter(|code| !DoctorCheck::OPT_IN.contains(code))
    {
        let (narrowed, _) = store.doctor_scoped(Some(code), None).unwrap();
        assert_eq!(
            narrowed.checks.len(),
            1,
            "--check {code} has to select exactly its own diagnostic"
        );
        assert_eq!(narrowed.checks[0].code, *code);
    }
}

/// The two numbers that mattered when a store stopped opening.
///
/// A newer build migrates a store the first time it opens one — silently, one
/// way, and from then on every older binary on the machine refuses it. That
/// happened for real: a store stamped 4 against an installed CLI that read 3,
/// and the only place either number appeared was in the error from the binary
/// that could not open it. Answering "what is my store at?" meant opening the
/// file with something that was not Leteo.
///
/// They agree here by construction — a version this build does not understand
/// never reaches a report — and that is the point. The report is what you run
/// on the binary that *does* work, to learn what the other one has to match.
#[test]
fn the_doctor_says_what_the_store_is_at_and_what_this_build_reads() {
    let (_temp, store) = store();
    let report = store.doctor().unwrap();

    assert_eq!(report.schema_supported, SCHEMA_VERSION);
    assert_eq!(
        report.version,
        crate::build_info::version(),
        "the report names the build that ran, as `--version` does"
    );
    assert_eq!(
        report.schema_version, SCHEMA_VERSION,
        "a store this build opened has been brought to the version it reads"
    );
    assert!(
        report.schema_version > 0,
        "an unstamped database is adopted and stamped before any report exists"
    );
}

/// A check that could not be made is not a check that failed.
///
/// SQLite's FTS5 integrity check is run by writing a magic row into the index,
/// so anything that stops a write stops the check: a database opened read-only,
/// one another process holds, a disk with nothing left on it. All of those were
/// reported as `the observation full-text index failed its integrity check`, in
/// the list of what is wrong with the store — so somebody whose only problem
/// was a file permission was told their full-text index had failed, which is
/// the kind of thing people rebuild an index over.
///
/// The verdict stays the same: a store that could not be inspected has not
/// passed. What changes is the sentence, and it is one sentence now — `issues`
/// and the check's own detail used to be written separately and contradicted
/// each other in the same reply.
#[test]
fn an_index_that_could_not_be_checked_does_not_read_as_one_that_failed() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "A memory", "with a body"))
        .unwrap();
    let healthy = store.doctor().unwrap();
    assert!(healthy.healthy, "{:?}", healthy.issues);

    // A connection that can read the store and cannot write the index into it.
    // A read-only *file* used to be this state, and `doctor` now skips the four
    // writing checks over one instead of running them (#657); `query_only` is
    // the same SQLite answer — "attempt to write a readonly database" — without
    // taking away the read the rest of the report comes from.
    store
        .connection()
        .execute_batch("PRAGMA query_only = ON")
        .unwrap();
    let report = store.doctor().unwrap();

    assert!(
        !report.healthy,
        "a store that could not be inspected has not passed"
    );
    let integrity: Vec<&String> = report
        .checks
        .iter()
        .filter(|check| !check.ok && check.code.contains("fts_integrity"))
        .filter_map(|check| check.detail.as_ref())
        .collect();
    assert!(!integrity.is_empty(), "{report:?}");
    for detail in &integrity {
        assert!(
            detail.contains("could not be checked"),
            "the reason has to be the one that happened: {detail}"
        );
        assert!(
            !detail.contains("failed its integrity check"),
            "and not the one that did not: {detail}"
        );
    }
    for detail in integrity {
        assert!(report.issues.contains(detail), "{report:?}");
    }
}

/// No sentence doctor prints carries the indentation of the code it lives in.
///
/// A message written across two lines of Rust keeps every space of the second
/// line unless the continuation is exact, and the result reads as a stutter:
/// `describes them, so                      nothing can be`. It has happened
/// five times in this codebase and four of them were caught by the guard over
/// the MCP hints — which does not see these, because `doctor`'s issues are
/// built where the check is made.
///
/// Every issue, from a store deliberately broken in every way the report knows
/// how to name.
#[test]
fn no_sentence_doctor_prints_carries_the_code_indentation_with_it() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("stutter.db"));
    let mut store = Store::open(config).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "A memory", "with a body"))
        .unwrap();

    store
        .connection()
        .execute_batch(
            "UPDATE observations SET normalized_hash = 'not the hash of anything';
             INSERT INTO observations_fts(observations_fts) VALUES('delete-all');
             INSERT INTO observations_exact(observations_exact) VALUES('delete-all');
             INSERT INTO prompts_fts(prompts_fts) VALUES('delete-all');",
        )
        .unwrap();

    let report = store.doctor().unwrap();
    assert!(!report.healthy, "the store was broken on purpose");
    assert!(report.issues.len() >= 2, "{:?}", report.issues);

    for issue in &report.issues {
        assert!(
            !issue.contains("   "),
            "a run of spaces inside a sentence is source indentation that escaped: {issue:?}"
        );
        assert!(
            !issue.contains('\n'),
            "an issue is one line, because it is printed in a list: {issue:?}"
        );
    }
    for check in &report.checks {
        if let Some(detail) = &check.detail {
            assert!(!detail.contains("   "), "{}: {detail:?}", check.code);
        }
    }
}

/// A hash that has stopped describing its memory is found, and put back.
///
/// The hash is what dedupe compares — a save whose body matches an existing one
/// bumps that row instead of writing a second — so a hash that no longer
/// matches its own content is a memory nothing can ever be deduplicated
/// against, silently and for good. A real store of 3,940 held three, all from
/// one project on one day, none of them ever revised, and the text their hashes
/// were taken of is in no row of that store.
///
/// Nothing noticed. This is the same kind of invariant as the index checks
/// beside it: two things the store keeps that have to agree.
#[test]
fn a_hash_that_stopped_describing_its_memory_is_found_and_put_back() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("hashes.db"));
    let mut store = Store::open(config).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let kept = store
        .add_observation(observation("s1", "Left alone", "a body nobody touched"))
        .unwrap()
        .observation;
    let broken = store
        .add_observation(observation("s1", "Broken", "a body whose hash will drift"))
        .unwrap()
        .observation;
    assert!(store.doctor().unwrap().healthy);

    store
        .connection()
        .execute(
            "UPDATE observations SET normalized_hash = 'not the hash of anything' WHERE id = ?1",
            rusqlite::params![broken.id],
        )
        .unwrap();

    let report = store.doctor().unwrap();
    assert!(!report.healthy);
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.code == "observation_hash_sync" && !check.ok),
        "{report:?}"
    );

    assert_eq!(store.recompute_stale_hashes().unwrap(), 1);
    assert!(store.doctor().unwrap().healthy);
    // And nothing else moved: the hash is derived, the body is the truth.
    let hash_of = |id: i64| -> String {
        store
            .connection()
            .query_row(
                "SELECT normalized_hash FROM observations WHERE id = ?1",
                rusqlite::params![id],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        hash_of(kept.id),
        crate::memory::normalize::normalized_hash(&kept.content)
    );
    assert_eq!(
        store.get_observation(broken.id).unwrap().content,
        broken.content
    );
    assert_eq!(store.recompute_stale_hashes().unwrap(), 0);
}

/// A lost trigger is named, put back, and the index caught up with the edits.
///
/// The triggers are the whole mechanism keeping a full-text index level with
/// its table: nothing else writes to one. A store that has lost them goes on
/// answering searches — with yesterday's words, for good, and without a word of
/// complaint. `observation_fts_sync` cannot see it, because it compares how
/// many rows each side holds and editing a memory leaves both counts alone.
#[test]
fn a_full_text_trigger_that_went_missing_is_named_and_put_back() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("triggers.db"));
    let mut store = Store::open(config).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let saved = store
        .add_observation(observation(
            "s1",
            "Un titulo cualquiera",
            "zurriagazo inicial",
        ))
        .unwrap()
        .observation;
    assert!(store.doctor().unwrap().healthy);

    store
        .connection()
        .execute_batch(
            "DROP TRIGGER obs_fts_update;
             DROP TRIGGER obs_exact_update;",
        )
        .unwrap();

    let report = store.doctor().unwrap();
    assert!(!report.healthy);
    let named = report
        .checks
        .iter()
        .find(|check| check.code == "full_text_triggers")
        .expect("the roll call is a check of its own");
    assert!(!named.ok, "{report:?}");
    let detail = named.detail.clone().unwrap_or_default();
    assert!(detail.contains("obs_fts_update"), "{detail:?}");
    assert!(detail.contains("obs_exact_update"), "{detail:?}");

    // The drift, before the repair: the edit reaches the row and not the index.
    store
        .update_observation(
            saved.id,
            None,
            crate::memory::model::UpdateObservation {
                content: Some("garrapinada posterior".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        store
            .search("garrapinada", SearchOptions::default())
            .unwrap()
            .len(),
        0,
        "with the trigger gone the new word cannot be in the index"
    );

    let restored = store.restore_full_text_triggers().unwrap();
    assert_eq!(restored, vec!["obs_fts_update", "obs_exact_update"]);
    store.rebuild_full_text_indexes().unwrap();
    assert!(store.doctor().unwrap().healthy);
    assert_eq!(
        store
            .search("garrapinada", SearchOptions::default())
            .unwrap()
            .len(),
        1,
        "the rebuild is what recovers the edits made while the trigger was gone"
    );

    assert!(store.restore_full_text_triggers().unwrap().is_empty());
}

/// Every trigger on the roll call has a definition the repair can find.
///
/// The two lists are kept in different languages — the names in Rust, the SQL
/// in the migrations — and a rename on one side would leave `--repair`
/// reporting a trigger restored that it never wrote.
#[test]
fn every_named_trigger_has_its_statement_in_a_migration() {
    for name in crate::store::schema::FULL_TEXT_TRIGGERS {
        let sql = crate::store::schema::full_text_trigger_sql(name)
            .unwrap_or_else(|| panic!("{name} is on the roll call with no definition behind it"));
        assert!(sql.starts_with(&format!("CREATE TRIGGER {name} ")), "{sql}");
        assert!(sql.ends_with("END;"), "{sql}");
    }
}

/// What `doctor` says can be repaired, `--repair` repairs — and it says so.
///
/// The flag exists because a report that can see a broken index and offer
/// nothing is only half a diagnosis. Then the two checks written after it named
/// the remedy in their own sentence and the five it was built for did not, so
/// the person whose hash had drifted was told what to run and the person whose
/// index had gone empty was told a row count and left to work it out.
///
/// Both halves are asserted here, because either alone is a promise with no
/// second end: every failing check names the flag, and running what the flag
/// runs leaves the store healthy.
#[test]
fn every_break_the_report_can_repair_names_the_flag_and_is_repaired_by_it() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("remedy.db"));
    let mut store = Store::open(config).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "A memory", "with a body"))
        .unwrap();
    store
        .add_prompt(crate::AddPrompt {
            session_id: "s1".to_owned(),
            content: "una pregunta cualquiera".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();

    // Every break `--repair` knows how to undo, at once: the three indexes
    // emptied under their own triggers, a hash that stopped describing its
    // memory, and two triggers gone.
    store
        .connection()
        .execute_batch(
            "UPDATE observations SET normalized_hash = 'not the hash of anything';
             INSERT INTO observations_fts(observations_fts) VALUES('delete-all');
             INSERT INTO observations_exact(observations_exact) VALUES('delete-all');
             INSERT INTO prompts_fts(prompts_fts) VALUES('delete-all');
             DROP TRIGGER obs_fts_update;
             DROP TRIGGER prompt_fts_update;",
        )
        .unwrap();

    let report = store.doctor().unwrap();
    assert!(!report.healthy, "the store was broken on purpose");
    let failed: Vec<&crate::memory::model::DoctorCheck> = report
        .checks
        .iter()
        .filter(|check| !check.ok && check.severity == crate::memory::model::DoctorSeverity::Error)
        .collect();
    assert!(failed.len() >= 5, "{:?}", report.checks);
    for check in &failed {
        let detail = check.detail.clone().unwrap_or_default();
        assert!(
            detail.contains("--repair"),
            "{} says what is wrong and not what to do: {detail:?}",
            check.code
        );
    }

    // And what it names is what puts it back, in the order the flag runs it.
    store.restore_full_text_triggers().unwrap();
    store.rebuild_full_text_indexes().unwrap();
    store.recompute_stale_hashes().unwrap();
    let report = store.doctor().unwrap();
    assert!(report.healthy, "{:?}", report.issues);
}

/// Two checks that were only ever seen passing.
///
/// `every_break_the_report_can_repair_names_the_flag_and_is_repaired_by_it`
/// covers the five `--repair` undoes. These two it does not: a foreign key
/// violation is asserted absent on a healthy store and never made to happen,
/// and the full-text integrity check has a test for the branch where it *could
/// not run* and none for the branch where it ran and found corruption. A check
/// nobody has seen fail is a check that may be watching nothing.
///
/// The two sentences are the point as much as the two failures. "Failed its
/// integrity check" and "could not be checked" are different states and calling
/// one the other is how a healthy store gets reported as corrupt.
#[test]
fn the_checks_that_are_only_ever_seen_passing_can_still_go_red() {
    // A row whose session is not there. `foreign_keys` is enforced on every
    // connection Leteo opens, so the violation has to be written past it —
    // which is exactly how one arrives in real life: something else wrote to
    // the file without turning it on.
    {
        let (_temp, mut store) = store();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store
            .add_observation(observation("s1", "A memory", "with a body"))
            .unwrap();
        assert!(store.doctor().unwrap().healthy, "healthy to begin with");

        store
            .connection()
            .execute_batch(
                "PRAGMA foreign_keys = OFF;
                 INSERT INTO observations (sync_id, session_id, type, title, content, scope)
                 VALUES ('obs-orphan', 'no-such-session', 'decision', 'Orphan', 'body', 'project');
                 PRAGMA foreign_keys = ON;",
            )
            .unwrap();
        let report = store.doctor().unwrap();
        let keys = report
            .checks
            .iter()
            .find(|check| check.code == "foreign_keys")
            .expect("the doctor reports foreign keys");
        assert!(
            !keys.ok,
            "an observation whose session does not exist is a violation: {report:?}"
        );
        assert!(
            keys.detail
                .as_ref()
                .is_some_and(|detail| detail.contains("foreign key")),
            "and it says which kind of fault it is: {:?}",
            keys.detail
        );
    }

    {
        // And an index whose shadow tables have lost a row: corruption that the
        // check runs and finds, rather than one it cannot look at.
        let (_temp, mut store) = store();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        for index in 0..4 {
            store
                .add_observation(observation(
                    "s1",
                    &format!("Memory {index}"),
                    "a body with words in it",
                ))
                .unwrap();
        }
        assert!(store.doctor().unwrap().healthy, "healthy to begin with");

        store
            .connection()
            .execute_batch(
                "DELETE FROM observations_fts_data
                 WHERE id = (SELECT MAX(id) FROM observations_fts_data);",
            )
            .unwrap();
        let report = store.doctor().unwrap();
        let integrity = report
            .checks
            .iter()
            .find(|check| check.code == "observation_fts_integrity")
            .expect("the doctor reports the observation index");
        assert!(
            !integrity.ok,
            "a mangled index is not a healthy one: {report:?}"
        );
        let detail = integrity.detail.clone().unwrap_or_default();
        assert!(
            detail.contains("failed its integrity check"),
            "the reason has to be the one that happened: {detail}"
        );
        assert!(
            !detail.contains("could not be checked"),
            "and not the one that did not: {detail}"
        );
    }
}

/// A merge refuses a shared key, and `doctor` still catches a store that has
/// one.
///
/// The invariant is one live memory per key, per project, per scope, because the
/// revision lookup finds it by exactly that triple. Merging two projects could
/// break it — each may have had its own memory under one key — and the merge
/// used to count the collisions, commit, and leave a store `doctor` calls
/// unhealthy; the count was one number in one reply that nothing mentioned
/// again. It refuses now and names the key (#515).
///
/// The check stays for the stores older builds left behind: their merges did
/// produce the pair. The fabricated move below stands in for one of those, which
/// is the only way to reach the state now that a merge will not make it. The
/// cost is not theoretical: the next save under that key revises whichever row
/// the lookup reaches first, and the other can never be revised by its own key
/// again.
#[test]
fn a_merge_that_would_share_a_key_is_refused_and_doctor_still_catches_one() {
    let (_temp, mut store) = store();
    let mut filed = Vec::new();
    for project in ["uno", "dos"] {
        store
            .create_session(&format!("s-{project}"), project, "C:/repo")
            .unwrap();
        filed.push(
            store
                .add_observation(AddObservation {
                    session_id: format!("s-{project}"),
                    kind: "decision".to_owned(),
                    title: format!("The {project} version"),
                    content: format!("what {project} had to say"),
                    tool_name: None,
                    project: Some(project.to_owned()),
                    scope: "project".to_owned(),
                    topic_key: Some("shared/key".to_owned()),
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation,
        );
    }
    let clean = store.doctor().unwrap();
    assert!(
        clean
            .checks
            .iter()
            .any(|check| check.code == "topic_key_uniqueness" && check.ok),
        "two projects with the same key are not a collision: {clean:?}"
    );

    // Nor is a deleted one beside a live one, which is the other half of what
    // the invariant says: the lookup that revises by key only ever sees the
    // live rows, so a tombstone under the same key collides with nothing.
    store
        .add_observation(AddObservation {
            session_id: "s-uno".to_owned(),
            kind: "decision".to_owned(),
            title: "One that was thrown away".to_owned(),
            content: "and left a tombstone under the key".to_owned(),
            tool_name: None,
            project: Some("uno".to_owned()),
            scope: "project".to_owned(),
            topic_key: Some("buried/key".to_owned()),
            prompt_sync_id: None,
        })
        .unwrap();
    let buried = live_under_key(&store, "buried/key")[0].0;
    store.delete_observation(buried, None, false).unwrap();
    store
        .add_observation(AddObservation {
            session_id: "s-uno".to_owned(),
            kind: "decision".to_owned(),
            title: "The one that took its place".to_owned(),
            content: "written under the same key afterwards".to_owned(),
            tool_name: None,
            project: Some("uno".to_owned()),
            scope: "project".to_owned(),
            topic_key: Some("buried/key".to_owned()),
            prompt_sync_id: None,
        })
        .unwrap();
    let with_a_tombstone = store.doctor().unwrap();
    assert!(
        with_a_tombstone
            .checks
            .iter()
            .any(|check| check.code == "topic_key_uniqueness" && check.ok),
        "a deleted memory does not share a key with a live one: {with_a_tombstone:?}"
    );

    let refused = store
        .merge_projects(&["dos".to_owned()], "uno")
        .unwrap_err();
    assert!(
        matches!(
            refused,
            StoreError::MergeTopicKeys {
                collisions: 1,
                ref keys,
                ..
            } if keys == "shared/key"
        ),
        "the merge names the key it would share: {refused}"
    );
    let after_refusal = store.doctor().unwrap();
    assert!(
        after_refusal
            .checks
            .iter()
            .any(|check| check.code == "topic_key_uniqueness" && check.ok),
        "the refused merge left the store as it was: {after_refusal:?}"
    );

    // What an older build left: the same merge, committed. One row moved by
    // hand is the state that build produced.
    store
        .connection
        .execute(
            "UPDATE observations SET project = 'uno' WHERE id = ?1",
            [filed[1].id],
        )
        .unwrap();
    let report = store.doctor().unwrap();
    let check = report
        .checks
        .iter()
        .find(|check| check.code == "topic_key_uniqueness")
        .expect("the doctor reports it");
    assert!(!check.ok, "and the state is caught: {report:?}");
    assert!(
        check
            .detail
            .as_ref()
            .is_some_and(|detail| detail.contains("unreachable by that key")),
        "naming what it costs: {:?}",
        check.detail
    );
    assert!(!report.healthy, "which is not a healthy store");

    // What it costs, driven rather than asserted: a save under the shared key
    // revises one of the two and the other is left where it is.
    let before: Vec<(i64, i64)> = live_under_key(&store, "shared/key");
    assert_eq!(before.len(), 2, "{before:?}");
    store
        .add_observation(AddObservation {
            session_id: "s-uno".to_owned(),
            kind: "decision".to_owned(),
            title: "A third version".to_owned(),
            content: "written after the merge".to_owned(),
            tool_name: None,
            project: Some("uno".to_owned()),
            scope: "project".to_owned(),
            topic_key: Some("shared/key".to_owned()),
            prompt_sync_id: None,
        })
        .unwrap();
    let after = live_under_key(&store, "shared/key");
    assert_eq!(after.len(), 2, "still two, and still one key: {after:?}");
    let revised = after
        .iter()
        .filter(|(id, revisions)| before.iter().any(|(was, had)| was == id && revisions > had))
        .count();
    assert_eq!(
        revised, 1,
        "one of them took the save and the other did not: {before:?} then {after:?}"
    );

    // A merge that brings no key is not refused by the pair it inherited: the
    // group was there before the merge, and the merge did not touch it. Every
    // earlier merge into this project was refused for it, naming an operation
    // that had moved nothing (#661).
    store
        .create_session("s-tercero", "tercero", "C:/repo")
        .unwrap();
    store
        .add_observation(AddObservation {
            session_id: "s-tercero".to_owned(),
            kind: "decision".to_owned(),
            title: "What tercero decided".to_owned(),
            content: "with no topic key at all".to_owned(),
            tool_name: None,
            project: Some("tercero".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap();
    let merged = store
        .merge_projects(&["tercero".to_owned()], "uno")
        .expect("a merge that brings no key is not the pair's doing");
    assert_eq!(merged.sources_merged, vec!["tercero".to_owned()]);
    let still_reported = store.doctor().unwrap();
    assert!(
        still_reported
            .checks
            .iter()
            .any(|check| check.code == "topic_key_uniqueness" && !check.ok),
        "and the pair is still the store's finding: {still_reported:?}"
    );

    // A merge that brings a third memory under the shared key is refused: it
    // does not create the group, but it makes the loss larger, which is the
    // same loss.
    store
        .create_session("s-cuatro", "cuatro", "C:/repo")
        .unwrap();
    store
        .add_observation(AddObservation {
            session_id: "s-cuatro".to_owned(),
            kind: "decision".to_owned(),
            title: "A fourth voice on the same key".to_owned(),
            content: "which the merge would add to the pair".to_owned(),
            tool_name: None,
            project: Some("cuatro".to_owned()),
            scope: "project".to_owned(),
            topic_key: Some("shared/key".to_owned()),
            prompt_sync_id: None,
        })
        .unwrap();
    let worse = store
        .merge_projects(&["cuatro".to_owned()], "uno")
        .unwrap_err();
    assert!(
        matches!(
            worse,
            StoreError::MergeTopicKeys {
                collisions: 1,
                ref keys,
                ..
            } if keys == "shared/key"
        ),
        "a merge that enlarges the pair names the key it shares: {worse}"
    );
    let untouched: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM observations
              WHERE deleted_at IS NULL AND ifnull(project, '') = 'cuatro'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(untouched, 1, "and nothing moved");

    // A merge that creates a pair on another key is refused for that key alone:
    // the pair it inherited is not this merge's doing, so it may not appear in
    // the number or in the names (#689).
    store.create_session("s-cinco", "cinco", "C:/repo").unwrap();
    for (index, title) in ["The first of cinco", "The second of cinco"]
        .iter()
        .enumerate()
    {
        store
            .add_observation(AddObservation {
                session_id: "s-cinco".to_owned(),
                kind: "decision".to_owned(),
                title: (*title).to_owned(),
                content: format!("what cinco had to say about {index}"),
                tool_name: None,
                project: Some("cinco".to_owned()),
                scope: "project".to_owned(),
                topic_key: Some(format!("cinco/key-{index}")),
                prompt_sync_id: None,
            })
            .unwrap();
    }
    store
        .connection()
        .execute(
            "UPDATE observations SET topic_key = 'fresh/key'
              WHERE ifnull(project, '') = 'cinco'",
            [],
        )
        .unwrap();
    let fresh = store
        .merge_projects(&["cinco".to_owned()], "uno")
        .unwrap_err();
    assert!(
        matches!(
            fresh,
            StoreError::MergeTopicKeys {
                collisions: 1,
                ref keys,
                ..
            } if keys == "fresh/key"
        ),
        "the pair the merge creates is the only one it names: {fresh}"
    );

    // The same key grown in two scopes is one key in the sentence. It used to be
    // counted per (key, scope) group and named per key, so this state said
    // "2 topic key(s) (shared/key)" (#689).
    store.create_session("s-seis", "seis", "C:/repo").unwrap();
    let mut other_scope = Vec::new();
    for index in 0..2 {
        other_scope.push(
            store
                .add_observation(AddObservation {
                    session_id: "s-seis".to_owned(),
                    kind: "decision".to_owned(),
                    title: format!("The other scope, {index}"),
                    content: "written in a second scope".to_owned(),
                    tool_name: None,
                    project: Some("seis".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: Some(format!("seis/key-{index}")),
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
                .id,
        );
    }
    for id in &other_scope {
        store
            .connection()
            .execute(
                "UPDATE observations SET project = 'uno', scope = 'global',
                 topic_key = 'shared/key' WHERE id = ?1",
                [id],
            )
            .unwrap();
    }
    store.create_session("s-siete", "siete", "C:/repo").unwrap();
    for scope in ["project", "global"] {
        store
            .add_observation(AddObservation {
                session_id: "s-siete".to_owned(),
                kind: "decision".to_owned(),
                title: format!("One more in the {scope} scope"),
                content: "which the merge would add to that group".to_owned(),
                tool_name: None,
                project: Some("siete".to_owned()),
                scope: scope.to_owned(),
                topic_key: Some("shared/key".to_owned()),
                prompt_sync_id: None,
            })
            .unwrap();
    }
    let both_scopes = store
        .merge_projects(&["siete".to_owned()], "uno")
        .unwrap_err();
    assert!(
        matches!(
            both_scopes,
            StoreError::MergeTopicKeys {
                collisions: 1,
                ref keys,
                ..
            } if keys == "shared/key"
        ),
        "one key grown in two scopes is one key: {both_scopes}"
    );

    // More keys than the sentence has room for: the number is all of them and
    // the list is five, so a reader is told both (#689).
    store.create_session("s-ocho", "ocho", "C:/repo").unwrap();
    let mut ocho = Vec::new();
    for index in 0..12 {
        ocho.push(
            store
                .add_observation(AddObservation {
                    session_id: "s-ocho".to_owned(),
                    kind: "decision".to_owned(),
                    title: format!("The voice {index} of ocho"),
                    content: "which the merge would pair up".to_owned(),
                    tool_name: None,
                    project: Some("ocho".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
                .id,
        );
    }
    for (index, pair) in ocho.chunks(2).enumerate() {
        for id in pair {
            store
                .connection()
                .execute(
                    "UPDATE observations SET topic_key = ?1 WHERE id = ?2",
                    rusqlite::params![format!("ocho/key-{index}"), id],
                )
                .unwrap();
        }
    }
    let many = store
        .merge_projects(&["ocho".to_owned()], "uno")
        .unwrap_err();
    let StoreError::MergeTopicKeys {
        collisions,
        ref keys,
        ..
    } = many
    else {
        panic!("the merge is refused for the keys it would pair: {many}");
    };
    assert_eq!(collisions, 6, "the number is every key it would pair");
    assert_eq!(
        keys.split(", ").count(),
        5,
        "and the list is cut where the sentence says it is: {keys}"
    );
    assert!(
        keys.starts_with("ocho/key-0"),
        "the keys are named in order: {keys}"
    );

    // A memory entering a scope where the key has no pair creates nothing: the
    // group holds one memory, and one is not a collision. Grouped by key alone
    // the key's total would grow and the merge would be refused for a pair no
    // scope holds (#699).
    store.create_session("s-nueve", "nueve", "C:/repo").unwrap();
    store
        .add_observation(AddObservation {
            session_id: "s-nueve".to_owned(),
            kind: "decision".to_owned(),
            title: "The only one in this scope".to_owned(),
            content: "under the key another scope shares".to_owned(),
            tool_name: None,
            project: Some("nueve".to_owned()),
            scope: "personal".to_owned(),
            topic_key: Some("shared/key".to_owned()),
            prompt_sync_id: None,
        })
        .unwrap();
    let allowed = store
        .merge_projects(&["nueve".to_owned()], "uno")
        .expect("a scope holding one memory under the key is not a pair");
    assert_eq!(allowed.sources_merged, vec!["nueve".to_owned()]);
    let alone: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM observations
              WHERE deleted_at IS NULL AND ifnull(project, '') = 'uno'
                AND scope = 'personal' AND topic_key = 'shared/key'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(alone, 1, "and it landed in the scope it came from");
}

/// The live memories under one key, as (id, revision_count).
fn live_under_key(store: &Store, key: &str) -> Vec<(i64, i64)> {
    let mut statement = store
        .connection()
        .prepare(
            "SELECT id, revision_count FROM observations
              WHERE topic_key = ?1 AND deleted_at IS NULL ORDER BY id",
        )
        .unwrap();
    let rows = statement
        .query_map([key], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap();
    rows.collect::<Result<Vec<_>, _>>().unwrap()
}

/// An import leaves the store as though the rows had been written one by one.
///
/// They are not: the full-text triggers come off first and the indexes are
/// built once at the end, because every insert otherwise tokenises a title and
/// a body through `porter unicode61` three times over. On a real store — 4,013
/// memories, 486 sessions, 1,198 prompts, 326 relations — that is 13.3 seconds
/// against 1.5.
///
/// So what has to be asserted is the *outcome*, which the speed must not have
/// changed: every trigger back, every index level with its rows, and the
/// memories findable by their own words. A store that imported without its
/// triggers restored answers searches with yesterday's words for ever, and
/// nothing about the import would have looked wrong.
#[test]
fn an_import_leaves_the_indexes_and_the_triggers_it_found() {
    let (_temp, mut source) = store();
    source.create_session("s1", "leteo", "C:/repo").unwrap();
    for index in 0..12 {
        source
            .add_observation(observation(
                "s1",
                &format!("Una memoria {index}"),
                &format!("con un cuerpo distinto sobre engranajes {index}"),
            ))
            .unwrap();
    }
    source
        .add_prompt(crate::AddPrompt {
            session_id: "s1".to_owned(),
            content: "una pregunta sobre engranajes".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();
    let exported = source.export().unwrap();

    let (_target_temp, mut target) = store();
    let result = target.import(&exported).unwrap();
    assert_eq!(result.observations_imported, 12, "{result:?}");

    // Every trigger the schema names, by name rather than by count.
    let missing = crate::store::schema::missing_full_text_triggers(target.connection()).unwrap();
    assert!(missing.is_empty(), "left without {missing:?}");

    // Every index level with its rows, which is what the rebuild is for.
    let report = target.doctor().unwrap();
    assert!(report.healthy, "{:?}", report.issues);

    // And findable, which is the only assertion that would notice an index
    // rebuilt from nothing at all.
    let found = target
        .search("engranajes", crate::SearchOptions::default())
        .unwrap();
    assert_eq!(found.len(), 10, "the imported memories are searchable");

    // The triggers work afterwards too: an index that was rebuilt and then left
    // untriggered goes stale from the next write, which no count taken now
    // would show.
    target
        .add_observation(observation(
            "s1",
            "Una escrita despues del import",
            "con la palabra zarandaja dentro",
        ))
        .unwrap();
    assert_eq!(
        target
            .search("zarandaja", crate::SearchOptions::default())
            .unwrap()
            .len(),
        1,
        "a write after the import reaches the index"
    );
}

/// An answer the settings file gives that Leteo is reading past is named.
///
/// Each field already falls back to its own default when it cannot be read, and
/// that is deliberate: hooks read this file on every event, so one typo must not
/// take the rest of the file with it, and a half-written file has to be survived
/// rather than reported. What it left was a person with no way to find out.
/// `"context_size": "slimm"` is answered with the default size and not a word,
/// and the sign of it is a context the wrong length three weeks later.
///
/// So the same reading is done once more, out loud, where somebody asks what is
/// wrong. Both spellings of the mistake are named: a value that is not one of
/// the accepted ones, and a key that is not one of the five — `contextsize`
/// without its underscore was read past exactly as quietly.
#[test]
fn a_setting_that_is_read_past_is_named() {
    let temp = TempDir::new().unwrap();
    let store = Store::open(StoreConfig::new(temp.path().join("settings.db"))).unwrap();
    let settings = temp.path().join("settings.json");
    let verdict = |store: &Store| -> crate::memory::model::DoctorCheck {
        store
            .doctor()
            .unwrap()
            .checks
            .into_iter()
            .find(|check| check.code == "settings_readable")
            .expect("the doctor reports it")
    };

    assert!(verdict(&store).ok, "no file is not a broken file");
    std::fs::write(
        &settings,
        r#"{"language":"español","context_size":"slim","voice":"quiet"}"#,
    )
    .unwrap();
    assert!(verdict(&store).ok, "and neither is one that reads");

    std::fs::write(
        &settings,
        r#"{"language":"español","context_size":"slimm"}"#,
    )
    .unwrap();
    let said = verdict(&store);
    assert!(!said.ok, "a size nobody offers is being read past");
    let detail = said.detail.clone().unwrap_or_default();
    assert!(
        detail.contains("context_size") && detail.contains("slimm"),
        "naming the field and what was in it: {detail}"
    );
    assert!(
        !detail.contains("language"),
        "and not the answer beside it, which still counts: {detail}"
    );

    std::fs::write(&settings, r#"{"contextsize":"slim"}"#).unwrap();
    let said = verdict(&store);
    assert!(!said.ok, "a key nobody reads is being read past");
    assert!(
        said.detail
            .as_ref()
            .is_some_and(|detail| detail.contains("contextsize")),
        "{:?}",
        said.detail
    );

    std::fs::write(
        &settings,
        r#"{"voice":"loud","interface":"klingon","language":"español"}"#,
    )
    .unwrap();
    let detail = verdict(&store).detail.unwrap_or_default();
    assert!(
        detail.contains("voice") && detail.contains("interface"),
        "both of them: {detail}"
    );

    // And a file that is not JSON is one entry rather than five, because there
    // is nothing in it to blame a field for.
    std::fs::write(&settings, "{ not json at all").unwrap();
    let detail = verdict(&store).detail.unwrap_or_default();
    assert!(detail.contains("not JSON"), "{detail}");
    assert!(!detail.contains("context_size"), "{detail}");

    // The reading itself is unchanged: what is named here is still read past
    // rather than refused, which is what a hook depends on.
    std::fs::write(&settings, r#"{"context_size":"slimm"}"#).unwrap();
    assert_eq!(
        crate::settings::load(temp.path()).context_size(),
        crate::settings::ContextSize::default(),
        "the default is used, exactly as before"
    );
}

/// A cloud configuration the servers ignore is named, and the store stays well.
///
/// `leteo mcp` and `leteo serve` used to propagate the parse error, so a typo in
/// an optional feature's file took away every memory tool with the reason on a
/// stream most hosts hide (#504). They start without replication now. This is
/// where the file that caused it is named — a warning, because every memory tool
/// works and the store is not broken.
#[test]
fn a_cloud_configuration_that_cannot_be_used_is_named_as_a_warning() {
    let temp = TempDir::new().unwrap();
    let store = Store::open(StoreConfig::new(temp.path().join("cloud.db"))).unwrap();
    let cloud = temp.path().join(crate::cloud::client::CLIENT_CONFIG_FILE);
    let verdict = |store: &Store| -> crate::memory::model::DoctorCheck {
        store
            .doctor()
            .unwrap()
            .checks
            .into_iter()
            .find(|check| check.code == "cloud_config")
            .expect("the doctor reports it")
    };

    assert!(verdict(&store).ok, "no file is not a broken file");

    std::fs::write(
        &cloud,
        r#"{"server":"https://memory.example.com","poll_interval_seconds":"60"}"#,
    )
    .unwrap();
    let said = verdict(&store);
    assert!(!said.ok, "a value the schema cannot read is named");
    assert_eq!(
        said.severity,
        crate::memory::model::DoctorSeverity::Warning,
        "the memories are all still served"
    );
    let detail = said.detail.clone().unwrap_or_default();
    assert!(detail.contains("could not be parsed"), "{detail}");
    assert!(detail.contains("cloud replication is off"), "{detail}");
    assert!(
        detail.contains(&cloud.display().to_string()),
        "naming the file to fix: {detail}"
    );

    let report = store.doctor().unwrap();
    assert!(
        report.healthy,
        "a warning leaves the store healthy: {:?}",
        report.issues
    );

    // Not JSON at all, and a path that cannot be read: each has its own
    // sentence, and none of them is `serde_json`'s wording, which the doctor
    // has no business promising.
    std::fs::write(&cloud, b"{ not json").unwrap();
    let said = verdict(&store);
    assert!(!said.ok, "a file that is not JSON is named");
    let detail = said.detail.clone().unwrap_or_default();
    assert!(detail.contains("could not be parsed"), "{detail}");
    assert!(detail.contains("cloud replication is off"), "{detail}");

    std::fs::remove_file(&cloud).unwrap();
    std::fs::create_dir(&cloud).unwrap();
    let said = verdict(&store);
    assert!(!said.ok, "a path that cannot be read is named");
    let detail = said.detail.clone().unwrap_or_default();
    assert!(detail.contains("could not be read"), "{detail}");
    assert!(detail.contains("cloud replication is off"), "{detail}");
    assert!(
        detail.contains(&cloud.display().to_string()),
        "naming the file to fix: {detail}"
    );
    std::fs::remove_dir(&cloud).unwrap();

    std::fs::write(&cloud, r#"{"server":"https://memory.example.com"}"#).unwrap();
    assert!(
        verdict(&store).ok,
        "a file that reads is not a problem, however incomplete the configuration"
    );
}

/// A memory filed under a word no filter can ask for is found and named.
///
/// The category is a search filter, and the save door folds an unknown word
/// onto `discovery` now — a memory nothing can filter to is a memory nothing
/// finds. A store written before that fold still holds the old words, and this
/// is where it is said, as a warning and not an error: the memories are there
/// and full-text search still reaches them.
///
/// Measured on a real store of 4,121: thirty-eight, under five words.
#[test]
fn a_type_no_filtered_search_can_name_is_reported_with_the_words() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("kinds.db"));
    let mut store = Store::open(config).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();

    // Every kind an agent is taught, plus the one Leteo writes itself, and the
    // check has nothing to say about any of them.
    for kind in crate::memory::rules::KINDS {
        let mut add = observation("s1", &format!("A {kind}"), "a body");
        add.kind = (*kind).to_owned();
        store.add_observation(add).unwrap();
    }
    let mut summary = observation("s1", "What the session was for", "a body");
    summary.kind = crate::memory::model::SESSION_SUMMARY.to_owned();
    store.add_observation(summary).unwrap();
    let report = store.doctor().unwrap();
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.code == "observation_type_searchable" && check.ok),
        "the eight and the summary are all filterable: {report:?}"
    );

    // Sized from the constant, and one word over it, or the cap this names is
    // one the fixture never reaches.
    let words = crate::store::diagnostics::UNSEARCHABLE_KIND_EXAMPLES + 1;
    for index in 0..words {
        // Descending counts, so the commonest word is named first and the
        // rarest is the one that falls off the end.
        for copy in 0..(words - index) {
            let mut add = observation("s1", &format!("Filed as w{index} no {copy}"), "a body");
            add.kind = "discovery".to_owned();
            store.add_observation(add).unwrap();
        }
    }
    // Behind the store's back: the save door folds an unknown word now, so
    // these are the rows a store written before that fold kept.
    for index in 0..words {
        store
            .connection
            .execute(
                &format!(
                    "UPDATE observations SET type = 'w{index}' WHERE title LIKE 'Filed as w{index} no %'"
                ),
                [],
            )
            .unwrap();
    }
    let expected: i64 = (1..=words as i64).sum();

    let report = store.doctor().unwrap();
    assert!(
        report.healthy,
        "a word no filter can name is a warning, not a broken store: {report:?}"
    );
    let check = report
        .checks
        .iter()
        .find(|check| check.code == "observation_type_searchable")
        .expect("the check is reported");
    assert!(!check.ok);
    assert_eq!(
        check.severity,
        crate::memory::model::DoctorSeverity::Warning
    );
    let detail = check.detail.as_deref().unwrap_or_default();
    assert!(
        detail.starts_with(&format!("{expected} memories")),
        "the total counts every memory, not every word: {detail}"
    );
    assert!(
        detail.contains("w0 (9)") && detail.contains("w7 (2)"),
        "the words are named with their counts, commonest first: {detail}"
    );
    assert!(
        !detail.contains("w8") && detail.contains("and 1 more word(s)"),
        "the published cap is the cap that is applied: {detail}"
    );
    // And the remedy names the eight it is asking for, from the one list.
    for kind in crate::memory::rules::KINDS {
        assert!(detail.contains(kind), "{kind} is missing from: {detail}");
    }
}

/// The project list is answered per project, not by reading every memory.
///
/// Grouping the whole table by project and taking `MAX(created_at)` per group
/// returns exactly the same names in exactly the same order as seventeen index
/// seeks do, which is why this sat here costing nine tenths of `stats` — 7.7 ms
/// of 9.4 on a real store of 4,121 memories — with every result-based test
/// green. So this one reads the plan.
///
/// What the plan must not do is walk the table. `idx_obs_project` holds the
/// project and nothing else, so a row of it costs a lookup for `deleted_at` and
/// `created_at`; `idx_obs_project_order` is `(project, datetime(created_at)
/// DESC, id DESC)` and has each project's newest memory first, which is the
/// whole answer in one seek.
#[test]
fn the_project_list_seeks_per_project_rather_than_reading_every_memory() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("projects.db"));
    let mut store = Store::open(config).unwrap();

    // Enough rows that the planner has something to prefer, and enough per
    // project that walking them is visibly the wrong shape.
    for project in ["alpha", "beta", "gamma", "delta"] {
        store
            .create_session(&format!("s-{project}"), project, "C:/repo")
            .unwrap();
        for index in 0..60 {
            let mut add = observation(
                &format!("s-{project}"),
                &format!("{project} memory {index}"),
                "a body",
            );
            add.project = Some(project.to_owned());
            store.add_observation(add).unwrap();
        }
    }

    let plan: Vec<String> = store
        .connection()
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            crate::store::diagnostics::PROJECTS_BY_RECENCY
        ))
        .unwrap()
        .query_map([], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let joined = plan.join("\n");
    assert!(
        joined.contains("COVERING INDEX idx_obs_project"),
        "the names come out of the index without touching the table:\n{joined}"
    );
    assert!(
        joined.contains("idx_obs_project_order"),
        "each project's newest memory is one seek into the ordered index:\n{joined}"
    );
    assert!(
        !joined.contains("SCAN observations"),
        "nothing here reads every memory:\n{joined}"
    );
}

/// And it says the same thing the old shape said, in the same order.
///
/// Newest first; a project every one of whose memories is deleted is not a
/// project this lists; and two projects whose newest memory lands on the same
/// timestamp come out by name rather than by whatever the scan happened to
/// produce.
#[test]
fn the_project_list_is_newest_first_and_leaves_out_the_ones_with_nothing_left() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("order.db"));
    let mut store = Store::open(config).unwrap();
    let write = |store: &mut Store, project: &str, title: &str, created: &str| -> i64 {
        store.create_session(project, project, "C:/repo").ok();
        let mut add = observation(project, title, "a body");
        add.project = Some(project.to_owned());
        let id = store.add_observation(add).unwrap().observation.id;
        store
            .connection()
            .execute(
                "UPDATE observations SET created_at = ?1 WHERE id = ?2",
                rusqlite::params![created, id],
            )
            .unwrap();
        id
    };

    write(&mut store, "oldest", "First", "2020-01-01 00:00:00");
    write(&mut store, "newest", "Last", "2030-01-01 00:00:00");
    // Two projects sharing a timestamp, so the tie-break is exercised rather
    // than assumed.
    write(&mut store, "zebra", "Tied", "2025-06-01 00:00:00");
    write(&mut store, "aardvark", "Tied too", "2025-06-01 00:00:00");
    let doomed = write(&mut store, "emptied", "Deleted", "2029-01-01 00:00:00");
    store.delete_observation(doomed, None, false).unwrap();
    // One that is still here, whose newest memory was deleted: it belongs where
    // its newest *live* memory puts it, which is last. Counting the deleted one
    // would put it second, and without this pair the clause that excludes it
    // from the maximum could be dropped with every test still green.
    write(&mut store, "pruned", "What is left", "2019-01-01 00:00:00");
    let recent = write(&mut store, "pruned", "Deleted since", "2029-06-01 00:00:00");
    store.delete_observation(recent, None, false).unwrap();

    assert_eq!(
        store.stats().unwrap().projects,
        vec![
            "newest".to_owned(),
            "aardvark".to_owned(),
            "zebra".to_owned(),
            "oldest".to_owned(),
            "pruned".to_owned()
        ]
    );

    // The tie above comes out by name, and on this build it would even without
    // being asked to: the distinct projects are read out of an index, so they
    // arrive alphabetically and the temporary sort keeps them that way. That is
    // the plan being helpful rather than the query being right, and a plan is
    // not a promise - so the clause is asserted where it is written.
    assert!(
        crate::store::diagnostics::PROJECTS_BY_RECENCY
            .trim_end()
            .ends_with("p.project"),
        "the last ordering key is the name, or two projects sharing a timestamp come out in \
         whatever order the plan happened to produce"
    );
}

/// The bounded list an agent reads keeps the order `stats` gives it, and counts
/// the cut.
///
/// `mem_stats` passes the store's own list ceiling, so this is the number that
/// bounds the reply; what the test protects is that the ceiling truncates rather
/// than reshapes, that the head is answered per project, and that the projects
/// it drops are counted rather than lost.
#[test]
fn the_bounded_project_list_keeps_the_stats_order_and_counts_the_rest() {
    let temp = TempDir::new().unwrap();
    let mut store = Store::open(StoreConfig::new(temp.path().join("bounded.db"))).unwrap();
    let write = |store: &mut Store, project: &str, created: &str| {
        store.create_session(project, project, "C:/repo").ok();
        let mut add = observation(project, "A memory", "a body");
        add.project = Some(project.to_owned());
        let id = store.add_observation(add).unwrap().observation.id;
        store
            .connection()
            .execute(
                "UPDATE observations SET created_at = ?1 WHERE id = ?2",
                rusqlite::params![created, id],
            )
            .unwrap();
    };

    write(&mut store, "oldest", "2020-01-01 00:00:00");
    write(&mut store, "middle", "2025-01-01 00:00:00");
    write(&mut store, "newest", "2030-01-01 00:00:00");

    // The order is `stats`'s, not this call's: `mem_stats` reads the names once
    // and answers the head of them, so the two must agree on it.
    let names = store.stats().unwrap().projects;
    assert_eq!(
        names,
        ["newest", "middle", "oldest"],
        "stats is newest first"
    );

    let (listed, omitted) = store.project_stats_for(&names, 2).unwrap();
    let answered: Vec<&str> = listed.iter().map(|project| project.name.as_str()).collect();
    assert_eq!(
        answered,
        ["newest", "middle"],
        "the head is answered in order"
    );
    assert_eq!(omitted, 1, "and the project the cut left out is counted");
    assert_eq!(
        listed[0].last_activity.as_deref(),
        Some("2030-01-01 00:00:00"),
        "each row carries the newest instant in its project"
    );

    let (all, none) = store.project_stats_for(&names, 20).unwrap();
    assert_eq!(all.len(), 3, "a ceiling above the count cuts nothing");
    assert_eq!(none, 0, "and reports nothing cut");
}

/// An imported export's types fold the way every other door folds them.
///
/// `manual` is `mem_save`'s default type, and an export written by a build
/// that stored it verbatim restores it verbatim — so the memory is filed under
/// a word no filtered search asks for and `doctor` reports the store unhealthy
/// for it. Reading the format back has to apply the rules writing it applies,
/// which is `normalize::kind` and nothing else.
#[test]
fn json_import_folds_types() {
    let (_temp, mut store) = store();
    let engram_export = r#"{
      "version": "0.1.0",
      "exported_at": "2026-07-28 17:00:39",
      "sessions": [
        {"id": "s1", "project": "interop", "directory": "C:/repo", "started_at": "2026-07-28 17:00:39"}
      ],
      "observations": [
        {"id": 1, "sync_id": "obs-bug", "session_id": "s1", "type": "bug",
         "title": "An unnormalised bug", "content": "body", "project": "interop",
         "scope": "project", "revision_count": 1, "duplicate_count": 1,
         "created_at": "2026-07-28 17:00:39", "updated_at": "2026-07-28 17:00:39"},
        {"id": 2, "sync_id": "obs-manual", "session_id": "s1", "type": "manual",
         "title": "An unnormalised manual", "content": "body", "project": "interop",
         "scope": "project", "revision_count": 1, "duplicate_count": 1,
         "created_at": "2026-07-28 17:00:40", "updated_at": "2026-07-28 17:00:40"}
      ],
      "prompts": null
    }"#;

    store.import_json(engram_export).unwrap();

    let kinds: Vec<(String, String)> = store
        .connection()
        .prepare("SELECT sync_id, type FROM observations ORDER BY sync_id")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        kinds,
        vec![
            ("obs-bug".to_owned(), "bugfix".to_owned()),
            ("obs-manual".to_owned(), "discovery".to_owned())
        ]
    );
}

/// An import bounds the fields a save bounds, and refuses an id it cannot use.
///
/// The title was the body's bound here too, and a project name was folded but
/// never sized, so restoring a file written before the bound planted a 60 KB
/// name in every table at once. The session id is the one that cannot be cut:
/// it names a state file, and a cut id is a different session — so the import
/// says which id is unusable instead of splitting the store in two.
#[test]
fn an_import_bounds_the_title_and_the_project_and_refuses_an_unusable_id() {
    let (_temp, mut store) = store();
    let long_title = "t".repeat(crate::memory::normalize::TITLE_MAX_BYTES + 500);
    let long_project = "p".repeat(crate::memory::normalize::PROJECT_MAX_BYTES + 500);
    let export = serde_json::json!({
        "version": "0.1.0",
        "exported_at": "2026-07-28 17:00:39",
        "sessions": [
            {"id": "s1", "project": long_project, "directory": "/repo",
             "started_at": "2026-07-28 17:00:39"}
        ],
        "observations": [
            {"id": 1, "sync_id": "obs-long", "session_id": "s1", "type": "decision",
             "title": long_title, "content": "body", "project": long_project,
             "scope": "project", "revision_count": 1, "duplicate_count": 1,
             "created_at": "2026-07-28 17:00:39", "updated_at": "2026-07-28 17:00:39"}
        ],
        "prompts": [
            {"id": 1, "sync_id": "prompt-long", "session_id": "s1",
             "content": "why?", "project": long_project,
             "created_at": "2026-07-28 17:00:39"}
        ]
    })
    .to_string();
    store.import_json(&export).unwrap();

    let expected = "p".repeat(crate::memory::normalize::PROJECT_MAX_BYTES);
    for table in ["sessions", "observations", "prompts"] {
        let project: String = store
            .connection()
            .query_row(&format!("SELECT project FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(project, expected, "{table} kept a project past the bound");
    }
    let title: String = store
        .connection()
        .query_row("SELECT title FROM observations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        title.len(),
        crate::memory::normalize::TITLE_MAX_BYTES,
        "the title is cut to its own bound"
    );

    let unusable = "s".repeat(crate::memory::normalize::SESSION_ID_MAX_BYTES + 1);
    let export = serde_json::json!({
        "version": "0.1.0",
        "exported_at": "2026-07-28 17:00:39",
        "sessions": [
            {"id": unusable, "project": "leteo", "directory": "/repo",
             "started_at": "2026-07-28 17:00:39"}
        ],
        "observations": null,
        "prompts": null
    })
    .to_string();
    let refused = store.import_json(&export);
    assert!(
        matches!(refused, Err(StoreError::InvalidParameter(_))),
        "{refused:?}"
    );
}

/// `doctor --repair` folds the types an older adoption copied verbatim.
///
/// The fold is the same `normalize::kind` the save door uses, so the repair and
/// the door agree: every word outside the vocabulary lands on `discovery`. No
/// migration: a released one is never edited, and a new one would run once and
/// leave every store opened before it unrepaired.
#[test]
fn a_repair_folds_the_types_the_save_door_folds() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for title in ["A bug", "A manual", "An implementation"] {
        store
            .add_observation(observation("s1", title, "body"))
            .unwrap();
    }
    store
        .connection()
        .execute_batch(
            "UPDATE observations SET type = 'bug' WHERE title = 'A bug';
             UPDATE observations SET type = 'manual' WHERE title = 'A manual';
             -- Mixed case folds too: `kind` lowercases before it decides.
             UPDATE observations SET type = 'Implementation' WHERE title = 'An implementation';",
        )
        .unwrap();

    assert_eq!(store.fold_observation_types().unwrap(), 3);
    let kinds: Vec<String> = store
        .connection()
        .prepare("SELECT type FROM observations ORDER BY title")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        kinds,
        vec![
            "bugfix".to_owned(),
            "discovery".to_owned(),
            "discovery".to_owned()
        ],
        "every synonym and every unknown word moves onto a documented kind"
    );
    assert_eq!(
        store.fold_observation_types().unwrap(),
        0,
        "a second repair is a no-op"
    );
}

/// The counts are of live memories, grouped by the language each was written
/// under, in code order.
#[test]
fn the_language_counts_are_of_live_memories_under_the_language_they_were_written_in() {
    let temp = TempDir::new().unwrap();
    let mut spanish = StoreConfig::new(temp.path().join("leteo.db"));
    spanish.memory_language = Some(crate::settings::Interface::Spanish);
    let mut store = Store::open(spanish).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Ejecuta el cron", "Cada noche."))
        .unwrap();
    store
        .add_observation(observation("s1", "Otra nota", "Cada día."))
        .unwrap();
    drop(store);

    let mut english = StoreConfig::new(temp.path().join("leteo.db"));
    english.memory_language = Some(crate::settings::Interface::English);
    let mut store = Store::open(english).unwrap();
    store
        .add_observation(observation("s1", "Runs the nightly job", "Every night."))
        .unwrap();

    assert_eq!(
        store.stem_language_counts().unwrap(),
        vec![("en".to_owned(), 1), ("es".to_owned(), 2)],
        "a row is counted under the language it was written in, not the one in force"
    );

    store
        .connection
        .execute(
            "UPDATE observations SET deleted_at = ?1 WHERE title = 'Otra nota'",
            [crate::timestamp::now()],
        )
        .unwrap();
    assert_eq!(
        store.stem_language_counts().unwrap(),
        vec![("en".to_owned(), 1), ("es".to_owned(), 1)],
        "a deleted memory is not one a change of language leaves behind"
    );
}

/// The language the connection records a new memory under is the one it was
/// opened with, not whatever the setting says later.
#[test]
fn the_store_reports_the_language_it_records_a_new_memory_under() {
    let temp = TempDir::new().unwrap();
    let mut config = StoreConfig::new(temp.path().join("leteo.db"));
    config.memory_language = Some(crate::settings::Interface::Spanish);
    let spanish = Store::open(config).unwrap();
    assert_eq!(
        spanish.memory_language(),
        crate::settings::Interface::Spanish
    );
    drop(spanish);

    // No override: the setting beside the database answers, and a store with
    // none is English.
    let (_other, plain) = store();
    assert_eq!(plain.memory_language(), crate::settings::Interface::English);
    assert!(plain.stem_language_counts().unwrap().is_empty());
}

/// A store in two languages is reported, not repaired: the rows keep the
/// language they were written in, so `doctor` says how many of each as
/// information and never as a fault.
#[test]
fn a_store_whose_rows_are_not_in_the_memory_language_is_reported_as_information() {
    let temp = TempDir::new().unwrap();
    let mut spanish = StoreConfig::new(temp.path().join("leteo.db"));
    spanish.memory_language = Some(crate::settings::Interface::Spanish);
    let mut store = Store::open(spanish).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Ejecuta el cron", "Cada noche."))
        .unwrap();
    store
        .add_observation(observation("s1", "Otra nota", "Cada día."))
        .unwrap();
    drop(store);

    // Reopened under English, which is what a change of the setting does.
    let mut english = StoreConfig::new(temp.path().join("leteo.db"));
    english.memory_language = Some(crate::settings::Interface::English);
    let store = Store::open(english).unwrap();

    let report = store.doctor().unwrap();
    let check = report
        .checks
        .iter()
        .find(|check| check.code == "memory_language")
        .expect("the language check is part of the report");
    assert!(check.ok, "two languages is not a fault: {check:?}");
    assert_eq!(check.severity, crate::memory::model::DoctorSeverity::Info);
    let detail = check.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("2 in es"),
        "the count is per language: {detail}"
    );
    assert!(
        detail.contains("written in en"),
        "and names what a new row gets: {detail}"
    );
    assert!(report.healthy, "a split store is healthy: {report:?}");
}

/// A store whose rows are all in the language in force has nothing to say.
#[test]
fn a_store_whose_rows_are_all_in_the_memory_language_is_not_reported() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Runs the nightly job", "Every night."))
        .unwrap();

    let report = store.doctor().unwrap();
    let check = report
        .checks
        .iter()
        .find(|check| check.code == "memory_language")
        .expect("the language check is part of the report");
    assert!(check.ok);
    assert_eq!(check.severity, crate::memory::model::DoctorSeverity::Info);
    assert_eq!(
        check.detail, None,
        "nothing is said when nothing is left behind"
    );
}

/// Makes every statement that reads `column` of `table` fail to prepare, the way
/// a damaged page or a lost permission would, without touching a real store.
/// The name `sqlite_master` is matched by prefix because SQLite reports it as
/// either `sqlite_master` or `sqlite_schema`.
fn forbid_reading(store: &Store, table: &'static str, column: &'static str) {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    store
        .connection()
        .authorizer(Some(move |context: AuthContext<'_>| match context.action {
            AuthAction::Read {
                table_name,
                column_name,
            } if (table_name == table || (table == "sqlite_" && table_name.starts_with(table)))
                && (column_name == column || column.is_empty()) =>
            {
                Authorization::Deny
            }
            _ => Authorization::Allow,
        }))
        .unwrap();
}

/// A check whose query failed says it could not run, and does not pass.
///
/// Each of these used to turn its error into the answer a healthy store gives —
/// zero shared keys, no unfiled kinds, no stale hashes, no missing triggers — so
/// a store that could not be read was reported as one with nothing wrong. The
/// verdict is unhealthy, as it is for an index that could not be checked, and
/// the sentence says which of the two it was.
#[test]
fn a_check_whose_query_failed_says_it_could_not_run_and_does_not_pass() {
    let cases: [(&str, &'static str, &'static str); 5] = [
        ("topic_key_uniqueness", "observations", "topic_key"),
        ("observation_type_searchable", "observations", "type"),
        ("observation_hash_sync", "observations", "normalized_hash"),
        ("full_text_triggers", "sqlite_", ""),
        ("observation_stems_sync", "observations", "id"),
    ];
    for (code, table, column) in cases {
        let (_temp, mut store) = store();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store
            .add_observation(observation("s1", "A memory", "with a body"))
            .unwrap();
        assert!(store.doctor().unwrap().healthy, "healthy to begin with");

        forbid_reading(&store, table, column);
        let (report, _) = store.doctor_scoped(Some(code), None).unwrap();
        let check = report
            .checks
            .iter()
            .find(|check| check.code == code)
            .unwrap_or_else(|| panic!("{code} is reported"));
        assert!(
            !check.ok,
            "{code} read a failed query as a pass: {report:?}"
        );
        assert_eq!(
            check.severity,
            crate::memory::model::DoctorSeverity::Error,
            "{code}"
        );
        let detail = check.detail.clone().unwrap_or_default();
        assert!(
            detail.contains("could not be checked"),
            "{code} has to say it did not run: {detail}"
        );
        assert!(!report.healthy, "{code}: {report:?}");
        assert!(report.issues.contains(&detail), "{code}: {report:?}");
    }
}

fn assert_could_not_be_checked(store: &Store, code: &str) {
    let (report, _) = store.doctor_scoped(Some(code), None).unwrap();
    let check = report
        .checks
        .iter()
        .find(|check| check.code == code)
        .unwrap_or_else(|| panic!("{code} is reported"));
    assert!(!check.ok, "{code} passed without running: {report:?}");
    let detail = check.detail.clone().unwrap_or_default();
    assert!(
        detail.contains("could not be checked"),
        "{code} has to say it did not run: {detail}"
    );
    assert!(
        !detail.contains("-1"),
        "{code} printed a sentinel as a count: {detail}"
    );
    assert!(!report.healthy, "{code}: {report:?}");
}

/// The three sync checks used to compare the table against a count that was
/// `-1` when the shadow table could not be read, and reported the mismatch
/// `fts=-1` instead of saying the count could not be taken.
#[test]
fn a_full_text_row_count_that_failed_is_not_reported_as_a_mismatch() {
    let cases = [
        ("observation_fts_sync", "observations_fts_docsize"),
        ("observation_exact_fts_sync", "observations_exact_docsize"),
        ("prompt_fts_sync", "prompts_fts_docsize"),
        ("observation_stems_sync", "observations_stemmed_docsize"),
    ];
    for (code, shadow) in cases {
        let (_temp, mut store) = store();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store
            .add_observation(observation("s1", "A memory", "with a body"))
            .unwrap();
        assert!(store.doctor().unwrap().healthy, "healthy to begin with");

        forbid_reading(&store, shadow, "");
        assert_could_not_be_checked(&store, code);
    }
}

/// `entries` used to turn any `read_dir` failure into an empty list, so a spool
/// nobody could read was reported as nothing waiting. A file where the
/// directory should be fails the listing for every user, root included, which a
/// permission bit would not.
#[cfg(unix)]
#[test]
fn a_spool_that_cannot_be_listed_says_it_could_not_be_checked() {
    let (_temp, store) = store();
    let spool = crate::hooks::spool::directory(store.data_dir());
    std::fs::create_dir_all(spool.parent().unwrap()).unwrap();
    std::fs::write(&spool, "not a directory").unwrap();

    assert_could_not_be_checked(&store, "hook_spool");
}

#[test]
fn a_spool_that_does_not_exist_is_an_empty_one() {
    let (_temp, store) = store();
    let (report, _) = store.doctor_scoped(Some("hook_spool"), None).unwrap();
    assert!(report.checks[0].ok, "{report:?}");
}

/// `settings::load` falls back to the defaults for a file it cannot read, and
/// `ignored` used to answer that with an empty list, so `settings_readable`
/// passed on a file nothing was reading.
#[cfg(unix)]
#[test]
fn a_settings_file_that_cannot_be_read_says_it_could_not_be_checked() {
    let (_temp, store) = store();
    std::fs::create_dir(crate::settings::path_in(store.data_dir())).unwrap();

    assert_could_not_be_checked(&store, "settings_readable");
}

/// A memory with no hash at all is one nothing can be deduplicated against.
///
/// A database adopted from an early Engram schema gets the column added
/// nullable and never filled, and the check used to read the column as a
/// non-null string, so those rows were dropped from the count and `--repair`
/// skipped the same rows: a stale hash was reported as no hash problem.
#[test]
fn a_memory_with_no_hash_counts_as_stale_and_is_repaired() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = store
        .add_observation(observation(
            "s1",
            "Never hashed",
            "a body from before hashes",
        ))
        .unwrap()
        .observation;
    assert!(store.doctor().unwrap().healthy, "healthy to begin with");

    store
        .connection()
        .execute(
            "UPDATE observations SET normalized_hash = NULL WHERE id = ?1",
            rusqlite::params![memory.id],
        )
        .unwrap();

    let report = store.doctor().unwrap();
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.code == "observation_hash_sync" && !check.ok),
        "{report:?}"
    );

    assert_eq!(store.recompute_stale_hashes().unwrap(), 1);
    assert!(store.doctor().unwrap().healthy);
    let hash: String = store
        .connection()
        .query_row(
            "SELECT normalized_hash FROM observations WHERE id = ?1",
            rusqlite::params![memory.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        hash,
        crate::memory::normalize::normalized_hash(&memory.content)
    );
}

/// A repair that could not read a row or write a hash says so, instead of
/// returning the count of the ones it did reach.
///
/// `doctor --repair` prints this number as what was put back, so an `Ok` that
/// left rows alone would report a store as repaired that it had not touched.
#[test]
fn a_hash_repair_that_could_not_read_or_write_says_so() {
    let (_temp, mut unreadable) = store();
    unreadable.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = unreadable
        .add_observation(observation("s1", "Unreadable body", "a body"))
        .unwrap()
        .observation;
    unreadable
        .connection()
        .execute(
            "UPDATE observations SET normalized_hash = x'ff00' WHERE id = ?1",
            rusqlite::params![memory.id],
        )
        .unwrap();
    assert!(
        unreadable.recompute_stale_hashes().is_err(),
        "a row whose hash cannot be read was skipped and the repair reported success"
    );

    let (_temp, mut unwritable) = store();
    unwritable.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = unwritable
        .add_observation(observation("s1", "Unwritable hash", "a body"))
        .unwrap()
        .observation;
    unwritable
        .connection()
        .execute(
            "UPDATE observations SET normalized_hash = NULL WHERE id = ?1",
            rusqlite::params![memory.id],
        )
        .unwrap();
    {
        use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
        unwritable
            .connection()
            .authorizer(Some(|context: AuthContext<'_>| match context.action {
                AuthAction::Update {
                    table_name,
                    column_name,
                } if table_name == "observations" && column_name == "normalized_hash" => {
                    Authorization::Deny
                }
                _ => Authorization::Allow,
            }))
            .unwrap();
    }
    assert!(
        unwritable.recompute_stale_hashes().is_err(),
        "a hash that could not be written was counted as put back"
    );
}

/// Runs git in `directory` and returns what it printed. These tests need git, as
/// the suite does everywhere it runs: a test that skipped without it would be
/// one that checks nothing on the machine that most needs the answer.
fn git_in(directory: &std::path::Path, arguments: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(directory)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
        ])
        .args(arguments)
        .output()
        .expect("these tests need git on the PATH");
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A repository holding one commit and one file, and the commit's name.
fn repository_with_one_commit(temp: &TempDir) -> (std::path::PathBuf, String) {
    let root = temp.path().join("cited-repo");
    std::fs::create_dir_all(root.join("src")).unwrap();
    git_in(&root, &["init", "--quiet"]);
    std::fs::write(root.join("src").join("kept.rs"), "fn main() {}\n").unwrap();
    git_in(&root, &["add", "."]);
    git_in(&root, &["commit", "--quiet", "-m", "first"]);
    let commit = git_in(&root, &["rev-parse", "HEAD"]);
    (root, commit)
}

fn save_in(store: &mut Store, project: &str, scope: &str, content: &str) -> i64 {
    let session = format!("session-of-{project}");
    store.create_session(&session, project, "dir").unwrap();
    store
        .add_observation(AddObservation {
            project: Some(project.to_owned()),
            scope: scope.to_owned(),
            ..observation(&session, &format!("a note {content}"), content)
        })
        .unwrap()
        .observation
        .id
}

fn citations_check(
    store: &Store,
    directory: &std::path::Path,
    project: Option<&str>,
) -> crate::memory::model::DoctorCheck {
    let scope = crate::citations::Scope {
        directory: directory.to_path_buf(),
        project: project.map(str::to_owned),
    };
    let (report, _) = store
        .doctor_scoped_citing(Some(DoctorCheck::STALE_CITATIONS), None, Some(&scope))
        .unwrap();
    assert_eq!(report.checks.len(), 1, "{report:?}");
    assert!(
        report.healthy,
        "stale citations say nothing about the store: {report:?}"
    );
    report.checks.into_iter().next().unwrap()
}

#[test]
fn the_check_names_the_memory_citing_a_commit_that_resolves_to_nothing() {
    let temp = TempDir::new().unwrap();
    let (root, commit) = repository_with_one_commit(&temp);
    let project = crate::project::detect_project(&root).project;
    let (_store_dir, mut store) = store();

    let live = save_in(
        &mut store,
        &project,
        "project",
        &format!("fixed in {commit}"),
    );
    let dead = save_in(
        &mut store,
        &project,
        "project",
        &format!("fixed in {}", "0".repeat(40)),
    );

    let check = citations_check(&store, &root, None);
    let detail = check.detail.clone().unwrap_or_default();
    assert!(!check.ok, "{check:?}");
    assert_eq!(check.severity, DoctorSeverity::Warning, "{check:?}");
    assert!(
        detail.contains(&format!("Memory ids: {dead}.")),
        "only the memory citing forty zeros is named: {detail}"
    );
    assert!(
        detail.starts_with("1 of 2 memories") && detail.contains("1 of 2 commit(s)"),
        "{detail}"
    );
    assert_ne!(live, dead);
}

#[test]
fn a_cited_path_is_stale_once_it_is_gone_and_an_unreachable_commit_still_resolves() {
    let temp = TempDir::new().unwrap();
    let (root, commit) = repository_with_one_commit(&temp);
    let tree = git_in(&root, &["rev-parse", "HEAD^{tree}"]);
    // A commit nothing points at: in the object database, reachable from nowhere.
    let dangling = git_in(&root, &["commit-tree", &tree, "-m", "orphan"]);
    let project = crate::project::detect_project(&root).project;
    let (_store_dir, mut store) = store();
    // An abbreviation is only read when it has a digit and a letter, and a
    // random hash starts with only digits once in a few hundred.
    let short = (7..40)
        .map(|length| &commit[..length])
        .find(|prefix| {
            prefix.bytes().any(|byte| byte.is_ascii_digit())
                && prefix.bytes().any(|byte| byte.is_ascii_lowercase())
        })
        .unwrap();

    save_in(
        &mut store,
        &project,
        "project",
        &format!("see `{short}` and `src/kept.rs:1-3` and commit {dangling}"),
    );
    let check = citations_check(&store, &root, None);
    assert!(check.ok, "everything cited resolves: {check:?}");
    assert!(
        check
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("2 commit(s) and 1 path(s)")),
        "{check:?}"
    );

    let gone = save_in(
        &mut store,
        &project,
        "project",
        "it lived in `src/removed.rs`",
    );
    let check = citations_check(&store, &root, None);
    let detail = check.detail.unwrap_or_default();
    assert!(
        detail.contains(&format!("Memory ids: {gone}.")) && detail.contains("1 of 2 path(s)"),
        "{detail}"
    );
}

#[test]
fn only_the_project_memories_of_the_detected_project_are_read() {
    let temp = TempDir::new().unwrap();
    let (root, _) = repository_with_one_commit(&temp);
    let project = crate::project::detect_project(&root).project;
    let (_store_dir, mut store) = store();
    let dead = format!("fixed in {}", "0".repeat(40));

    save_in(&mut store, &project, "personal", &dead);
    save_in(&mut store, "another-project", "project", &dead);

    let check = citations_check(&store, &root, None);
    assert!(check.ok, "{check:?}");
    assert!(
        check
            .detail
            .as_deref()
            .is_some_and(|detail| detail.starts_with("0 memories")),
        "nothing of this project at project scope was there to read: {check:?}"
    );
}

#[test]
fn the_check_says_it_could_not_run_instead_of_passing() {
    let temp = TempDir::new().unwrap();
    let (root, _) = repository_with_one_commit(&temp);
    let (_store_dir, mut store) = store();
    let project = crate::project::detect_project(&root).project;
    save_in(
        &mut store,
        &project,
        "project",
        &format!("x {}", "0".repeat(40)),
    );

    let outside = temp.path().join("not-a-repository");
    std::fs::create_dir_all(&outside).unwrap();
    let nowhere = citations_check(&store, &outside, None);
    assert!(!nowhere.ok, "{nowhere:?}");
    assert!(
        nowhere
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("could not be checked")
                && detail.contains("not inside a git repository")),
        "{nowhere:?}"
    );

    // A `.git` that links into nothing is a repository nobody can name, so the
    // project of the directory is a folder's name standing in for an answer.
    let broken = temp.path().join("broken-link");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(
        broken.join(".git"),
        format!(
            "gitdir: {}\n",
            temp.path()
                .join("gone")
                .join("worktrees")
                .join("x")
                .display()
        ),
    )
    .unwrap();
    let guessed = citations_check(&store, &broken, None);
    assert!(!guessed.ok, "{guessed:?}");
    assert!(
        guessed.detail.as_deref().is_some_and(
            |detail| detail.contains("could not be checked") && detail.contains("only a guess")
        ),
        "{guessed:?}"
    );

    let elsewhere = citations_check(&store, &root, Some("some-other-project"));
    assert!(!elsewhere.ok, "{elsewhere:?}");
    assert!(
        elsewhere
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("could not be checked")
                && detail.contains("belongs to project")),
        "{elsewhere:?}"
    );
}

#[test]
fn the_citations_check_is_in_a_report_only_when_it_is_asked_for() {
    let temp = TempDir::new().unwrap();
    let (root, _) = repository_with_one_commit(&temp);
    let (_store_dir, store) = store();

    let (without, _) = store.doctor_scoped(None, None).unwrap();
    assert!(
        without
            .checks
            .iter()
            .all(|check| check.code != DoctorCheck::STALE_CITATIONS)
    );

    let scope = crate::citations::Scope {
        directory: root,
        project: None,
    };
    let (with, _) = store
        .doctor_scoped_citing(None, None, Some(&scope))
        .unwrap();
    assert_eq!(with.checks.len(), DoctorCheck::CODES.len());
    assert!(
        with.checks
            .iter()
            .any(|check| check.code == DoctorCheck::STALE_CITATIONS)
    );
}

/// A cycle of judged `supersedes` hides every memory on it, and `doctor` says
/// so — one answer per pair, so the way out is a memory at a time.
///
/// Written past the door on purpose: the door refuses to close one now, which
/// is exactly why this check exists. A store written by a build that did not
/// refuse it would otherwise stay silent, and the memories would stay
/// unreachable behind a relation nobody looks at.
#[test]
fn a_supersedes_cycle_is_reported_and_answering_not_conflict_ends_it() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memories: Vec<Observation> = ["One", "Two", "Three"]
        .into_iter()
        .map(|title| {
            store
                .add_observation(observation("s1", title, "the body"))
                .unwrap()
                .observation
        })
        .collect();
    for (index, memory) in memories.iter().enumerate() {
        let next = &memories[(index + 1) % memories.len()];
        store
            .connection
            .execute(
                "INSERT INTO memory_relations
                     (sync_id, source_id, target_id, relation, judgment_status)
                     VALUES (?1, ?2, ?3, ?4, 'judged')",
                params![
                    format!("rel-{index}"),
                    memory.sync_id,
                    next.sync_id,
                    RELATION_SUPERSEDES
                ],
            )
            .unwrap();
    }

    let hidden = store
        .recent_observations(Some("leteo"), None, false)
        .unwrap();
    assert!(
        hidden.is_empty(),
        "every memory on the cycle is hidden: {hidden:?}"
    );

    let report = store.doctor().unwrap();
    let check = report
        .checks
        .iter()
        .find(|check| check.code == "supersession_cycles")
        .expect("the doctor reports it");
    assert!(!check.ok, "and the finding is there: {report:?}");
    assert!(
        check
            .detail
            .as_ref()
            .is_some_and(|detail| detail.contains("supersede themselves")),
        "naming what it costs: {:?}",
        check.detail
    );

    for index in 0..memories.len() {
        store
            .judge_relation(JudgeRelationParams {
                judgment_id: format!("rel-{index}"),
                relation: RELATION_NOT_CONFLICT.to_owned(),
                marked_by_actor: "agent".to_owned(),
                marked_by_kind: "agent".to_owned(),
                ..JudgeRelationParams::default()
            })
            .unwrap();
    }
    let titles = store
        .recent_observations(Some("leteo"), None, false)
        .unwrap()
        .into_iter()
        .map(|memory| memory.title)
        .collect::<Vec<_>>();
    assert_eq!(
        titles.len(),
        3,
        "each answer brings one memory back: {titles:?}"
    );
    let after = store.doctor().unwrap();
    assert!(
        after
            .checks
            .iter()
            .any(|check| check.code == "supersession_cycles" && check.ok),
        "{after:?}"
    );
}

/// A judged `supersedes` from a memory to itself hides the only memory it
/// names, which reads from the outside as a memory somebody deleted.
#[test]
fn a_relation_joining_a_memory_to_itself_is_reported_and_can_be_answered() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = store
        .add_observation(observation("s1", "Cache layer", "the cache is Redis"))
        .unwrap()
        .observation;
    store
        .connection
        .execute(
            "INSERT INTO memory_relations
                 (sync_id, source_id, target_id, relation, judgment_status)
                 VALUES ('rel-self', ?1, ?1, ?2, 'judged')",
            params![memory.sync_id, RELATION_SUPERSEDES],
        )
        .unwrap();

    assert!(
        store
            .recent_observations(Some("leteo"), None, false)
            .unwrap()
            .is_empty(),
        "the pair hides the memory it joins"
    );
    let report = store.doctor().unwrap();
    let check = report
        .checks
        .iter()
        .find(|check| check.code == "supersession_cycles")
        .expect("the doctor reports it");
    assert!(!check.ok, "{report:?}");
    assert!(
        check
            .detail
            .as_ref()
            .is_some_and(|detail| detail.contains("join a memory to itself")),
        "{:?}",
        check.detail
    );
    assert!(
        check
            .detail
            .as_ref()
            .is_some_and(|detail| !detail.contains("chain of verdicts")),
        "one row is one finding, not also a cycle: {:?}",
        check.detail
    );

    store
        .judge_relation(JudgeRelationParams {
            judgment_id: "rel-self".to_owned(),
            relation: RELATION_NOT_CONFLICT.to_owned(),
            marked_by_actor: "agent".to_owned(),
            marked_by_kind: "agent".to_owned(),
            ..JudgeRelationParams::default()
        })
        .unwrap();
    assert_eq!(
        store
            .recent_observations(Some("leteo"), None, false)
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .doctor()
            .unwrap()
            .checks
            .iter()
            .any(|check| check.code == "supersession_cycles" && check.ok)
    );
}

/// A pair nobody has judged hides nothing, so the check leaves it alone.
///
/// `not_superseded` reads judged verdicts only, and a store that carried a
/// pending self-pair from a build that filed one has no memory hidden by it.
/// Reporting it would teach the operator to ignore the check, which is how the
/// finding that matters gets missed.
#[test]
fn a_pending_relation_to_a_memory_itself_is_not_a_finding() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = store
        .add_observation(observation("s1", "Cache layer", "the cache is Redis"))
        .unwrap()
        .observation;
    store
        .connection
        .execute(
            "INSERT INTO memory_relations
                 (sync_id, source_id, target_id, relation, judgment_status)
                 VALUES ('rel-self', ?1, ?1, ?2, 'pending')",
            params![memory.sync_id, RELATION_SUPERSEDES],
        )
        .unwrap();

    assert_eq!(
        store
            .recent_observations(Some("leteo"), None, false)
            .unwrap()
            .len(),
        1
    );
    assert!(
        store
            .doctor()
            .unwrap()
            .checks
            .iter()
            .any(|check| check.code == "supersession_cycles" && check.ok)
    );
}

/// A row whose title is not text stops the language check and nothing else.
///
/// `leteo_memory_language` reads its arguments as text, so a BLOB makes it
/// answer an error. Every other check wraps that in `could_not_run`; this one
/// used `?`, and the whole report stopped at the first odd row — which is
/// exactly the store a diagnostic exists for.
#[test]
fn a_row_whose_title_is_not_text_says_the_language_check_could_not_run() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Runs the nightly job", "Every night."))
        .unwrap();
    // The stems trigger reads the title through the same function, so a write
    // gone through it cannot produce such a row: it comes from a store written
    // while the trigger was missing, which is a state `doctor` itself knows
    // about. Dropped for the write and put back with the definition the
    // migrations own.
    store
        .connection
        .execute("DROP TRIGGER obs_stems_update", [])
        .unwrap();
    store
        .connection
        .execute("UPDATE observations SET title = x'00ff' WHERE id = 1", [])
        .unwrap();
    store.restore_full_text_triggers().unwrap();

    let report = store.doctor().unwrap();

    let language = report
        .checks
        .iter()
        .find(|check| check.code == "memory_language")
        .expect("the language check is part of the report");
    assert!(!language.ok, "the check did not run, so it cannot pass");
    let detail = language.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("could not be checked"),
        "and it has to say that rather than a verdict: {detail}"
    );
    for code in [
        "full_text_triggers",
        "sqlite_integrity",
        "observation_hash_sync",
    ] {
        assert!(
            report
                .checks
                .iter()
                .any(|check| check.code == code && check.ok),
            "{code} still answers after the one that could not run: {:?}",
            report.checks
        );
    }
    assert!(
        report.checks.len() > 10,
        "and the report still holds its roll: {:?}",
        report.checks
    );
}

/// The doctor says how many prompts the harness wrote and what they cost.
///
/// They are hidden and never shown, so nothing else in the store surfaces them:
/// the count and the bytes are the only evidence a person has that a quarter of
/// the prompt text is not theirs.
#[test]
fn the_doctor_names_the_prompts_a_harness_wrote_and_the_text_they_hold() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for content in [
        "<task-notification>the job is done</task-notification>",
        "<agent-message>hello from another session</agent-message>",
        "what did we decide about the storage engine?",
    ] {
        store
            .add_prompt(AddPrompt {
                session_id: "s1".to_owned(),
                content: content.to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
    }
    let stored = store.stored_harness_prompts().unwrap();
    assert_eq!(stored.prompts, 2);

    let (report, _) = store
        .doctor_scoped(Some("stored_harness_prompts"), None)
        .unwrap();
    assert_eq!(report.checks.len(), 1);
    let check = &report.checks[0];
    assert_eq!(check.code, "stored_harness_prompts");
    assert!(!check.ok);
    assert_eq!(
        check.severity,
        DoctorSeverity::Warning,
        "the store works; what it holds is text nobody wrote"
    );
    let detail = check.detail.as_deref().expect("a warning says what it saw");
    assert!(detail.contains("2 prompt(s)"), "{detail}");
    assert!(
        detail.contains(&format!("{} bytes of stored text", stored.bytes)),
        "{detail}"
    );
    assert!(detail.contains("doctor --repair"), "{detail}");

    // A warning is a finding and not a broken store.
    let (full, _) = store.doctor_scoped(None, None).unwrap();
    assert!(full.healthy, "{:?}", full.issues);

    // Once the repair has run, the check passes rather than warning about 0.
    store.remove_harness_prompts().unwrap();
    let (report, _) = store
        .doctor_scoped(Some("stored_harness_prompts"), None)
        .unwrap();
    assert!(report.checks[0].ok);
    assert_eq!(report.checks[0].severity, DoctorSeverity::Info);
}

/// The figure reads in the unit a file size is read in, and the trunk is exact.
#[test]
fn the_byte_figure_reads_in_the_unit_a_file_is_measured_in() {
    use crate::store::diagnostics::describe_bytes;

    assert_eq!(describe_bytes(0), "0 bytes");
    assert_eq!(describe_bytes(1023), "1023 bytes");
    assert_eq!(describe_bytes(1024), "1.0 KB");
    assert_eq!(describe_bytes(2048), "2.0 KB");
    assert_eq!(describe_bytes(1024 * 1024), "1.0 MB");
    assert_eq!(describe_bytes(39_958_700), "38.1 MB");
}

/// An export with `count` memories, all in one session, each with a marker.
fn export_with_observations(count: usize) -> ExportData {
    let observations = (0..count)
        .map(|index| Observation {
            id: index as i64 + 1,
            sync_id: format!("obs-batch-{index:016}"),
            session_id: "batch-session".to_owned(),
            kind: "discovery".to_owned(),
            title: format!("Memory {index}"),
            content: format!("the batch marker is in memory {index}"),
            tool_name: None,
            project: Some("leteo".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            revision_count: 1,
            duplicate_count: 1,
            last_seen_at: None,
            review_after: None,
            prompt_sync_id: None,
            directory: None,
            pinned: false,
            created_at: "2026-07-28 17:00:39".to_owned(),
            updated_at: "2026-07-28 17:00:39".to_owned(),
            deleted_at: None,
        })
        .collect();
    ExportData {
        version: "0.1.0".to_owned(),
        exported_at: "2026-07-28 17:00:39".to_owned(),
        sessions: vec![Session {
            id: "batch-session".to_owned(),
            project: "leteo".to_owned(),
            directory: "C:/repo".to_owned(),
            started_at: "2026-07-28 17:00:39".to_owned(),
            ended_at: None,
            summary: None,
            remote: String::new(),
        }],
        observations,
        prompts: Vec::new(),
        relations: Vec::new(),
        observation_versions: Vec::new(),
        prompt_tombstones: Vec::new(),
        observation_tombstones: Vec::new(),
    }
}

/// An import larger than one batch keeps every row and indexes the last one.
///
/// The batches are invisible from outside except in what they must not change:
/// the count is the file's, the row in the final chunk is findable because the
/// trigger indexed it as it landed, and every trigger is still there. A batch
/// boundary that dropped a row would fail here.
#[test]
fn an_import_writes_more_rows_than_one_batch_and_indexes_them_all() {
    let (_temp, mut store) = store();
    let count = crate::store::diagnostics::IMPORT_BATCH_ROWS * 2 + 3;
    let mut exported = export_with_observations(count);
    let last = exported.observations.last_mut().expect("the last memory");
    last.content = "the last chunk carries zarandaja".to_owned();

    let result = store.import(&exported).unwrap();
    assert_eq!(result.observations_imported, count as i64, "{result:?}");

    assert_eq!(
        store.export().unwrap().observations.len(),
        count,
        "every row of every chunk is there"
    );
    assert_eq!(
        store
            .search("zarandaja", SearchOptions::default())
            .unwrap()
            .len(),
        1,
        "the row in the final chunk reached the index the import rebuilt"
    );
    let missing = crate::store::schema::missing_full_text_triggers(store.connection()).unwrap();
    assert!(missing.is_empty(), "the import left without {missing:?}");
    let report = store.doctor().unwrap();
    assert!(report.healthy, "{:?}", report.issues);
}

/// A batch that fails leaves the batches before it, and the next run finishes.
///
/// This is what a process killed between batches looks like from the store's
/// side: the rows up to the last commit are there, the failing batch is not.
/// The file that killed it — here a memory naming a session the export does not
/// carry — is not something a second run can complete, so the second run is
/// given the same file without that row, and it must finish without duplicates.
#[test]
fn an_import_that_fails_after_a_batch_keeps_what_the_batches_before_it_wrote() {
    let (_temp, mut store) = store();
    let batch = crate::store::diagnostics::IMPORT_BATCH_ROWS;
    let mut exported = export_with_observations(batch + 2);
    // The ghost lands in the second chunk, after the first has committed.
    let mut ghost = exported.observations[0].clone();
    ghost.sync_id = "obs-batch-ghost".to_owned();
    ghost.session_id = "a-session-this-export-does-not-carry".to_owned();
    exported.observations.push(ghost);

    let failed = store.import(&exported);
    assert!(
        failed.is_err(),
        "an observation without its session is refused"
    );
    assert_eq!(
        store.export().unwrap().observations.len(),
        batch,
        "the rows the first batch committed are kept, and the failing batch is not"
    );

    // The same file, minus the row that cannot land.
    exported
        .observations
        .retain(|observation| observation.session_id != "a-session-this-export-does-not-carry");
    let finished = store.import(&exported).unwrap();
    assert_eq!(
        finished.observations_imported, 2,
        "the second run writes what is missing, not what is there: {finished:?}"
    );
    assert_eq!(
        store.export().unwrap().observations.len(),
        batch + 2,
        "and the store holds every row exactly once"
    );
    let missing = crate::store::schema::missing_full_text_triggers(store.connection()).unwrap();
    assert!(
        missing.is_empty(),
        "the failed import left without {missing:?}"
    );
}

/// A batch that fails keeps none of its rows.
///
/// The batch is the unit the commit is made of, so a row written inside one
/// that fails is not half-kept: either the batch committed or nothing in it
/// did. This is what keeps a second import from finding half a row.
#[test]
fn a_failed_batch_keeps_none_of_its_rows() {
    let (_temp, mut store) = store();
    let failed = store.import_batch(false, |tx| {
        tx.execute(
            "INSERT INTO sessions (id, project, directory, started_at)
             VALUES ('failed-batch', 'leteo', '', '2026-07-28 17:00:39')",
            [],
        )?;
        Err(StoreError::InvalidParameter(
            "a batch that fails".to_owned(),
        ))
    });
    assert!(failed.is_err(), "the closure's error is the batch's");
    assert!(
        store.get_session("failed-batch").is_err(),
        "the row written inside the failed batch is gone"
    );
}

/// A row the file did not name is imported once, however often the file runs.
///
/// The export's `id` column is unique only within the store that wrote it, so a
/// blank sync id is derived from the row and its place in the file. A random
/// one — which is what this used to mint — made a resumed import insert every
/// row the kill had already committed a second time, because the only guard
/// against a duplicate is the sync id.
#[test]
fn an_import_of_rows_without_sync_ids_is_idempotent() {
    let (_temp, mut store) = store();
    let mut exported = export_with_observations(3);
    for observation in &mut exported.observations {
        observation.sync_id.clear();
    }
    exported.prompts.push(Prompt {
        id: 1,
        sync_id: String::new(),
        session_id: "batch-session".to_owned(),
        content: "a prompt the file did not name".to_owned(),
        project: "leteo".to_owned(),
        created_at: "2026-07-28 17:00:39".to_owned(),
    });

    // What a kill after the first batch would leave.
    let mut partial = exported.clone();
    partial.observations.truncate(2);
    partial.prompts.clear();
    let first = store.import(&partial).unwrap();
    assert_eq!(first.observations_imported, 2, "{first:?}");

    let rest = store.import(&exported).unwrap();
    assert_eq!(
        rest.observations_imported, 1,
        "only the row the kill left: {rest:?}"
    );
    assert_eq!(rest.prompts_imported, 1, "{rest:?}");
    assert_eq!(store.export().unwrap().observations.len(), 3);
    assert_eq!(store.export().unwrap().prompts.len(), 1);

    // And the whole file again changes nothing.
    let again = store.import(&exported).unwrap();
    assert_eq!(again.observations_imported, 0, "{again:?}");
    assert_eq!(again.prompts_imported, 0, "{again:?}");
    assert_eq!(store.export().unwrap().observations.len(), 3);
}

/// An unusable session id is refused before the first batch commits.
///
/// With one transaction the refusal could happen anywhere and roll everything
/// back. Batches make the order visible: the ids are read before any transaction
/// opens, so a file with a good session first and a bad one second still leaves
/// nothing, rather than a store whose first five hundred rows are committed.
#[test]
fn an_unusable_session_id_refuses_the_import_before_the_first_batch() {
    let (_temp, mut store) = store();
    let unusable = "s".repeat(crate::memory::normalize::SESSION_ID_MAX_BYTES + 1);
    let export = serde_json::json!({
        "version": "0.1.0",
        "exported_at": "2026-07-28 17:00:39",
        "sessions": [
            {"id": "good-session", "project": "leteo", "directory": "/repo",
             "started_at": "2026-07-28 17:00:39"},
            {"id": unusable, "project": "leteo", "directory": "/repo",
             "started_at": "2026-07-28 17:00:39"}
        ],
        "observations": [
            {"id": 1, "sync_id": "obs-before-the-refusal", "session_id": "good-session",
             "type": "discovery", "title": "A memory", "content": "a body",
             "project": "leteo", "scope": "project", "revision_count": 1,
             "duplicate_count": 1, "created_at": "2026-07-28 17:00:39",
             "updated_at": "2026-07-28 17:00:39"}
        ]
    })
    .to_string();

    let refused = store.import_json(&export);
    assert!(
        matches!(refused, Err(StoreError::InvalidParameter(_))),
        "{refused:?}"
    );
    let exported = store.export().unwrap();
    assert!(exported.sessions.is_empty(), "no session landed");
    assert!(exported.observations.is_empty(), "and no memory");
}

/// The report says what the search ran under, in fields and not only in prose.
///
/// `tools/memory-bench` publishes tables of what a search returned, and a run
/// with the semantic stage off beside one with it on is two measurements under
/// one heading: the page quoted a figure without saying which search produced
/// it. The fields are read from the same values the two checks describe, so the
/// configuration a page records cannot disagree with what `doctor` prints.
#[test]
fn the_doctor_reports_the_search_the_store_would_run() {
    let (_temp, store) = store();

    let report = store.doctor().unwrap();
    assert_eq!(
        report.search.semantic_search,
        crate::settings::load(store.data_dir()).semantic_search(),
        "the report says whether the stage may run, as the setting decides"
    );
    assert_eq!(report.search.language, store.memory_language().code());
    assert_eq!(report.search.language_detected, store.detects_language());
    assert_eq!(
        report.search.model, None,
        "a temporary directory holds no model, and a run without one searches by words only"
    );

    let mut chosen = StoreConfig::new(store.data_dir().join("spanish.db"));
    chosen.memory_language = Some(crate::settings::Interface::Spanish);
    let spanish = Store::open(chosen).unwrap();
    let report = spanish.doctor().unwrap();
    assert_eq!(report.search.language, "es");
    assert!(
        !report.search.language_detected,
        "a language set by hand is not each memory's own words, and a run measured under it is a different search"
    );
}

/// The count of what the stage can see is the one the check describes.
///
/// The two were computed separately while this was written, and a store whose
/// vectors lagged said "40 of 91" in the check and something else in the field
/// beside it. One gather, one answer.
#[test]
fn the_vector_coverage_in_the_report_is_the_one_the_check_describes() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "A memory", "with a body"))
        .unwrap();

    let report = store.doctor().unwrap();
    let coverage = report
        .search
        .vectors
        .expect("a readable store has a coverage");
    assert_eq!(coverage.total, 1, "one memory, and the stage can reach it");
    assert_eq!(
        coverage.covered, 0,
        "nothing embedded it in a temporary store"
    );
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.code == "semantic_vectors"
                && check
                    .detail
                    .as_deref()
                    .is_some_and(|detail| detail.starts_with("0 of 1"))),
        "the check and the field describe the same store"
    );
}
