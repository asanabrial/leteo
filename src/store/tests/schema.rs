//! Opening a database of any provenance, and moving it forward.

use super::*;

#[test]
fn two_processes_can_open_one_legacy_database_at_the_same_time() {
    use std::sync::Arc;
    use std::sync::Barrier;

    // Opening runs the legacy table rebuilds, which write. Starting two
    // agents at once against the same old database is ordinary, and a
    // deferred rebuild transaction used to fail the second one outright.
    let (temp, config) = legacy_database(EARLY_ENGRAM_SCHEMA);
    let barrier = Arc::new(Barrier::new(6));
    let openers = (0..6)
        .map(|_| {
            let config = config.clone();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                Store::open(config).map(|_| ())
            })
        })
        .collect::<Vec<_>>();

    for opener in openers {
        opener
            .join()
            .expect("the opening thread did not panic")
            .expect("concurrent opens of a legacy database succeed");
    }
    drop(temp);
}

#[test]
fn the_migrated_schema_is_exactly_what_the_queries_expect() {
    let (_temp, store) = store();
    for (table, expected) in EXPECTED_COLUMNS {
        let mut statement = store
            .connection
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        let actual = statement
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<Result<BTreeSet<_>, _>>()
            .unwrap();
        let expected = expected
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<BTreeSet<_>>();

        let missing = expected.difference(&actual).collect::<Vec<_>>();
        assert!(
            missing.is_empty(),
            "{table} is missing {missing:?}; a query reading them would fail at runtime"
        );
        let unexpected = actual.difference(&expected).collect::<Vec<_>>();
        assert!(
            unexpected.is_empty(),
            "{table} has {unexpected:?} that no code reads; a renamed column leaves the \
                 old one behind like this"
        );
    }
}

#[test]
fn every_shared_column_list_is_valid_sql_against_the_real_schema() {
    // The lists are strings pasted into queries, so a typo in one is only
    // found when something happens to run it. Preparing each one here means
    // that is at build-and-test time instead of in front of a user.
    let (_temp, store) = store();
    for (label, sql) in [
        (
            "OBSERVATION_COLUMNS",
            format!("SELECT {OBSERVATION_COLUMNS} FROM observations"),
        ),
        (
            "OBSERVATION_COLUMNS_JOINED",
            format!(
                "SELECT {OBSERVATION_COLUMNS_JOINED} FROM observations_fts fts \
                     CROSS JOIN observations o ON o.id = fts.rowid"
            ),
        ),
        (
            "PROMPT_COLUMNS",
            format!("SELECT {PROMPT_COLUMNS} FROM prompts"),
        ),
        (
            "PROMPT_COLUMNS_JOINED",
            format!(
                "SELECT {PROMPT_COLUMNS_JOINED} FROM prompts_fts fts \
                     CROSS JOIN prompts p ON p.id = fts.rowid"
            ),
        ),
        (
            "RELATION_COLUMNS",
            format!("SELECT {RELATION_COLUMNS} FROM memory_relations"),
        ),
        (
            "SYNC_MUTATION_COLUMNS",
            format!("SELECT {SYNC_MUTATION_COLUMNS} FROM sync_mutations"),
        ),
        (
            "OBSERVATION_VERSION_COLUMNS",
            format!("SELECT {OBSERVATION_VERSION_COLUMNS} FROM observation_versions"),
        ),
    ] {
        store
            .connection
            .prepare(&sql)
            .unwrap_or_else(|error| panic!("{label} does not match the schema: {error}"));
    }
}

/// A store carries the numbers its own queries are planned from.
///
/// Nothing here had ever run `ANALYZE`, so `sqlite_stat1` did not exist in any
/// store and every plan came from SQLite's built-in guesses. The listing below
/// is what that cost: it was answered by narrowing on `deleted_at` — which
/// excludes almost nothing — and sorting the remainder in a temporary B-tree.
/// On a real store of 3,719 memories that took 8.8 ms with the index that
/// answers it outright sitting unused beside it, and 0.01 ms once the planner
/// had the numbers to choose it.
///
/// Both halves are asserted, because either alone passes while the other is
/// broken: statistics nothing consults, or a plan that happens to be right on
/// a fixture too small to have a wrong one.
#[test]
fn opening_a_store_leaves_the_planner_the_numbers_it_plans_with() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    {
        let mut store = Store::open(StoreConfig::new(path.clone())).unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        // Enough of them that the sort is worth avoiding. A handful would be
        // planned either way and would assert nothing — the same trap that
        // kept the bm25 floor alive for two months.
        for index in 0..400 {
            store
                .add_observation(observation(
                    "s1",
                    &format!("Memoria número {index}"),
                    "Un cuerpo cualquiera, largo lo justo para ocupar sitio en la página.",
                ))
                .unwrap();
        }
    }

    // Reopened, because the statistics describe what was there when the store
    // was opened and the first open found an empty file.
    let store = Store::open(StoreConfig::new(path)).unwrap();
    let described: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM sqlite_stat1", [], |row| row.get(0))
        .expect("a store that has been opened holds statistics");
    assert!(
        described > 0,
        "opening a store with memories in it has to leave the planner something to plan with"
    );

    // The production statement, not a copy of it.
    let plan: Vec<String> = store
        .connection
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {}",
            crate::store::observations::unfiltered_page_sql("")
        ))
        .unwrap()
        .query_map(rusqlite::params![20_i64, 0_i64], |row| {
            row.get::<_, String>(3)
        })
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let joined = plan.join(" | ");
    assert!(
        !joined.contains("TEMP B-TREE"),
        "the listing has an index that answers it in order; sorting means the planner did not know: {joined}"
    );
}

/// A database that already exists gets the index the baseline hands out.
///
/// The listing's index ships in `0001_baseline_finalize.sql`, and a store
/// stamped `1` never runs the baseline again — so every database created
/// before it was added listed memories by scanning the table and sorting it,
/// for ever. On a real store of 3,719 memories that is 7.8 ms a page against
/// 0.01 ms, and no amount of statistics fixes it, because there is nothing to
/// choose.
///
/// The fixture is that store: stamped `1`, with the index removed.
#[test]
fn a_database_stamped_before_the_index_existed_is_given_it() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    {
        let store = Store::open(StoreConfig::new(path.clone())).unwrap();
        store
            .connection
            .execute_batch(
                "DROP INDEX IF EXISTS idx_obs_created_order;
                 PRAGMA user_version = 0;",
            )
            .unwrap();
    }

    let store = Store::open(StoreConfig::new(path)).unwrap();
    assert_eq!(
        schema_version(&store.connection).unwrap(),
        SCHEMA_VERSION,
        "an old store is brought forward rather than left where it was"
    );
    let indexes: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master
              WHERE type = 'index' AND name = 'idx_obs_created_order'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        indexes, 1,
        "the migration exists so that a database older than the index is given it"
    );
}

#[test]
fn opening_stamps_the_schema_version_and_leaves_it_alone_afterwards() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    let store = Store::open(StoreConfig::new(path.clone())).unwrap();
    assert_eq!(
        schema_version(&store.connection).unwrap(),
        SCHEMA_VERSION,
        "a fresh database is stamped with the version that created it"
    );
    drop(store);

    // Reopening is a no-op, not another adoption.
    let store = Store::open(StoreConfig::new(path)).unwrap();
    assert_eq!(schema_version(&store.connection).unwrap(), SCHEMA_VERSION);
}

#[test]
fn an_unstamped_database_is_adopted_rather_than_rejected() {
    // This is every database that predates versioning: an old Leteo store
    // and every Engram one. They carry no version and must still open.
    let (temp, config) = legacy_database(EARLY_ENGRAM_SCHEMA);
    {
        let connection = Connection::open(&config.database_path).unwrap();
        assert_eq!(
            schema_version(&connection).unwrap(),
            0,
            "the fixture starts unstamped, like a real foreign database"
        );
    }

    let store = Store::open(config).unwrap();
    assert_eq!(
        schema_version(&store.connection).unwrap(),
        SCHEMA_VERSION,
        "adoption stamps the database so it never gets adopted twice"
    );
    drop(temp);
}

#[test]
fn a_database_from_a_newer_leteo_is_refused_instead_of_damaged() {
    // An older binary cannot know what a newer one changed. Writing the
    // shape it remembers would corrupt the file, so it declines to try.
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    Store::open(StoreConfig::new(path.clone())).unwrap();
    {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 7))
            .unwrap();
    }

    let error = match Store::open(StoreConfig::new(path)) {
        Ok(_) => panic!("a database from the future must not open"),
        Err(error) => error.to_string(),
    };
    assert!(
        error.contains(&format!("schema version {}", SCHEMA_VERSION + 7))
            && error.contains("upgrade Leteo"),
        "the refusal should say what it found and what to do: {error}"
    );
}

#[test]
fn every_shipped_migration_is_numbered_in_order_and_within_reach() {
    let mut previous = 1;
    for (number, migration) in MIGRATIONS {
        assert!(
            *number > previous,
            "migration {number} does not come after {previous}; they must ascend"
        );
        // Every migration ships the file explaining itself, whether the file is
        // also what runs. A step carried out in Rust is the one most in need of
        // the prose, because the reasoning is nowhere near the numbers.
        let documentation = match migration {
            Migration::Sql(sql) => sql,
            Migration::Rust(documentation, _) => documentation,
        };
        assert!(
            !documentation.trim().is_empty(),
            "migration {number} is empty; a released number must do something"
        );
        previous = *number;
    }
    assert_eq!(
        previous, SCHEMA_VERSION,
        "SCHEMA_VERSION must match the last shipped migration"
    );
}

#[test]
fn an_export_stamps_the_format_version_not_the_build_version() {
    // These were the same string by coincidence. Tying the export to the
    // crate version meant the first release bump would have made Leteo
    // refuse its own earlier exports, and every Engram one.
    let (_temp, mut store) = store();
    store.create_session("s1", "Leteo", "C:/repo").unwrap();
    store
        .add_observation(observation("s1", "versioned", "body"))
        .unwrap();

    let exported: ExportData = serde_json::from_str(&store.export_json(None).unwrap()).unwrap();
    assert_eq!(exported.version, EXPORT_FORMAT_VERSION);

    let (_other_temp, mut other) = super::tests::store();
    let error = other
        .import_json(r#"{"version":"9.9.9","exported_at":"now","sessions":[]}"#)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("unsupported export format 9.9.9"),
        "unexpected error: {error}"
    );
}

#[test]
fn an_empty_full_text_index_is_reported_as_unhealthy() {
    let (_temp, mut store) = store();
    store.create_session("s1", "Leteo", "C:/repo").unwrap();
    store
        .add_observation(observation(
            "s1",
            "Chose Postgres",
            "the migration ran twice",
        ))
        .unwrap();
    assert!(store.doctor().unwrap().healthy);

    // Wipe the indexes the way a half-finished migration or a restored file
    // would leave them. `SELECT COUNT(*)` on an index still reads through to
    // the table and reports one row, so this used to pass as healthy while
    // search returned nothing.
    //
    // Both of them, because search reads both: wiping only the stemmed one
    // leaves the unstemmed one answering, which is the point of there being
    // two and would make the assertion below untrue for a good reason.
    store
        .connection
        .execute_batch(
            "INSERT INTO observations_fts(observations_fts) VALUES('delete-all');
             INSERT INTO observations_exact(observations_exact) VALUES('delete-all');",
        )
        .unwrap();
    // A word only the index carries. The title-fragment stage reads titles
    // directly, so a title word would still find the memory with both indexes
    // wiped — right for that stage, and wrong as a probe of the index. This one
    // is in the body, where only the index can reach it.
    assert!(
        store
            .search("migration", SearchOptions::default())
            .unwrap()
            .is_empty(),
        "the index really is empty"
    );

    let report = store.doctor().unwrap();
    assert!(
        !report.healthy,
        "a store whose search finds nothing is not healthy"
    );
    assert!(
        report
            .checks
            .iter()
            .any(|check| check.code == "observation_fts_sync" && !check.ok),
        "the mismatch should be reported by name: {:?}",
        report.checks
    );
}

/// A writer that meets a held lock waits for it instead of failing.
///
/// Two writers is the normal case: the MCP server, the HTTP server, the hooks
/// and the autosync thread all open the same file. With a deferred transaction
/// the second one used to fail immediately with "database is locked" — SQLite
/// refuses to run the busy handler for a reader that is upgrading, so the
/// five-second `busy_timeout` never applied. `write_transaction` asks for
/// `IMMEDIATE`, which is what makes the handler run.
///
/// # Why the lock is held for a fixed time rather than fought over
///
/// This used to run two threads writing as fast as they could — one bounded at
/// 600 observations, the other unbounded until told to stop — and assert that
/// neither ever saw `DatabaseBusy`. That asserts something the code cannot
/// promise. Under sustained contention the wait for a lock is a property of the
/// machine, and a loaded runner can exceed five seconds; when it does, SQLite
/// returns busy *correctly* and the test reads it as the promise broken. It
/// failed exactly that way in CI on a commit that touched no Rust at all, then
/// passed on a re-run of the same commit — the same shape of mistake as the
/// timing guards in `Store::open`, which is why that one measures
/// `budget_left_after_opening` rather than a stopwatch.
///
/// So the contention is arranged instead of provoked: one connection holds the
/// write lock for a known interval, and the second writer must come through it.
/// A slow machine makes the waiting longer, which is the direction that keeps
/// this true rather than the direction that breaks it.
#[test]
fn a_second_writer_waits_for_the_lock_instead_of_failing() {
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    let mut one = Store::open(StoreConfig::new(path.clone())).unwrap();
    one.create_session("shared", "Leteo", "C:/repo").unwrap();

    // Opened before the lock is taken, because `Store::open` spends part of the
    // same budget waiting and would arrive at the write with less of it left
    // than a real second process has.
    let mut two = Store::open(StoreConfig::new(path.clone())).unwrap();

    // Long enough that the writer is certainly inside `add_observation` before
    // the lock is released, and far short of the five seconds it is allowed to
    // wait, so the margin absorbs a stall rather than being spent by one.
    let held = Duration::from_secs(1);

    let holder = rusqlite::Connection::open(&path).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();

    let (about_to_write, waiting) = mpsc::channel();
    let writer = std::thread::spawn(move || {
        about_to_write.send(()).unwrap();
        let start = Instant::now();
        let outcome = two.add_observation(observation("shared", "b", "second writer"));
        (outcome, start.elapsed())
    });

    waiting.recv().unwrap();
    std::thread::sleep(held);
    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);

    let (outcome, waited) = writer.join().unwrap();
    outcome.expect("a writer that meets a held lock waits for it");

    // And it reached the lock while it was held, rather than tidily after it
    // was released — without this the assertion above would pass on a store
    // that never waited for anything. A tenth of the hold, because what is
    // being ruled out is "did not block at all".
    assert!(
        waited >= held / 10,
        "the second writer returned in {waited:?}, so it never met the lock \
         and this checked nothing"
    );
}

#[test]
fn opening_an_older_database_folds_the_types_already_written_to_it() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("leteo.db"));

    // A store written by the build before this fold existed.
    {
        let mut store = Store::open(config.clone()).unwrap();
        store.create_session("s1", "Leteo", "C:/repo").unwrap();
        for (title, kind) in [
            ("Fixed the leak", "bugfix"),
            ("Wrote the adapter", "discovery"),
        ] {
            let mut input = observation("s1", title, "body");
            input.kind = kind.to_owned();
            store.add_observation(input).unwrap();
        }
        // Behind the store's back, because writes are canonical now and
        // this is what the rows looked like before they were.
        store
            .connection
            .execute_batch(
                "UPDATE observations SET type = 'bug' WHERE title = 'Fixed the leak';
                 UPDATE observations SET type = 'implementation'
                  WHERE title = 'Wrote the adapter';",
            )
            .unwrap();
        // Cleared rather than set to the version this ran at before. The
        // numbered migrations were folded into the baseline for the first
        // release, so the data rules now run once, on the way in, for a
        // database of unknown provenance — and an unstamped database is what
        // that means.
        store
            .connection
            .execute("PRAGMA user_version = 0", [])
            .unwrap();
    }

    let store = Store::open(config).unwrap();
    let kinds = |title: &str| -> String {
        store
            .connection
            .query_row(
                "SELECT type FROM observations WHERE title = ?1",
                params![title],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    assert_eq!(kinds("Fixed the leak"), "bugfix");
    // The reopen rule is frozen — a released migration gives every database the
    // same answer whenever it runs — so a word its own vocabulary never knew is
    // left as the row held it. The save door and `doctor --repair` are what fold
    // it now, through the live `normalize::kind`.
    assert_eq!(kinds("Wrote the adapter"), "implementation");
    assert_eq!(schema_version(&store.connection).unwrap(), SCHEMA_VERSION);
}

#[test]
fn a_project_that_arrived_with_capitals_stops_hiding_from_every_query() {
    // Almost every statement in the store compares a project raw —
    // `ifnull(project, '') = ?1` — against a value that went through
    // `normalize::project`, which lowercases. That is correct only while the
    // column is already lowercase, which the write path guarantees and
    // adoption does not: `engram::adopt` translates an Engram database across
    // without normalising anything.
    //
    // The damage is quiet in the way that matters. `find_candidates` is the
    // conflict detection `mem_save` runs on every save, and it filters by
    // project this way — so for an adopted memory it matched nothing and the
    // save reported `candidates: []`. That reads as "nothing here contradicts
    // this", when nothing was looked at.
    let (_temp, config) = legacy_database(PRE_CONFLICT_SCHEMA_WITH_OLD_FTS);
    {
        let connection = Connection::open(&config.database_path).unwrap();
        connection
            .execute_batch(
                "UPDATE sessions SET project = 'MyProject';
                 UPDATE observations SET project = 'MyProject';",
            )
            .unwrap();
    }

    let mut store = Store::open(config).unwrap();

    // The column now holds what the queries assume.
    let raw: Vec<String> = store
        .connection
        .prepare("SELECT DISTINCT ifnull(project, '') FROM observations")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(raw, ["myproject"], "the migration folds the case");

    // And the queries that assumed it can see the memory again. This is the
    // one that mattered: a save that cannot see its own project reports no
    // conflicts rather than reporting that it could not look.
    let session: String = store
        .connection
        .query_row("SELECT id FROM sessions LIMIT 1", [], |row| row.get(0))
        .unwrap();
    // Filler first, and load-bearing. A candidate has to score past the floor
    // `find_candidates` applies, and a bm25 term weight grows with how rare a
    // word is across the store: on a two-memory fixture a term both of them
    // carry scores *above* zero, so nothing reaches any floor at all.
    for index in 0..40 {
        store
            .add_observation(AddObservation {
                session_id: session.clone(),
                kind: "discovery".to_owned(),
                title: format!("Unrelated note {index} on deployment windows"),
                content: format!("Body {index}: staged rollout, canaries, rollback."),
                tool_name: None,
                project: Some("MyProject".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    let saved = store
        .add_observation(AddObservation {
            session_id: session,
            kind: "discovery".to_owned(),
            title: "Normalized tokenizer panic on edge case".to_owned(),
            content: "a second account of the same thing".to_owned(),
            tool_name: None,
            project: Some("MyProject".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap()
        .observation;
    let candidates = store
        .find_candidates(saved.id, CandidateOptions::default())
        .unwrap();
    assert!(
        !candidates.is_empty(),
        "a save has to see the memory it may be contradicting"
    );

    // And the full-text index was rebuilt, so the rows the migration rewrote
    // are still findable — an UPDATE goes around the triggers.
    assert!(
        !store
            .search("tokenizer panic", SearchOptions::default())
            .unwrap()
            .is_empty()
    );
}

/// The listings must narrow by project, not ask every row whether to.
///
/// `WHERE (?1 IS NULL OR project = ?1)` serves both callers with one prepared
/// statement and reads like the obvious thing to write. It also costs a full
/// table scan on every call, including the calls that name a project: SQLite
/// picks its plan before `?1` is bound, so a column in a disjunction with a
/// parameter is not an index term, and the plan that works either way is
/// `SCAN`. Measured on 3,587 memories: 5.7 ms against 0.015 ms.
///
/// A result-based test cannot see this — both forms return exactly the same
/// rows, which is precisely why it sat here unnoticed while a session opening
/// paid it four times. So the guard reads the source.
///
/// Not every disjunction is wrong. The three left in `search.rs` sit behind a
/// full-text `MATCH` or `topic_key =`, which drives the plan and leaves the
/// project a residual filter over a handful of candidates — measured at 0.008
/// against 0.007 ms, which is nothing. The rule is about the queries that have
/// no other index term to lean on.
#[test]
fn the_project_listings_narrow_rather_than_scan() {
    let listings = [
        ("count_observations", include_str!("../observations.rs")),
        (
            "recent_observations_page",
            include_str!("../observations.rs"),
        ),
        ("pinned_observations", include_str!("../observations.rs")),
        ("review_due", include_str!("../observations.rs")),
        ("recent_prompts", include_str!("../prompts.rs")),
        ("recent_sessions", include_str!("../sessions.rs")),
    ];
    for (function, source) in listings {
        let start = source
            .find(&format!("fn {function}("))
            .unwrap_or_else(|| panic!("{function} is in this file"));
        let body = &source[start..];
        let end = body.find("\n    }\n").map_or(body.len(), |at| at + 6);
        let body = &body[..end];

        assert!(
            body.contains("narrowing.equals(\"") || body.contains(".equals(\""),
            "{function} has to build its project narrowing, not embed one"
        );
        assert!(
            !body.contains("IS NULL OR"),
            "{function} asks every row whether the filter applies; that plan \
             is a SCAN whatever the parameter turns out to be"
        );
    }
}

/// The case 0004 could not reach: a store that was already past it.
///
/// 0004 folded the rows in front of it and declared the convention true by
/// construction. Adoption then went on writing rows that broke it — it builds a
/// fresh database, so every migration runs against nothing, and only afterwards
/// does it copy Engram's rows in. A store adopted after 0004 shipped is stamped
/// version 4 and holds exactly what 0004 existed to remove.
///
/// `--` rather than capitals, because that is the half 0004 never did.
/// `normalize::project` collapses repeated separators as well as folding case,
/// so `My--Project` is asked for as `my-project` and lowercasing alone leaves
/// it just as unreachable as it started.
#[test]
fn a_project_adopted_after_the_lowercasing_migration_is_still_folded() {
    let (_temp, config) = legacy_database(PRE_CONFLICT_SCHEMA_WITH_OLD_FTS);
    {
        // Open once so the database converges and is stamped current, which is
        // the state an adopted store is left in.
        let store = Store::open(config.clone()).unwrap();
        assert_eq!(schema_version(&store.connection).unwrap(), SCHEMA_VERSION);
    }
    {
        // Then write the way adoption does: straight past the write path, and
        // clear the stamp so the next open treats it as a database of unknown
        // provenance — which since the first release is the only kind there is
        // to converge.
        let connection = Connection::open(&config.database_path).unwrap();
        crate::stemming::register(&connection, Default::default()).unwrap();
        connection
            .execute_batch(
                "UPDATE sessions SET project = 'My--Project';
                 UPDATE observations SET project = 'My--Project';
                 PRAGMA user_version = 0;",
            )
            .unwrap();
    }

    let store = Store::open(config).unwrap();
    let raw: Vec<String> = store
        .connection
        .prepare("SELECT DISTINCT ifnull(project, '') FROM observations")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        raw,
        [crate::memory::normalize::project("My--Project")],
        "the separators collapse too, not just the case"
    );
    assert_eq!(schema_version(&store.connection).unwrap(), SCHEMA_VERSION);

    // Rebuilt, for the same reason 0004 rebuilt: these updates go around the
    // triggers that keep `project` current in the index.
    assert!(
        !store
            .search("tokenizer panic", SearchOptions::default())
            .unwrap()
            .is_empty()
    );
}

/// Nine hundred memories were stored, indexed, undamaged and unreachable.
///
/// `mem_session_summary` titled every summary `Session summary: <project>` and
/// nothing else, so a real store held 507 under one name. A title is the
/// highest-weighted field in the ranking — 5.0 against 1.0 for the body — and
/// it was identifying nothing: asked for its own title, such a memory competes
/// with five hundred identical ones and loses. Measured over that store, 9.6%
/// of summaries came back for their own title against 99.9% of the memories
/// with a title of their own. After this migration, 97.8%.
#[test]
fn session_summaries_are_retitled_by_what_each_session_was_for() {
    let (_temp, config) = legacy_database(PRE_CONFLICT_SCHEMA_WITH_OLD_FTS);
    {
        let store = Store::open(config.clone()).unwrap();
        assert_eq!(schema_version(&store.connection).unwrap(), SCHEMA_VERSION);
    }
    {
        let connection = Connection::open(&config.database_path).unwrap();
        crate::stemming::register(&connection, Default::default()).unwrap();
        // Three summaries with one name between them, which is the defect, and
        // the shape a real one has. The third has nothing worth lifting.
        for (id, body) in [
            (
                901,
                "## Goal\nAudit the cookie and privacy policies against the code\n\n## Notes\n.",
            ),
            (
                902,
                "## Goal\nRestore deterministic chunk ordering after the rebuild\n",
            ),
            (903, "## Goal\n2026-08-02\n"),
            // The shape that defeats a literal reading of the second line: a
            // title line, a blank, and only then the goal. 22 of 898 real
            // summaries look like this, and they are exactly the ones a
            // `substr` migration left with the name it was written to replace.
            (
                904,
                "# Session Summary — cleanup\n\n## Goal\nRetire the duplicated chunk writer\n",
            ),
        ] {
            connection
                .execute(
                    "INSERT INTO observations (id, sync_id, session_id, type, title, content,
                         project, scope, created_at, updated_at)
                     SELECT ?1, ?2, id, 'session_summary', 'Session summary: myproject', ?3,
                         'myproject', 'project', datetime('now'), datetime('now')
                     FROM sessions LIMIT 1",
                    params![id, format!("sum-{id}"), body],
                )
                .unwrap();
        }
        connection
            .execute_batch("PRAGMA user_version = 0; UPDATE sessions SET project = 'myproject';")
            .unwrap();
    }

    let store = Store::open(config).unwrap();
    let title = |id: i64| -> String {
        store
            .connection
            .query_row(
                "SELECT title FROM observations WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        title(901),
        "Session summary: myproject — Audit the cookie and privacy policies against the code"
    );
    assert_eq!(
        title(902),
        "Session summary: myproject — Restore deterministic chunk ordering after the rebuild"
    );
    // A bare date is not a headline. Keeping the old name beats inventing a
    // worse one.
    assert_eq!(title(903), "Session summary: myproject");
    // Blanks and headings are skipped rather than counted, so a summary that
    // opens with its own title line still gets a headline.
    assert_eq!(
        title(904),
        "Session summary: myproject — Retire the duplicated chunk writer"
    );

    // The point of all of it: the memory can now be found by its own title,
    // which needs the index rebuilt because an UPDATE goes around the triggers.
    let found = store
        .search("deterministic chunk ordering", SearchOptions::default())
        .unwrap();
    assert!(
        found.iter().any(|result| result.observation.id == 902),
        "a retitled summary has to be reachable by what it was retitled to"
    );
}

/// A store from the pre-release numbering is refused, and says both numbers.
///
/// Eleven migrations accumulated before anything shipped, on top of the six
/// before them, so a database carried through development is stamped somewhere
/// in 2..=17. All of them were folded into the baseline, and the folded file
/// runs for a database stamped 0 and for no other — so bringing such a store
/// forward would give it migration 18 and none of the tables, indexes and data
/// folds the migrations above its own number would have made — a store stamped
/// 8 holds what 0002 through 0008 did and has never seen 0009 through 0017 —
/// then stamp it current and hand it to a fast path that never looks again.
///
/// Migration 18 raised `SCHEMA_VERSION` above every one of those numbers, which
/// changed what the refusal is *for* without removing it. It used to guard an
/// ambiguity — at `SCHEMA_VERSION = 1` a stamp of 6 could equally have meant a
/// newer Leteo — and that ambiguity is gone. What is left is the reason the
/// refusal was right anyway, and it is the stronger one: those stores cannot be
/// completed by this code, and saying so is better than stamping them and
/// forgetting.
///
/// The recovery the message names has to be reachable with this binary: set
/// `user_version` to 0 and open again so adoption runs, or start a fresh store.
/// "Export and import" was not — every export takes a `Store` that `open` has
/// already refused to build.
///
/// The one store in the world in that position is re-stamped by hand. Code that
/// recognised the old numbering would outlive the reason for it, and this is a
/// test rather than that code: what it holds is that both refusals name what
/// was found and what is understood, so whoever meets one knows which it is.
#[test]
fn a_store_from_the_pre_release_numbering_is_refused_and_says_both_numbers() {
    for stamped in [2, 6, 15, 16, LAST_PRE_RELEASE_VERSION, SCHEMA_VERSION + 1] {
        let temp = tempfile::tempdir().unwrap();
        let config = StoreConfig::new(temp.path().join("old.db"));
        {
            let store = Store::open(config.clone()).unwrap();
            store
                .connection
                .execute_batch(&format!("PRAGMA user_version = {stamped}"))
                .unwrap();
        }
        let said = match Store::open(config) {
            Err(error) => error.to_string(),
            Ok(_) => panic!("a store stamped {stamped} is not one this build can complete"),
        };
        assert!(
            said.contains(&stamped.to_string()) && said.contains(&SCHEMA_VERSION.to_string()),
            "the refusal names what it found and what it understands: {said}"
        );
        if stamped <= LAST_PRE_RELEASE_VERSION {
            assert!(
                said.contains("user_version = 0") && said.contains("fresh store"),
                "the pre-release refusal names an action this binary can complete: {said}"
            );
        }
    }
}

/// A baseline store is carried up to the version this build ships.
///
/// The companion to the refusal above, and the half it cannot hold: that a
/// stamp of 1 is *accepted* and ends at `SCHEMA_VERSION`. Asserting the number
/// alone would prove nothing, because `migrate` ends by stamping
/// `SCHEMA_VERSION` on any store it accepts whether or not a single migration
/// ran — so this asserts the stamp and something only migration 18 does, and
/// the second half is what makes the first mean anything.
#[test]
fn a_baseline_store_is_carried_to_this_builds_version_by_running_the_migrations() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("baseline.db"));
    {
        let mut store = Store::open(config.clone()).unwrap();
        store.create_session("s1", "Leteo", "C:/repo").unwrap();
        let mut input = observation("s1", "Counted the SQLite way", "body");
        input.kind = "decision".to_owned();
        store.add_observation(input).unwrap();
        store
            .connection
            .execute_batch(
                "UPDATE observations SET created_at = '2026-08-31 12:00:00';
                 UPDATE observations SET review_after = datetime(created_at, '+6 months');
                 PRAGMA user_version = 1;",
            )
            .unwrap();
    }

    let store = Store::open(config).unwrap();
    let stamped: i32 = store
        .connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stamped, SCHEMA_VERSION, "a baseline store comes forward");

    let clock: String = store
        .connection
        .query_row(
            "SELECT review_after FROM observations WHERE title = 'Counted the SQLite way'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        clock, "2027-02-28 12:00:00",
        "the stamp moved because the migrations ran, not because the end of `migrate` writes it"
    );
}

/// Several agents upgrading one database at once end with all of it, once.
///
/// This is what an upgrade looks like in practice: the hooks of whatever
/// sessions are open all fire at the same file, and today's migrations build a
/// second full-text index and delete a journal. Measured against a copy of a
/// real store, eight processes at once all returned their context and the file
/// came out at the current version with both indexes complete — and killing one
/// mid-migration left the old version stamped and nothing half-built, because
/// the whole run is one transaction.
///
/// Threads rather than processes so it stays a unit test; they exercise the
/// same `prepare` retry loop, which is what turns "database is locked" into
/// waiting.
#[test]
fn several_openers_of_a_database_that_needs_upgrading_all_get_it_whole() {
    use std::sync::{Arc, Barrier};

    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    {
        let mut store = Store::open(StoreConfig::new(path.clone())).unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        for index in 0..30 {
            store
                .add_observation(observation(
                    "s1",
                    &format!("Memoria número {index}"),
                    "Un cuerpo cualquiera.",
                ))
                .unwrap();
        }
        // Wound back to what a database from before today looks like.
        store
            .connection
            .execute_batch(
                "DROP INDEX IF EXISTS idx_obs_created_order;
                 DROP TRIGGER IF EXISTS obs_exact_insert;
                 DROP TRIGGER IF EXISTS obs_exact_delete;
                 DROP TRIGGER IF EXISTS obs_exact_update;
                 DROP TABLE IF EXISTS observations_exact;
                 PRAGMA user_version = 0;",
            )
            .unwrap();
    }

    let barrier = Arc::new(Barrier::new(6));
    let openers = (0..6)
        .map(|_| {
            let config = StoreConfig::new(path.clone());
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                Store::open(config).map(|_| ())
            })
        })
        .collect::<Vec<_>>();
    for opener in openers {
        opener
            .join()
            .expect("the opening thread did not panic")
            .expect("an upgrade several agents race is still an upgrade");
    }

    let store = Store::open(StoreConfig::new(path)).unwrap();
    assert_eq!(schema_version(&store.connection).unwrap(), SCHEMA_VERSION);
    let count = |sql: &str| -> i64 {
        store
            .connection
            .query_row(sql, [], |row| row.get(0))
            .unwrap()
    };
    assert_eq!(
        count("SELECT COUNT(*) FROM observations_exact_docsize"),
        count("SELECT COUNT(*) FROM observations"),
        "the second index holds every memory, and exactly once"
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM sqlite_master
              WHERE type = 'trigger' AND name LIKE 'obs_exact_%'"
        ),
        3,
        "an index without its triggers is one nothing keeps up to date"
    );
    assert_eq!(
        count(
            "SELECT COUNT(*) FROM sqlite_master
              WHERE type = 'index' AND name = 'idx_obs_created_order'"
        ),
        1
    );
    let integrity: String = store
        .connection
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
}

/// The type vocabulary reaches memories that were saved before it existed.
///
/// There is a fold at the door and a fold for a database of unknown
/// provenance, and between them they cover everything except the case that
/// actually happened: a store stamped with a version, holding rows written
/// before the vocabulary was. The canonicalising pass only runs on an
/// unstamped database, so a real store at version 11 kept eighteen memories
/// typed `manual` — the default value of `mem_save`'s `type`, which is to say
/// the word left behind by a caller who did not choose, and one no agent ever
/// searches for.
#[test]
fn a_type_the_vocabulary_folds_is_folded_in_a_store_that_was_already_stamped() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("leteo.db"));
    {
        let mut store = Store::open(config.clone()).unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        for (title, kind) in [
            ("A memory nobody typed", "discovery"),
            ("Another one", "discovery"),
        ] {
            let mut input = observation("s1", title, "body");
            input.kind = kind.to_owned();
            store.add_observation(input).unwrap();
        }
        // Behind the store's back and stamped one version short, which is what
        // a store that has been running since before the fold looks like.
        store
            .connection
            .execute_batch(
                "UPDATE observations SET type = 'manual' WHERE title = 'A memory nobody typed';
                 UPDATE observations SET type = 'implementation' WHERE title = 'Another one';
                 PRAGMA user_version = 0;",
            )
            .unwrap();
    }

    let store = Store::open(config).unwrap();
    let kind_of = |title: &str| -> String {
        store
            .connection
            .query_row(
                "SELECT type FROM observations WHERE title = ?1",
                params![title],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };
    assert_eq!(
        kind_of("A memory nobody typed"),
        "discovery",
        "a word the vocabulary folds has to be folded wherever it is"
    );
    assert_eq!(
        kind_of("Another one"),
        "implementation",
        "and the frozen reopen rule leaves a word its own vocabulary never \
         knew exactly as it was"
    );
    // The indexes follow by their triggers, or a typed search would still find
    // the old word and miss the new one.
    let indexed: i64 = store
        .connection
        .query_row(
            "SELECT count(*) FROM observations_fts WHERE observations_fts MATCH 'type:manual'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, 0, "the full-text index still holds the old type");
}

/// Rows already filed under a directory find their project again.
///
/// `normalize::project` reduces a path-shaped name to its last segment, and
/// that runs at the door — so it only ever applied to what was written after
/// it. A real store had 44 prompts and sessions left behind, under three
/// distinct paths whose last segments were all projects it actually held.
///
/// Nothing found those rows as they stood: every read narrows by project, so
/// they sat in a project that existed nowhere else, out of every opening
/// context.
#[test]
fn prompts_and_sessions_filed_under_a_directory_are_moved_to_the_project() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("leteo.db"));
    {
        let mut store = Store::open(config.clone()).unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store
            .add_prompt(AddPrompt {
                session_id: "s1".to_owned(),
                content: "a question that was asked".to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
        // Behind the store's back, which is the only way such a row can exist
        // now and exactly what an older store is full of.
        store
            .connection
            .execute_batch(
                r#"UPDATE prompts SET project = 'h:\repo\nas.archive';
                 UPDATE sessions SET project = '\users\asanabrial\skills\task-board\';
                 PRAGMA user_version = 0;"#,
            )
            .unwrap();
    }

    let store = Store::open(config).unwrap();
    let project_of = |table: &str| -> String {
        store
            .connection
            .query_row(&format!("SELECT project FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    };
    assert_eq!(project_of("prompts"), "nas.archive");
    assert_eq!(project_of("sessions"), "task-board");
}

/// The question `mem_review` asks is answered by an index, not by a scan.
///
/// It filters and orders by `datetime(review_after)`, so a plain index on the
/// column is not one SQLite can use — the same reason the ordering index is on
/// `datetime(created_at)`. Without this one the tool read every row and sorted
/// the answer in a temporary B-tree: 4.5 ms on a real store to answer with
/// nothing, and 14 ms once it holds sixty thousand memories.
#[test]
fn the_review_queue_is_read_through_its_own_index() {
    // Enough memories for the planner to prefer an index, and its statistics
    // refreshed the way opening a store refreshes them.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for index in 0..40 {
        let mut input = observation("s1", &format!("A decision {index}"), "body");
        input.kind = "decision".to_owned();
        store.add_observation(input).unwrap();
    }
    store.connection.execute_batch("ANALYZE").unwrap();
    let plan: Vec<String> = store
        .connection
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT id FROM observations
              WHERE deleted_at IS NULL AND review_after IS NOT NULL
                AND datetime(review_after) <= datetime('now')
              ORDER BY datetime(review_after) ASC, id ASC LIMIT 20",
        )
        .unwrap()
        .query_map([], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let plan = plan.join(" | ");
    assert!(
        plan.contains("idx_obs_review_due"),
        "the review queue is scanned rather than looked up: {plan}"
    );
    assert!(
        !plan.contains("TEMP B-TREE"),
        "the index carries the ordering too, or it is only half an index: {plan}"
    );
}

/// A review clock left behind by a revision is wound for the type it ended up
/// being.
///
/// Only three kinds go stale. Revising a memory used to leave the clock alone,
/// and its type can change on that path, so a real store held both mistakes at
/// once: 19 memories asking to be reread that never go stale — bugfixes,
/// architecture notes, discoveries, all with `revision_count` above one — and
/// 14 decisions and preferences that would never be asked about at all.
///
/// The third case is the one that keeps this honest: a date already correct is
/// left exactly as it was, because the fix fills holes rather than rewriting a
/// column.
#[test]
fn a_review_clock_a_revision_left_behind_is_wound_for_the_type_it_became() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("leteo.db"));
    let settled;
    {
        let mut store = Store::open(config.clone()).unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        for (title, kind) in [
            ("A bugfix that thinks it goes stale", "bugfix"),
            ("A decision nobody will ever reread", "decision"),
            ("A preference nobody will ever reread", "preference"),
            ("A decision with a clock already right", "decision"),
        ] {
            let mut input = observation("s1", title, "body");
            input.kind = kind.to_owned();
            store.add_observation(input).unwrap();
        }
        settled = store
            .connection
            .query_row(
                "SELECT review_after FROM observations WHERE title = 'A decision with a clock already right'",
                [],
                |row| row.get::<_, String>(0),
            )
            .unwrap();
        // What a store that ran before `reschedule_review` looks like: a clock
        // on something that does not go stale, and none on things that do.
        store
            .connection
            .execute_batch(
                "UPDATE observations SET review_after = datetime('now', '+40 days')
                  WHERE title = 'A bugfix that thinks it goes stale';
                 UPDATE observations SET review_after = NULL
                  WHERE title LIKE '%nobody will ever reread';
                 PRAGMA user_version = 0;",
            )
            .unwrap();
    }

    let store = Store::open(config).unwrap();
    let clock = |title: &str| -> Option<String> {
        store
            .connection
            .query_row(
                "SELECT review_after FROM observations WHERE title = ?1",
                params![title],
                |row| row.get::<_, Option<String>>(0),
            )
            .unwrap()
    };

    assert_eq!(
        clock("A bugfix that thinks it goes stale"),
        None,
        "a bugfix is as true in a year as it is today"
    );
    assert!(
        clock("A decision nobody will ever reread").is_some(),
        "a decision without a clock is one nobody is ever asked about"
    );
    assert!(clock("A preference nobody will ever reread").is_some());
    assert_eq!(
        clock("A decision with a clock already right"),
        Some(settled),
        "a clock that was already right is left alone"
    );

    // And the window is the one the rules say, counted from when the memory was
    // written rather than from whenever this happened to run.
    //
    // Against `rules::review_after` rather than against a span of days written
    // here. This asserted `175..=181` when the migration counted months of
    // thirty days, and a fourth opinion about how long six months is was
    // exactly what the consolidation was for.
    let due: String = clock("A decision nobody will ever reread").unwrap();
    let expected = crate::memory::rules::review_after("decision", chrono::Utc::now().naive_utc())
        .map(crate::timestamp::format)
        .expect("a decision has a window");
    assert_eq!(
        due.get(..10),
        expected.get(..10),
        "a decision is reread when the rules say, and nowhere else"
    );
}

/// The session list is grouped through a covering index, not through the table.
///
/// Every opening block asks which sessions were touched last, which means
/// counting a project's memories per session and taking each one's newest date.
/// `idx_obs_session` finds a session's rows and stops there, so the group read
/// the table for every one of them — bodies included, to use a count and a
/// date. On a real store that was 3.36 ms of a 7.53 ms opening block, spent on
/// five rows; 0.64 ms with the index, and 2.13 ms against 0.16 on the next
/// project down.
///
/// The plan is what is asserted rather than the time, because timing does not
/// transfer between SQLite builds and this does: what changed is that the table
/// is not read at all.
#[test]
fn the_session_list_is_grouped_through_a_covering_index() {
    let (_temp, mut store) = store();
    for session in 0..6 {
        let id = format!("s{session}");
        store.create_session(&id, "leteo", "C:/repo").unwrap();
        for index in 0..12 {
            store
                .add_observation(observation(
                    &id,
                    &format!("Una memoria {session}-{index}"),
                    "un cuerpo cualquiera",
                ))
                .unwrap();
        }
    }
    store.connection.execute_batch("ANALYZE").unwrap();
    let plan: Vec<String> = store
        .connection
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT s.id, s.project, s.started_at, s.ended_at, s.summary, COUNT(o.id),
                    MAX(datetime(COALESCE(o.created_at, s.started_at)))
               FROM sessions s
               LEFT JOIN observations o ON o.session_id = s.id AND o.deleted_at IS NULL
              WHERE s.project = ?1
              GROUP BY s.id
             HAVING COUNT(o.id) > 0 OR trim(ifnull(s.summary, '')) <> ''
              ORDER BY MAX(datetime(COALESCE(o.created_at, s.started_at))) DESC, s.id DESC
              LIMIT 5",
        )
        .unwrap()
        .query_map(["leteo"], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let plan = plan.join(" | ");
    assert!(
        plan.contains("COVERING INDEX idx_obs_session_activity"),
        "the group reads the table instead of the index: {plan}"
    );
}

/// Migration 18 repairs a clock the baseline counted SQLite's way, and leaves a
/// reviewed one alone.
///
/// The two arithmetics disagree only when the day of the month does not exist
/// in the target month, so the fixture is dated 2026-08-31 rather than left to
/// `now()`: six months on is 2027-02-31, which chrono clamps to 2027-02-28 and
/// SQLite rolls forward to 2027-03-03. A test that used today's date would pass
/// on 358 days of the year while watching nothing, which is how the defect this
/// migration repairs survived a consolidation that was supposed to remove it.
///
/// The second row is the one that makes the repair safe to ship. `mark_reviewed`
/// writes `review_after` from `Utc::now()`, so a memory somebody has confirmed
/// deliberately carries a clock that is *not* its own `created_at` plus the
/// window. Recomputing every row would undo every review a store has recorded,
/// and nothing else here would notice.
#[test]
fn the_review_clock_repair_fixes_what_sqlite_counted_and_spares_what_was_reviewed() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("clocks.db"));

    let reviewed_at = "2030-01-15 09:00:00";
    {
        let mut store = Store::open(config.clone()).unwrap();
        store.create_session("s1", "Leteo", "C:/repo").unwrap();
        for title in ["Counted the SQLite way", "Confirmed by somebody"] {
            let mut input = observation("s1", title, "body");
            input.kind = "decision".to_owned();
            store.add_observation(input).unwrap();
        }
        store
            .connection
            .execute_batch(&format!(
                "UPDATE observations SET created_at = '2026-08-31 12:00:00';
                 UPDATE observations SET review_after = datetime(created_at, '+6 months')
                  WHERE title = 'Counted the SQLite way';
                 UPDATE observations SET review_after = '{reviewed_at}'
                  WHERE title = 'Confirmed by somebody';
                 PRAGMA user_version = 1;"
            ))
            .unwrap();
    }

    let store = Store::open(config).unwrap();
    let clock = |title: &str| -> String {
        store
            .connection
            .query_row(
                "SELECT review_after FROM observations WHERE title = ?1",
                params![title],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };

    let by_the_rule = crate::memory::rules::review_after(
        "decision",
        crate::timestamp::parse("2026-08-31 12:00:00").unwrap(),
    )
    .map(crate::timestamp::format)
    .expect("a decision has a window");
    assert_eq!(
        by_the_rule, "2027-02-28 12:00:00",
        "the fixture only means anything on a day the two disagree"
    );
    assert_eq!(
        clock("Counted the SQLite way"),
        by_the_rule,
        "a clock the baseline rolled forward is put back to the rule's answer"
    );
    assert_eq!(
        clock("Confirmed by somebody"),
        reviewed_at,
        "a clock somebody set by reviewing is not recomputed from created_at"
    );
}

/// Migration 18 cannot abort an open, or claim a repair it did not write, on a
/// TEXT primary key — the shape `migrate_legacy_observations_table` leaves when
/// `id` is already a primary key of any type.
///
/// Before the fix, `CAST(id AS INTEGER)` of a NULL aborted the step with
/// `InvalidColumnType`, and a zero-padded TEXT id (`'001'`) cast to `1` so the
/// `UPDATE ... WHERE id = 1` bound an integer that affinity turned into `'1'`,
/// matched nothing, and still counted as repaired. Addressing the write-back by
/// `rowid` closes both: NULL is never read as the key, and `'001'` is updated.
#[test]
fn migration_18_repairs_through_a_text_primary_key_and_survives_a_null_id() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("text-pk.db"));
    {
        let mut store = Store::open(config.clone()).unwrap();
        store.create_session("s1", "Leteo", "C:/repo").unwrap();
        let mut input = observation("s1", "Zero-padded text id", "body");
        input.kind = "decision".to_owned();
        store.add_observation(input).unwrap();
        store
            .connection
            .execute_batch(
                r#"
                CREATE TABLE observations_text_pk (
                    id TEXT PRIMARY KEY,
                    sync_id TEXT,
                    session_id TEXT NOT NULL,
                    type TEXT NOT NULL,
                    title TEXT NOT NULL,
                    content TEXT NOT NULL,
                    tool_name TEXT,
                    project TEXT,
                    scope TEXT NOT NULL DEFAULT 'project',
                    topic_key TEXT,
                    normalized_hash TEXT,
                    revision_count INTEGER NOT NULL DEFAULT 1,
                    duplicate_count INTEGER NOT NULL DEFAULT 1,
                    last_seen_at TEXT,
                    pinned BOOLEAN NOT NULL DEFAULT 0,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    deleted_at TEXT,
                    review_after TEXT,
                    prompt_sync_id TEXT,
                    expires_at TEXT,
                    embedding BLOB,
                    embedding_model TEXT,
                    embedding_created_at TEXT
                );
                INSERT INTO observations_text_pk (
                    id, sync_id, session_id, type, title, content, tool_name, project,
                    scope, topic_key, normalized_hash, revision_count, duplicate_count,
                    last_seen_at, pinned, created_at, updated_at, deleted_at,
                    review_after, prompt_sync_id, expires_at, embedding,
                    embedding_model, embedding_created_at
                )
                SELECT printf('%03d', id), sync_id, session_id, type, title, content,
                       tool_name, project, scope, topic_key, normalized_hash,
                       revision_count, duplicate_count, last_seen_at, pinned,
                       '2026-08-31 12:00:00', updated_at, deleted_at,
                       datetime('2026-08-31 12:00:00', '+6 months'),
                       prompt_sync_id, expires_at, embedding, embedding_model,
                       embedding_created_at
                  FROM observations;
                INSERT INTO observations_text_pk (
                    id, session_id, type, title, content, scope, pinned,
                    created_at, updated_at, review_after
                ) VALUES (
                    NULL, 's1', 'decision', 'Null id row', 'body', 'project', 0,
                    '2026-08-31 12:00:00', '2026-08-31 12:00:00',
                    datetime('2026-08-31 12:00:00', '+6 months')
                );
                DROP TRIGGER obs_stems_insert;
                DROP TRIGGER obs_stems_update;
                DROP TRIGGER stems_fts_insert;
                DROP TRIGGER stems_fts_delete;
                DROP TRIGGER stems_fts_update;
                DROP TABLE observations_stemmed;
                DROP TABLE observation_stems;
                DROP TABLE observations;
                ALTER TABLE observations_text_pk RENAME TO observations;
                PRAGMA user_version = 1;
                "#,
            )
            .unwrap();
    }

    let store = Store::open(config)
        .expect("a TEXT primary key or a NULL id must not make migration 18 abort the open");
    let clock = |title: &str| -> String {
        store
            .connection
            .query_row(
                "SELECT review_after FROM observations WHERE title = ?1",
                params![title],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        clock("Zero-padded text id"),
        "2027-02-28 12:00:00",
        "a TEXT id that casts to a different spelling is still repaired"
    );
    assert_eq!(
        clock("Null id row"),
        "2027-02-28 12:00:00",
        "a NULL id is addressed by rowid rather than aborting the step"
    );
    let kept: String = store
        .connection
        .query_row(
            "SELECT id FROM observations WHERE title = 'Zero-padded text id'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        kept, "001",
        "the TEXT primary key value itself is unchanged"
    );
}

/// Adoption writes the rolled-forward clock and migration 18 takes it back,
/// inside the one transaction.
///
/// The companion above stamps 1 and so exercises the migration loop. This one
/// stamps 0, which is the path that actually had the defect: the baseline
/// backfill in `0001_baseline_after_the_tables.sql` fills the empty clock with
/// SQLite's arithmetic, and migration 18 has to undo it before the transaction
/// commits, or a freshly adopted database is wrong from its first open.
///
/// Dated 2026-08-31 for the same reason as its sibling, and stated again
/// because it is the whole point: `a_review_clock_a_revision_left_behind_is_wound_for_the_type_it_became`
/// covers this path from `Utc::now()`, so on roughly 358 days a year it would
/// pass with the repair deleted from the adoption path entirely. A guard that
/// only bites on seven days a year is how the defect got in.
#[test]
fn an_adopted_store_gets_the_rules_clock_and_not_the_one_the_backfill_wrote() {
    let temp = TempDir::new().unwrap();
    let config = StoreConfig::new(temp.path().join("adopted.db"));
    {
        let mut store = Store::open(config.clone()).unwrap();
        store.create_session("s1", "Leteo", "C:/repo").unwrap();
        let mut input = observation("s1", "Written on a day the two disagree", "body");
        input.kind = "decision".to_owned();
        store.add_observation(input).unwrap();
        store
            .connection
            .execute_batch(
                "UPDATE observations SET created_at = '2026-08-31 12:00:00',
                                         review_after = NULL;
                 PRAGMA user_version = 0;",
            )
            .unwrap();
    }

    let store = Store::open(config).unwrap();
    let clock: String = store
        .connection
        .query_row(
            "SELECT review_after FROM observations
              WHERE title = 'Written on a day the two disagree'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        clock, "2027-02-28 12:00:00",
        "adoption fills the clock with SQLite's answer; the migration owes us the rule's"
    );
}

/// Adding calendar months via `checked_add_months` or the literal ` months'`
/// happens in two Rust places and four SQL ones, and no more.
///
/// This is the guard #82 asked for, and it has to count both spellings because
/// the defect was a disagreement *between* them: the review windows were
/// consolidated into `rules::REVIEW_WINDOWS` and the arithmetic that consumes
/// them was not, so `rules::review_after` and the baseline's
/// `datetime(created_at, '+6 months')` drifted for about seven days a year with
/// nothing watching. A guard that counted only `checked_add_months` would have
/// counted one at the moment the bug existed and would have been satisfied.
///
/// Two in Rust: `rules::review_after`, which owns the rule, and migration 18,
/// which freezes it because a released migration must give every database the
/// same answer whenever it runs. Four in SQL: the baseline's three literals,
/// which are released history and can never change, and migration 18's
/// recomputation of them, which is how it recognises what the baseline wrote.
/// A fifth of either kind is the drift coming back.
///
/// The match is the literal ` months'` (and `checked_add_months`), not every
/// spelling SQLite would accept. `'+6 month'`, `'+6 MONTHS'`, `'+180 days'`,
/// and `datetime('now','-6 months')` are outside what this sentence claims —
/// broadening the match invites false positives on retention queries; the
/// honest bound is the spellings the known sites use.
#[test]
fn adding_calendar_months_happens_only_where_this_test_names() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));

    let mut chrono_sites = Vec::new();
    let mut sql_sites = Vec::new();
    let mut pending = vec![root.join("src")];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).expect("the crate's own source") {
            let path = entry.expect("a readable directory entry").path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name == "tests") {
                    continue;
                }
                pending.push(path);
                continue;
            }
            // Test sources are not the review-clock path, and this file names
            // both strings it looks for, so counting itself is the first thing
            // it would find. Modules are files here as often as directories.
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            if path.extension().is_none_or(|kind| kind != "rs") || name.ends_with("tests.rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("a readable source file");
            for line in source.lines().map(str::trim) {
                if line.starts_with("//") {
                    continue;
                }
                if line.contains("checked_add_months") {
                    chrono_sites.push(format!("{}: {line}", path.display()));
                }
                if line.contains(" months'") {
                    sql_sites.push(format!("{}: {line}", path.display()));
                }
            }
        }
    }

    for entry in std::fs::read_dir(root.join("migrations")).expect("the migrations") {
        let path = entry.expect("a readable directory entry").path();
        if path.extension().is_none_or(|kind| kind != "sql") {
            continue;
        }
        let source = std::fs::read_to_string(&path).expect("a readable migration");
        for line in source.lines().map(str::trim) {
            if line.starts_with("--") {
                continue;
            }
            if line.contains(" months'") {
                sql_sites.push(format!("{}: {line}", path.display()));
            }
        }
    }

    assert_eq!(
        chrono_sites.len(),
        2,
        "calendar months are added in {} Rust places. One is `rules::review_after`, which owns \
         the rule; the other is migration 18, which freezes it because a released migration \
         cannot read a list the crate may change: {chrono_sites:#?}",
        chrono_sites.len()
    );
    assert_eq!(
        sql_sites.len(),
        4,
        "calendar months are added in {} SQL places. Three are the baseline's frozen literals \
         and one is migration 18 recomputing them to recognise what the baseline wrote. A fifth \
         is a second opinion about how long six months is, which is the defect #82 repaired: \
         {sql_sites:#?}",
        sql_sites.len()
    );
}

#[test]
fn a_database_migrated_with_an_empty_session_keeps_that_name_known() {
    let (_temp, store) = store();
    let path = store.database_path().to_path_buf();
    store
        .connection
        .execute_batch(
            "ALTER TABLE sessions DROP COLUMN declared;
             INSERT INTO sessions (id, project, directory)
                 VALUES ('old', 'tmp', 'C:/tmp');
             PRAGMA user_version = 26;",
        )
        .unwrap();
    drop(store);

    let mut reopened = Store::open(StoreConfig::new(path.clone())).unwrap();
    assert!(reopened.project_exists("tmp").unwrap());

    reopened.create_session("new", "later", "C:/later").unwrap();
    assert!(
        !reopened.project_exists("later").unwrap(),
        "only the rows that existed at the upgrade are carried over"
    );
    drop(reopened);

    // A migration interrupted after adding the column is retried from the top,
    // and the retry must not run the backfill again, which would declare every
    // session opened since.
    Connection::open(&path)
        .unwrap()
        .execute_batch("PRAGMA user_version = 26")
        .unwrap();
    let reopened = Store::open(StoreConfig::new(path)).unwrap();
    assert!(!reopened.project_exists("later").unwrap());
}

#[test]
fn a_migration_leaves_a_copy_at_the_schema_it_came_from() {
    // The one-way door the backup closes. A migration rewrites the schema in
    // place; afterwards an older binary refuses the store, so the copy taken
    // before it is the only way back. Rewound one version rather than driven
    // through the pre-release band, so the migration that runs is a real one and
    // the copy it must leave is the schema it actually read.
    let (temp, store) = store();
    let path = store.database_path().to_path_buf();
    store
        .connection
        .execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION - 1))
        .unwrap();
    drop(store);

    let reopened = Store::open(StoreConfig::new(path.clone())).unwrap();

    let copy = path.with_file_name(format!("leteo.db.pre-schema-{}", SCHEMA_VERSION - 1));
    assert!(
        copy.exists(),
        "a migration must leave the schema it came from beside the store"
    );
    // Restorable is the claim, so the test restores it the only way that
    // matters: open it and read what it says its schema is.
    let restored = Connection::open(&copy).unwrap();
    let version: i32 = restored
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        version,
        SCHEMA_VERSION - 1,
        "the copy still carries the schema it was taken at"
    );
    drop(restored);

    let migrated: i32 = reopened
        .connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        migrated, SCHEMA_VERSION,
        "and the store beside it moved forward"
    );
    drop(reopened);
    drop(temp);
}

#[test]
fn pruning_keeps_the_newest_copies_and_ignores_a_name_it_cannot_read() {
    // The copy is the only way back from a one-way migration, and the pruning
    // is what stops the directory holding more copies than the thing being
    // copied. A bug in the sort would delete the newest — the one a person
    // reaches for — and nothing else would notice.
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    let copy = |from: i32| temp.path().join(format!("leteo.db.pre-schema-{from}"));
    for from in [18, 19, 20, 21, 22] {
        std::fs::write(copy(from), b"older").unwrap();
    }
    // A name that carries the infix and does not parse, and one that is not a
    // copy at all: neither is a candidate, so neither is pruned.
    let unreadable = temp.path().join("leteo.db.pre-schema-x");
    std::fs::write(&unreadable, b"not a schema").unwrap();
    let stranger = temp.path().join("leteo.db.bak-before-migrate");
    std::fs::write(&stranger, b"mine").unwrap();

    prune_backups(&path, "leteo.db");

    for from in [20, 21, 22] {
        assert!(
            copy(from).exists(),
            "the newest {BACKUPS_KEPT} copies stay: {from} went, and it should not have"
        );
    }
    for from in [18, 19] {
        assert!(
            !copy(from).exists(),
            "a copy past the newest {BACKUPS_KEPT} goes: {from} stayed, and it should not"
        );
    }
    assert!(
        unreadable.exists(),
        "a suffix that is not a schema is not a copy, so it is left alone"
    );
    assert!(
        stranger.exists(),
        "and a file that is not named like a copy is not pruned"
    );
}

#[test]
fn every_opener_of_a_store_that_needs_migrating_takes_its_copy() {
    use std::sync::Arc;
    use std::sync::Barrier;

    // The copy used to go straight to its final name, so two openers of a store
    // that needs migrating both saw no file and the second `VACUUM INTO` met the
    // first's destination. A refused destination is not `SQLITE_BUSY`, so the
    // open's retry loop never retried it and one of the two failed. Measured on
    // a copy of a real store: 7 of 20 paired opens failed, 0 of 20 after. The
    // rounds make the window likely rather than certain, which is all a test
    // can do with a gap it cannot hold open.
    for round in 0..8 {
        let (temp, store) = store();
        let path = store.database_path().to_path_buf();
        let equal = SCHEMA_VERSION - 1;
        store
            .connection
            .execute_batch(&format!("PRAGMA user_version = {equal}"))
            .unwrap();
        drop(store);

        let barrier = Arc::new(Barrier::new(8));
        let openers = (0..8)
            .map(|_| {
                let barrier = Arc::clone(&barrier);
                let path = path.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    Store::open(StoreConfig::new(path)).map(|store| {
                        store
                            .connection
                            .query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))
                            .unwrap()
                    })
                })
            })
            .collect::<Vec<_>>();

        for opener in openers {
            let version = opener.join().unwrap().unwrap_or_else(|error| {
                panic!("round {round}: an opener of a store that needs migrating failed: {error}")
            });
            assert_eq!(
                version, SCHEMA_VERSION,
                "round {round}: and left it migrated"
            );
        }
        assert_eq!(
            copy_version(&temp.path().join(format!("leteo.db.pre-schema-{equal}"))),
            Some(equal),
            "round {round}: with a complete copy of the schema it came from"
        );
    }
}

#[test]
fn a_complete_copy_left_by_an_earlier_attempt_stands() {
    // `VACUUM INTO` refuses an existing destination, and a copy that reads as a
    // database at this schema is no fresher for being taken again. Taking a
    // second one costs a full pass over a store that can be hundreds of
    // megabytes, on the open that immediately follows an upgrade, and it would
    // replace a file somebody may already have reached for with one that is not
    // more of a way back. The first copy stands, marker row and all.
    let (temp, store) = store();
    let path = store.database_path().to_path_buf();
    let from = SCHEMA_VERSION - 1;
    store
        .connection
        .execute_batch(&format!("PRAGMA user_version = {from}"))
        .unwrap();
    drop(store);

    let target = temp.path().join(format!("leteo.db.pre-schema-{from}"));
    Connection::open(&target)
        .unwrap()
        .execute_batch(&format!(
            "CREATE TABLE sessions (
                 id TEXT PRIMARY KEY,
                 project TEXT NOT NULL,
                 directory TEXT NOT NULL);
             INSERT INTO sessions (id, project, directory)
                 VALUES ('marker', 'p', 'd');
             PRAGMA user_version = {from};"
        ))
        .unwrap();

    let connection = Connection::open(&path).unwrap();
    backup_before_migrate(&connection, &path, from).unwrap();

    let marker: i64 = Connection::open(&target)
        .unwrap()
        .query_row(
            "SELECT count(*) FROM sessions WHERE id = 'marker'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        marker, 1,
        "a copy that reads as a database at this schema is the same copy, and stands"
    );
}

#[test]
fn a_copy_taken_after_another_opener_migrated_is_discarded() {
    // The vacuum reads the store as it stands, and another opener may have
    // finished migrating it in the meantime. A file named `pre-schema-26` that
    // holds schema 27 is not the way back its name promises, and the opener
    // that won the race has already written the real one: this copy goes, so it
    // cannot replace or stand beside it.
    //
    // The winner's copy is under the final name, which is the state the discard
    // branch reads to tell the race from a copy that went wrong (#558): with
    // nothing there, the same vacuum result is the error
    // `a_discarded_copy_with_nothing_else_left_stops_the_open` names.
    let (temp, store) = store();
    let path = store.database_path().to_path_buf();
    let from = SCHEMA_VERSION - 1;
    let target = temp.path().join(format!("leteo.db.pre-schema-{from}"));
    // The copy the winning opener left: taken while the store was still at the
    // schema the name claims.
    store
        .connection
        .execute_batch(&format!("PRAGMA user_version = {from}"))
        .unwrap();
    store
        .connection
        .execute(
            "VACUUM INTO ?1",
            [target.to_string_lossy().into_owned().as_str()],
        )
        .unwrap();
    store
        .connection
        .execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
        .unwrap();
    drop(store);

    let connection = Connection::open(&path).unwrap();
    backup_before_migrate(&connection, &path, from).unwrap();

    assert_eq!(
        copy_version(&target),
        Some(from),
        "the winner's copy is the way back, and stands"
    );
    let leftovers: Vec<String> = std::fs::read_dir(temp.path())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".part"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "and no working file is left beside the copy that stands: {leftovers:?}"
    );
}

#[test]
fn a_discarded_copy_with_nothing_else_left_stops_the_open() {
    // The vacuum reads the store as it stands, and the copy it takes may read
    // at another schema. With nothing under the final name the copy went wrong
    // rather than another opener having taken the real one, and carrying on
    // would migrate in place with nothing to go back to (#558).
    let (temp, store) = store();
    let path = store.database_path().to_path_buf();
    let from = SCHEMA_VERSION - 1;
    drop(store);

    let connection = Connection::open(&path).unwrap();
    let error = backup_before_migrate(&connection, &path, from)
        .expect_err("a copy that leaves no way back stops the open")
        .to_string();

    let target = temp.path().join(format!("leteo.db.pre-schema-{from}"));
    assert!(
        error.contains(&format!("keep {}", target.display())),
        "the error names the file it could not keep, as an unwritable destination does: {error}"
    );
    let leftovers: Vec<String> = std::fs::read_dir(temp.path())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".part"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "and the copy it took goes with it: {leftovers:?}"
    );
}

#[test]
fn the_discard_decision_needs_a_copy_at_the_schema_the_name_claims() {
    // The decision takes the final name's `copy_version` rather than reading
    // the file, so its three states are reachable without a filesystem that
    // fails mid-write — which no portable test can arrange.
    let target = std::path::Path::new("/tmp/leteo.db.pre-schema-27");
    assert!(
        a_copy_is_left(target, None, 27).is_err(),
        "nothing under the final name is no way back"
    );
    assert!(
        a_copy_is_left(target, Some(26), 27).is_err(),
        "a file under the name that reads at another schema is not the way back either"
    );
    a_copy_is_left(target, Some(27), 27).expect("the winner's copy is the way back");
}

#[test]
fn a_partial_copy_under_the_final_name_is_replaced_by_a_complete_one() {
    // What a killed `VACUUM INTO` left under the final name in the build before
    // this one: a file the migration never finished writing, which SQLite
    // answers with "file is not a database". Every later open saw it there and
    // skipped the copy, so the only way back from a one-way migration was a
    // file that could not be opened. The name is taken by a complete copy now.
    let (temp, store) = store();
    let path = store.database_path().to_path_buf();
    let from = SCHEMA_VERSION - 1;
    store
        .connection
        .execute_batch(&format!("PRAGMA user_version = {from}"))
        .unwrap();
    drop(store);

    let target = temp.path().join(format!("leteo.db.pre-schema-{from}"));
    std::fs::write(&target, b"half a copy").unwrap();

    let reopened = Store::open(StoreConfig::new(path.clone())).unwrap();

    assert_eq!(
        copy_version(&target),
        Some(from),
        "the file under the final name is a copy of the schema it is named for"
    );
    let restored = Connection::open(&target).unwrap();
    let version: i32 = restored
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, from, "and it is readable, which is the way back");
    drop(restored);

    let leftovers: Vec<String> = std::fs::read_dir(temp.path())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".part"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "a copy that finished leaves no working file behind: {leftovers:?}"
    );

    let migrated: i32 = reopened
        .connection
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(migrated, SCHEMA_VERSION, "and the store moved forward");
}

#[test]
fn a_copy_is_written_under_a_name_of_its_own() {
    // The two things that make the rename what it is: the same directory, so it
    // is a rename and not a copy across a filesystem boundary, and a name that
    // is not the final one, so a killed process cannot leave a partial file
    // under a name every later open trusts.
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    let first = temporary_copy(&path, "leteo.db", 26);
    let second = temporary_copy(&path, "leteo.db", 26);

    assert_eq!(
        first.parent(),
        path.parent(),
        "a rename is atomic only inside one filesystem"
    );
    assert_ne!(
        first,
        path.with_file_name("leteo.db.pre-schema-26"),
        "the copy is not written under the name the next open looks for"
    );
    let name = first.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with(&format!(".leteo.db{BACKUP_INFIX}26.")) && name.ends_with(".part"),
        "and it is named as a working file for this copy: {name}"
    );
    assert_ne!(
        first, second,
        "two copies taken at once do not share a working name, or one deletes the other's"
    );
}

#[test]
fn a_copy_that_cannot_be_taken_stops_the_open() {
    // A backup that fails is not a migration that carries on without one: an
    // unwritable destination has to abort the open, because the alternative is
    // a one-way migration with no way back and no word about it.
    let temp = TempDir::new().unwrap();
    let connection = Connection::open(temp.path().join("leteo.db")).unwrap();
    // The copy's parent is a file, so `VACUUM INTO` cannot write beside it.
    let blocker = temp.path().join("blocker");
    std::fs::write(&blocker, b"file").unwrap();

    let outcome = backup_before_migrate(&connection, &blocker.join("leteo.db"), SCHEMA_VERSION - 1);

    assert!(
        outcome.is_err(),
        "a copy that cannot be taken has to be an error, not silence: {outcome:?}"
    );
    // What the failed vacuum may have written is removed where it can be, but
    // a `.part` needs a copy that dies after creating its file — a full disk —
    // to exist at all, and this suite cannot arrange one. A `.part` that
    // survives is the same file the killed-process story leaves, and nothing
    // sweeps either.
}

#[test]
fn there_is_no_copy_when_there_is_nothing_to_lose() {
    // A brand-new file has nothing in it and a store already at this version is
    // not migrated, so neither is copied — a copy of either would be a file
    // named for a migration that did not happen.
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    let connection = Connection::open(&path).unwrap();

    for from in [0, SCHEMA_VERSION] {
        backup_before_migrate(&connection, &path, from).unwrap();
    }

    for from in [0, SCHEMA_VERSION] {
        assert!(
            !temp
                .path()
                .join(format!("leteo.db.pre-schema-{from}"))
                .exists(),
            "nothing is copied at stamp {from}"
        );
    }
}

/// A store written before the remote column keeps its project names and claims
/// no repository.
///
/// The column is what tells two repositories with one name apart, and a row
/// written before it existed does not say which one it belonged to. Inventing
/// an answer would turn an unknown into a claim, so the upgrade leaves the row
/// empty and the first checkout to open claims its own name — the second remote
/// found under it is the collision the column exists to settle.
#[test]
fn a_store_written_before_the_remote_column_keeps_its_projects_and_claims_nothing() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    {
        let store = Store::open(StoreConfig::new(path.clone())).unwrap();
        store
            .connection
            .execute_batch(
                "INSERT INTO sessions (id, project, directory) VALUES ('s1', 'api', 'C:/one');
                 ALTER TABLE sessions DROP COLUMN remote;
                 PRAGMA user_version = 27;",
            )
            .unwrap();
    }

    let store = Store::open(StoreConfig::new(path)).unwrap();
    let session = store.get_session("s1").unwrap();
    assert_eq!(session.project, "api", "an existing project keeps its name");
    assert_eq!(session.remote, "", "and nobody's remote is invented for it");
}

/// What one full-text index's shadow data holds, byte for byte.
///
/// FTS5 keeps the index in `_data` tables beside the external-content one, and
/// any write to it — a delete, an insert, or a rebuild — changes one of those
/// blocks. Reading the blocks rather than counting them is what makes this a
/// measure of the index and not of how many rows it indexes: a delete followed
/// by an insert of the same text leaves the count alone and the blocks
/// different.
fn index_blocks(store: &Store, index: &str) -> Vec<(i64, Vec<u8>)> {
    let mut statement = store
        .connection
        .prepare(&format!("SELECT id, block FROM {index}_data ORDER BY id"))
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

#[test]
fn a_pin_does_not_rewrite_the_indexes_of_words_that_did_not_change() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = store
        .add_observation(observation(
            "s1",
            "Queue backend",
            "the queue backend is Redis, in config/queue.toml",
        ))
        .unwrap()
        .observation;

    let before: Vec<_> = ["observations_fts", "observations_exact"]
        .iter()
        .map(|index| index_blocks(&store, index))
        .collect();
    store.pin_observation(memory.id, None).unwrap();
    store.unpin_observation(memory.id, None).unwrap();
    store.mark_reviewed(memory.id, None).unwrap();
    let after: Vec<_> = ["observations_fts", "observations_exact"]
        .iter()
        .map(|index| index_blocks(&store, index))
        .collect();
    assert_eq!(
        after, before,
        "a pin, an unpin and a review write no column either index carries"
    );
}

#[test]
fn a_revised_title_is_found_in_both_indexes() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = store
        .add_observation(observation(
            "s1",
            "Memoization policy",
            "the queue backend is Postgres, in config/queue.toml",
        ))
        .unwrap()
        .observation;

    store
        .update_observation(
            memory.id,
            None,
            crate::memory::model::UpdateObservation {
                title: Some("Redis queue backend".to_owned()),
                ..Default::default()
            },
        )
        .unwrap();

    for index in ["observations_fts", "observations_exact"] {
        let found: i64 = store
            .connection
            .query_row(
                &format!("SELECT COUNT(*) FROM {index} WHERE {index} MATCH 'redis'"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(found, 1, "{index} follows a title that changed");
        let stale: i64 = store
            .connection
            .query_row(
                &format!("SELECT COUNT(*) FROM {index} WHERE {index} MATCH 'memoization'"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stale, 0, "{index} still holds the title that was replaced");
    }
    assert_eq!(store.search("redis", Default::default()).unwrap().len(), 1);
}

#[test]
fn the_indexes_hold_after_a_hundred_mixed_writes() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for i in 0..100 {
        let saved = store
            .add_observation(observation(
                "s1",
                &format!("Note {i}"),
                &format!("body {i} about the queue backend"),
            ))
            .unwrap()
            .observation;
        match i % 10 {
            0 => store.pin_observation(saved.id, None),
            1 => store.mark_reviewed(saved.id, None),
            2 => store
                .update_observation(
                    saved.id,
                    None,
                    crate::memory::model::UpdateObservation {
                        content: Some(format!("rewritten body {i} about the worker pool")),
                        ..Default::default()
                    },
                )
                .map(|_| ()),
            3 => store.delete_observation(saved.id, None, false),
            4 => store
                .update_observation(
                    saved.id,
                    None,
                    crate::memory::model::UpdateObservation {
                        title: Some(format!("Retitled note {i} about the scheduler")),
                        ..Default::default()
                    },
                )
                .map(|_| ()),
            5 => store
                .update_observation(
                    saved.id,
                    None,
                    crate::memory::model::UpdateObservation {
                        project: Some("Elsewhere".to_owned()),
                        ..Default::default()
                    },
                )
                .map(|_| ()),
            6 => store
                .update_observation(
                    saved.id,
                    None,
                    crate::memory::model::UpdateObservation {
                        topic_key: Some(format!("key-{i}")),
                        ..Default::default()
                    },
                )
                .map(|_| ()),
            7 => store
                .add_observation(observation(
                    "s1",
                    &format!("Note {i}"),
                    &format!("body {i} about the queue backend"),
                ))
                .map(|_| ()),
            8 => store.delete_observation(saved.id, None, true),
            _ => store.unpin_observation(saved.id, None),
        }
        .unwrap();
    }
    for index in ["observations_fts", "observations_exact"] {
        store
            .connection
            .execute(
                &format!("INSERT INTO {index}({index}) VALUES('integrity-check')"),
                [],
            )
            .unwrap_or_else(|error| panic!("{index} failed its integrity check: {error}"));
    }
}

/// A trigger follows the columns its index carries, and nothing else.
///
/// The defect was a trigger with no column list, and the shape it is replaced
/// with is easy to get half right. The trigger names its columns twice — once in
/// `UPDATE OF`, which decides whether it fires, and once in the `WHEN` clause,
/// which decides whether the write counts as a change — and a column missing
/// from either one makes the index silently stale for that column alone. So all
/// three lists are held together here: the two in the trigger, and the index's
/// own `PRAGMA table_info`, read out of the definition `doctor --repair` would
/// restore rather than out of the migration alone.
#[test]
fn each_update_trigger_lists_the_columns_its_index_carries() {
    let (_temp, store) = store();
    for (trigger, index) in [
        ("obs_fts_update", "observations_fts"),
        ("obs_exact_update", "observations_exact"),
    ] {
        let sql = crate::store::schema::full_text_trigger_sql(trigger)
            .unwrap_or_else(|| panic!("{trigger} has no definition to restore"));
        let header = sql
            .split(" ON observations")
            .next()
            .unwrap_or_else(|| panic!("{trigger} has no ON clause: {sql}"));
        let mut listed: Vec<String> = header
            .split("AFTER UPDATE OF ")
            .nth(1)
            .unwrap_or_else(|| panic!("{trigger} has no column list: {header}"))
            .split(',')
            .map(|column| column.trim().to_owned())
            .collect();
        let when = sql
            .split("WHEN ")
            .nth(1)
            .and_then(|rest| rest.split("BEGIN").next())
            .unwrap_or_else(|| panic!("{trigger} has no WHEN clause: {sql}"));
        let mut compared: Vec<String> = when
            .split(" OR ")
            .map(|clause| {
                let clause = clause.trim();
                clause
                    .strip_prefix("new.")
                    .and_then(|rest| rest.split(" IS NOT ").next())
                    .unwrap_or_else(|| {
                        panic!("{trigger} compares with something other than `IS NOT`: {clause}")
                    })
                    .to_owned()
            })
            .collect();
        let mut indexed: Vec<String> = store
            .connection
            .prepare(&format!("PRAGMA table_info({index})"))
            .unwrap()
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for columns in [&mut listed, &mut compared, &mut indexed] {
            columns.sort_unstable();
        }
        assert_eq!(listed, indexed, "{trigger} fires on {index}'s columns");
        assert_eq!(
            compared, indexed,
            "{trigger} counts a change to {index}'s columns"
        );
    }
}

/// A column that goes from a value to null still counts as a change.
///
/// The `WHEN` clause compares with `IS NOT` for this: `<>` is null where either
/// side is null, so clearing an indexed column would read as "unchanged" and
/// leave the words it held searchable for a memory that no longer says them.
#[test]
fn an_indexed_column_cleared_to_null_leaves_both_indexes() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let mut add = observation("s1", "Rotation window", "the cache expires after an hour");
    add.topic_key = Some("queue-backend".to_owned());
    let memory = store.add_observation(add).unwrap().observation;

    for index in ["observations_fts", "observations_exact"] {
        let held: i64 = store
            .connection
            .query_row(
                &format!("SELECT COUNT(*) FROM {index} WHERE {index} MATCH 'backend'"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(held, 1, "{index} starts out holding the key");
    }

    store
        .update_observation(
            memory.id,
            None,
            crate::memory::model::UpdateObservation {
                topic_key: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();

    for index in ["observations_fts", "observations_exact"] {
        let held: i64 = store
            .connection
            .query_row(
                &format!("SELECT COUNT(*) FROM {index} WHERE {index} MATCH 'backend'"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(held, 0, "{index} let go of a key that was cleared");
        let kept: i64 = store
            .connection
            .query_row(
                &format!("SELECT COUNT(*) FROM {index} WHERE {index} MATCH 'rotation'"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(kept, 1, "{index} still holds the memory itself");
    }
}

/// The triggers an existing store ends up with, by upgrade and by repair.
///
/// The column-list guard above reads the restore *source*; this one reads the
/// database. They fail apart: a migration that installs the new shape but is
/// not first in the source list leaves `doctor --repair` putting the baseline's
/// back, and a source list that is right proves nothing about the store this
/// machine actually opened.
#[test]
fn an_upgrade_and_a_repair_install_the_trigger_that_names_its_columns() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("leteo.db");
    {
        let store = Store::open(StoreConfig::new(path.clone())).unwrap();
        store
            .connection
            .execute_batch(
                "DROP TRIGGER obs_fts_update;
                 CREATE TRIGGER obs_fts_update AFTER UPDATE ON observations BEGIN
                     INSERT INTO observations_fts(observations_fts, rowid, title, content, tool_name, type, project, topic_key)
                     VALUES ('delete', old.id, old.title, old.content, old.tool_name, old.type, old.project, old.topic_key);
                     INSERT INTO observations_fts(rowid, title, content, tool_name, type, project, topic_key)
                     VALUES (new.id, new.title, new.content, new.tool_name, new.type, new.project, new.topic_key);
                 END;
                 DROP TRIGGER obs_exact_update;
                 CREATE TRIGGER obs_exact_update AFTER UPDATE ON observations BEGIN
                     INSERT INTO observations_exact(observations_exact, rowid, title, content, tool_name, type, project, topic_key)
                     VALUES ('delete', old.id, old.title, old.content, old.tool_name, old.type, old.project, old.topic_key);
                     INSERT INTO observations_exact(rowid, title, content, tool_name, type, project, topic_key)
                     VALUES (new.id, new.title, new.content, new.tool_name, new.type, new.project, new.topic_key);
                 END;
                 PRAGMA user_version = 28;",
            )
            .unwrap();
    }

    let store = Store::open(StoreConfig::new(path)).unwrap();
    for trigger in ["obs_fts_update", "obs_exact_update"] {
        let installed: String = store
            .connection
            .query_row(
                "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?1",
                [trigger],
                |row| row.get(0),
            )
            .unwrap();
        assert!(
            installed
                .contains("AFTER UPDATE OF title, content, tool_name, type, project, topic_key"),
            "the upgrade left {trigger} as {installed}"
        );
    }

    store
        .connection
        .execute_batch("DROP TRIGGER obs_exact_update;")
        .unwrap();
    let restored = crate::store::schema::restore_full_text_triggers(store.connection()).unwrap();
    assert_eq!(restored, vec!["obs_exact_update"]);
    let installed: String = store
        .connection
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'obs_exact_update'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        installed.contains("AFTER UPDATE OF title, content, tool_name, type, project, topic_key"),
        "the repair restored the baseline's shape: {installed}"
    );
}
