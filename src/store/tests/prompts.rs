//! One prompt asked once, however many callers record it.

use super::*;

#[test]
fn one_prompt_recorded_twice_stays_one_prompt() {
    // Two lifecycle hooks were registered for one event, and every prompt was
    // stored twice for as long as that lasted — twenty-three pairs in a real
    // store. The registration is guarded now, but the store is the one thing
    // both callers share, so a repeat is refused here whatever causes it.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let ask = |store: &mut Store| {
        store
            .add_prompt(AddPrompt {
                session_id: "s1".to_owned(),
                content: "what did we decide about the storage engine?".to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap()
    };

    let first = ask(&mut store);
    let echo = ask(&mut store);

    assert_eq!(
        echo.id, first.id,
        "the echo is the prompt, not a second one"
    );
    assert_eq!(echo.sync_id, first.sync_id);
    assert_eq!(
        store.recent_prompts(Some("leteo"), Some(10)).unwrap().len(),
        1
    );
}

#[test]
fn an_echo_is_not_journaled_a_second_time_either() {
    // A duplicate row would have replicated to every peer as a separate
    // prompt, so the mutation has to be refused with it.
    let (_temp, mut store) = store();
    store.enroll_project("leteo").unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let ask = |store: &mut Store| {
        store
            .add_prompt(AddPrompt {
                session_id: "s1".to_owned(),
                content: "dale".to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap()
    };
    ask(&mut store);
    let before: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations WHERE entity = 'prompt'",
            [],
            |row| row.get(0),
        )
        .unwrap();

    ask(&mut store);

    let after: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations WHERE entity = 'prompt'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(after, before);
}

#[test]
fn the_same_words_in_another_session_are_another_prompt() {
    // Two agents working the same project ask the same thing, and both asked.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store.create_session("s2", "leteo", "C:/repo").unwrap();
    for session in ["s1", "s2"] {
        store
            .add_prompt(AddPrompt {
                session_id: session.to_owned(),
                content: "continue".to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
    }

    assert_eq!(
        store.recent_prompts(Some("leteo"), Some(10)).unwrap().len(),
        2
    );
}

#[test]
fn asking_the_same_thing_again_later_is_asking_again() {
    // The window is seconds, not the fifteen minutes observations use: saying
    // "continue" twice in one conversation is two requests, and losing the
    // second would lose what the person actually did.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "continue".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();
    store
        .connection
        .execute(
            "UPDATE prompts SET created_at = datetime('now', '-1 minute')",
            [],
        )
        .unwrap();

    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "continue".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();

    assert_eq!(
        store.recent_prompts(Some("leteo"), Some(10)).unwrap().len(),
        2
    );
}

#[test]
fn the_prompt_id_lookup_reads_one_column_and_not_the_whole_row() {
    // The one invariant here that no behavioural test can reach. Widening the
    // `SELECT` returns the same identifier, so asserting on the answer passes
    // whatever the query asks for — a mutation that fetched the whole row
    // survived a full sweep for exactly that reason, and was right to.
    //
    // What it costs is `content`: the largest column in the table, a whole
    // prompt, read off disk on a path that runs on every save that links a
    // memory to the question behind it. So the query itself is what gets
    // checked, because it is the only place the rule is written down.
    let select = Store::LATEST_PROMPT_SYNC_ID
        .split_once("FROM")
        .expect("a SELECT with a FROM")
        .0;
    assert!(
        !select.contains('*'),
        "a star selects the body along with everything else: {select}"
    );
    assert!(
        !select.contains("content"),
        "the body is what this must never read: {select}"
    );
    // Commas at the top level only. `ifnull(sync_id, '')` carries one of its
    // own, and counting that as a second column made this fail on the query it
    // is meant to accept — a test that cannot pass is as useless as one that
    // cannot fail.
    let mut depth = 0_i32;
    let separators = select
        .chars()
        .filter(|character| {
            match character {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            *character == ',' && depth == 0
        })
        .count();
    assert_eq!(
        separators, 0,
        "one column, and a top-level comma means a second one: {select}"
    );
    assert!(
        select.contains("sync_id"),
        "and it still has to be the identifier: {select}"
    );
}

#[test]
fn the_recent_prompts_are_the_recent_distinct_ones() {
    // These ten go into the context every session opens with. Taken by time
    // alone, anything asked twice spends two of the ten places — and the shapes
    // that repeat are the ordinary ones: a slash command, "continue", a loop
    // firing on a timer, a question retyped after a failure.
    //
    // Measured on a real store: five of twelve projects had three or four
    // distinct prompts among their last ten, so most of that section of the
    // context was one sentence printed several times.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    fn ask(store: &mut Store, content: &str) {
        store
            .add_prompt(AddPrompt {
                session_id: "s1".to_owned(),
                content: content.to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
    }
    ask(&mut store, "what broke the search?");
    // Spaced out, because an echo within seconds is already refused on the way
    // in — see `one_prompt_recorded_twice_stays_one_prompt`. What accumulates
    // is the same thing asked again minutes later, which is the ordinary shape
    // of "carry on" and of a command run on a timer.
    for _ in 0..4 {
        ask(&mut store, "carry on");
        store
            .connection
            .execute(
                "UPDATE prompts SET created_at = datetime(created_at, '-5 minutes')",
                [],
            )
            .unwrap();
    }
    ask(&mut store, "why is the queue full?");

    let recent = store
        .recent_distinct_prompts(Some("leteo"), Some(10), None)
        .unwrap();
    let asked: Vec<&str> = recent.iter().map(|p| p.content.as_str()).collect();
    assert_eq!(
        asked,
        [
            "why is the queue full?",
            "carry on",
            "what broke the search?"
        ],
        "a repeat should take one place, not four"
    );

    // The one that survives is the most recent, so the timestamps stay in
    // order and "when was this last asked" keeps its answer.
    let repeated = recent
        .iter()
        .find(|p| p.content == "carry on")
        .expect("the repeat is still there once");
    let all_ids: Vec<i64> = store
        .connection
        .prepare("SELECT id FROM prompts WHERE content = 'carry on' ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(all_ids.len(), 4, "nothing was deleted, only folded");
    assert_eq!(repeated.id, *all_ids.last().unwrap());
}

/// Older versions stored what the harness wrote as if somebody had asked it:
/// five of the ten lines of one real opening block. Left out before the page is
/// counted, so it is still filled with prompts somebody typed.
#[test]
fn a_stored_harness_message_is_not_listed_and_does_not_take_a_place() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for n in 0..3 {
        store
            .add_prompt(AddPrompt {
                session_id: "s1".to_owned(),
                content: format!("typed question {n}"),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
    }
    // Inserted directly, as the rows an older version left behind; the hook no
    // longer writes them. They are the newest, so they would fill the page.
    for (n, prefix) in crate::memory::normalize::HARNESS_MESSAGE_PREFIXES
        .iter()
        .cycle()
        .take(9)
        .enumerate()
    {
        store
            .connection
            .execute(
                "INSERT INTO prompts (sync_id, session_id, content, project, created_at)
                 VALUES (?1, 's1', ?2, 'leteo', datetime('now', '+1 minute'))",
                rusqlite::params![format!("harness-{n}"), format!("\n  {prefix} body {n}")],
            )
            .unwrap();
    }
    store
        .connection
        .execute(
            "INSERT INTO prompts (sync_id, session_id, content, project)
             VALUES ('pasted', 's1', '<pasted_content> a log somebody pasted', 'leteo')",
            [],
        )
        .unwrap();

    let listed = store
        .recent_distinct_prompts(Some("leteo"), Some(4), None)
        .unwrap();

    let contents: Vec<&str> = listed.iter().map(|p| p.content.as_str()).collect();
    assert_eq!(listed.len(), 4, "{contents:?}");
    assert!(
        listed.iter().all(|p| !p.content.contains(" body ")),
        "{contents:?}"
    );
    assert!(contents.contains(&"<pasted_content> a log somebody pasted"));

    // The plain listing is for a person reading everything, and stays whole.
    let everything = store.recent_prompts(Some("leteo"), Some(50)).unwrap();
    assert_eq!(everything.len(), 13);
}

/// The hook and the listing have to agree about what may stand in front of a
/// harness prefix. The listing used to skip a fixed ASCII set in SQL while the
/// hook used Rust's `trim_start`, which also skips U+00A0, U+0085, U+2003 and
/// U+3000: a stored `\u{a0}<task-notification>` was a harness message to the
/// hook and was still listed.
#[test]
fn the_listing_and_the_hook_agree_on_whitespace_before_a_harness_prefix() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let prefix = crate::memory::normalize::HARNESS_MESSAGE_PREFIXES[0];
    let leaders = [
        " ", "\t", "\n", "\u{b}", "\u{c}", "\r", "\u{a0}", "\u{85}", "\u{2003}", "\u{3000}",
    ];
    for (n, leader) in leaders.iter().enumerate() {
        store
            .connection
            .execute(
                "INSERT INTO prompts (sync_id, session_id, content, project)
                 VALUES (?1, 's1', ?2, 'leteo')",
                rusqlite::params![format!("lead-{n}"), format!("{leader}{prefix} body {n}")],
            )
            .unwrap();
    }
    let listed: Vec<String> = store
        .recent_distinct_prompts(Some("leteo"), Some(50), None)
        .unwrap()
        .into_iter()
        .map(|prompt| prompt.content)
        .collect();
    for leader in leaders {
        let content = format!("{leader}{prefix} body");
        let by_hook = crate::memory::normalize::is_harness_message(&content);
        let by_listing = !listed
            .iter()
            .any(|listed| listed.starts_with(&format!("{leader}{prefix}")));
        assert_eq!(
            by_hook, by_listing,
            "{leader:?} before {prefix}: the hook says harness={by_hook}, the listing hides it={by_listing}"
        );
    }
}

#[test]
fn a_prompt_with_nothing_in_it_is_refused_like_a_memory_with_nothing_in_it() {
    // The door that refuses an empty memory did not exist for prompts, and a
    // real store held eleven rows recording that somebody had asked something
    // and not what. `mem_save_prompt` accepted an empty string, spaces, and a
    // newline and a tab, reporting success for all four.
    //
    // It costs more than a wasted row now. A prompt is what a memory is linked
    // to when it records the question it answers, so an empty one is a link to
    // nothing — and it takes one of the ten places the opening context keeps
    // for saying what somebody has been asking about.
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let ask = |store: &mut Store, content: &str| {
        store.add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: content.to_owned(),
            project: Some("leteo".to_owned()),
        })
    };
    for blank in ["", "   ", "\n\t ", "\u{a0}"] {
        assert!(
            ask(&mut store, blank).is_err(),
            "an empty prompt was stored: {blank:?}"
        );
    }
    assert!(ask(&mut store, "why is the queue full?").is_ok());

    // A prompt that was *all* private is not empty: it says a question was
    // asked and that its words are not for keeping.
    let redacted = ask(&mut store, "<private>the token is hunter2</private>").unwrap();
    assert_eq!(redacted.content, "[REDACTED]");

    let stored: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM prompts", [], |row| row.get(0))
        .unwrap();
    assert_eq!(stored, 2);
}

/// A prompt arriving over the wire is held to the same rules as a typed one.
///
/// The observation path was fixed for exactly this and its sibling was left
/// behind: this one normalised nothing at all. A replicated prompt kept its
/// `<private>` spans verbatim, ignored the length cap, and stored the project
/// name however it was spelled — so `Leteo` never matched the `leteo` every
/// query narrows by, and the prompt was invisible to the opening context for
/// ever.
///
/// Redaction is the one that matters most. It is the promise that a secret
/// typed into a prompt is not kept, and a promise that only holds on the
/// machine it was typed on is not one.
#[test]
fn a_replicated_prompt_is_redacted_capped_and_filed_like_a_typed_one() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let long = "palabra ".repeat(store.config.max_observation_length);
    let mutation = SyncMutation {
        seq: 4,
        target_key: "cloud".to_owned(),
        entity: "prompt".to_owned(),
        entity_key: "prompt-from-a-peer".to_owned(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "sync_id": "prompt-from-a-peer",
            "session_id": "s1",
            "content": format!("¿por qué falla? <private>ghp_secreto</private> {long}"),
            "project": "LETEO",
            "created_at": "2026-08-05 04:00:00",
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: "2026-08-05 04:00:00".to_owned(),
        acked_at: None,
    };
    store.apply_pulled(&mutation).unwrap();

    let stored = store
        .connection
        .query_row(
            "SELECT content, project FROM prompts WHERE sync_id = 'prompt-from-a-peer'",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .unwrap();
    assert!(
        !stored.0.contains("ghp_secreto"),
        "a secret a peer sent is still a secret: {}",
        &stored.0[..80.min(stored.0.len())]
    );
    assert!(
        stored.0.len() <= store.config.max_observation_length + 32,
        "the length cap is the store's, not the sender's: {} bytes",
        stored.0.len()
    );
    assert_eq!(
        stored.1, "leteo",
        "a project spelled another way is the same project, or it is invisible"
    );

    // And invisible is what it was: the opening context narrows by the
    // normalised name.
    let listed = store
        .recent_distinct_prompts(Some("leteo"), Some(10), None)
        .unwrap();
    assert!(
        listed
            .iter()
            .any(|prompt| prompt.sync_id == "prompt-from-a-peer"),
        "the replicated prompt has to be reachable by its project"
    );
}

/// One question does not spend two of the places a session opens with.
///
/// Deduplicating by the text exactly catches a question retyped and misses the
/// shape its own note named first: a slash command in front of it. `/loop find
/// bugs` and `find bugs` are one request — typed once to start a loop and again
/// by the loop — and on a real store they were the two longest prompts in the
/// section, 444 bytes of 1,278.
#[test]
fn a_question_asked_with_and_without_its_slash_command_is_listed_once() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let ask = |store: &mut Store, content: &str| {
        store
            .add_prompt(AddPrompt {
                session_id: "s1".to_owned(),
                content: content.to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
    };
    ask(&mut store, "busca fallos en el core");
    ask(&mut store, "/loop busca fallos en el core");
    ask(&mut store, "  BUSCA   fallos  en el core  ");
    ask(&mut store, "$task-board busca fallos en el core");
    ask(&mut store, "otra pregunta distinta");

    let listed = store
        .recent_distinct_prompts(Some("leteo"), Some(10), None)
        .unwrap();
    assert_eq!(
        listed.len(),
        2,
        "four ways of asking one thing, plus one other: {:?}",
        listed.iter().map(|p| &p.content).collect::<Vec<_>>()
    );
    assert_eq!(listed[0].content, "otra pregunta distinta");
    assert_eq!(listed[1].content, "$task-board busca fallos en el core");

    // A bare slash command is the whole question, not a prefix on one, so two
    // different commands stay two.
    ask(&mut store, "/doctor");
    ask(&mut store, "/humo");
    let listed = store
        .recent_distinct_prompts(Some("leteo"), Some(10), None)
        .unwrap();
    assert_eq!(listed.len(), 4, "{listed:?}");
}

#[test]
fn a_question_asked_in_another_sitting_is_not_what_a_memory_answers() {
    // The window is the whole of what makes the project fallback safe, and
    // nothing held it. A save that names no session lands in a per-project
    // bucket prompts are never written to, so the only question available is
    // whatever the project was last asked — which is the right answer minutes
    // later and a fabrication a day later. "No question recorded" is the honest
    // state, and reporting the nearest one instead is exactly what this must
    // not do.
    let (_temp, mut store) = store();
    store.create_session("chat", "leteo", "C:/repo").unwrap();
    let asked = store
        .add_prompt(AddPrompt {
            session_id: "chat".to_owned(),
            content: "why does the clock start from the memory".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();

    assert_eq!(
        store.prompt_behind_a_save("manual-save-leteo", "leteo", false),
        Some(asked.sync_id.clone()),
        "a sessionless save takes the project's last question"
    );

    store
        .connection
        .execute(
            "UPDATE prompts SET created_at = datetime('now', ?1) WHERE id = ?2",
            rusqlite::params![
                format!("-{} minutes", PROMPT_ATTRIBUTION_MINUTES + 1),
                asked.id
            ],
        )
        .unwrap();
    assert_eq!(
        store.prompt_behind_a_save("manual-save-leteo", "leteo", false),
        None,
        "a question from another sitting is not what this memory answers"
    );

    // And the session rule has no window at all, which is right: a conversation
    // is one conversation however long it has been open, and the bucket above
    // is not one. The same prompt, now hours old, still answers a save that
    // names the session it was asked in.
    assert_eq!(
        store.prompt_behind_a_save("chat", "leteo", true),
        Some(asked.sync_id),
        "a conversation's own question does not expire with the clock"
    );
}

/// A prompt whose words are distinctive enough to look for in the journal.
fn ask_once(store: &mut Store) -> Prompt {
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "la clave del proxy es swordfish-42".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap()
}

fn journal_payloads_for(store: &Store, sync_id: &str) -> Vec<String> {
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

/// The two marks a deleted prompt must leave, whatever took it away.
///
/// #455: `delete_prompt` wrote a tombstone and the four path-shaped deletes did
/// not, so a prompt deleted with its session or its project came back on the
/// next backfill; and none of the five touched the journal, so the words stayed
/// in `sync_mutations` and were pushed to the cloud if nobody had acknowledged
/// them yet. A prompt is where a pasted secret ends up.
fn assert_deleted_cleanly(store: &Store, prompt: &Prompt, path: &str) {
    let tombstones: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM prompt_deletions WHERE sync_id = ?1",
            [&prompt.sync_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        tombstones, 1,
        "{path} left no tombstone, so a peer's backfill or an older export brings the prompt back"
    );
    let payloads = journal_payloads_for(store, &prompt.sync_id);
    assert!(
        !payloads.is_empty(),
        "{path} left nothing in the journal, so this is watching nothing"
    );
    for payload in &payloads {
        assert!(
            !payload.contains("swordfish-42"),
            "{path} left the prompt's words in the journal: {payload}"
        );
    }
}

#[test]
fn deleting_one_prompt_leaves_a_tombstone_and_no_text_in_the_journal() {
    let (_temp, mut store) = store();
    let asked = ask_once(&mut store);
    assert!(
        journal_payloads_for(&store, &asked.sync_id)
            .iter()
            .any(|payload| payload.contains("swordfish-42"))
    );

    store.delete_prompt(asked.id).unwrap();

    assert_deleted_cleanly(&store, &asked, "delete_prompt");
}

#[test]
fn deleting_a_session_leaves_a_tombstone_and_no_text_in_the_journal() {
    let (_temp, mut store) = store();
    let asked = ask_once(&mut store);

    store.delete_session("s1").unwrap();

    assert_deleted_cleanly(&store, &asked, "delete_session");
}

#[test]
fn deleting_a_session_and_its_contents_leaves_a_tombstone_and_no_text() {
    let (_temp, mut store) = store();
    let asked = ask_once(&mut store);

    store.delete_session_and_contents("s1", true).unwrap();

    assert_deleted_cleanly(&store, &asked, "delete_session_and_contents");
}

#[test]
fn pruning_a_project_leaves_a_tombstone_and_no_text_in_the_journal() {
    let (_temp, mut store) = store();
    let asked = ask_once(&mut store);

    store.prune_project("leteo").unwrap();

    assert_deleted_cleanly(&store, &asked, "prune_project");
}

#[test]
fn deleting_a_project_leaves_a_tombstone_and_no_text_in_the_journal() {
    let (_temp, mut store) = store();
    let asked = ask_once(&mut store);

    store.delete_project("leteo", true).unwrap();

    assert_deleted_cleanly(&store, &asked, "delete_project");
}

/// A peer replaying the prompt it pulled before the delete, older than the
/// tombstone, which is the shape a backfill arrives in.
///
/// One construction, so the three tests below are about what the delete wrote
/// and not about the payload they happen to share.
fn replayed_prompt(asked: &Prompt) -> SyncMutation {
    SyncMutation {
        seq: 7,
        target_key: "cloud".to_owned(),
        entity: "prompt".to_owned(),
        entity_key: asked.sync_id.clone(),
        op: crate::sync::OP_UPSERT.to_owned(),
        payload: serde_json::json!({
            "sync_id": asked.sync_id,
            "session_id": "s1",
            "content": "la clave del proxy es swordfish-42",
            "project": "leteo",
            "created_at": "2026-08-05 04:00:00",
        })
        .to_string(),
        source: "remote".to_owned(),
        project: "leteo".to_owned(),
        occurred_at: "2026-08-05 04:00:00".to_owned(),
        acked_at: None,
    }
}

fn prompt_rows_with_sync_id(store: &Store, sync_id: &str) -> i64 {
    store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM prompts WHERE sync_id = ?1",
            [sync_id],
            |row| row.get(0),
        )
        .unwrap()
}

/// The tombstone is what refuses the peer, and a session delete used to write
/// none for the prompts it took with it.
///
/// The delete here keeps the session row — a soft session delete takes the
/// prompts and leaves it — so the tombstone is the only thing that can refuse
/// the replay and the test is about the tombstone alone.
#[test]
fn an_upsert_of_a_prompt_deleted_with_its_session_is_refused() {
    let (_temp, mut store) = store();
    let asked = ask_once(&mut store);
    store.delete_session_and_contents("s1", false).unwrap();
    assert!(
        store.get_session("s1").is_ok(),
        "the session has to survive for the tombstone to be the only thing refusing the peer"
    );

    store.apply_pulled(&replayed_prompt(&asked)).unwrap();

    assert_eq!(
        prompt_rows_with_sync_id(&store, &asked.sync_id),
        0,
        "the deleted prompt came back from the peer"
    );
}

/// The same refusal where the session row goes too.
///
/// Before #455 wrote the tombstone ahead of the rows, this replay reached the
/// insert with a `session_id` no row held and failed its foreign key. That is
/// not a quiet refusal: `apply_pulled_sync_mutation` returns it, the pull
/// records a failure and backs off, and the next attempt fetches the same page
/// and fails identically, so the sync never recovers — the cost
/// `backfill_project_tx` records for the observation path.
#[test]
fn an_upsert_of_a_prompt_deleted_with_a_hard_session_is_refused() {
    let (_temp, mut store) = store();
    let asked = ask_once(&mut store);
    store.delete_session("s1").unwrap();
    assert!(
        store.get_session("s1").is_err(),
        "the session goes with its prompts, so only the tombstone can refuse the replay"
    );

    let applied = store.apply_pulled(&replayed_prompt(&asked));
    assert!(
        applied.is_ok(),
        "refused, not a pull that never finishes: {applied:?}"
    );
    assert_eq!(
        prompt_rows_with_sync_id(&store, &asked.sync_id),
        0,
        "the deleted prompt came back from the peer"
    );
}

/// And where a hard project delete takes the session with the prompts.
///
/// The project path erases the tombstones of earlier soft deletes before it
/// deletes the live rows, so it is the one place where "the tombstone was
/// written first" has to hold over a sweep rather than over a single prompt.
#[test]
fn an_upsert_of_a_prompt_deleted_with_its_project_is_refused() {
    let (_temp, mut store) = store();
    let asked = ask_once(&mut store);
    store.delete_project("leteo", true).unwrap();
    assert!(
        store.get_session("s1").is_err(),
        "a hard project delete takes the emptied sessions"
    );

    let applied = store.apply_pulled(&replayed_prompt(&asked));
    assert!(
        applied.is_ok(),
        "refused, not a pull that never finishes: {applied:?}"
    );
    assert_eq!(
        prompt_rows_with_sync_id(&store, &asked.sync_id),
        0,
        "the deleted prompt came back from the peer"
    );
}

/// The prompt deletes an origin queues travel before the session's own, but a
/// peer that joined late may never see them, and this path takes the rows
/// itself.
#[test]
fn a_pulled_session_delete_leaves_tombstones_for_the_prompts_it_takes() {
    let (_temp, mut store) = store();
    store
        .apply_pulled(&SyncMutation {
            seq: 1,
            target_key: "cloud".to_owned(),
            entity: "session".to_owned(),
            entity_key: "s1".to_owned(),
            op: crate::sync::OP_UPSERT.to_owned(),
            payload: serde_json::json!({
                "id": "s1", "project": "leteo", "directory": "C:/repo",
                "started_at": "2026-08-05 04:00:00",
            })
            .to_string(),
            source: "remote".to_owned(),
            project: "leteo".to_owned(),
            occurred_at: "2026-08-05 04:00:00".to_owned(),
            acked_at: None,
        })
        .unwrap();
    store
        .apply_pulled(&SyncMutation {
            seq: 2,
            target_key: "cloud".to_owned(),
            entity: "prompt".to_owned(),
            entity_key: "prompt-from-a-peer".to_owned(),
            op: crate::sync::OP_UPSERT.to_owned(),
            payload: serde_json::json!({
                "sync_id": "prompt-from-a-peer", "session_id": "s1",
                "content": "la clave del proxy es swordfish-42",
                "project": "leteo", "created_at": "2026-08-05 04:00:00",
            })
            .to_string(),
            source: "remote".to_owned(),
            project: "leteo".to_owned(),
            occurred_at: "2026-08-05 04:00:00".to_owned(),
            acked_at: None,
        })
        .unwrap();

    store
        .apply_pulled(&SyncMutation {
            seq: 3,
            target_key: "cloud".to_owned(),
            entity: "session".to_owned(),
            entity_key: "s1".to_owned(),
            op: crate::sync::OP_DELETE.to_owned(),
            payload: serde_json::json!({ "id": "s1", "hard_delete": true }).to_string(),
            source: "remote".to_owned(),
            project: "leteo".to_owned(),
            occurred_at: "2026-08-05 05:00:00".to_owned(),
            acked_at: None,
        })
        .unwrap();

    let tombstones: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM prompt_deletions WHERE sync_id = 'prompt-from-a-peer'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        tombstones, 1,
        "the session delete took the prompt without a tombstone, so a backfill brings it back"
    );
}

/// A prompt keeps the question when its project name is past the bound.
///
/// Refusing the prompt would lose the question a person asked; the project is
/// attribution, so it is cut at the published bound instead, and every listing
/// that carries it stops paying for a name nobody can read.
#[test]
fn a_prompt_with_an_oversized_project_keeps_the_question() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let long = "p".repeat(normalize::PROJECT_MAX_BYTES + 500);
    let prompt = store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "what did we decide?".to_owned(),
            project: Some(long),
        })
        .unwrap();
    assert_eq!(prompt.content, "what did we decide?");
    let expected = "p".repeat(normalize::PROJECT_MAX_BYTES);
    assert_eq!(prompt.project, expected);
}

/// The prompts an older build kept from messages the harness wrote.
///
/// Nobody typed them and nothing shows them — the recent listing skips them and
/// 0.5.0 stopped storing new ones — but they stay in the table, in the index and
/// in the journal. The rule that decides which they are is
/// [`crate::memory::normalize::is_harness_message`], which skips leading
/// non-ASCII whitespace that SQLite's `trim` does not, so a store that asked
/// the question in SQL would count a different set from the hook's own rule.
#[test]
fn stored_harness_messages_are_counted_and_removed_as_deletes() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let ask = |store: &mut Store, content: &str| {
        store
            .add_prompt(AddPrompt {
                session_id: "s1".to_owned(),
                content: content.to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap()
    };
    let task = ask(
        &mut store,
        "<task-notification>the harnessonlyneedle finished</task-notification>",
    );
    let cross = ask(
        &mut store,
        "<cross-session-message from=\"other\">hello</cross-session-message>",
    );
    // Inserted directly, as an older build left it: the leading non-breaking
    // space is the row SQL and the hook disagreed on, and `add_prompt` would
    // have trimmed it before storing.
    let spaced = "\u{a0}<agent-message>one more</agent-message>".to_owned();
    store
        .connection
        .execute(
            "INSERT INTO prompts (sync_id, session_id, content, project)
             VALUES ('spaced', 's1', ?1, 'leteo')",
            rusqlite::params![&spaced],
        )
        .unwrap();
    let typed = ask(
        &mut store,
        "please read <task-notification> in the log and tell me what it says",
    );
    let ordinary = ask(&mut store, "what did we decide about the storage engine?");

    let found = store.stored_harness_prompts().unwrap();
    assert_eq!(found.prompts, 3, "the three the rule catches: {found:?}");
    assert_eq!(
        found.bytes,
        (task.content.len() + cross.content.len() + spaced.len()) as i64,
        "the text they hold, in UTF-8 bytes"
    );

    let indexed = |store: &Store, term: &str| -> i64 {
        store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM prompts_fts WHERE prompts_fts MATCH ?1",
                [term],
                |row| row.get(0),
            )
            .unwrap()
    };
    assert_eq!(indexed(&store, "harnessonlyneedle"), 1);

    let removed = store.remove_harness_prompts().unwrap();
    assert_eq!(removed, found, "the repair removes what the check counted");

    assert_eq!(store.stored_harness_prompts().unwrap().prompts, 0);
    let left: Vec<i64> = store
        .connection
        .prepare("SELECT id FROM prompts ORDER BY id")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(
        left,
        vec![typed.id, ordinary.id],
        "a question that quotes the tag is a question somebody typed"
    );
    assert_eq!(
        indexed(&store, "harnessonlyneedle"),
        0,
        "the index entry went with the row"
    );

    // The delete path, not a bare `DELETE`: a peer applies a tombstone and a
    // journal entry, and neither exists for a row removed any other way.
    let tombstones: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM prompt_deletions", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(tombstones, 3);
    let deletes: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations WHERE entity = 'prompt' AND op = 'delete'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        deletes, 3,
        "one delete per row, for a project that replicates"
    );
}

/// Nothing to remove is not an error and not a claim of work.
#[test]
fn a_store_with_no_harness_messages_removes_none() {
    let (_temp, mut store) = store();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_prompt(AddPrompt {
            session_id: "s1".to_owned(),
            content: "what did we decide about the storage engine?".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();

    assert_eq!(store.stored_harness_prompts().unwrap().prompts, 0);
    assert_eq!(
        store.remove_harness_prompts().unwrap(),
        StoredHarnessPrompts::default()
    );
}
