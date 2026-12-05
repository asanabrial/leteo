//! Finding one again.

use super::*;

#[test]
fn migrates_old_fts_and_additive_columns_idempotently() {
    let (_temp, config) = legacy_database(PRE_CONFLICT_SCHEMA_WITH_OLD_FTS);
    let store = Store::open(config.clone()).unwrap();

    let observation = store.get_observation(1).unwrap();
    assert_eq!(observation.sync_id, "obs-pre-conflict");
    assert_eq!(
        observation.content,
        "Normalized tokenizer panic on edge case"
    );
    assert_eq!(observation.scope, "project");
    assert_eq!(observation.topic_key, None);
    assert_eq!(observation.revision_count, 1);
    assert_eq!(observation.duplicate_count, 1);
    assert_eq!(observation.updated_at, "2024-03-01 10:00:00");
    assert!(!observation.pinned);
    assert!(observation.review_after.is_none());

    let fts_columns = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_xinfo('observations_fts')
                 WHERE name = 'topic_key'",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();
    assert_eq!(fts_columns, 1);

    // Adoption builds the index the old way and stamps version 1; the
    // numbered migrations then run in order. A database of unknown
    // provenance has to come out the far end stemmed like any other, or
    // an imported store would quietly search worse than a native one.
    let definition: String = store
        .connection
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'observations_fts'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        definition.contains("porter"),
        "an adopted database ends up stemmed: {definition}"
    );
    assert_eq!(schema_version(&store.connection).unwrap(), SCHEMA_VERSION);
    assert_eq!(
        store
            .search("tokenizer panic", SearchOptions::default())
            .unwrap()[0]
            .observation
            .sync_id,
        "obs-pre-conflict"
    );

    drop(store);
    let mut reopened = Store::open(config).unwrap();
    assert_eq!(
        reopened.get_observation(1).unwrap().sync_id,
        "obs-pre-conflict"
    );
    assert_eq!(
        reopened
            .search("tokenizer", SearchOptions::default())
            .unwrap()
            .len(),
        1
    );

    // Rebuilding the index for the new column drops the full-text triggers,
    // and the baseline finalize step is what puts them back. The rows above
    // were indexed by the rebuild itself, so only a write made afterwards
    // shows whether the triggers actually returned.
    let written = reopened
        .add_observation(AddObservation {
            session_id: "pre-conflict".to_owned(),
            kind: "discovery".to_owned(),
            title: "Cormorant".to_owned(),
            content: "written after the migration".to_owned(),
            tool_name: None,
            project: Some("engram".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap();
    let hits = reopened
        .search("Cormorant", SearchOptions::default())
        .unwrap();
    assert_eq!(
        hits.len(),
        1,
        "a row written after the migration was not indexed"
    );
    assert_eq!(hits[0].observation.id, written.observation.id);
}

#[test]
fn the_full_text_triggers_follow_every_write() {
    // The index is maintained by triggers, and their definitions live in
    // one migration file while the migration code drops them and relies on
    // that file to put them back. Nothing else here would notice a write
    // path whose trigger went missing: the row would save cleanly and
    // simply never be findable.
    let (_temp, mut store) = store();
    store.create_session("s1", "Leteo", "C:/repo").unwrap();
    let saved = store
        .add_observation(observation("s1", "Kingfisher", "the original body"))
        .unwrap();
    let id = saved.observation.id;

    let hits = store
        .search("Kingfisher", SearchOptions::default())
        .unwrap();
    assert_eq!(hits.len(), 1, "the insert trigger did not index the row");

    store
        .update_observation(
            id,
            None,
            UpdateObservation {
                title: Some("Bittern".to_owned()),
                ..UpdateObservation::default()
            },
        )
        .unwrap();
    assert_eq!(
        store
            .search("Bittern", SearchOptions::default())
            .unwrap()
            .len(),
        1,
        "the update trigger did not index the new title"
    );
    assert!(
        store
            .search("Kingfisher", SearchOptions::default())
            .unwrap()
            .is_empty(),
        "the update trigger left the old title in the index"
    );

    store.delete_observation(id, None, true).unwrap();
    assert!(
        store
            .search("Bittern", SearchOptions::default())
            .unwrap()
            .is_empty(),
        "the delete trigger left the row in the index"
    );
}

#[test]
fn prompts_can_be_listed_and_deleted_with_tombstones() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let first = store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "How should SQLite transactions work?".to_owned(),
            project: Some("Leteo".to_owned()),
        })
        .unwrap();
    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "A second unrelated request".to_owned(),
            project: Some("other".to_owned()),
        })
        .unwrap();

    // Asked through the door that has a reader. `list_prompts` and
    // `search_prompts` answered the same questions and nothing reached them —
    // no command, no tool, no hook — so they are gone and this asks
    // `recent_prompts`, which the opening context uses.
    assert_eq!(
        store.recent_prompts(Some("LETEO"), Some(10)).unwrap(),
        vec![first.clone()]
    );

    store.delete_prompt(first.id).unwrap();
    assert!(
        store
            .recent_prompts(Some("leteo"), None)
            .unwrap()
            .is_empty()
    );
    let tombstone: String = store
        .connection
        .query_row(
            "SELECT sync_id FROM prompt_deletions WHERE sync_id = ?1",
            [&first.sync_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tombstone, first.sync_id);
    let operation: String = store
        .connection
        .query_row(
            "SELECT op FROM sync_mutations WHERE entity = 'prompt' AND entity_key = ?1
                 ORDER BY seq DESC LIMIT 1",
            [&first.sync_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(operation, crate::sync::OP_DELETE);
    assert!(store.delete_prompt(first.id).is_err());
}

#[test]
fn hostile_search_queries_never_reach_the_full_text_parser() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Injection probe", "needle body"))
        .unwrap();

    // Every one of these is FTS5 syntax that would change the query's
    // meaning, or break it outright, if it were not quoted as a phrase.
    for hostile in [
        "\"",
        "\"\"\"",
        "needle OR 1",
        "needle AND NOT body",
        "NEAR(needle body, 2)",
        "*",
        "^needle",
        "needle*",
        "(needle",
        "{title}: needle",
        "needle\" OR title:\"x",
        "-needle",
        ":",
        "\u{0}needle",
    ] {
        let result = store.search(hostile, SearchOptions::default());
        assert!(
            result.is_ok(),
            "search({hostile:?}) must not fail: {:?}",
            result.err()
        );
    }

    // Whitespace-only input is refused before it can reach SQLite.
    assert!(matches!(
        store.search("   \t\n ", SearchOptions::default()),
        Err(StoreError::EmptySearch)
    ));

    // Storing hostile text must not poison later reads either: the title
    // feeds candidate detection, which builds its own full-text query.
    let saved = store
        .add_observation(observation(
            "s1",
            "Title with \u{0} a NUL and \"quotes\"",
            "content with \u{0} a NUL",
        ))
        .unwrap()
        .observation;
    store
        .find_candidates(saved.id, CandidateOptions::default())
        .expect("candidate detection survives hostile titles");
    store
        .scan_project(ScanOptions {
            project: "leteo".to_owned(),
            ..ScanOptions::default()
        })
        .expect("scanning survives hostile titles");
}

/// A query with no word in it is answered empty, not rewritten into a word.
///
/// `*`, `-`, `%`, an emoji and a run of punctuation are not tokens to the
/// tokenizer. Quoted, they still looked like terms to the correction stage,
/// which read each as the nearest one-character word the vocabulary held — so
/// `*` on a real store answered with an unrelated memory and a hint saying it
/// had searched for `0` instead. Nothing tokenizes, so nothing is asked and
/// nothing is corrected.
#[test]
fn a_query_of_punctuation_finds_nothing_and_corrects_nothing() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    // A one-letter word on purpose: the correction stage can only rewrite `*`
    // if the vocabulary holds a word one edit away, and an empty fixture would
    // make this guard pass for the wrong reason.
    store
        .add_observation(observation("s1", "Injection probe", "a needle in a 0 body"))
        .unwrap();

    for symbols in ["*", "-", "%", "!!!", ":", "😀"] {
        let (found, _, corrections) = store
            .search_with_more_and_corrections(symbols, SearchOptions::default())
            .unwrap();
        assert!(
            found.is_empty(),
            "{symbols:?} is not a word and must find nothing: {found:?}"
        );
        assert!(
            corrections.is_empty(),
            "{symbols:?} must not be rewritten into a word: {corrections:?}"
        );
    }
}

/// A NUL is where SQLite ends a string, so a query of nothing but NUL is the
/// empty query it always was — refused as such, not answered as no match.
#[test]
fn a_query_of_nuls_is_the_empty_query_it_always_was() {
    let (_temp, store) = store();
    for empty in ["\0", " \0\t ", "\0\0\0"] {
        assert!(
            matches!(
                store.search(empty, SearchOptions::default()),
                Err(StoreError::EmptySearch)
            ),
            "{empty:?} has nothing to search for"
        );
    }
}

/// A NUL between two words keeps them apart on the way in, so both are found.
///
/// Removing it joined them into one token: `before\0zebraword` was stored as
/// `beforezebraword`, which no search for `zebraword` could reach.
#[test]
fn a_nul_between_two_words_keeps_them_apart() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let saved = store
        .add_observation(observation("s1", "Nul probe", "before\0zebraword"))
        .unwrap()
        .observation;

    let hits = store.search("zebraword", SearchOptions::default()).unwrap();
    assert_eq!(hits.len(), 1, "the word after the NUL is reachable");
    assert_eq!(hits[0].observation.id, saved.id);
    assert!(
        hits[0].observation.content.contains("before zebraword"),
        "and the boundary is stored as a space, not lost: {:?}",
        hits[0].observation.content
    );
}

/// A query longer than the cap is refused, and one at the cap is not.
///
/// The raw string had no bound, so a pasted log was tokenised whole and the
/// strict stage built one conjunction term per distinct word. The guard reads
/// `MAX_QUERY_BYTES` rather than a copy of the number, so it moves with the
/// constant, and it asserts both sides of the boundary: the refusal names the
/// cap, and the byte count exactly at it is still answered.
#[test]
fn a_query_over_the_byte_cap_is_refused_and_one_at_the_cap_is_not() {
    let cap = crate::store::search::MAX_QUERY_BYTES;
    let (_temp, store) = store();

    // Exactly at the cap. `a ` repeated halves to the exact byte count, and
    // `fts_terms` folds the repetition to one term, so this is cheap to answer
    // as well as legal.
    let at_the_cap = "a ".repeat(cap / 2);
    assert_eq!(at_the_cap.len(), cap);
    assert!(
        store.search(&at_the_cap, SearchOptions::default()).is_ok(),
        "a query exactly at the cap has to be answered, not refused"
    );

    // One byte past it. The whole raw query is counted, whitespace included.
    let over = format!("{at_the_cap}b");
    assert_eq!(over.len(), cap + 1);
    match store.search(&over, SearchOptions::default()) {
        Err(StoreError::QueryTooLong { bytes, cap: named }) => {
            assert_eq!(bytes, cap + 1, "the refusal reports the size it saw");
            assert_eq!(named, cap, "and the cap it applied");
            let said = StoreError::QueryTooLong { bytes, cap }.to_string();
            assert!(
                said.contains(&cap.to_string()),
                "the refusal has to name the cap: {said}"
            );
        }
        other => panic!("an over-long query must be refused: {other:?}"),
    }
}

#[test]
fn doctor_reports_sqlite_fts_foreign_keys_and_journal_health() {
    let opening = std::time::Instant::now();
    let (_temp, mut store) = store();
    let opened_in = opening.elapsed();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Doctor", "doctor body"))
        .unwrap();
    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "doctor prompt".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();

    let report = store.doctor().unwrap();
    assert!(report.healthy, "{:?}", report.issues);
    assert_eq!(report.integrity_check, Some(vec!["ok".to_owned()]));
    assert_eq!(
        report.foreign_key_violations,
        Some(Vec::new()),
        "the check ran and found nothing"
    );
    assert_eq!(report.observation_fts_ok, Some(true));
    assert_eq!(report.prompt_fts_ok, Some(true));
    assert_eq!(report.observations, report.observation_fts_rows);
    assert_eq!(report.prompts, report.prompt_fts_rows);
    assert!(report.pending_mutations >= 3);
    assert_eq!(report.journal_mode.to_lowercase(), "wal");
    // What this store was opened with, less whatever the open spent: the wait
    // is one budget for the whole open now, and a hook opens with a smaller one
    // than the default five seconds.
    //
    // Measured against how long the open actually took rather than against a
    // guess at it. The guess was a flat second, which is a claim about the
    // machine: under a loaded one — the suite running beside a release build —
    // the schema pass took 1.6 s of the five and this failed at 3,361 ms, which
    // is the design working exactly as written.
    //
    // With a few milliseconds of slack, and they are rounding rather than
    // generosity. Both sides are truncated to whole milliseconds — the deadline
    // inside `open` and the `Instant` around it — on two clocks started at
    // different moments, so the sum can come up a millisecond or two short of
    // the budget while nothing at all is wrong. It did: 4,982 left of 5,000
    // after an open that took 17. What this catches is a budget spent twice,
    // and that was 1,639 ms of five seconds.
    const ROUNDING: i64 = 50;
    assert!(report.busy_timeout_ms > 0);
    assert!(
        report.busy_timeout_ms + opened_in.as_millis() as i64 + ROUNDING
            >= store.config.busy_timeout.as_millis() as i64,
        "{} ms left of {} ms after an open that took {} ms",
        report.busy_timeout_ms,
        store.config.busy_timeout.as_millis(),
        opened_in.as_millis()
    );
    assert!(report.busy_timeout_ms <= store.config.busy_timeout.as_millis() as i64);
}

#[test]
fn a_question_with_one_unknown_word_still_finds_what_it_was_about() {
    // Requiring every word fails completely rather than partially: one word
    // the store has never seen takes the whole question down with it, and the
    // caller gets the same empty list as a subject nobody ever wrote about.
    // Measured over two hundred questions drawn from the titles of a real
    // 2,643-memory store, that happened to 12% of the long ones.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "The CROSS JOIN that made search fast",
            "SQLite planned the join the other way round",
        ))
        .unwrap();

    // Every word is there, so nothing is widened and nothing is marked.
    let exact = store
        .search("CROSS JOIN search", SearchOptions::default())
        .unwrap();
    assert_eq!(exact.len(), 1, "{exact:?}");
    assert!(
        !exact[0].partial,
        "an exact match must not be labelled a partial one"
    );

    // One word nobody ever wrote, and the memory is still found — labelled.
    let widened = store
        .search("CROSS JOIN search kubernetes", SearchOptions::default())
        .unwrap();
    assert_eq!(
        widened.len(),
        1,
        "an unknown word must not take the question down with it: {widened:?}"
    );
    assert!(
        widened[0].partial,
        "a memory that matched some of the words says so"
    );
    assert_eq!(widened[0].observation.id, exact[0].observation.id);

    // A question about nothing in the store is still answered with nothing.
    // The retry widens; it does not invent.
    assert!(
        store
            .search("kubernetes helm istio", SearchOptions::default())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_question_that_matched_exactly_is_never_diluted_by_one_that_half_matched() {
    // The widened retry runs only when the strict pass came back empty. If it
    // ran alongside, every exact answer would be padded out to the limit with
    // memories that share one common word, and the ranking that makes the top
    // hit the right one would be spent on them.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Postgres connection pooling",
            "pgbouncer in transaction mode",
        ))
        .unwrap();
    for n in 0..5 {
        store
            .add_observation(observation(
                "s1",
                &format!("Postgres note {n}"),
                "unrelated body",
            ))
            .unwrap();
    }

    let results = store
        .search("Postgres pooling", SearchOptions::default())
        .unwrap();
    assert_eq!(
        results.len(),
        1,
        "only the memory with both words: {:?}",
        results
            .iter()
            .map(|r| &r.observation.title)
            .collect::<Vec<_>>()
    );
    assert!(!results[0].partial);
}

#[test]
fn a_topic_key_is_found_however_it_was_typed() {
    // Keys are normalised on the way in, and the lookup used to compare the
    // raw query against the normalised column. So the exact branch fired only
    // for a caller who had already spelled the key the way the store holds it,
    // and every other spelling fell through to ranked full-text against the
    // whole family — 125 memories under `architecture/` on a real store.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let mut filed = observation("s1", "Wizard split", "the body");
    filed.topic_key = Some("Architecture/Wizard Split".to_owned());
    let saved = store.add_observation(filed).unwrap().observation;
    assert_eq!(
        saved.topic_key.as_deref(),
        Some("architecture/wizard-split")
    );

    // Something else under the same family, so a fuzzy answer is visibly
    // different from an exact one rather than accidentally identical.
    let mut sibling = observation("s1", "Wizard split of the other thing", "body");
    sibling.topic_key = Some("architecture/other".to_owned());
    store.add_observation(sibling).unwrap();

    for typed in [
        "architecture/wizard-split",
        "Architecture/Wizard-Split",
        "ARCHITECTURE/WIZARD-SPLIT",
        "  architecture/wizard split  ",
    ] {
        let results = store.search(typed, SearchOptions::default()).unwrap();
        assert_eq!(
            results[0].observation.id, saved.id,
            "{typed:?} must reach the memory filed under that key: {results:?}"
        );
        assert_eq!(
            results[0].rank, -1000.0,
            "{typed:?} must be answered by the exact lookup, not by ranking"
        );
    }

    // A query with no key in it is not a key lookup, whatever else it holds.
    let plain = store
        .search("wizard split", SearchOptions::default())
        .unwrap();
    assert!(
        plain.iter().all(|result| result.rank > -1000.0),
        "an ordinary question must not be treated as a topic key: {plain:?}"
    );
}

#[test]
fn the_full_text_side_drives_the_join_that_search_depends_on() {
    // `CROSS JOIN` is not decoration. With a plain `JOIN`, SQLite 3.51.3 picks
    // `observations` as the outer loop — driven by the index on `deleted_at`,
    // which it reads as selective when it matches every live row — and re-runs
    // the full-text query once per row. On a store of 3,400 memories a
    // ten-word question took 4,075 ms against 14.9 ms, for the same ten ids in
    // the same order.
    //
    // That is why nothing caught it: the answer is identical, only the time
    // changes, so every assertion about results goes on passing. A mutation
    // run downgraded the keyword and the whole suite stayed green.
    //
    // Asserted on the plan rather than on a stopwatch. `SCAN`ning the base
    // table first is the failure; the full-text side has to be the outer loop
    // and `observations` has to be reached by rowid.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "Postgres pooling", "pgbouncer"))
        .unwrap();

    // The production statement, not a copy of it. A test that writes its own
    // SQL proves SQLite plans that copy well and nothing about what runs.
    let plan: Vec<String> = store
        .connection
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            crate::store::search::matching_observations_sql(
                crate::store::search::FTS_STEMMED,
                crate::store::BM25_WEIGHTS,
            )
        ))
        .unwrap()
        .query_map(
            rusqlite::params![
                "\"postgres\"",
                None::<String>,
                None::<String>,
                None::<String>,
                10_i64
            ],
            |row| row.get::<_, String>(3),
        )
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();

    // SQLite names the aliases, so the plan for a correct query reads:
    //   SCAN fts VIRTUAL TABLE INDEX 0:M6
    //   SEARCH o USING INTEGER PRIMARY KEY (rowid=?)
    let joined = plan.join(" | ");
    let step_of = |needle: &str| plan.iter().position(|step| step.starts_with(needle));
    let fts_driving = step_of("SCAN fts");
    let base_by_rowid = plan
        .iter()
        .position(|step| step.starts_with("SEARCH o ") && step.contains("PRIMARY KEY"));

    assert!(
        fts_driving.is_some(),
        "the full-text side has to be the outer loop, scanned once: {joined}"
    );
    assert!(
        base_by_rowid.is_some(),
        "the base table has to be reached by rowid, not scanned: {joined}"
    );
    assert!(
        fts_driving < base_by_rowid,
        "reversing these is the 273x regression this exists for: {joined}"
    );
}

/// The bm25 field weights, pinned to the measurements that chose them.
///
/// Retuning these looks like free precision and is a trap, because the obvious
/// way to measure it is rigged. Questions drawn from memory *titles* reward
/// weighting titles, and a sweep on 250 of those "improved" MRR from 0.9119 to
/// 0.9448 with `(title 20, content 0.3, topic 6)`. On questions drawn from
/// memory *bodies* the same weights were **worse**, and the gain evaporated on
/// a title set built with a different seed: +0.0019.
///
/// Tuning the other way is no better. Optimised against body questions,
/// `(title 8, content 8, topic 0)` gained +0.0174 on the set it was fitted to,
/// **+0.0016 on a held-out body set** — noise — and lost **0.0315** on titles.
///
/// That is why the content weight moved to 0.5, and why it took a third shape
/// of question to justify it. Both shapes above are quotations: somebody
/// pasting words that are already in the store. The shape neither of them
/// covers is somebody *asking* — which is every prompt, and the only shape the
/// per-prompt hint ever sees. Measured on 253 real prompts with a leak-free
/// label, split in half by prompt id so the second half is held out:
///
/// ```text
///                          speaks   right
///   fitting half   1.0      85.1%   25.6%
///                  0.5      89.3%   33.9%
///   held out       1.0      88.6%   22.7%
///                  0.5      93.2%   34.1%
/// ```
///
/// It holds where the earlier candidates evaporated, and it is larger on the
/// half it was not chosen on. What it costs on the two quotation shapes, on
/// held-out halves under two sampling seeds: bodies +0.0035 and +0.0006,
/// titles +0.0011 and **-0.0072**. So there is a trade and it is a small one —
/// at MRR 0.98 that worst case is about one title question in 140 dropping
/// from first to second — against eleven points on the shape that answers
/// every prompt somebody types.
///
/// Change them again if a measurement says so, and hold it to this bar: a
/// held-out set, of every shape, including the one that is a question rather
/// than a quotation.
///
/// Conflict detection scores with its own weights and deliberately: see
/// `Store::find_candidates`, which zeroes only the project column and is
/// searching for something else.
#[test]
fn the_ranking_weights_are_the_ones_that_were_measured() {
    assert_eq!(
        crate::store::BM25_WEIGHTS,
        "5.0, 0.5, 0.0, 0.0, 0.0, 3.0",
        "the weights above are the ones the tables in this comment measured"
    );
    // And nothing ranks with its own copy of them. Three call sites wrote the
    // vector out by hand, which is how a search and the hint that answers the
    // same question drift apart in one edit.
    //
    // One statement takes them as a parameter, and that is the exception this
    // names rather than a hole in the rule: the retrieval measurement under
    // `tools/` exists to compare weight vectors, and the only way it can do
    // that against the query the product issues is to pass its own. So the
    // interpolation is allowed where the builder writes it, and every caller
    // inside the product has to hand it `BM25_WEIGHTS` — which is what the
    // second loop below checks.
    for (file, source) in [
        ("src/store/search.rs", include_str!("../search.rs")),
        (
            "src/store/observations.rs",
            include_str!("../observations.rs"),
        ),
    ] {
        for (number, line) in source.lines().enumerate() {
            if line.contains("bm25(observations_fts") || line.contains("bm25({index}") {
                assert!(
                    line.contains("{BM25_WEIGHTS}") || line.contains("{weights}"),
                    "{file}:{} ranks with weights of its own: {}",
                    number + 1,
                    line.trim()
                );
            }
            if let Some(at) = line.find("matching_observations_sql(")
                && !line[..at].contains("fn ")
            {
                let call = &line[at..];
                assert!(
                    call.contains("BM25_WEIGHTS") || call.contains(","),
                    "{file}:{} builds the ranking without saying which weights: {}",
                    number + 1,
                    line.trim()
                );
            }
        }
    }
}

/// The reranked statement differs from the shipped one only in its sort key.
///
/// The retrieval measurement under `tools/` compares the two orderings on one
/// corpus, and any difference in the join or the filters would confound that
/// comparison rather than measure the rerank. Both builders are functions so a
/// test can hold their prefixes together, which is the only way to know the
/// measurement is of the sort key and not of a query the product does not
/// issue. Broken by dropping a `WHERE` clause from the reranked builder, which
/// fails this as it should.
#[test]
fn the_reranked_statement_differs_only_in_its_sort_key() {
    let shipped = crate::store::search::matching_observations_sql(
        crate::store::search::FTS_STEMMED,
        crate::store::BM25_WEIGHTS,
    );
    let reranked = crate::store::search::matching_observations_reranked_sql(
        crate::store::search::FTS_STEMMED,
        crate::store::BM25_WEIGHTS,
    );
    let before_the_order = |sql: &str| sql.split("ORDER BY").next().unwrap().to_owned();
    assert_eq!(
        before_the_order(&shipped),
        before_the_order(&reranked),
        "the rerank has to be the same query with a different sort key"
    );
    assert_ne!(
        shipped, reranked,
        "and it has to actually change the ordering"
    );
}

#[test]
fn a_question_in_a_language_the_store_does_not_hold_is_answered_with_nothing() {
    // Widening rescues a question one unknown word took down. Left unchecked
    // it also answers a question nobody asked: a question in another language
    // matches on *function words* — `la`, `de`, `no` — against whichever
    // memories happen to share them. Measured on 22 Spanish questions against
    // a real English store, the widened pass returned ten rows for every one
    // and 21 were entirely wrong: asking about passive capture came back with
    // a session summary for an unrelated project.
    //
    // The fixture needs memories the weak query *can* reach, or this passes
    // because nothing matched at all rather than because anything was
    // refused. So a handful are in Spanish, sharing the question's function
    // words and nothing else.
    //
    // What refuses them is that the retry drops **one** term rather than
    // relaxing to any: every variant still demands eight of the nine words,
    // and these memories have none of them.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for title in [
        "The retry budget is per host and not per request",
        "The cache is invalidated on write and not on read",
        "The parser is generated and not written by hand",
    ] {
        store
            .add_observation(observation("s1", title, "a body about the same thing"))
            .unwrap();
    }
    // Enough of them that an any-word retry would have plenty to return: on
    // the real store that form gave ten rows for all 22 Spanish questions.
    for n in 0..40 {
        store
            .add_observation(observation(
                "s1",
                &format!("La factura de enero no se genera sin el impuesto {n}"),
                "un cuerpo sobre otra cosa",
            ))
            .unwrap();
    }

    // Every content word is absent; only `de`, `la`, `no` and `se` are shared,
    // which is exactly what the widened pass would answer with. The fixture is
    // checked against the index directly, because the product no longer asks
    // this question: a disjunction still drops the function words before it
    // reaches the index, and that is the other half of this test.
    let question = "por que no se guarda nada de la memoria pasiva";
    let stop_word_matches: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM observations_fts
              WHERE observations_fts MATCH '\"de\" OR \"la\" OR \"no\" OR \"se\"'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        stop_word_matches >= MIN_RECALL_SAMPLE as i64,
        "the fixture has to give the widened pass something to wrongly return, or the floor is \
         never exercised: {stop_word_matches} rows share only function words"
    );

    let answered = store.search(question, SearchOptions::default()).unwrap();
    assert!(
        answered.is_empty(),
        "a question this store cannot answer has to come back empty: {:?}",
        answered
            .iter()
            .map(|result| &result.observation.title)
            .collect::<Vec<_>>()
    );
    let any = store
        .search(
            question,
            SearchOptions {
                mode: SearchMode::Any,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        any.is_empty(),
        "a disjunction of the function words is not an answer either: {:?}",
        any.iter()
            .map(|result| &result.observation.title)
            .collect::<Vec<_>>()
    );

    let rescued = store
        .search(
            "retry budget per host and not per request kubernetes",
            SearchOptions::default(),
        )
        .unwrap();
    assert!(
        rescued
            .iter()
            .any(|result| result.observation.title.starts_with("The retry budget")),
        "one unknown word must not take the question down: {rescued:?}"
    );
    assert!(rescued.iter().all(|result| result.partial));
}

/// The tokenizer is load-bearing in Spanish too, and now measured there.
///
/// `0003` chose `porter unicode61` on English evidence and offered one Spanish
/// example in passing. Writing memories in the language of the conversation
/// makes that aside structural, so it is checked here rather than assumed.
///
/// Measured against 232 real Spanish messages out of this store: Porter folds
/// 2,117 distinct terms to 1,868. Reading all 314 merged groups by hand, the
/// Spanish ones are right — `aparece`/`aparecer`, `mantener`/`mantenible`,
/// `puede`/`puedes`, `mensaje`/`mensajes` — and it folds across languages as
/// well, putting `agente` and `agentes` on `agent`. No Spanish word was merged
/// with an unrelated one.
///
/// What it does **not** reach is participles (`guardar`/`guardado`), gender
/// (`escrito`/`escrita`) and derivations (`buscar`/`búsqueda`). Those stay
/// apart, which costs recall rather than precision, and no stemmer bundled with
/// FTS5 fixes it — the alternative to Porter here is nothing at all.
///
/// Diacritics fold before any of this: `búsqueda` and `busqueda` are one term,
/// as are `año` and `ano`, so `remove_diacritics 2` would change nothing.
#[test]
fn spanish_plurals_and_verb_forms_reach_the_same_term() {
    // The measurement below is about one tokenizer, so it is worth nothing if
    // the store has quietly moved to another. The baseline is where both
    // indexes get theirs — it was migration `0003` until that was folded in for
    // the first release — and every `fts5` table it creates has to name this
    // one.
    const TOKENIZER: &str = "tokenize = 'porter unicode61'";
    const BASELINE: &str = include_str!("../../../migrations/0001_baseline_tables.sql");
    assert_eq!(
        BASELINE.matches("USING fts5(").count(),
        BASELINE.matches(TOKENIZER).count(),
        "an index without {TOKENIZER} is not the one this test measured"
    );

    let temp = tempfile::tempdir().unwrap();
    let connection = rusqlite::Connection::open(temp.path().join("tokenize.db")).unwrap();
    connection
        .execute_batch(
            "CREATE VIRTUAL TABLE probe USING fts5(body, tokenize = 'porter unicode61');",
        )
        .unwrap();

    let mut insert = connection
        .prepare("INSERT INTO probe(body) VALUES (?1)")
        .unwrap();
    // One word per row, so a match means the two words share a term rather
    // than that they happened to sit in the same sentence.
    let together = [
        // The plural the migration named, and the `-ciones` family it did not:
        // that is most of the vocabulary an agent writes about its own work.
        ("sesion", "sesiones"),
        ("configuracion", "configuraciones"),
        ("version", "versiones"),
        ("memoria", "memorias"),
        // Verb forms, which the migration did not claim at all.
        ("puede", "puedes"),
        ("aparece", "aparecer"),
        // And the accent, which somebody asking a question often leaves off.
        ("busqueda", "búsqueda"),
    ];
    for (first, second) in together {
        insert.execute([first]).unwrap();
        let found: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM probe WHERE probe MATCH ?1",
                [format!("\"{second}\"")],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            found, 1,
            "{first:?} and {second:?} have to be one term, not two"
        );
        connection.execute("DELETE FROM probe", []).unwrap();
    }

    // And the honest other half: these are two terms, and a question using one
    // does not reach a memory written with the other.
    for (first, second) in [("guardar", "guardado"), ("buscar", "busqueda")] {
        insert.execute([first]).unwrap();
        let found: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM probe WHERE probe MATCH ?1",
                [format!("\"{second}\"")],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            found, 0,
            "{first:?} and {second:?} do not fold; if they now do, the \
             tokenizer changed and the measurement above is stale"
        );
        connection.execute("DELETE FROM probe", []).unwrap();
    }
}

/// The hint in front of a prompt reads the whole question, not its opening.
///
/// Words are taken in the order they were typed and cut at
/// `MAX_ANY_TERMS`, which was a dozen — about where an ordinary question
/// stops introducing itself and starts saying what it is about. Measured over
/// 223 real prompts against the memory saved after each: nine gained the right
/// memory when the cut moved out to thirty-two, and none lost it.
///
/// Nothing tested this function at all, which is how a bound that halved what
/// it read went unnoticed while the note above it described a pipeline that no
/// longer existed.
#[test]
fn a_prompt_is_read_past_its_opening_words() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    // Enough memories to be a sample rather than a coincidence: the recall
    // refuses to claim anything from fewer than three rows, and it keeps only
    // what beats the median of what it found.
    for index in 0..8 {
        store
            .add_observation(observation(
                "s1",
                &format!("Nota general sobre el arranque número {index}"),
                "Un cuerpo cualquiera que habla del arranque y de la sesión.",
            ))
            .unwrap();
    }
    store
        .add_observation(observation(
            "s1",
            "El planificador de consultas y sus estadísticas",
            "Por qué un índice sin estadísticas no se elige nunca.",
        ))
        .unwrap();

    // Twelve words of preamble, and then the word that says what is being
    // asked. Every one of the first twelve is in the other memories, so a
    // reader that stops there has plenty to answer with and answers wrong.
    let prompt = "hola buenas mira sobre esto que hablamos antes del arranque \
                  general nota cuerpo estadisticas";
    let matches = store.prompt_matches(prompt, "leteo", 3).unwrap();
    let titles: Vec<&str> = matches
        .iter()
        .map(|found| found.title.as_str())
        .collect::<Vec<_>>();
    assert!(
        titles
            .iter()
            .any(|title| title.contains("planificador de consultas")),
        "the word the question turns on comes after the preamble: {titles:?}"
    );
}

/// A word found only where the ranking gives it no weight names nothing.
///
/// Forty memories, every one of type `discovery` in project `leteo`, and not
/// one says either word in its title or body. Before the hint was asked only of
/// the weighted columns, both prompts matched all forty at exactly zero, the
/// median of the sample was zero, and the first three cleared a floor of zero.
#[test]
fn a_prompt_matching_only_zero_weight_columns_names_nothing() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for index in 0..40 {
        store
            .add_observation(observation(
                "s1",
                &format!("Staged rollout step {index}"),
                &format!("the rollout of wave {index} waits for the previous wave's error budget"),
            ))
            .unwrap();
    }
    let policy = store
        .add_observation(observation(
            "s1",
            "Error budget policy",
            "a wave that spends its error budget halts the next one",
        ))
        .unwrap()
        .observation;

    // The positive control: words in a weighted column still pick a memory
    // out, so the silence below is the filter's and not a hint that says
    // nothing to anybody.
    let named: Vec<i64> = store
        .prompt_matches("error budget", "leteo", 3)
        .unwrap()
        .into_iter()
        .map(|memory| memory.id)
        .collect();
    assert!(named.contains(&policy.id), "{named:?}");

    // Two words each, because one word is below `MIN_PROMPT_TERMS` and would be
    // silent whatever the columns were.
    for prompt in ["discovery leteo", "leteo discovery"] {
        let named: Vec<String> = store
            .prompt_matches(prompt, "leteo", 3)
            .unwrap()
            .into_iter()
            .map(|memory| memory.title)
            .collect();
        assert!(
            named.is_empty(),
            "`{prompt}` is only a type and a project name here: {named:?}"
        );
    }
}

/// `OBSERVATION_INDEX_COLUMNS` is the live index's column order.
///
/// `weighted_index_columns` pairs it with `BM25_WEIGHTS` by position, so a list
/// out of step with the table would put a weight on the wrong column and the
/// hint would search one the ranking ignores.
#[test]
fn the_index_columns_are_the_ones_the_table_declares() {
    let (_temp, store) = store();
    let declared: Vec<String> = store
        .connection
        .prepare("SELECT name FROM pragma_table_info('observations_fts') ORDER BY cid")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(declared, crate::store::OBSERVATION_INDEX_COLUMNS);
    assert_eq!(
        crate::store::BM25_WEIGHTS.split(',').count(),
        declared.len(),
        "one weight a column"
    );
}

/// A function word alone is not evidence that a memory is about the prompt.
///
/// `for` is rare enough in a store of four memories to score better than the
/// floor on its own: asking for a name for a cat named the paging decision
/// until this rule existed. The limit is ten, well past the four memories, so
/// nothing here is excluded by how many were asked for — the paging memory is
/// absent because the rule refused it, and the naming memory is present because
/// the prompt is about it.
#[test]
fn a_function_word_alone_is_not_evidence_of_a_subject() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for (title, body) in [
        (
            "Keyset pagination for the orders list",
            "a (created_at, id) cursor makes page N cost the same as page 1",
        ),
        (
            "Naming a release",
            "a release takes the name of the tag that published it",
        ),
        (
            "The office cat",
            "a cat sleeps on the keyboard and wakes when the build fails",
        ),
        (
            "Suggesting a name in the review",
            "the reviewer suggests a name and the cat is never consulted about it",
        ),
    ] {
        store
            .add_observation(observation("s1", title, body))
            .unwrap();
    }

    let named = store
        .prompt_matches("suggest a name for a cat", "leteo", 10)
        .unwrap();
    let titles: Vec<&str> = named.iter().map(|memory| memory.title.as_str()).collect();
    assert!(
        titles.contains(&"Suggesting a name in the review"),
        "the memory the prompt is about is named: {titles:?}"
    );
    assert!(
        !titles.contains(&"Keyset pagination for the orders list"),
        "`for` is the only word the paging memory shares: {titles:?}"
    );

    assert_eq!(
        store
            .prompt_matches("suggest a name for a cat", "leteo", 1)
            .unwrap()
            .len(),
        1,
        "the caller's limit still bounds what is named"
    );
}

/// The function words are read from every language, not only English.
///
/// `para` is Spanish and Portuguese and `que` is Spanish, French and Catalan,
/// so the exclusive map `detect` counts holds neither: asking that map this
/// question answers no for both. Then `que para como` carries content, the
/// index memory matches two of those words strongly enough to clear the floor,
/// and it is named. With the lists read as a union, the prompt has no subject
/// word and is answered with nothing.
///
/// The named-memory side of the rule is the English test beside this one; the
/// only difference between them is which lists a word is looked up in.
#[test]
fn a_spanish_function_word_alone_is_not_evidence_either() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for (title, body) in [
        (
            "Índice parcial para los pedidos activos",
            "el 90% de las filas están archivadas y el índice bajó de 3 GB a 280 MB",
        ),
        (
            "El nombre del gato",
            "el gato se llama Miso y el nombre que le pusieron consta en la libreta",
        ),
        (
            "Sugerir un nombre",
            "cuando alguien sugiere un nombre, el gato decide y nadie discute",
        ),
        (
            "Nombres en la revisión",
            "el revisor apunta el nombre para el gato del equipo",
        ),
    ] {
        store
            .add_observation(observation("s1", title, body))
            .unwrap();
    }

    let named = store.prompt_matches("que para como", "leteo", 10).unwrap();
    assert!(
        named.is_empty(),
        "`que` and `para` reach the memories and say nothing about the prompt: {named:?}"
    );
}

/// Search reads two indexes, and each rescues what the other loses.
///
/// The stemmed index is what lets a question asked with a different ending
/// find anything: `porter` folds `configuracion`/`configuraciones`. What it
/// costs is that more memories match the same words, so the one somebody
/// quoted is diluted — measured on a real store, six words quoted out of a
/// memory find it first 78% of the time stemmed and 84% unstemmed, while a
/// question with two of six words re-inflected is answered 63% of the time
/// stemmed and **0%** unstemmed.
///
/// Both halves are asserted, and each fails with one index alone. The first
/// fails on the stemmed index: twelve plurals crowd out the singular that was
/// quoted word for word. The second fails on the unstemmed one, and not
/// through the widened retry either — one term is below the two the widening
/// needs, so an unstemmed store answers nothing at all.
#[test]
fn both_the_written_word_and_the_inflected_one_find_the_memory() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    // Plurals of every word of the question, in titles shorter than the one
    // that answers it — which is what makes bm25 prefer them once a stemmer
    // has made all of them match.
    for index in 0..12 {
        store
            .add_observation(observation(
                "s1",
                &format!("Memorias perdidas solas {index}"),
                "Cuerpo corto.",
            ))
            .unwrap();
    }
    store
        .add_observation(observation(
            "s1",
            "La memoria perdida sola de una configuracion que nadie encontro",
            "Un cuerpo bastante mas largo que el de los rivales, con relleno suficiente para que \
             su longitud pese en el ranking.",
        ))
        .unwrap();

    let found = |query: &str| {
        store
            .search(query, SearchOptions::default())
            .unwrap()
            .first()
            .map(|result| (result.observation.title.clone(), result.partial))
    };

    // Quoted as written. The stemmed index puts five plurals above it.
    assert_eq!(
        found("memoria perdida sola")
            .map(|(title, _)| title)
            .as_deref(),
        Some("La memoria perdida sola de una configuracion que nadie encontro"),
        "a question quoting the memory word for word has to find it first"
    );
    // And asked with another ending, which only the stemmer can answer. Not
    // partial: this is the strict pass, not the widened rescue.
    assert_eq!(
        found("configuraciones"),
        Some((
            "La memoria perdida sola de una configuracion que nadie encontro".to_owned(),
            false
        )),
        "an inflected question has to find it too; this is what the stemmer is for"
    );
}

/// One bar for every memory the hint might name.
///
/// There used to be two: a looser one for a memory outside the session's
/// opening block. Measured on 170 labelled prompts, dropping it made the hint
/// silent on 56 of 100 prompts with nothing to add instead of 23, for one lost
/// hit of 31; the numbers are in `prompt_matches`.
///
/// Asserted on numbers rather than on a corpus, and that is deliberate: bm25
/// needs a varied one for a median to mean anything, and fifty near-identical
/// fixtures score every term at nothing.
#[test]
fn the_bar_is_the_same_for_every_memory_the_hint_might_name() {
    use crate::store::search::worth_naming;

    // Scores are negative and better is more negative, so a smaller margin is
    // a looser bar: with a median of -10 the bar is -16.
    let median = -10.0;

    assert!(worth_naming(-20.0, median), "squarely good is named");
    let between = median * (FALLBACK_RECALL_MARGIN + RECALL_MARGIN) / 2.0;
    assert!(
        !worth_naming(between, median),
        "between the fallback margin and the hint's is what the looser bar let through"
    );
    assert!(!worth_naming(-5.0, median), "weak is weak");
}

/// A memory that only clears the old looser bar is not named, and a clearly
/// relevant one still is.
///
/// Built from a store and not from numbers, because the claim is about what the
/// hint does with a real ranking. The fixture is checked before it is used: it
/// recomputes the ranks the hint sees and requires at least one candidate that
/// clears `FALLBACK_RECALL_MARGIN` and not `RECALL_MARGIN`, the two bars the
/// hint once used, so a corpus that drifted into having none, or a retuning
/// that closes the band, cannot let the first assertion pass for nothing.
#[test]
fn a_memory_between_the_two_old_bars_is_no_longer_named() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    // Tiers, so the median sits on the ordinary match and the others stand off
    // it by a controlled amount: eight that carry only `arranque`, three that
    // carry it and `servicio`, four that carry `cola` as well, and the one that
    // is about the prompt. Unrelated memories, half of them saying `servicio`,
    // keep the project a realistic size and give the words a document
    // frequency.
    let save = |store: &mut Store, title: String, body: String| {
        store
            .add_observation(observation("s1", &title, &body))
            .unwrap();
    };
    for index in 0..8 {
        save(
            &mut store,
            format!("Nota {index} sobre el arranque"),
            format!("arranque del sistema {index}"),
        );
    }
    for index in 0..4 {
        save(
            &mut store,
            format!("Nota {index} sobre el arranque y la cola"),
            format!("arranque cola del sistema {index}"),
        );
    }
    for index in 0..3 {
        save(
            &mut store,
            format!("Nota {index} sobre el arranque del servicio"),
            format!("arranque del servicio {index}"),
        );
    }
    for index in 0..30 {
        save(
            &mut store,
            format!("Cambio {index} de otra cosa"),
            format!(
                "nada que ver con esto {index} {}",
                if index % 2 == 0 { "servicio" } else { "" }
            ),
        );
    }
    save(
        &mut store,
        "Planificador de consultas y estadisticas".to_owned(),
        "El planificador no elige el indice sin estadisticas del indice.".to_owned(),
    );

    let prompt = "arranque servicio cola planificador estadisticas";
    let terms =
        crate::memory::normalize::fts_any_of(&crate::memory::normalize::prompt_terms(prompt));
    let terms = crate::memory::normalize::fts_within_project(&terms, "leteo").unwrap_or(terms);
    let mut statement = store
        .connection
        .prepare(&crate::store::search::prompt_recall_sql())
        .unwrap();
    let ranked: Vec<(String, f64)> = statement
        .query_map(
            rusqlite::params![terms, "leteo", RECALL_SAMPLE as i64],
            |row| Ok((row.get::<_, String>("title")?, row.get::<_, f64>("rank")?)),
        )
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut sorted: Vec<f64> = ranked.iter().map(|(_, rank)| *rank).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let median = sorted[sorted.len() / 2];
    let between: Vec<&str> = ranked
        .iter()
        .filter(|(_, rank)| {
            *rank <= median * FALLBACK_RECALL_MARGIN && *rank > median * RECALL_MARGIN
        })
        .map(|(title, _)| title.as_str())
        .collect();
    assert!(
        !between.is_empty(),
        "the fixture needs a candidate that clears the fallback margin and not the hint's: {ranked:?}"
    );

    let named: Vec<String> = store
        .prompt_matches(prompt, "leteo", 20)
        .unwrap()
        .into_iter()
        .map(|found| found.title)
        .collect();
    for title in &between {
        assert!(
            !named.iter().any(|named| named == title),
            "{title:?} only clears the looser bar and must stay unnamed: {named:?}"
        );
    }
    assert!(
        named.iter().any(|title| title.starts_with("Planificador")),
        "the clearly relevant memory is still named: {named:?}"
    );
}

/// Narrowing inside the index must not narrow away the project's own memories.
///
/// The project is now part of the `MATCH`, as a phrase over a tokenised
/// column. That is only a way of not scoring other projects' memories, and it
/// can go wrong in a way the `WHERE` never could: a name the tokenizer splits
/// — `nas.archive`, `example-school.com`, `task-board` — has to keep
/// finding its own memories, and a name with no letters or digits in it at all
/// must not turn the query into a syntax error and silence the search.
#[test]
fn a_project_whose_name_the_tokenizer_splits_still_finds_its_memories() {
    let (_temp, mut store) = store();
    for project in ["nas.archive", "task-board", "---"] {
        store.enroll_project(project).unwrap();
        store
            .create_session(project, project, &format!("C:/{project}"))
            .unwrap();
        let mut memory = observation(project, "The connection pool leaked", "under load");
        memory.project = Some(project.to_owned());
        store.add_observation(memory).unwrap();
    }

    for project in ["nas.archive", "task-board", "---"] {
        let found = store
            .search(
                "connection pool",
                SearchOptions {
                    project: Some(project.to_owned()),
                    ..SearchOptions::default()
                },
            )
            .unwrap();
        assert_eq!(
            found.len(),
            1,
            "the project has to find its own memory: {project}"
        );
        // Normalised on the way in: `---` is stored as `-`, which is exactly
        // the name with nothing for the tokenizer to index.
        assert_eq!(
            found[0].observation.project,
            Some(crate::memory::normalize::project(project))
        );
    }

    // And the narrowing still means something: the memories are identical, so
    // only the project tells them apart.
    let found = store
        .search(
            "connection pool",
            SearchOptions {
                project: Some("task-board".to_owned()),
                ..SearchOptions::default()
            },
        )
        .unwrap();
    assert_eq!(found.len(), 1, "and no other project's copy comes with it");
}

/// Both indexes have to accept the narrowed query, not just the stemmed one.
///
/// `fused_observations` reads two tables and merges them by rank, and it is
/// deliberately forgiving: an unreadable unstemmed index logs a line and
/// searches the stemmed one alone. That is right for a store mid-migration and
/// wrong as a way to find out that a query the code builds is invalid — the
/// search would go on working, quietly back down to one tokenizer, and the
/// only difference would be worse answers.
///
/// So this asserts the narrowing parses against both, which is the thing that
/// could differ between them. What the fusion is worth is measured, not
/// asserted: the table is in `Store::fused_observations`.
#[test]
fn the_project_narrowing_is_valid_against_both_indexes() {
    let (_temp, store) = store();
    let narrowed =
        crate::memory::normalize::fts_within_project("\"pool\" OR \"leak\"", "leteo").unwrap();
    for index in [
        crate::store::search::FTS_STEMMED,
        crate::store::search::FTS_EXACT,
    ] {
        let count: Result<i64, _> = store.connection.query_row(
            &format!("SELECT count(*) FROM {index} WHERE {index} MATCH ?1"),
            [&narrowed],
            |row| row.get(0),
        );
        assert!(
            count.is_ok(),
            "{index} refused the narrowed query: {count:?}"
        );
    }
}

/// How many are named and what an ordinary match looks like are two questions.
///
/// The floor is the median of the candidates scored, so how many are scored
/// decides where it lands — and the sample used to be `(limit * 8).max(24)`,
/// which tied it to what the caller asked for. Measured over 277 real prompts
/// with a leak-free label, on the held-out half, a sample of 24 is right 31.5%
/// of the time and one of 40 is right 24.5%. So raising the limit from three
/// to five would have deepened the sample underneath and cost seven points —
/// while looking exactly like the price of naming more memories, which is the
/// opposite of true: naming five out of a sample of 24 measures *better* than
/// naming three, 39.2% against 36.0%.
///
/// Asserted on the source rather than on behaviour, and that is not laziness.
/// A deeper sample can only *loosen* the floor — bm25 is negative and the tail
/// of a candidate list sits near zero, so more candidates pull the median
/// toward zero — and rank order does not change with depth. So the top three
/// clear both bars and come back identical either way: the damage is to what
/// else is let in, and to what the bar would have been on a different corpus.
/// Two fixtures were written trying to catch it before this was understood,
/// and both passed with the bug in place.
#[test]
fn the_sample_the_floor_is_taken_from_does_not_depend_on_the_limit() {
    let source = include_str!("../search.rs");
    let line = source
        .lines()
        .find(|line| line.contains("let sample"))
        .expect("prompt_matches samples candidates before it judges them");
    assert!(
        line.contains("RECALL_SAMPLE"),
        "the sample has to be the constant, not a function of the caller's limit: {}",
        line.trim()
    );
    assert!(
        !line.contains("limit"),
        "the sample must not mention the limit at all: {}",
        line.trim()
    );
}

/// A question gets an answer, marked for what it is.
///
/// The strict pass wants every word and the widened one wants all but one:
/// both are built for a quotation with a word wrong in it. A question is not
/// that, and on 277 real prompts the two of them together came back empty for
/// 80.5% — while the per-prompt hint, given the same words, named something
/// useful a third of the time. The tool an agent calls on purpose was the one
/// that said nothing.
#[test]
fn a_question_that_matches_no_memory_word_for_word_is_still_answered() {
    let (_temp, mut store) = store();
    store.create_session("s1", "Leteo", "C:/repo").unwrap();
    for (title, body) in [
        (
            "The connection pool leaked",
            "it was never returned on the error path and the process ran out",
        ),
        (
            "The retry budget outlived its timeout",
            "three attempts against a two second deadline, so the last never ran",
        ),
        (
            "SQLite planned the join badly",
            "no statistics existed, so the index added for it was never chosen",
        ),
        (
            "A deleted memory called itself active",
            "the state field looked at the wrong column first",
        ),
    ] {
        store
            .add_observation(observation("s1", title, body))
            .unwrap();
    }

    // Fourteen words, none of them a quotation: this is what somebody asks.
    // Long enough that the all-but-one retry does not run either.
    let asked = "why does the connection get lost when the deadline passes and nobody \
                 retries anything";
    let found = store
        .search(
            asked,
            SearchOptions {
                project: Some("leteo".to_owned()),
                ..SearchOptions::default()
            },
        )
        .unwrap();

    assert!(
        !found.is_empty(),
        "a question about something the store holds must not come back empty"
    );
    assert!(
        found.iter().all(|result| result.partial),
        "and it has to say these matched some of the words, not all of them"
    );
    // Still a floor, not everything that shares a word.
    assert!(
        found.len() <= 3,
        "the closest few, not the whole project: {}",
        found.len()
    );
}

/// A loosened question does not come back headed by a session summary.
///
/// The strict pass keeps them: a question whose words name what a session did
/// should find that session. The relaxed stages do not, which is the rule
/// `nearest_observations` and `prompt_matches` already keep — they are the most
/// common memories on a busy project, they all read alike, and they were most
/// of what the relevance test was there to reject.
///
/// Measured over 80 real questions asked in their own projects: six were
/// answered by the strict pass and none of those led with a summary, while 74
/// fell through to a relaxed stage and 54 of those — 73% — came back headed by
/// one. Removing them cost no question its answer: 80 of 80 still found
/// something.
#[test]
fn a_loosened_question_is_not_answered_by_a_session_summary() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();

    let mut summary = observation(
        "s1",
        "Session summary: leteo",
        "the session went over the connection pool, the retry ladder, the index the \
         planner would not choose, and a great many other things besides",
    );
    summary.kind = crate::memory::model::SESSION_SUMMARY.to_owned();
    let summary = store.add_observation(summary).unwrap().observation;
    let specific = store
        .add_observation(observation(
            "s1",
            "The retry ladder was capped at three",
            "the connection pool gave up too early",
        ))
        .unwrap()
        .observation;

    // Loosened: `kubernetes` is a word this store has never seen, so the strict
    // pass finds nothing and the widened one answers.
    let widened = store
        .search("retry ladder kubernetes", SearchOptions::default())
        .unwrap();
    assert!(widened.iter().all(|hit| hit.partial), "{widened:?}");
    assert!(
        widened.iter().all(|hit| hit.observation.id != summary.id),
        "a loosened question must not be answered by a summary: {:?}",
        widened
            .iter()
            .map(|hit| &hit.observation.title)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        widened.first().map(|hit| hit.observation.id),
        Some(specific.id),
        "the memory that answers it is still there: {widened:?}"
    );

    // And the strict pass still finds a summary by its own words.
    let exact = store
        .search("Session summary leteo", SearchOptions::default())
        .unwrap();
    assert_eq!(
        exact.first().map(|hit| hit.observation.id),
        Some(summary.id),
        "a question that names the session must still find it: {exact:?}"
    );
    assert!(!exact[0].partial);
}

/// A search that names the type finds the summary the relaxed stages keep out.
///
/// `is_searchable_kind` says a search narrowed by type can return a summary, and
/// `visible_observations` narrows to it — but every relaxed stage then removed
/// it, so `type: session_summary` returned nothing at all once the strict pass
/// failed. The exclusion is for a query that did not ask; one that names the
/// type asked for exactly this.
#[test]
fn a_query_that_names_the_type_finds_the_summary_the_relaxed_stages_keep_out() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();

    let mut summary = observation(
        "s1",
        "Session summary: leteo",
        "the session went over the connection pool, the retry ladder, the index the \
         planner would not choose, and a great many other things besides",
    );
    summary.kind = crate::memory::model::SESSION_SUMMARY.to_owned();
    let summary = store.add_observation(summary).unwrap().observation;
    store
        .add_observation(observation(
            "s1",
            "The retry ladder was capped at three",
            "the connection pool gave up too early",
        ))
        .unwrap();

    let by_type = || SearchOptions {
        kind: Some(crate::memory::model::SESSION_SUMMARY.to_owned()),
        ..SearchOptions::default()
    };

    // The widened stage: `kubernetes` is a word this store has never seen, so the
    // strict pass finds nothing and one word is dropped.
    let widened = store.search("retry ladder kubernetes", by_type()).unwrap();
    assert!(
        widened.iter().any(|hit| hit.observation.id == summary.id),
        "a type-narrowed loosened question finds the summary: {widened:?}"
    );

    // The prefix stage: no word is dropped and none is added, so the strict pass
    // cannot match `sess` against `session`.
    let prefix = store.search("sess summ leteo", by_type()).unwrap();
    assert!(
        prefix.iter().any(|hit| hit.observation.id == summary.id),
        "a type-narrowed fragment finds the summary: {prefix:?}"
    );
}

#[test]
fn a_full_page_says_whether_more_is_behind_it_at_every_limit_including_the_cap() {
    // Asked at the cap, the answer used to be silence.
    //
    // `search_with_more` asks for one row past the limit and reports `more` if
    // it comes back, but it asked through `search`, which clamps to
    // `max_search_results` itself. So the probe row was thrown away at exactly
    // the limit where it decides the answer: a search for twenty on a store
    // holding twenty-five matches came back with a full page, `more` false, and
    // neither surface said a word. Below the cap the caller's own limit ended
    // the list and the reply said so; above it the reply said the cap had; at
    // the cap, which is where a caller who wants everything lands, nothing.
    //
    // Driven by the property rather than by the three cases, so a fourth
    // arrives already covered: at every limit, `more` is true exactly when a
    // memory matched that was not handed back.
    let (_temp, mut store) = store();
    let cap = store.config.max_search_results;
    store.create_session("s1", "Leteo", "C:/repo").unwrap();
    let total = cap + 5;
    for n in 0..total {
        store
            .add_observation(observation("s1", &format!("Widget {n}"), "widget"))
            .unwrap();
    }

    for asked in [1, 3, cap - 1, cap, cap + 1, cap * 3] {
        let (found, more) = store
            .search_with_more(
                "widget",
                SearchOptions {
                    limit: Some(asked),
                    ..SearchOptions::default()
                },
            )
            .unwrap();
        let handed_back = asked.min(cap);
        assert_eq!(
            found.len(),
            handed_back,
            "a search for {asked} of {total} matches should hand back {handed_back}"
        );
        assert!(
            more,
            "{total} matched and {handed_back} came back, so something is behind the page"
        );
    }

    // And the other half of the property, which is what keeps the sentence
    // honest: with nothing behind the page, `more` is false however the page
    // was ended. Asking for fifty and matching exactly twenty was called
    // clamped, and "not everything that matched" was a false statement about a
    // complete answer.
    for asked in [total, cap + 1, cap * 3] {
        let (found, more) = store
            .search_with_more(
                "Widget 0",
                SearchOptions {
                    limit: Some(asked),
                    ..SearchOptions::default()
                },
            )
            .unwrap();
        assert_eq!(found.len(), 1, "one memory carries that exact title");
        assert!(!more, "one matched and one came back, so nothing is behind");
    }
}

/// A blank narrowing is no narrowing, on every read that takes one.
///
/// `project` had this right — an empty one falls back to detection — and the
/// two beside it did not, in two different ways. `scope: ""` went through
/// `normalize::scope`, which folds anything it does not recognise onto
/// `project`, so an empty filter quietly narrowed the answer to project scope.
/// `type: ""` went through `normalize::kind`, which leaves it empty, so the
/// answer was narrowed to a type no memory has — and came back empty with the
/// hint that blames the words, which is the one explanation that was not true.
///
/// The fold is right for a value being stored and wrong for one being asked
/// about, and that is the whole distinction: the same normaliser, two jobs.
#[test]
fn a_blank_narrowing_narrows_nothing() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for (title, scope) in [
        ("A project memory", "project"),
        ("A personal memory", "personal"),
        ("Another project memory", "project"),
    ] {
        store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: title.to_owned(),
                content: "a widget body worth finding".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: scope.to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    store
        .add_observation(observation("s1", "A bugfix", "a widget body worth finding"))
        .unwrap();

    let search = |kind: Option<&str>, scope: Option<&str>| {
        store
            .search(
                "widget",
                SearchOptions {
                    kind: kind.map(str::to_owned),
                    scope: scope.map(str::to_owned),
                    ..SearchOptions::default()
                },
            )
            .unwrap()
            .len()
    };
    let everything = search(None, None);
    assert!(everything >= 4, "all four are findable: {everything}");

    // Blank in either of the two, in either spelling, answers the whole thing.
    for blank in ["", "   "] {
        assert_eq!(
            search(Some(blank), None),
            everything,
            "an empty type is not a type filter"
        );
        assert_eq!(
            search(None, Some(blank)),
            everything,
            "an empty scope is not a scope filter"
        );
    }

    // And the filters still filter, without which the above passes by doing
    // nothing at all.
    assert!(
        search(Some("decision"), None) < everything,
        "a real type narrows"
    );
    assert!(
        search(None, Some("personal")) < everything,
        "a real scope narrows"
    );

    // The other two reads that take a scope, which shared the fold.
    let recent = |scope: Option<&str>| {
        store
            .recent_memories(Some("leteo"), scope, 50)
            .unwrap()
            .len()
    };
    assert_eq!(recent(Some("")), recent(None), "recent takes it too");
    assert!(recent(Some("personal")) < recent(None), "and still narrows");

    store.pin_observation(2, None).unwrap();
    let pinned = |scope: Option<&str>| {
        store
            .pinned_observations(Some("leteo"), scope, usize::MAX)
            .unwrap()
            .0
            .len()
    };
    assert_eq!(pinned(Some("   ")), pinned(None), "and so does pinned");
    assert!(pinned(None) > 0, "there is a pinned one to count");
}

/// The answer keeps the order the ranking chose, and every field of every row.
///
/// The stages rank ids now and the bodies are fetched once at the end, because
/// reading three times as many whole rows as are returned moved 9.8 MB of
/// memory bodies through `map_observation` to show 392 memories over 200 real
/// prompts — 91% of it discarded unread. Two things can go quietly wrong when
/// a fetch is split off from the ranking that decided it.
///
/// `WHERE id IN (…)` does not promise the order of the list, and SQLite will
/// happily answer it by rowid: an answer sorted by id instead of by rank looks
/// entirely reasonable and is the wrong memory first. So the fixture is built
/// with the ranking deliberately against the ids — the best match is the
/// highest id — and nothing here would notice if the two agreed.
///
/// And the row that comes back has to be the whole row. What the stages carry
/// is an id, a type and a score; every other field arrives only from the
/// fetch, so a body or a project left behind would show up as an empty string
/// rather than as an error.
#[test]
fn the_fetch_keeps_the_ranking_and_brings_the_whole_row() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for (index, (title, content)) in [
        ("Una nota lateral", "menciona zarandaja una vez de pasada"),
        ("Otra nota lateral", "menciona zarandaja una vez"),
        ("Zarandaja de refilón", "el cuerpo habla de otra cosa"),
        (
            "Zarandaja, zarandaja y zarandaja",
            "zarandaja por todas partes",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: title.to_owned(),
                content: content.to_owned(),
                tool_name: Some(format!("herramienta-{index}")),
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }

    let found = store.search("zarandaja", SearchOptions::default()).unwrap();
    assert_eq!(found.len(), 4, "{found:?}");
    assert!(
        found[0].observation.id > found[3].observation.id,
        "el mejor casamiento es el id más alto, así que un orden por id se vería aquí: {:?}",
        found
            .iter()
            .map(|r| (r.observation.id, r.rank))
            .collect::<Vec<_>>()
    );
    for pair in found.windows(2) {
        assert!(
            pair[0].rank <= pair[1].rank,
            "bm25 es mejor cuanto más bajo: {:?}",
            found.iter().map(|r| r.rank).collect::<Vec<_>>()
        );
    }

    // And the whole row, not the three columns it was ordered by.
    let mejor = &found[0].observation;
    assert_eq!(mejor.title, "Zarandaja, zarandaja y zarandaja");
    assert_eq!(mejor.content, "zarandaja por todas partes");
    assert_eq!(mejor.kind, "decision");
    assert_eq!(mejor.project.as_deref(), Some("leteo"));
    assert_eq!(mejor.scope, "project");
    assert_eq!(mejor.tool_name.as_deref(), Some("herramienta-3"));
    assert_eq!(mejor.session_id, "s1");
    assert!(!mejor.sync_id.is_empty());
    assert!(!mejor.created_at.is_empty());
}

/// A word somebody half-remembers is found by the part they do remember.
///
/// The strict pass wants the whole token, so `pgboun` fails it exactly the way
/// a word the store has never seen does. The prefix stage opens every word at
/// its end — the smaller claim than the widening's dropping one — and the
/// benchmark's partial-word set is what it is for: over those thirteen queries
/// the two fragment stages take MRR from 0.231 to 0.923.
///
/// The fragment is taken from the *body* on purpose. The substring stage below
/// reads titles only, so a fragment that happened to sit in a title would be
/// answered by that stage too and this test would pass with the prefix stage
/// gone. Here the title does not contain it, and with one memory in the store
/// the last-resort stage has nothing to sample either, so the prefix stage is
/// the only one that can answer.
#[test]
fn a_word_somebody_half_remembers_is_found_by_its_prefix() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Connection notes",
            "pgbouncer pools connections in transaction mode",
        ))
        .unwrap();

    let found = store.search("pgboun", SearchOptions::default()).unwrap();
    assert_eq!(
        found.len(),
        1,
        "a half-remembered word has to find the memory: {found:?}"
    );
    assert_eq!(found[0].observation.title, "Connection notes");
    assert!(
        found[0].partial,
        "a fragment matched less than the whole word, and has to say so"
    );
}

/// A fragment from inside a word is found in the title that holds it.
///
/// `telemetr` is not the beginning of `OpenTelemetry`, so no prefix query
/// reaches it, and dropping the word leaves nothing to search on. The substring
/// stage asks whether the title *contains* the fragment, which is the only
/// question that answers an identifier somebody half-remembers from the middle
/// out.
#[test]
fn a_fragment_from_inside_a_word_is_found_in_the_title() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "OpenTelemetry collector setup",
            "the exporter sends spans to the collector",
        ))
        .unwrap();

    let found = store.search("telemetr", SearchOptions::default()).unwrap();
    assert_eq!(
        found.len(),
        1,
        "a fragment from inside a word has to find the memory: {found:?}"
    );
    assert_eq!(found[0].observation.title, "OpenTelemetry collector setup");
    assert!(
        found[0].partial,
        "a fragment matched less than the whole word, and has to say so"
    );
}

/// A title's accented capitals are folded by the same rule as the term.
///
/// The substring stage lowered the title with SQLite's `lower()`, which folds
/// ASCII only, while the term was lowercased by Rust — so `CONFIGURACIÓN`
/// stayed `configuraciÓn` on the title's side and `instr` could not find
/// `guració` in it. The fragment is inside the title and the body carries no
/// other word the earlier stages could use, so the stage under test is the one
/// that has to answer.
#[test]
fn a_fragment_with_an_accented_capital_is_found_in_the_title() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "CONFIGURACIÓN del servidor",
            "el archivo de la máquina cambió",
        ))
        .unwrap();

    let found = store.search("guració", SearchOptions::default()).unwrap();
    assert_eq!(
        found.len(),
        1,
        "a fragment of a shouted word with an accent has to find the memory: {found:?}"
    );
    assert_eq!(found[0].observation.title, "CONFIGURACIÓN del servidor");
    assert!(
        found[0].partial,
        "a fragment matched less than the whole word, and has to say so"
    );
}

/// The title fragment stage wants every word inside the title, never any of
/// them.
///
/// A disjunction here would answer a question the widened retry is about to
/// answer properly with whichever title shares one common word — the noise the
/// widened stage's own note is about — and it would run before that retry, so
/// the wrong answer would arrive first. `telemetr` is inside both titles;
/// `kubernetes` is inside neither, and requiring both terms returns nothing
/// because no title holds both.
#[test]
fn the_title_fragment_stage_demands_every_word() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "OpenTelemetry collector setup",
            "the exporter sends spans to the collector",
        ))
        .unwrap();
    store
        .add_observation(observation(
            "s1",
            "Telemetry and the dashboard",
            "a different memory",
        ))
        .unwrap();

    let found = store
        .search("telemetr kubernetes", SearchOptions::default())
        .unwrap();
    assert!(
        found.is_empty(),
        "the fragment stage has to demand every word, not any: {found:?}"
    );
}

/// The vocabulary a correction reads, whether or not this connection built it.
fn vocabulary_tables(store: &Store) -> i64 {
    store
        .connection
        .query_row(
            "SELECT count(*) FROM sqlite_temp_master WHERE name = ?1",
            [crate::store::search::VOCAB_TABLE],
            |row| row.get(0),
        )
        .unwrap()
}

/// A typo is read as the word the store holds, and both surfaces can say which.
#[test]
fn a_typo_is_read_as_the_word_the_store_holds() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Fixed connection pool exhaustion under load",
            "one pgxpool.Pool is built in main and injected",
        ))
        .unwrap();

    let (found, _more, corrections) = store
        .search_with_more_and_corrections("conection pool exaustion", SearchOptions::default())
        .unwrap();
    assert_eq!(
        found.len(),
        1,
        "a question with two typos has to find the memory: {found:?}"
    );
    assert_eq!(
        corrections,
        vec![
            Correction {
                asked: "conection".to_owned(),
                used: "connection".to_owned(),
            },
            Correction {
                asked: "exaustion".to_owned(),
                used: "exhaustion".to_owned(),
            },
        ],
        "every corrected term is named, in the order it was asked"
    );
}

/// A search that answers never builds the vocabulary.
///
/// The correction stage is only worth its cost on an empty strict pass, and
/// "only" is the acceptance: a query the store can answer must not pay for a
/// table it will not read. The temp table is the observable, because it is
/// created on the correction path and nowhere else, so this fails the moment
/// the stage runs before the empty check.
#[test]
fn a_search_that_answers_never_consults_the_vocabulary() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Fixed connection pool exhaustion under load",
            "one pgxpool.Pool is built in main and injected",
        ))
        .unwrap();
    store
        .add_observation(observation(
            "s1",
            "OpenTelemetry collector setup",
            "the exporter sends spans to the collector",
        ))
        .unwrap();

    let answered = store
        .search("connection pool", SearchOptions::default())
        .unwrap();
    assert_eq!(answered.len(), 1, "{answered:?}");
    assert_eq!(
        vocabulary_tables(&store),
        0,
        "a search that answered must not have built the correction vocabulary"
    );

    // And a query a relaxed stage answered is a query that answered too: the
    // correction stage sits below the fragment stages, so reaching it would
    // mean rewriting a question that was already found.
    let fragment = store.search("telemetr", SearchOptions::default()).unwrap();
    assert_eq!(fragment.len(), 1, "{fragment:?}");
    assert_eq!(
        vocabulary_tables(&store),
        0,
        "a query the substring stage answered must not have built the vocabulary"
    );

    // And the same store, asked a typo it cannot answer exactly, does build it.
    let (_, _, corrections) = store
        .search_with_more_and_corrections("conection pool", SearchOptions::default())
        .unwrap();
    assert_eq!(corrections.len(), 1, "the correction stage did run");
    assert_eq!(vocabulary_tables(&store), 1);
}

/// One unknown word with no near word refuses the whole correction.
///
/// A conjunction that still carries an unknown word fails exactly as the
/// original did, so correcting the rest would read the vocabulary and report a
/// substitution that changed no answer. `kubernetes` has no word near it, and
/// the query that also carries a correctable typo must come back with nothing
/// to say.
#[test]
fn a_correction_needs_every_unknown_word_to_be_placed() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Fixed connection pool exhaustion under load",
            "one pgxpool.Pool is built in main and injected",
        ))
        .unwrap();

    let (_, _, corrections) = store
        .search_with_more_and_corrections("conection kubernetes", SearchOptions::default())
        .unwrap();
    assert!(
        corrections.is_empty(),
        "one unplaceable word refuses the whole correction: {corrections:?}"
    );
}

/// A store whose unstemmed index is missing still searches.
///
/// The correction vocabulary is built over `observations_exact`, and neither
/// `CREATE VIRTUAL TABLE IF NOT EXISTS ... USING fts5vocab` nor a store that
/// could not build the index is an error — the read is where "no such fts5
/// table" surfaces. That read has to fall through the way `fused_observations`
/// already falls through a missing second index, not hard-fail the search.
#[test]
fn a_missing_unstemmed_index_does_not_fail_a_correction() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Fixed connection pool exhaustion under load",
            "one pgxpool.Pool is built in main and injected",
        ))
        .unwrap();
    store
        .connection
        .execute_batch("DROP TABLE observations_exact;")
        .unwrap();

    // The typo reaches the correction stage, whose vocabulary cannot be read.
    // The search must still answer from the stemmed index, saying nothing about
    // a correction it did not make.
    let (found, _more, corrections) = store
        .search_with_more_and_corrections("conection pool", SearchOptions::default())
        .unwrap();
    assert!(
        corrections.is_empty(),
        "nothing was corrected without a vocabulary: {corrections:?}"
    );
    assert!(
        !found.is_empty(),
        "the widened stage still answers from the stemmed index: {found:?}"
    );
}

/// An absent word is not rewritten into a word it only resembles.
///
/// The seven below were the observed rewrites on a real store: a correctly
/// spelt word the store does not hold came back as rows for another one, with
/// no `partial` flag and only a hint. Each of the candidate words is seeded
/// here, in a memory of the language it belongs to, so a correction that still
/// fires is a correction these rules failed to refuse — not a missing word.
#[test]
fn an_absent_word_is_not_read_as_a_word_it_only_resembles() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for (title, content) in [
        ("Fallos de la pasarela", "la falla del servicio de pagos"),
        ("Manifiestos del cluster", "el fichero yaml del despliegue"),
        (
            "Instancias del pool",
            "una instancia por núcleo del servidor",
        ),
        ("Importes y moneda", "el importe en euro se redondea"),
        (
            "Convenciones de nombres",
            "naming conventions for the modules",
        ),
        ("Rama de integración", "hay que quitar la dependencia vieja"),
        (
            "Muestras del perfilador",
            "una muestra del perfil por minuto",
        ),
    ] {
        store
            .add_observation(observation("s1", title, content))
            .unwrap();
    }

    for absent in [
        "paella",
        "saml",
        "insurance",
        "seguro",
        "nómina",
        "guitar",
        "muestreo",
    ] {
        let (_, _, corrections) = store
            .search_with_more_and_corrections(absent, SearchOptions::default())
            .unwrap();
        assert!(
            corrections.is_empty(),
            "{absent} is a word of its own and must not be rewritten: {corrections:?}"
        );
    }
}

/// The typos the anchors still have to keep resolving.
///
/// An insertion that lengthens the word is the shape the corpus's `typo` kind
/// leans on, and it is the one a second-edit rule leaves alone.
#[test]
fn typical_typos_still_resolve_under_the_anchors() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Fixed connection pool exhaustion under load",
            "one pgxpool.Pool is built in main and injected",
        ))
        .unwrap();
    store
        .add_observation(observation(
            "s1",
            "Upload multipart files",
            "the upload streams each part to storage",
        ))
        .unwrap();

    let (_, _, corrections) = store
        .search_with_more_and_corrections("conection pool", SearchOptions::default())
        .unwrap();
    assert_eq!(
        corrections,
        vec![Correction {
            asked: "conection".to_owned(),
            used: "connection".to_owned(),
        }],
        "an insertion inside a word is still read as the word held"
    );

    let (_, _, corrections) = store
        .search_with_more_and_corrections("uplod multipart", SearchOptions::default())
        .unwrap();
    assert_eq!(
        corrections,
        vec![Correction {
            asked: "uplod".to_owned(),
            used: "upload".to_owned(),
        }],
        "a second insertion is still read as the word held"
    );
}

/// A corrected answer marks every row it found, the way the relaxed stages do.
///
/// The rows match words other than the ones typed, and an agent reading the page
/// without knowing that treats a typo's answer as an exact one.
#[test]
fn a_corrected_answer_is_flagged_partial() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Fixed connection pool exhaustion under load",
            "one pgxpool.Pool is built in main and injected",
        ))
        .unwrap();

    let (found, _, corrections) = store
        .search_with_more_and_corrections("conection pool exaustion", SearchOptions::default())
        .unwrap();
    assert_eq!(corrections.len(), 2, "the correction stage ran");
    assert!(!found.is_empty(), "the corrected query answered: {found:?}");
    assert!(
        found.iter().all(|result| result.partial),
        "every row of a corrected answer says so: {found:?}"
    );
}

/// A one-word typo is corrected to the word of its own language.
///
/// The rule below reads the question's function words, and one word has none:
/// the detector answers English for it, so a Spanish typo was held to an
/// English word the store does not hold, the correction was refused and the
/// question answered nothing. A store that detects languages cannot read one
/// out of a single word, and must not answer as though it had.
#[test]
fn a_one_word_typo_is_corrected_to_the_word_of_its_own_language() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Despliegue nocturno",
            "los despliegues del servicio se revisan y las bases se limpian",
        ))
        .unwrap();

    let (found, _, corrections) = store
        .search_with_more_and_corrections("despligue", SearchOptions::default())
        .unwrap();
    assert_eq!(
        corrections
            .iter()
            .map(|correction| correction.used.as_str())
            .collect::<Vec<_>>(),
        ["despliegue"],
        "the Spanish typo is read as the Spanish word it misspells"
    );
    assert!(
        !found.is_empty(),
        "and the corrected question answers: {found:?}"
    );
}

/// A question that names a language is not read as the other one's word.
///
/// End to end, because the rule is only ever as good as the call that applies
/// it: a Spanish question whose typo is one edit from an English word the store
/// holds answers nothing rather than that English memory.
#[test]
fn a_question_is_not_corrected_across_languages() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Session store",
            "the session store keeps the token in redis",
        ))
        .unwrap();
    store
        .add_observation(observation(
            "s1",
            "Despliegue nocturno",
            "los despliegues del servicio se revisan y las bases se limpian",
        ))
        .unwrap();

    assert!(
        store
            .corrected_fts("las sesion del servicio y las bases")
            .unwrap()
            .is_none(),
        "a Spanish question is refused the English word it nearly spells"
    );
}

/// The second edit is read as the word exactly when it adds a letter.
#[test]
fn a_second_edit_is_read_as_the_word_only_when_it_adds_one() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Configuration",
            "the configuration lives in one file",
        ))
        .unwrap();

    let (_, _, corrections) = store
        .search_with_more_and_corrections("configurton", SearchOptions::default())
        .unwrap();
    assert_eq!(
        corrections
            .iter()
            .map(|correction| correction.used.as_str())
            .collect::<Vec<_>>(),
        ["configuration"],
        "two edits that lengthen the word are a typo of it"
    );

    let (_, _, corrections) = store
        .search_with_more_and_corrections("confgiuration", SearchOptions::default())
        .unwrap();
    assert!(
        corrections.is_empty(),
        "two edits onto the same length are as often another word: {corrections:?}"
    );
}

/// A correction does not cross languages.
///
/// The store records each memory under the language it was written in, and a
/// word held only by memories of another language is not a word this question
/// was about. Read directly, because the refusal is only observable through the
/// correction the stage reports, and a correction that crossed languages would
/// usually match nothing and be dropped before it could be reported — the rule
/// stops the crossing rather than the reporting.
#[test]
fn a_correction_does_not_cross_languages() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Despliegue nocturno",
            "los informes del servicio se revisan y las bases se limpian",
        ))
        .unwrap();
    store
        .add_observation(observation(
            "s1",
            "Session store",
            "the session store keeps the token in redis",
        ))
        .unwrap();

    assert_eq!(
        store.query_language("los tests de las sesiones del servicio"),
        Some(crate::settings::Interface::Spanish),
        "a question with Spanish function words is Spanish"
    );
    assert_eq!(
        store.query_language("the store that keeps it"),
        Some(crate::settings::Interface::English),
        "a question with English function words is English"
    );
    assert_eq!(
        store.query_language("sesion"),
        None,
        "and a question with no function word names no language at all"
    );

    assert!(
        store
            .term_is_in_language("informes", crate::settings::Interface::Spanish)
            .unwrap(),
        "the Spanish memory holding `informes` is Spanish"
    );
    assert!(
        !store
            .term_is_in_language("informes", crate::settings::Interface::English)
            .unwrap(),
        "and it is not also an English word"
    );
    assert!(
        !store
            .term_is_in_language("session", crate::settings::Interface::Spanish)
            .unwrap(),
        "`session` is held only by the English memory"
    );
    assert!(
        store
            .term_is_in_language("session", crate::settings::Interface::English)
            .unwrap(),
        "which is where it is held"
    );
}

/// The topic-key lookup answers first and is not exempt from what every other
/// stage hides. It used to carry a copy of the visibility clause, and the copy
/// had dropped the project's `LOWER`; it reads the shared one now, and a memory a
/// verdict has superseded is not handed back by its key.
#[test]
fn a_topic_key_lookup_does_not_hand_back_a_superseded_memory() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let mut keyed = observation("s1", "Rate limits per API key", "token bucket in Redis");
    keyed.topic_key = Some("architecture/rate-limit".to_owned());
    let keyed = store.add_observation(keyed).unwrap().observation;
    let found = store
        .search("architecture/rate-limit", SearchOptions::default())
        .unwrap();
    assert_eq!(found.first().map(|hit| hit.observation.id), Some(keyed.id));

    let newer = store
        .add_observation(observation(
            "s1",
            "Rate limits revised",
            "sliding window now",
        ))
        .unwrap()
        .observation;
    store
        .judge_by_semantic(crate::memory::model::JudgeBySemanticParams {
            source_id: newer.sync_id.clone(),
            target_id: keyed.sync_id.clone(),
            relation: "supersedes".to_owned(),
            confidence: Some(0.9),
            reasoning: Some("replaced".to_owned()),
            ..Default::default()
        })
        .unwrap();
    let found = store
        .search("architecture/rate-limit", SearchOptions::default())
        .unwrap();
    assert!(
        found.iter().all(|hit| hit.observation.id != keyed.id),
        "a superseded memory is hidden from the exact lookup too: {found:?}"
    );
}

/// A memory that shares only a function word is not a match.
///
/// The fixture is the shape the issue reported: one memory carrying `fuga` and
/// `memoria`, and a rack of Spanish notes that share nothing with the question
/// but `de`. Under `match_mode: any` the disjunction matched every one of them,
/// and reciprocal rank fusion put them beside the answer because they matched
/// the same words in all three indexes. A row that shares no content word is
/// not a partial match, and it is not an answer either.
#[test]
fn a_memory_that_shares_only_a_function_word_is_not_a_match() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Fuga de memoria en el servicio de imágenes",
            "El servicio de imágenes perdía memoria porque cada petición creaba un búfer que nadie liberaba.",
        ))
        .unwrap();
    for index in 0..8 {
        store
            .add_observation(observation(
                "s1",
                &format!("Revisada la política de reintentos del servicio de facturación {index}"),
                "Se revisaron los tiempos de respuesta y los errores en los registros de despliegue.",
            ))
            .unwrap();
    }

    let exact = store
        .search("fuga de memoria", SearchOptions::default())
        .unwrap();
    assert_eq!(
        exact.len(),
        1,
        "only the memory with both content words: {:?}",
        exact
            .iter()
            .map(|result| &result.observation.title)
            .collect::<Vec<_>>()
    );

    let any = store
        .search(
            "fuga de memoria",
            SearchOptions {
                mode: SearchMode::Any,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        any.len(),
        1,
        "a disjunction over the content words must not return the notes that share only `de`: {:?}",
        any.iter()
            .map(|result| &result.observation.title)
            .collect::<Vec<_>>()
    );
    assert_eq!(any[0].observation.title, exact[0].observation.title);
}

/// A question made of function words and words no memory carries has no answer.
///
/// `receta de paella valenciana` names a dish no memory is about, and the only
/// word it shares with the store is `de`. The fallback used to return the
/// memories with the strongest `de` as a partial answer; an agent believes what
/// memory returns, so a list of unrelated notes under a caveat is still worse
/// than nothing. `de la` and `the` are the same question with no absent word at
/// all: a query with no subject is not a query.
#[test]
fn a_question_of_function_words_and_absent_words_is_answered_with_nothing() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for index in 0..12 {
        let body: String = std::iter::repeat_n("de la reunión ", index + 1).collect();
        store
            .add_observation(observation(
                "s1",
                &format!("Nota {index} de la reunión de equipo"),
                &format!("{body}Se habló del calendario y de los turnos de guardia."),
            ))
            .unwrap();
    }
    store
        .add_observation(observation(
            "s1",
            "The report of the meeting",
            "The minutes of the meeting were sent to the team.",
        ))
        .unwrap();

    for query in ["receta de paella valenciana", "de la", "the"] {
        let answered = store.search(query, SearchOptions::default()).unwrap();
        assert!(
            answered.is_empty(),
            "{query:?} has no subject in this store and must not be answered: {:?}",
            answered
                .iter()
                .map(|result| &result.observation.title)
                .collect::<Vec<_>>()
        );
    }
}
