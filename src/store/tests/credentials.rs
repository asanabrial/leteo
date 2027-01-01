use super::*;

const KIND: &str = "GitHub token";

/// A store written before writes redacted anything: the value is put in with
/// SQL, in a live memory, a deleted one, an earlier version, a prompt, a
/// summary, a judgment and a queued mutation.
fn store_with_credentials_everywhere() -> (TempDir, Store, String) {
    let (temp, mut store) = store();
    let value = crate::memory::secrets::sample(KIND);
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store.end_session("s1", Some("closed")).unwrap();
    let mut ids = Vec::new();
    for title in ["Live", "Deleted", "Clean"] {
        ids.push(
            store
                .add_observation(observation("s1", title, &format!("{title} body")))
                .unwrap()
                .observation,
        );
    }
    store
        .update_observation(
            ids[2].id,
            None,
            UpdateObservation {
                content: Some("Clean now".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "how do we deploy?".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();
    store
        .save_relation(crate::memory::model::SaveRelationParams {
            sync_id: normalize::sync_id("rel"),
            source_id: ids[0].sync_id.clone(),
            target_id: ids[2].sync_id.clone(),
        })
        .unwrap();
    let text = format!("deploys with {value} today");
    let connection = &store.connection;
    for sql in [
        "UPDATE observations SET title = ?1, content = ?1 WHERE title = 'Live'",
        "UPDATE observations SET content = ?1, deleted_at = datetime('now') WHERE title = 'Deleted'",
        "UPDATE observation_versions SET content = ?1",
        "UPDATE prompts SET content = ?1",
        "UPDATE sessions SET summary = ?1",
        "UPDATE memory_relations SET reason = ?1, evidence = ?1",
    ] {
        assert!(connection.execute(sql, [&text]).unwrap() > 0, "{sql}");
    }
    connection
        .execute(
            "INSERT INTO sync_mutations (target_key, entity, entity_key, op, payload, source, project)
             VALUES ('cloud', 'prompt', 'p', 'upsert', ?1, 'local', 'leteo')",
            [serde_json::json!({ "content": text }).to_string()],
        )
        .unwrap();
    (temp, store, value)
}

/// Every byte of the database, its write-ahead log included.
fn file_bytes(temp: &TempDir) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut files = 0;
    for entry in std::fs::read_dir(temp.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            files += 1;
            bytes.extend(std::fs::read(path).unwrap());
        }
    }
    assert!(files > 0, "the store is somewhere else");
    bytes
}

fn holds(bytes: &[u8], text: &str) -> bool {
    bytes
        .windows(text.len())
        .any(|window| window == text.as_bytes())
}

#[test]
fn doctor_finds_a_stored_credential_wherever_it_is_and_never_prints_it() {
    let (_temp, store, value) = store_with_credentials_everywhere();
    let stored = store.stored_credentials().unwrap();
    assert_eq!(stored.texts, 9, "{stored:?}");
    assert_eq!(stored.kinds[KIND], 9);
    assert_eq!(
        stored.memories.len(),
        3,
        "the deleted one and the one whose version holds it"
    );

    let (report, _) = store
        .doctor_scoped(Some("stored_credentials"), None)
        .unwrap();
    let check = &report.checks[0];
    assert!(!check.ok);
    assert_eq!(check.severity, DoctorSeverity::Warning);
    let detail = check.detail.as_deref().unwrap();
    assert!(detail.contains("9 stored text(s)"), "{detail}");
    assert!(detail.contains("GitHub token: 9"), "{detail}");
    assert!(detail.contains("revoke it"), "{detail}");
    assert!(!detail.contains(&value), "{detail}");
}

/// The rows, the indexes and the file: a value that is gone from the table and
/// still in a free page is one anybody with the file can read.
#[test]
fn a_repair_leaves_the_credential_nowhere_in_the_file_and_changes_nothing_else() {
    let (temp, mut store, value) = store_with_credentials_everywhere();
    let secret = value.strip_prefix("ghp_").unwrap();
    let word = secret.to_lowercase();
    let before = file_bytes(&temp);
    assert!(holds(&before, secret), "the fixture holds the value");
    let stamps = |store: &Store| -> Vec<(i64, String, i64, Option<String>)> {
        store
            .connection
            .prepare(
                "SELECT id, updated_at, revision_count, deleted_at FROM observations ORDER BY id",
            )
            .unwrap()
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let versions = |store: &Store| -> i64 {
        store
            .connection
            .query_row("SELECT count(*) FROM observation_versions", [], |row| {
                row.get(0)
            })
            .unwrap()
    };
    let (stamped, versioned) = (stamps(&store), versions(&store));

    let redacted = store.redact_stored_credentials().unwrap();
    assert_eq!(redacted.texts, 9);
    assert_eq!(redacted.left_in_file, None);

    assert_eq!(
        stamps(&store),
        stamped,
        "no memory reads as edited or restored"
    );
    assert_eq!(
        versions(&store),
        versioned,
        "no version keeps what was removed"
    );
    let after = file_bytes(&temp);
    assert!(!holds(&after, secret), "the file still holds the value");
    assert!(!holds(&after, &word), "an index still holds the word");
    for index in crate::store::schema::FULL_TEXT_INDEXES {
        let found: i64 = store
            .connection
            .query_row(
                &format!("SELECT count(*) FROM {index} WHERE {index} MATCH ?1"),
                [format!("\"{word}\"")],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(found, 0, "{index}");
    }

    let kept: String = store
        .connection
        .query_row("SELECT content FROM prompts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(kept, "deploys with [REDACTED: GitHub token] today");
    let payload: String = store
        .connection
        .query_row(
            "SELECT payload FROM sync_mutations WHERE entity_key = 'p'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["content"], kept.as_str());

    let (report, _) = store.doctor_scoped(None, None).unwrap();
    assert!(report.healthy, "{:?}", report.issues);
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.code == "stored_credentials" && check.ok)
    );
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.code == "observation_hash_sync" && check.ok),
        "the hash is of the text that stays"
    );
}

/// A reader elsewhere keeps the file from being rewritten. The rows are redacted
/// all the same and the answer says the old bytes may remain.
#[test]
fn a_repair_that_cannot_rewrite_the_file_says_so_until_one_does() {
    let (temp, mut store, value) = store_with_credentials_everywhere();
    store
        .connection
        .busy_timeout(std::time::Duration::from_millis(50))
        .unwrap();
    let reader = Connection::open(store.connection.path().unwrap()).unwrap();
    reader
        .execute_batch("BEGIN; SELECT count(*) FROM observations;")
        .unwrap();

    let redacted = store.redact_stored_credentials().unwrap();
    assert!(redacted.left_in_file.is_some(), "{redacted:?}");
    assert_eq!(store.stored_credentials().unwrap().texts, 0);

    // The rows are clean, and the store still does not say that it is.
    let check = |store: &Store| {
        let (report, _) = store
            .doctor_scoped(Some("stored_credentials"), None)
            .unwrap();
        report.checks[0].clone()
    };
    let owed = check(&store);
    assert!(!owed.ok);
    assert!(owed.detail.unwrap().contains("doctor --repair` again"));

    drop(reader);
    let again = store.redact_stored_credentials().unwrap();
    assert_eq!(again.left_in_file, None, "the second repair finishes");
    assert!(check(&store).ok);
    let secret = value.strip_prefix("ghp_").unwrap();
    let bytes = file_bytes(&temp);
    assert!(!holds(&bytes, secret) && !holds(&bytes, &secret.to_lowercase()));
}

#[test]
fn a_store_without_credentials_is_not_written_to() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "About tokens", "the ghp_ prefix"))
        .unwrap();
    let changes = |store: &Store| -> i64 {
        store
            .connection
            .query_row("SELECT total_changes()", [], |row| row.get(0))
            .unwrap()
    };
    let before = changes(&store);
    let report = store.redact_stored_credentials().unwrap();
    assert_eq!(report, crate::memory::model::StoredCredentials::default());
    assert_eq!(changes(&store), before);
}
