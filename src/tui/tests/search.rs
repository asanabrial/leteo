//! Searching and filtering from the dashboard.

use super::*;

#[test]
fn typing_a_query_searches_as_it_goes_and_keeps_q_as_text() {
    let mut app = test_app();

    assert_eq!(app.handle_key(key(KeyCode::Char('/'))), Action::None);
    assert_eq!(app.page, Page::Dashboard);
    assert_eq!(app.focus, Focus::Query);

    // Every letter applies, the way ticking a project does. One narrowing
    // taking effect at once and the other waiting for Enter was two things
    // doing the same job behaving differently on the same screen.
    //
    // The `q` in "query" must not quit the program, which is why the input
    // takes every key while it has them.
    for character in ['q', 'u', 'e', 'r', 'y'] {
        assert_eq!(
            app.handle_key(key(KeyCode::Char(character))),
            Action::Narrow
        );
    }
    assert_eq!(app.query, "query");
    assert_eq!(app.handle_key(key(KeyCode::Backspace)), Action::Narrow);
    assert_eq!(app.query, "quer");

    // Enter has nothing left to run: it steps out of the input, and so does
    // Esc. Neither undoes the search — it has been in force since the first
    // letter, and dropping it is what Esc does from the list.
    assert_eq!(app.handle_key(key(KeyCode::Enter)), Action::None);
    assert_eq!(app.focus, Focus::List);
    assert_eq!(app.query, "quer", "and what was typed stays applied");
}

#[test]
fn a_search_matches_the_word_that_is_still_being_typed() {
    // Without this every partial word finds nothing, and a search that runs
    // as it is typed spends most of its life saying the store is empty.
    let (_temp, mut store) = store_of(0);
    for title in ["Chose postgres", "Chose sqlite"] {
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: title.to_owned(),
                content: "body".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    let mut app = App::load(&mut store).unwrap();
    app.page = Page::Dashboard;
    app.handle_key(key(KeyCode::Char('/')));

    for (character, expected) in [('p', 1), ('o', 1), ('s', 1), ('t', 1)] {
        let action = app.handle_key(key(KeyCode::Char(character)));
        apply_action(&mut app, &mut store, action);
        assert_eq!(
            app.recent_total, expected,
            "after typing {:?} the list should hold {expected}",
            app.query
        );
    }

    // And the word before the one being typed is a finished word: matching
    // it by prefix too would widen a search that had been narrowed.
    for character in [' ', 's', 'q'] {
        let action = app.handle_key(key(KeyCode::Char(character)));
        apply_action(&mut app, &mut store, action);
    }
    assert_eq!(app.recent_total, 0, "\"post sq\" is in neither of them");
}

#[test]
fn there_is_nothing_to_search_in_an_empty_store() {
    // The empty dashboard is the cat and a sentence, with no panels and no
    // row to type on — so `/` there would put the keys in an input that is
    // not drawn, and the screen would stop responding.
    let mut app = test_app();
    app.stats.total_observations = 0;
    app.recent.clear();
    app.sessions.clear();

    app.handle_key(key(KeyCode::Char('/')));
    assert_eq!(app.focus, Focus::List);
    assert!(
        app.status.as_ref().is_some_and(|status| status.is_error),
        "and it says why rather than doing nothing: {:?}",
        app.status
    );
}

#[test]
fn f_steps_into_the_filter_panel_and_out_again() {
    let mut app = test_app();
    app.page = Page::Dashboard;

    app.handle_key(key(KeyCode::Char('f')));
    assert_eq!(app.focus, Focus::Filters);
    app.handle_key(key(KeyCode::Char('f')));
    assert_eq!(app.focus, Focus::List, "f is a door, not a one-way trip");

    // Esc leaves the mode before it leaves the page: it should undo the
    // smallest thing it can.
    app.handle_key(key(KeyCode::Char('f')));
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.focus, Focus::List);
    assert_eq!(app.page, Page::Dashboard, "Esc should not also leave here");

    // And Tab out of the filter shows the next list rather than staying
    // in a panel somebody has finished with.
    app.handle_key(key(KeyCode::Char('f')));
    app.handle_key(key(KeyCode::Tab));
    assert_eq!(app.focus, Focus::List);
    assert_eq!(app.list, ListKind::Sessions);
}

#[test]
fn space_marks_and_unmarks_projects() {
    let mut app = test_app();
    app.page = Page::Dashboard;
    app.stats.projects = vec!["leteo".to_owned(), "engram".to_owned()];
    app.handle_key(key(KeyCode::Char('f')));

    // Several at once: asking about two projects together is a question
    // somebody has, and the store answers it in one query.
    assert_eq!(app.handle_key(key(KeyCode::Char(' '))), Action::Refresh);
    app.handle_key(key(KeyCode::Char('j')));
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.projects_filter, vec!["leteo", "engram"]);

    // Unticking is how a filter is cleared, rather than a key nobody would
    // guess at.
    app.handle_key(key(KeyCode::Char(' ')));
    assert_eq!(app.projects_filter, vec!["leteo"]);
    app.handle_key(key(KeyCode::Char('k')));
    app.handle_key(key(KeyCode::Char(' ')));
    assert!(
        app.projects_filter.is_empty(),
        "no marks means every project"
    );
}

#[test]
fn deleting_a_memory_removes_it_from_the_open_search_results() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("tui.db"))).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let doomed = store
        .add_observation(crate::memory::model::AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: "Doomed memory".to_owned(),
            content: "searchneedle".to_owned(),
            tool_name: None,
            project: Some("leteo".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap()
        .observation;
    let mut app = App::load(&mut store).unwrap();
    app.page = Page::Dashboard;
    app.query = "searchneedle".to_owned();
    app.refresh(&mut store).unwrap();
    assert_eq!(app.recent.len(), 1, "the search found it");

    let quit = apply_action(
        &mut app,
        &mut store,
        Action::Delete {
            what: Target::Observation(doomed.id),
            hard: false,
        },
    );

    assert!(!quit);
    // The search page used to keep its own copy of the results, which a
    // refresh did not touch — so a deleted memory stayed on screen and
    // opening it failed with "observation not found". There is one list
    // now, and one reload that produces it.
    assert!(
        app.recent.is_empty(),
        "a deleted memory must not stay on screen"
    );
    assert_eq!(app.recent_selected, 0);
    assert!(
        app.status.as_ref().is_some_and(|status| !status.is_error),
        "{:?}",
        app.status
    );
}

#[test]
fn deleting_a_project_takes_its_sessions_memories_and_prompts() {
    let (_temp, mut store) = store_of(3);
    // A second project, to show the delete is aimed rather than general.
    store.create_session("s2", "engram", "C:/other").unwrap();
    store
        .add_observation(crate::memory::model::AddObservation {
            session_id: "s2".to_owned(),
            kind: "decision".to_owned(),
            title: "Elsewhere".to_owned(),
            content: "body".to_owned(),
            tool_name: None,
            project: Some("engram".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap();
    let mut app = App::load(&mut store).unwrap();
    app.page = Page::Dashboard;

    // In the filter panel, `d` is aimed at the project whose box is
    // highlighted, so the key means the same thing wherever it is pressed.
    app.handle_key(key(KeyCode::Char('f')));
    let at = app
        .stats
        .projects
        .iter()
        .position(|project| project == "leteo")
        .expect("the store has it");
    app.project_selected = at;

    let action = app.handle_key(key(KeyCode::Char('D')));
    assert_eq!(
        action,
        Action::Confirm {
            what: Target::Project("leteo".to_owned()),
            hard: true
        }
    );
    apply_action(&mut app, &mut store, action);
    let pending = app.pending.clone().expect("a confirmation is up");
    assert!(pending.heading.contains("Delete project leteo"));
    assert!(
        pending.detail.iter().any(|line| line == "3 memory(s)"),
        "{:?}",
        pending.detail
    );
    assert!(pending.detail.iter().any(|line| line == "1 session(s)"));

    let confirmed = app.handle_key(key(KeyCode::Char('y')));
    apply_action(&mut app, &mut store, confirmed);
    assert_eq!(
        app.stats.projects,
        vec!["engram".to_owned()],
        "the project went, and the other one did not"
    );
    assert_eq!(app.recent.len(), 1);
    assert_eq!(app.recent[0].title, "Elsewhere");
}

/// A paste is one thing somebody copied, and none of it is a command.
///
/// A terminal that does not support bracketed paste delivers a paste as the
/// keystrokes it was copied from, which is how a bug report pasted into the
/// dashboard deleted the memory under the cursor: the first newline was Enter,
/// which steps out of the query line, then `d` raised the delete window and `y`
/// answered it.
#[test]
fn a_pasted_question_is_text_and_never_a_command() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    assert_eq!(app.focus, Focus::List);

    let burst = [
        Event::Key(key(KeyCode::Char('m'))),
        Event::Key(key(KeyCode::Char('e'))),
        Event::Key(key(KeyCode::Char('m'))),
        Event::Key(key(KeyCode::Enter)),
        Event::Key(key(KeyCode::Char('d'))),
        Event::Key(key(KeyCode::Char('y'))),
    ];
    let delivered = delivery(burst[0].clone(), burst[1..].to_vec(), Focus::List);
    assert!(
        matches!(delivered, Delivery::Paste(_)),
        "the burst is one paste"
    );
    assert!(!deliver(&mut app, &mut store, delivered));

    assert_eq!(
        store.count_observations(None).unwrap(),
        1,
        "the memory under the cursor is still there"
    );
    assert_eq!(app.query, "mem dy");
    assert_eq!(
        app.focus,
        Focus::Query,
        "the words went into the query line"
    );
    assert!(
        app.pending.is_none(),
        "nothing in a paste raises a confirmation"
    );
}

/// One key with nothing behind it is still a key, or the dashboard would have
/// no commands left.
#[test]
fn a_lone_key_is_still_a_command() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();

    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(Event::Key(key(KeyCode::Char('d'))), Vec::new(), Focus::List)
    ));
    let pending = app
        .pending
        .as_ref()
        .expect("the delete went up for agreement");
    assert_eq!(
        pending.action,
        Action::Delete {
            what: Target::Observation(1),
            hard: false
        }
    );
    assert!(app.query.is_empty());
}

/// A press with its own release behind it, a held key's repeat, or a control
/// chord beside a character, is still the key it is: none of them is text a
/// paste would have carried.
#[test]
fn a_release_or_repeat_does_not_turn_a_press_into_text() {
    let press = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::NONE);
    let release = KeyEvent::new_with_kind(
        KeyCode::Char('d'),
        KeyModifiers::NONE,
        KeyEventKind::Release,
    );
    let repeat =
        KeyEvent::new_with_kind(KeyCode::Char('d'), KeyModifiers::NONE, KeyEventKind::Repeat);
    let chord = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);

    assert_eq!(
        delivery(Event::Key(press), vec![Event::Key(release)], Focus::List),
        Delivery::Keys(vec![press])
    );
    assert_eq!(
        delivery(Event::Key(press), vec![Event::Key(repeat)], Focus::List),
        Delivery::Keys(vec![press, repeat])
    );
    assert_eq!(
        delivery(Event::Key(chord), vec![Event::Key(press)], Focus::List),
        Delivery::Keys(vec![chord, press])
    );
}

/// A burst with no text in it is every key it holds: a held arrow moves by as
/// many steps as the terminal sent, rather than losing all but the first.
#[test]
fn a_burst_of_arrows_moves_by_every_key_in_it() {
    let (_temp, mut store) = store_of(4);
    let mut app = App::load(&mut store).unwrap();
    app.navigate(Page::Dashboard);
    assert_eq!(app.recent_selected, 0);

    let down = Event::Key(key(KeyCode::Down));
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(down.clone(), vec![down], Focus::List)
    ));
    assert_eq!(app.recent_selected, 2);
}

/// The bracketed form is what a terminal that supports the mode sends: one
/// event carrying the newlines, which fold rather than switching focus.
#[test]
fn a_bracketed_paste_keeps_the_words_and_folds_the_newlines() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();

    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(
            Event::Paste("first line\r\nsecond line".to_owned()),
            Vec::new(),
            Focus::List
        )
    ));
    assert_eq!(app.query, "first line second line");
    assert_eq!(app.focus, Focus::Query);
    assert!(app.pending.is_none());
}

/// The confirmation is not merely spared the paste: a `y` that arrives with the
/// `d` that would raise it is text, because the delivery is one paste and never
/// a list of keys.
#[test]
fn a_confirming_key_in_the_same_burst_as_the_delete_raises_nothing() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();

    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(
            Event::Key(key(KeyCode::Char('d'))),
            vec![Event::Key(key(KeyCode::Char('y')))],
            Focus::List
        )
    ));
    assert_eq!(app.query, "dy");
    assert!(
        app.pending.is_none(),
        "the delete never went up for agreement"
    );
    assert_eq!(app.focus, Focus::Query);
}

/// A run of letters while the query line has the keys is somebody typing.
///
/// The loop draws, reads one event, then drains what queued while the last
/// action ran, and every letter re-reads three lists. Two keystrokes landing in
/// one delivery is the normal state of a slow query, and reading them as a
/// paste put a space between them: `he` and then `llo` searched for `he llo`
/// (#529).
#[test]
fn a_burst_of_letters_while_typing_searches_for_the_word_that_was_typed() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('h')));
    app.handle_key(key(KeyCode::Char('e')));

    let burst = [
        Event::Key(key(KeyCode::Char('l'))),
        Event::Key(key(KeyCode::Char('l'))),
        Event::Key(key(KeyCode::Char('o'))),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query)
    ));
    assert_eq!(app.query, "hello");
}

/// A space somebody typed is part of the query, at either end.
///
/// The paste path folded the text to a line and trimmed it, so a space that was
/// a keystroke went missing and the word it separated ran into the next one.
/// Both paths a burst can take are held here: the one where its presses are
/// keys, and the one where a key ends the run and its characters are carried as
/// text.
#[test]
fn a_typed_space_at_either_end_survives_a_burst() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));

    let trailing = [
        Event::Key(key(KeyCode::Char('a'))),
        Event::Key(key(KeyCode::Char(' '))),
    ];
    deliver(
        &mut app,
        &mut store,
        delivery(trailing[0].clone(), trailing[1..].to_vec(), Focus::Query),
    );
    assert_eq!(app.query, "a ");

    app.handle_key(key(KeyCode::Backspace));
    app.handle_key(key(KeyCode::Backspace));
    let leading = [
        Event::Key(key(KeyCode::Char(' '))),
        Event::Key(key(KeyCode::Char('b'))),
    ];
    deliver(
        &mut app,
        &mut store,
        delivery(leading[0].clone(), leading[1..].to_vec(), Focus::Query),
    );
    assert_eq!(app.query, " b");

    // The Esc ends the run, so this burst is text on its way through — and its
    // spaces are still the spaces somebody pressed.
    app.handle_key(key(KeyCode::Backspace));
    app.handle_key(key(KeyCode::Backspace));
    let spaced = [
        Event::Key(key(KeyCode::Char(' '))),
        Event::Key(key(KeyCode::Char('c'))),
        Event::Key(key(KeyCode::Char(' '))),
        Event::Key(key(KeyCode::Esc)),
    ];
    deliver(
        &mut app,
        &mut store,
        delivery(spaced[0].clone(), spaced[1..].to_vec(), Focus::Query),
    );
    assert_eq!(app.query, " c ");
    assert_eq!(app.focus, Focus::List);
}

/// A Backspace inside a burst deletes the letter before it, in its turn.
///
/// `ab<Backspace>c` in one delivery reached the query as `abc`: the burst was a
/// paste, the paste kept only characters, and the key somebody pressed to
/// correct themselves did nothing.
#[test]
fn a_backspace_inside_a_burst_deletes_the_letter_before_it() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));

    let burst = [
        Event::Key(key(KeyCode::Char('a'))),
        Event::Key(key(KeyCode::Char('b'))),
        Event::Key(key(KeyCode::Backspace)),
        Event::Key(key(KeyCode::Char('c'))),
    ];
    deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query),
    );
    assert_eq!(app.query, "ac");
}

/// Esc beside the letters it arrived with still leaves the line.
#[test]
fn an_escape_beside_typed_letters_still_leaves_the_line() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('a')));
    app.handle_key(key(KeyCode::Char('b')));

    let burst = [
        Event::Key(key(KeyCode::Char('x'))),
        Event::Key(key(KeyCode::Char('y'))),
        Event::Key(key(KeyCode::Esc)),
    ];
    deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query),
    );
    assert_eq!(app.query, "abxy");
    assert_eq!(app.focus, Focus::List, "the Esc was not dropped");
}

/// And a control chord beside them still does what it does.
#[test]
fn a_control_chord_beside_typed_letters_still_clears_the_query() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('a')));
    app.handle_key(key(KeyCode::Char('b')));

    let burst = [
        Event::Key(key(KeyCode::Char('c'))),
        Event::Key(key(KeyCode::Char('d'))),
        Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
    ];
    deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query),
    );
    assert_eq!(app.query, "", "the chord cleared what the burst typed");
}

/// Enter in a typed burst leaves the line, and the letters before it are typed.
///
/// Enter used to make the whole delivery a paste, so `hel` followed by the
/// queued `l`, `o` and Enter searched for `hel lo` and never left the line.
/// One press at a time is what the keys have to match (##529).
#[test]
fn letters_queued_with_enter_are_typed_and_enter_leaves_the_line() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('h')));
    app.handle_key(key(KeyCode::Char('e')));
    app.handle_key(key(KeyCode::Char('l')));

    let burst = [
        Event::Key(key(KeyCode::Char('l'))),
        Event::Key(key(KeyCode::Char('o'))),
        Event::Key(key(KeyCode::Enter)),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query)
    ));
    assert_eq!(app.query, "hello", "the queued letters were typed");
    assert_eq!(
        app.focus,
        Focus::List,
        "Enter left the line as it does alone"
    );
}

/// A block queued into the open query line does not run its words.
///
/// What follows a key that ended the run is the rest of the text somebody
/// typed or pasted, never a dashboard command: a bug report pasted into the
/// input carries `d` and `y`, and they must find the query rather than the
/// memory under the cursor.
#[test]
fn a_block_queued_in_the_open_query_line_does_not_run_its_words() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));

    let block = [
        Event::Key(key(KeyCode::Char('m'))),
        Event::Key(key(KeyCode::Char('e'))),
        Event::Key(key(KeyCode::Char('m'))),
        Event::Key(key(KeyCode::Enter)),
        Event::Key(key(KeyCode::Char('d'))),
        Event::Key(key(KeyCode::Char('y'))),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(block[0].clone(), block[1..].to_vec(), Focus::Query)
    ));
    assert_eq!(store.count_observations(None).unwrap(), 1);
    assert!(app.pending.is_none(), "no delete window was raised");
    assert_eq!(
        app.query, "mem dy",
        "the letters behind Enter are text, joined across the break"
    );
}

/// A key that is not a character still acts inside a pasted block.
///
/// The paste path kept only characters, so an Esc that queued up behind the
/// text was dropped and the line stayed open after the paste went in.
#[test]
fn an_escape_inside_a_pasted_block_still_leaves_the_line() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();

    let burst = [
        Event::Key(key(KeyCode::Char('a'))),
        Event::Key(key(KeyCode::Enter)),
        Event::Key(key(KeyCode::Esc)),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::List)
    ));
    assert_eq!(app.query, "a");
    assert_eq!(app.focus, Focus::List, "the Esc was applied after the text");
}

/// A key with nothing queued beside it is just that key.
///
/// The line-break rule is about a burst. Reading a lone Enter or Tab as pasted
/// whitespace swallowed both of them: Enter stopped opening the memory under
/// the cursor and Tab stopped moving between the lists (#529).
#[test]
fn a_lone_enter_or_tab_is_still_its_key() {
    let (_temp, mut store) = store_of(2);
    let mut app = App::load(&mut store).unwrap();
    app.navigate(Page::Dashboard);

    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(Event::Key(key(KeyCode::Enter)), Vec::new(), Focus::List)
    ));
    assert_eq!(
        app.page,
        Page::Detail,
        "Enter opened the memory under the cursor"
    );

    let mut app = test_app();
    let before = app.list;
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(Event::Key(key(KeyCode::Tab)), Vec::new(), Focus::List)
    ));
    assert_ne!(app.list, before, "Tab moved to the next list");
}

/// A burst that starts by leaving the line does not go on to run commands.
///
/// With the query line focused, `Esc`, `d` and `y` queued together used to be
/// read as typing: Esc left the line, `d` raised the delete window and `y`
/// answered it inside the same delivery, so a memory went without the window
/// ever being drawn (#529). Esc ends the run, and the letters behind it are
/// text.
#[test]
fn an_escape_that_leads_a_burst_does_not_delete_the_memory() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('a')));

    let burst = [
        Event::Key(key(KeyCode::Esc)),
        Event::Key(key(KeyCode::Char('d'))),
        Event::Key(key(KeyCode::Char('y'))),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query)
    ));
    assert_eq!(
        store.count_observations(None).unwrap(),
        1,
        "the memory under the cursor is still there"
    );
    assert!(app.pending.is_none(), "no delete window was raised");
    assert_eq!(
        app.query, "ady",
        "the letters continue the line Esc left, as typed"
    );
    assert_eq!(
        app.focus,
        Focus::List,
        "and the Esc that left the line stands"
    );
}

/// A held character inside a pasted block is that character, not a command.
///
/// A repeat is left out of the count that decides a burst, which is right, but
/// it then reached `handle_key`: a held `d` queued beside pasted text raised
/// the delete window and the `y` behind it answered, so the text arrived after
/// a memory had gone (#529).
#[test]
fn a_repeated_character_inside_a_pasted_block_stays_text() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();

    let burst = [
        Event::Key(KeyEvent::new_with_kind(
            KeyCode::Char('d'),
            KeyModifiers::NONE,
            KeyEventKind::Repeat,
        )),
        Event::Key(key(KeyCode::Enter)),
        Event::Key(key(KeyCode::Char('y'))),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::List)
    ));
    assert!(app.pending.is_none(), "the held d raised no window");
    assert_eq!(app.query, "d y");
    assert_eq!(store.count_observations(None).unwrap(), 1);
}

/// A single-line burst on the list is typed without a joining space, and that
/// is the trade this fix accepts.
///
/// Nothing separates a short single-line block from a person typing it, and the
/// keys win: `bar` pasted after `foo` gives `foobar` where the paste path gave
/// `foo bar`. A block is what a paste is made of, and it still carries the line
/// break that marks it.
#[test]
fn an_unbracketed_single_line_paste_is_typed_without_a_joining_space() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('f')));
    app.handle_key(key(KeyCode::Char('o')));
    app.handle_key(key(KeyCode::Char('o')));
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.query, "foo");

    let block = [
        Event::Key(key(KeyCode::Char('b'))),
        Event::Key(key(KeyCode::Char('a'))),
        Event::Key(key(KeyCode::Char('r'))),
    ];
    deliver(
        &mut app,
        &mut store,
        delivery(block[0].clone(), block[1..].to_vec(), Focus::List),
    );
    assert_eq!(app.query, "foobar");
}

/// An editing key and a chord inside a pasted block act, in their turn.
///
/// The paste path used to keep only characters, so a Backspace queued behind a
/// block did nothing and a Ctrl-U beside it left the query as it was.
#[test]
fn a_backspace_and_a_chord_inside_a_pasted_block_act() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();

    let edited = [
        Event::Key(key(KeyCode::Char('a'))),
        Event::Key(key(KeyCode::Char('b'))),
        Event::Key(key(KeyCode::Enter)),
        Event::Key(key(KeyCode::Char('c'))),
        Event::Key(key(KeyCode::Backspace)),
    ];
    deliver(
        &mut app,
        &mut store,
        delivery(edited[0].clone(), edited[1..].to_vec(), Focus::List),
    );
    assert_eq!(app.query, "ab ", "the Backspace popped the c it followed");

    let cleared = [
        Event::Key(key(KeyCode::Char('x'))),
        Event::Key(key(KeyCode::Enter)),
        Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
    ];
    deliver(
        &mut app,
        &mut store,
        delivery(cleared[0].clone(), cleared[1..].to_vec(), Focus::List),
    );
    assert_eq!(app.query, "", "the chord cleared it");
}

/// A key that is not a character still acts after the line has been left.
///
/// The presses behind a key that ended the run are text, but a key is a key: an
/// arrow that queued behind Esc still moves the cursor, and a chord still runs,
/// where the first shape of this rule swallowed everything that was not a
/// character (#529).
#[test]
fn an_arrow_behind_an_escape_still_moves_the_list() {
    let (_temp, mut store) = store_of(4);
    let mut app = App::load(&mut store).unwrap();
    app.navigate(Page::Dashboard);
    app.handle_key(key(KeyCode::Char('/')));
    assert_eq!(app.focus, Focus::Query);
    assert_eq!(app.recent_selected, 0);

    let burst = [
        Event::Key(key(KeyCode::Esc)),
        Event::Key(key(KeyCode::Down)),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query)
    ));
    assert_eq!(app.focus, Focus::List);
    assert_eq!(app.recent_selected, 1, "the arrow moved the list");
}

/// A key that fell through after the line was left keeps the text as text.
///
/// The arrow behind Esc acts, and the letters behind the arrow are still the
/// rest of what somebody typed: the first shape of this rule reset the
/// run-ending state on the acting key, so `Esc, Down, d, y` put `d` and `y`
/// back in the dashboard's hands and deleted the memory under the cursor.
#[test]
fn letters_after_a_key_behind_an_escape_are_still_text() {
    let (_temp, mut store) = store_of(4);
    let mut app = App::load(&mut store).unwrap();
    app.navigate(Page::Dashboard);
    app.handle_key(key(KeyCode::Char('/')));

    let burst = [
        Event::Key(key(KeyCode::Esc)),
        Event::Key(key(KeyCode::Down)),
        Event::Key(key(KeyCode::Char('d'))),
        Event::Key(key(KeyCode::Char('y'))),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query)
    ));
    assert!(app.pending.is_none(), "no delete window was raised");
    assert_eq!(store.count_observations(None).unwrap(), 4);
    assert_eq!(app.query, "dy", "the letters are the rest of the text");
    assert_eq!(
        app.focus,
        Focus::List,
        "and the Esc that left the line stands"
    );
}

/// Spaces typed behind an Esc are part of the line, not padding.
///
/// Text behind Enter is a block and is joined and trimmed like one; text behind
/// Esc continues the line that Esc left, so a space somebody pressed at either
/// end of it is theirs.
#[test]
fn spaces_typed_behind_an_escape_survive() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));

    let burst = [
        Event::Key(key(KeyCode::Esc)),
        Event::Key(key(KeyCode::Char(' '))),
        Event::Key(key(KeyCode::Char('b'))),
        Event::Key(key(KeyCode::Char(' '))),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query)
    ));
    assert_eq!(app.query, " b ");
}

/// A line break queued behind an Esc joins the words it separated.
///
/// Text behind an Esc continues the line, and the query is one line: an Enter
/// that queued up in the middle of it used to be appended as a newline, which
/// nobody could type one key at a time (#529).
#[test]
fn a_line_break_queued_behind_an_escape_joins_the_words() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));

    let burst = [
        Event::Key(key(KeyCode::Esc)),
        Event::Key(key(KeyCode::Char('a'))),
        Event::Key(key(KeyCode::Enter)),
        Event::Key(key(KeyCode::Char('b'))),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query)
    ));
    assert_eq!(app.query, "a b");
    assert!(!app.query.contains('\n'), "the query stays one line");
}

/// A Tab inside a typed burst separates words rather than disappearing.
#[test]
fn a_tab_in_a_typed_burst_separates_words() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));

    let burst = [
        Event::Key(key(KeyCode::Char('a'))),
        Event::Key(key(KeyCode::Tab)),
        Event::Key(key(KeyCode::Char('b'))),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query)
    ));
    assert_eq!(app.query, "a b");
}

/// A Tab is text wherever it is pressed while the query line has the keys: a
/// lone one separates the words around it exactly as a burst's does, and where
/// the delivery boundary falls is not part of the rule.
#[test]
fn a_tab_alone_is_the_same_word_boundary_as_one_in_a_burst() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));

    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(Event::Key(key(KeyCode::Tab)), Vec::new(), Focus::Query)
    ));
    assert_eq!(app.query, " ", "a lone Tab separates the words around it");

    let (mut one_at_a_time, mut one_delivery) = (test_app(), test_app());
    for app in [&mut one_at_a_time, &mut one_delivery] {
        app.handle_key(key(KeyCode::Char('/')));
        app.handle_key(key(KeyCode::Char('a')));
    }
    for event in [
        Event::Key(key(KeyCode::Backspace)),
        Event::Key(key(KeyCode::Tab)),
    ] {
        deliver(
            &mut one_at_a_time,
            &mut store,
            delivery(event, Vec::new(), Focus::Query),
        );
    }
    assert!(!deliver(
        &mut one_delivery,
        &mut store,
        delivery(
            Event::Key(key(KeyCode::Backspace)),
            vec![Event::Key(key(KeyCode::Tab))],
            Focus::Query
        )
    ));
    assert_eq!(
        one_delivery.query, one_at_a_time.query,
        "the delivery boundary is not part of the rule"
    );
    assert_eq!(one_delivery.query, " ");
}

/// An Enter or a Tab behind the key that left the line is text, not the key it
/// would be on its own: a blank line a copy carries joins the words beside it
/// instead of opening the memory under the cursor.
#[test]
fn an_enter_behind_the_key_that_left_the_line_is_text() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('a')));
    app.handle_key(key(KeyCode::Char('b')));

    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(
            Event::Key(key(KeyCode::Esc)),
            vec![Event::Key(key(KeyCode::Enter))],
            Focus::Query
        )
    ));
    assert_eq!(
        app.query, "ab ",
        "the Enter behind the Esc is the space the break would have been"
    );
    assert_eq!(app.page, Page::Dashboard, "no memory was opened");

    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('a')));

    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(
            Event::Key(key(KeyCode::Enter)),
            vec![Event::Key(key(KeyCode::Enter))],
            Focus::Query
        )
    ));
    assert_eq!(
        app.query, "a",
        "and a blank line between two blocks adds no word: the block behind the\n\
         Enter is empty"
    );
    assert_eq!(app.page, Page::Dashboard, "no memory was opened");
}

/// A Tab behind the key that left the line is text, and does not act.
///
/// The arm `deliver_keys` has names two keys, and every test that drove it
/// delivered Enter. Two lists, because a Tab that acted would move to the next
/// one and on a single list it would have nowhere to go (#694, #702).
#[test]
fn a_tab_behind_the_key_that_left_the_line_is_text() {
    let (_temp, mut store) = store_of(2);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('a')));
    let list = app.list;

    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(
            Event::Key(key(KeyCode::Enter)),
            vec![Event::Key(key(KeyCode::Tab))],
            Focus::Query
        )
    ));
    assert_eq!(
        app.query, "a",
        "a Tab behind the Enter is the blank line after it, and adds no word"
    );
    assert_eq!(app.list, list, "and it did not move the list");
    assert_eq!(app.page, Page::Dashboard, "no memory was opened");

    let (_temp, mut store) = store_of(2);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('a')));
    app.handle_key(key(KeyCode::Char('b')));
    let list = app.list;

    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(
            Event::Key(key(KeyCode::Esc)),
            vec![Event::Key(key(KeyCode::Tab))],
            Focus::Query
        )
    ));
    assert_eq!(
        app.query, "ab ",
        "the Tab behind the Esc is the space the break would have been"
    );
    assert_eq!(app.list, list, "and it did not move the list either");
}

/// Copied text and pressed characters keep the order they arrived in.
#[test]
fn a_bracketed_paste_and_the_keys_beside_it_keep_their_order() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();

    let burst = [
        Event::Paste("a\nb".to_owned()),
        Event::Key(key(KeyCode::Char('c'))),
        Event::Key(key(KeyCode::Enter)),
        Event::Key(key(KeyCode::Char('d'))),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::List)
    ));
    assert_eq!(app.query, "a b c d");
}

/// The order is the arrival order on either side of a paste, and a key that
/// carries no text still does its own work beside one.
#[test]
fn keys_arriving_before_a_paste_keep_their_order_and_still_act() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();

    let burst = [
        Event::Key(key(KeyCode::Char('x'))),
        Event::Key(key(KeyCode::Tab)),
        Event::Paste("a\nb".to_owned()),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::List)
    ));
    assert_eq!(
        app.query, "x a b",
        "what arrived before the paste is before it, and the Tab beside it is\n\
         still a word boundary"
    );

    // A key that arrived before the copy works on what was there before it, not
    // on what the copy brings: a Backspace ahead of a paste deletes the letter
    // that was already typed.
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('a')));

    let burst = [
        Event::Key(key(KeyCode::Backspace)),
        Event::Paste("bc".to_owned()),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query)
    ));
    assert_eq!(
        app.query, "bc",
        "the Backspace deleted what was typed, and the copy landed after it"
    );

    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('a')));

    let burst = [
        Event::Paste("bc".to_owned()),
        Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)),
    ];
    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(burst[0].clone(), burst[1..].to_vec(), Focus::Query)
    ));
    assert_eq!(
        app.query, "",
        "a Ctrl chord beside a paste still acts, after the text lands"
    );
}

/// A tab is a word boundary in pasted text, the same as a line break.
#[test]
fn a_pasted_tab_separates_words_instead_of_disappearing() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();

    deliver(
        &mut app,
        &mut store,
        delivery(
            Event::Paste("first\tsecond".to_owned()),
            Vec::new(),
            Focus::List,
        ),
    );
    assert_eq!(app.query, "first second");
}

/// A paste joins what is already typed, trims its ends, and types nothing when
/// there is nothing but whitespace in it.
#[test]
fn a_paste_joins_one_line_to_what_was_already_typed() {
    let mut app = test_app();
    app.handle_key(key(KeyCode::Char('/')));
    app.handle_key(key(KeyCode::Char('f')));
    app.handle_key(key(KeyCode::Char('i')));

    assert_eq!(app.paste(" \r\n x\r\n "), Action::Narrow);
    assert_eq!(app.query, "fi x");
    assert_eq!(app.paste(" \r\n\t "), Action::None, "nothing to type");
    assert_eq!(app.query, "fi x");
}

/// The setup flow and the detail pages have no query row, so a paste there has
/// nowhere to go and changes nothing.
#[test]
fn a_paste_on_a_page_without_a_query_line_is_dropped() {
    let (_temp, mut store) = store_of(1);
    let mut app = test_app();
    app.navigate(Page::Help);

    assert!(!deliver(
        &mut app,
        &mut store,
        delivery(
            Event::Paste("deleted by accident".to_owned()),
            Vec::new(),
            Focus::List
        )
    ));
    assert!(app.query.is_empty());
    assert_eq!(app.page, Page::Help, "the paste did not move the screen");
}
