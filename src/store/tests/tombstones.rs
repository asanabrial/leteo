use super::*;

/// A backup taken before a hard delete does not put the memory back.
///
/// This is the reproduction the issue was filed from: export, hard delete, then
/// import the file. The tombstone is in `observation_deletions` and the export
/// is older than it, so the note beside the table said the import was allowed
/// to restore what somebody wrote down on purpose. It is not: a hard delete is
/// how a secret is removed, and the file was taken before the removal was
/// asked for. The versions are the half that survives a memory-row check, so
/// they are asserted too — a restore that skipped the row and kept its history
/// has kept the text (#514).
#[test]
fn a_file_from_before_a_hard_delete_does_not_restore_the_memory() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let saved = store
        .add_observation(observation("s1", "A secret", "the first body"))
        .unwrap()
        .observation;
    // An earlier revision, so the export carries a version as well as the row.
    store
        .update_observation(
            saved.id,
            None,
            crate::memory::model::UpdateObservation {
                content: Some("the body as it is now".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();
    let exported = store.export_with_project(None).unwrap();
    assert_eq!(exported.observations.len(), 1);
    assert_eq!(
        exported.observation_versions.len(),
        1,
        "the history goes too"
    );

    store.delete_observation(saved.id, None, true).unwrap();
    let imported = store.import(&exported).unwrap();

    assert_eq!(imported.observations_imported, 0, "{imported:?}");
    assert_eq!(imported.observation_versions_imported, 0, "{imported:?}");
    let rows: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM observations", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0, "the memory stays deleted");
    let versions: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM observation_versions WHERE observation_sync_id = ?1",
            [&saved.sync_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(versions, 0, "and so does its history");
    let tombstones: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM observation_deletions", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(tombstones, 1, "the delete is still recorded");
}

/// An export carries both tombstone tables, and importing it restores them.
///
/// The other half of the same defect: the export had no tombstone section, so a
/// round trip into an empty store lost every deletion. The file restored there
/// then had nothing to refuse a memory that arrived later from a peer or an
/// older copy. `prompt_tombstones` was already read by the import and never
/// written by the export; both are written now (#514).
#[test]
fn an_export_carries_the_tombstones_and_an_import_restores_them() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let observation = store
        .add_observation(observation("s1", "Deleted on purpose", "the body"))
        .unwrap()
        .observation;
    let prompt = store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "a prompt deleted on purpose".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();
    store
        .delete_observation(observation.id, None, true)
        .unwrap();
    store.delete_prompt(prompt.id).unwrap();

    let exported = store.export_with_project(None).unwrap();
    assert_eq!(
        exported.observation_tombstones.len(),
        1,
        "the memory's delete is in the file: {exported:?}"
    );
    assert_eq!(
        exported.prompt_tombstones.len(),
        1,
        "and the prompt's: {exported:?}"
    );

    // The round trip the issue describes, into a store that has nothing else.
    let (_other_temp, mut restored) = crate::store::tests::store();
    let imported = restored.import(&exported).unwrap();
    assert_eq!(imported.observations_imported, 0);
    assert_eq!(imported.prompts_imported, 0);
    assert_eq!(imported.observation_tombstones_imported, 1, "{imported:?}");
    assert_eq!(imported.prompt_tombstones_imported, 1, "{imported:?}");
    for (table, expected) in [("observation_deletions", 1), ("prompt_deletions", 1)] {
        let rows: i64 = restored
            .connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, expected, "{table} after the round trip");
    }
}
