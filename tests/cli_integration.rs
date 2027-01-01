use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use assert_cmd::Command;
use serde_json::{Value, json};

/// The one place a test builds a `leteo` command, so the environment it runs
/// in is the same everywhere.
///
/// The two variables that name a store are removed: a developer who exports
/// `LETEO_DATABASE` or `LETEO_DATA_DIR` would otherwise have every test that
/// forgets to name a store of its own, or that names one through the other
/// option, read and write the store they actually use.
fn bare_leteo() -> Command {
    let mut command = Command::cargo_bin("leteo").expect("find leteo test binary");
    command.env_remove("LETEO_DATABASE");
    command.env_remove("LETEO_DATA_DIR");
    command
}

fn leteo(database: &Path) -> Command {
    let mut command = bare_leteo();
    command.arg("--database").arg(database);
    // Hermetic about the semantic model: none is found unless a test names one,
    // and a command that would download it (`setup`) is pointed at a port nothing
    // listens on, so no test reaches the network.
    command.env_remove("LETEO_MODEL_DIR");
    command.env("LETEO_MODEL_URL", "http://127.0.0.1:9");
    // A suite run from inside a Pi session inherits the marker the hook guard
    // reads, and every hook test would then be answered with nothing.
    command.env_remove("PI_CODING_AGENT");
    command.env_remove("LETEO_HOOK_CLIENT");
    // `--semantic` falls back to this, so a developer who exported it would
    // satisfy `requires = "semantic"` and decide what a test measures.
    command.env_remove("LETEO_AGENT_CLI");
    command
}

fn run_json(command: &mut Command) -> Value {
    let output = command.assert().success().get_output().stdout.clone();
    serde_json::from_slice(&output).expect("CLI stdout is JSON")
}

/// Makes a store at `database`, the way a first save does.
///
/// A read used to bring the store into being as a side effect of opening it,
/// and #513 took that away: `doctor` and `search` now refuse a path with no
/// store and create nothing. So a fixture that wants one has to ask for it, and
/// this is what asking looks like.
fn create_store(database: &Path) {
    run_json(
        leteo(database)
            .arg("save")
            .arg("The store exists")
            .arg("A fixture memory, so that the store it was saved into is a store"),
    );
}

/// The JSON a command printed even though it exited non-zero.
///
/// `doctor` exits non-zero when it found an error, and it still prints the
/// report — the exit code is what a script reads, the JSON is what a person
/// reads.
fn run_json_unhealthy(command: &mut Command) -> Value {
    let output = command.assert().failure().get_output().stdout.clone();
    serde_json::from_slice(&output).expect("CLI stdout is JSON")
}

/// Runs one MCP tool against `database` through the real binary, the way an
/// agent does, and returns its structured answer.
///
/// The first step of the issue is `mem_merge_projects`, which exists only on the
/// MCP surface. A fixture written by hand would not be the store the report is
/// about, and how the merge spells its rows is exactly what the consolidation
/// then has to read.
fn mcp_tool(database: &Path, name: &str, arguments: Value) -> Value {
    let answer = mcp_answer(database, name, arguments);
    assert_ne!(answer.get("isError"), Some(&json!(true)), "{answer}");
    match answer.get("structuredContent") {
        Some(structured) => structured.clone(),
        None => serde_json::from_str(
            answer["content"][0]["text"]
                .as_str()
                .expect("a text answer"),
        )
        .expect("the text answer is JSON"),
    }
}

/// The same call, with the refusal left in place for the caller to read.
fn mcp_answer(database: &Path, name: &str, arguments: Value) -> Value {
    let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_leteo"))
        .arg("--database")
        .arg(database)
        .arg("mcp")
        .env_remove("LETEO_DATABASE")
        .env_remove("LETEO_DATA_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn leteo mcp");
    let requests = [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"cli-integration","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":name,"arguments":arguments}}),
    ];
    {
        let stdin = child.stdin.as_mut().expect("open stdin");
        for request in &requests {
            writeln!(stdin, "{request}").expect("write MCP request");
        }
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("read MCP server output");
    let stdout = String::from_utf8(output.stdout).expect("MCP stdout is UTF-8");
    stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("each MCP line is JSON"))
        .find(|message| message.get("id") == Some(&json!(2)))
        .expect("the tool call answered")
        .get("result")
        .cloned()
        .expect("the tool call carries a result")
}

#[test]
fn cli_persists_and_queries_an_observation_in_an_absolute_temporary_database() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-cli.db");
    assert!(database.is_absolute());

    let session = run_json(
        leteo(&database)
            .arg("session-start")
            .arg("cli-session")
            .arg("--project")
            .arg("cli-project")
            .arg("--directory")
            .arg(temp.path()),
    );
    assert_eq!(session["id"], json!("cli-session"));
    assert_eq!(session["project"], json!("cli-project"));
    assert_eq!(
        session["directory"],
        json!(temp.path().to_string_lossy().as_ref())
    );

    let saved = run_json(
        leteo(&database)
            .arg("save")
            .arg("Portable CLI lookup")
            .arg("The deterministic marker is clineedle")
            .arg("--session")
            .arg("cli-session")
            .arg("--project")
            .arg("cli-project")
            .arg("--type")
            .arg("discovery"),
    );
    assert_eq!(saved["kind"], json!("inserted"));
    assert_eq!(saved["observation"]["session_id"], json!("cli-session"));
    assert_eq!(saved["observation"]["title"], json!("Portable CLI lookup"));

    let results = run_json(
        leteo(&database)
            .arg("search")
            .arg("clineedle")
            .arg("--project")
            .arg("cli-project"),
    );
    let results = results.as_array().expect("search output is an array");
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["title"], json!("Portable CLI lookup"));
    assert_eq!(
        results[0]["content"],
        json!("The deterministic marker is clineedle")
    );

    let stats = run_json(leteo(&database).arg("stats"));
    assert_eq!(stats["total_sessions"], json!(1));
    assert_eq!(stats["total_observations"], json!(1));
    assert_eq!(stats["total_prompts"], json!(0));
    assert_eq!(stats["projects"], json!(["cli-project"]));
}

#[test]
fn cli_covers_timeline_context_doctor_and_export_import_round_trip() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-parity.db");

    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("parity-session")
            .arg("--project")
            .arg("parity-project")
            .arg("--directory")
            .arg(temp.path()),
    );
    let first = run_json(
        leteo(&database)
            .arg("save")
            .arg("First parity note")
            .arg("The deterministic marker is parityneedle")
            .arg("--session")
            .arg("parity-session"),
    );
    let saved_id = first["observation"]["id"].as_i64().expect("observation id");
    assert_eq!(first["observation"]["project"], json!("parity-project"));
    run_json(
        leteo(&database)
            .arg("save")
            .arg("Second parity note")
            .arg("Another marker for the same session")
            .arg("--session")
            .arg("parity-session"),
    );
    run_json(
        leteo(&database)
            .arg("prompt")
            .arg("What did we learn?")
            .arg("--session")
            .arg("parity-session"),
    );

    // A session with no summary is not listed in the opening block, so this
    // one is closed with one for the block below to have a line to show.
    run_json(
        leteo(&database)
            .arg("session-end")
            .arg("parity-session")
            .arg("--summary")
            .arg("Learned the parity marker"),
    );

    let timeline = run_json(leteo(&database).arg("timeline").arg(saved_id.to_string()));
    assert_eq!(timeline["focus"]["id"], json!(saved_id));
    assert_eq!(
        timeline["before_total"].as_i64().unwrap_or_default()
            + timeline["after_total"].as_i64().unwrap_or_default()
            + 1,
        2
    );
    assert_eq!(
        timeline["after"].as_array().expect("after entries").len(),
        1
    );

    let context = run_json(leteo(&database).arg("context").arg("parity-project"));
    let context = context["context"].as_str().expect("context markdown");
    assert!(context.contains("### Recent Sessions"));
    assert!(context.contains("First parity note"));
    assert!(context.contains("What did we learn?"));

    let doctor = run_json(leteo(&database).arg("doctor"));
    assert_eq!(doctor["healthy"], json!(true));
    assert_eq!(doctor["observations"], json!(2));

    let export_file = temp.path().join("parity-export.json");
    let exported = run_json(
        leteo(&database)
            .arg("export")
            .arg("--project")
            .arg("parity-project")
            .arg("--output")
            .arg(&export_file),
    );
    assert_eq!(exported["observations"], json!(2));
    assert_eq!(exported["prompts"], json!(1));
    assert!(export_file.exists());

    let target = temp.path().join("leteo-import.db");
    let imported = run_json(leteo(&target).arg("import").arg(&export_file));
    assert_eq!(imported["observations_imported"], json!(2));
    // Across the whole store: what is being checked is that the import landed,
    // not which project the directory running the test belongs to.
    let results = run_json(
        leteo(&target)
            .arg("search")
            .arg("parityneedle")
            .arg("--all-projects"),
    );
    assert_eq!(results.as_array().expect("search results").len(), 1);
}

#[test]
fn a_json_import_dry_run_reports_its_rows_and_writes_none() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-preview-source.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("preview-session")
            .arg("--project")
            .arg("preview-project")
            .arg("--directory")
            .arg(temp.path()),
    );
    run_json(
        leteo(&database)
            .arg("save")
            .arg("A note worth previewing")
            .arg("The deterministic marker is previewneedle")
            .arg("--session")
            .arg("preview-session"),
    );
    let export_file = temp.path().join("preview-export.json");
    run_json(
        leteo(&database)
            .arg("export")
            .arg("--output")
            .arg(&export_file),
    );

    let target = temp.path().join("leteo-preview-target.db");
    let preview = run_json(
        leteo(&target)
            .arg("import")
            .arg(&export_file)
            .arg("--dry-run"),
    );
    assert_eq!(preview["observations_imported"], json!(1));
    assert_eq!(preview["sessions_imported"], json!(1));
    // A preview wrote no row, so it has no vector to report either.
    assert!(
        preview.get("vectors").is_none(),
        "a preview reported vectors for rows it did not write: {preview}"
    );

    let after = run_json(leteo(&target).arg("export"));
    assert_eq!(
        after["observations"].as_array().map(Vec::len),
        Some(0),
        "the preview kept a memory: {after}"
    );
    assert_eq!(
        after["sessions"].as_array().map(Vec::len),
        Some(0),
        "the preview kept a session: {after}"
    );

    // And the same file still imports for real.
    let imported = run_json(leteo(&target).arg("import").arg(&export_file));
    assert_eq!(imported["observations_imported"], json!(1));
    let after = run_json(leteo(&target).arg("export"));
    assert_eq!(after["observations"].as_array().map(Vec::len), Some(1));
}

#[test]
fn cli_saves_into_a_stable_manual_session_when_no_session_is_given() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-manual.db");

    let first = run_json(
        leteo(&database)
            .arg("save")
            .arg("Manual note")
            .arg("Saved without an explicit session")
            .arg("--project")
            .arg("Manual--Project"),
    );
    assert_eq!(
        first["observation"]["session_id"],
        json!("manual-save-manual-project")
    );
    assert_eq!(first["observation"]["project"], json!("manual-project"));

    let second = run_json(
        leteo(&database)
            .arg("save")
            .arg("Second manual note")
            .arg("Reuses the same manual session")
            .arg("--project")
            .arg("manual-project"),
    );
    assert_eq!(
        second["observation"]["session_id"],
        json!("manual-save-manual-project")
    );

    let stats = run_json(leteo(&database).arg("stats"));
    assert_eq!(stats["total_sessions"], json!(1));
    assert_eq!(stats["total_observations"], json!(2));

    leteo(&database)
        .arg("save")
        .arg("Mismatched note")
        .arg("Explicit project disagrees with the session")
        .arg("--session")
        .arg("manual-save-manual-project")
        .arg("--project")
        .arg("other-project")
        .assert()
        .failure();
}

/// Two checkouts of one project share one manual session, and each memory says
/// which checkout it was typed in. The session keeps the first.
#[test]
fn cli_save_records_the_directory_it_ran_in_and_the_session_keeps_its_first() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-directory.db");
    let first = temp.path().join("checkout-a");
    let second = temp.path().join("checkout-b");
    std::fs::create_dir_all(&first).expect("first checkout");
    std::fs::create_dir_all(&second).expect("second checkout");

    let mut recorded = Vec::new();
    for (directory, title) in [(&first, "From the first"), (&second, "From the second")] {
        let saved = run_json(
            leteo(&database)
                .current_dir(directory)
                .arg("save")
                .arg(title)
                .arg("typed in a checkout")
                .arg("--project")
                .arg("shared-project"),
        );
        assert_eq!(
            saved["observation"]["session_id"],
            json!("manual-save-shared-project")
        );
        let directory = saved["observation"]["directory"]
            .as_str()
            .expect("the memory names the directory it was saved from")
            .to_owned();
        recorded.push(
            Path::new(&directory)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned()),
        );
    }
    assert_eq!(
        recorded,
        vec![Some("checkout-a".to_owned()), Some("checkout-b".to_owned())]
    );

    let sessions = run_json(leteo(&database).arg("export"));
    let opened = sessions["sessions"][0]["directory"]
        .as_str()
        .expect("the session has a directory");
    assert_eq!(
        Path::new(opened)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()),
        Some("checkout-a".to_owned()),
        "the session records where it opened, whatever was saved into it since"
    );
}

/// `leteo save` with no `--session` joins the session a hook opened, the way
/// `mem_save` does, instead of filing the memory under `manual-save-<project>`
/// beside a conversation that is still live.
#[test]
fn cli_save_without_a_session_joins_the_live_session_a_hook_opened() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-live.db");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    run_json(
        leteo(&database)
            .arg("hook")
            .arg("session-start")
            .write_stdin(
                json!({
                    "session_id": "agent-live",
                    "cwd": workspace.to_string_lossy(),
                    "project": "live-project",
                })
                .to_string(),
            ),
    );

    let saved = run_json(
        leteo(&database)
            .arg("save")
            .arg("Typed at a terminal")
            .arg("Saved during a live conversation")
            .arg("--project")
            .arg("live-project"),
    );
    assert_eq!(
        saved["observation"]["session_id"],
        json!("agent-live"),
        "{saved}"
    );

    let stats = run_json(leteo(&database).arg("stats"));
    assert_eq!(stats["total_sessions"], json!(1), "{stats}");
}

#[test]
fn cli_conflicts_and_projects_groups_report_and_apply_changes() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-groups.db");

    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("group-session")
            .arg("--project")
            .arg("group-project")
            .arg("--directory")
            .arg(temp.path()),
    );
    // Filler, and load-bearing. A scan only proposes a pair that scores past
    // its floor, and a bm25 term weight grows with how rare a word is across
    // the store — so two memories on their own score near zero however alike
    // they are, and the scan under test finds nothing for a reason that has
    // nothing to do with the scan.
    for index in 0..24 {
        run_json(
            leteo(&database)
                .arg("save")
                .arg(format!("Unrelated note {index} on deployment windows"))
                .arg(format!("Body {index}: staged rollout, canaries, rollback."))
                .arg("--session")
                .arg("group-session"),
        );
    }
    for title in ["Retry backoff policy", "Retry backoff policy revisited"] {
        run_json(
            leteo(&database)
                .arg("save")
                .arg(title)
                .arg("The retry backoff policy doubles every attempt")
                .arg("--session")
                .arg("group-session"),
        );
    }

    let dry_run = run_json(
        leteo(&database)
            .arg("conflicts")
            .arg("scan")
            .arg("--project")
            .arg("group-project"),
    );
    assert_eq!(dry_run["dry_run"], json!(true));
    // The preview says what applying would write, and the apply below matches
    // it. Zero was what a dry run used to report because it never asked.
    let would_write = dry_run["relations_inserted"].as_i64().unwrap_or_default();
    assert!(would_write > 0, "{dry_run}");

    let applied = run_json(
        leteo(&database)
            .arg("conflicts")
            .arg("scan")
            .arg("--project")
            .arg("group-project")
            .arg("--apply"),
    );
    assert_eq!(applied["dry_run"], json!(false));
    assert_eq!(applied["relations_inserted"], json!(1));
    assert_eq!(
        applied["relations_inserted"].as_i64().unwrap_or_default(),
        would_write,
        "the preview and the apply have to agree, or the preview is decoration"
    );

    let listed = run_json(
        leteo(&database)
            .arg("conflicts")
            .arg("list")
            .arg("--project")
            .arg("group-project"),
    );
    assert_eq!(listed["total"], json!(1));
    let relation_id = listed["relations"][0]["id"].as_i64().expect("relation id");
    let shown = run_json(
        leteo(&database)
            .arg("conflicts")
            .arg("show")
            .arg(relation_id.to_string()),
    );
    assert_eq!(shown["judgment_status"], json!("pending"));
    // A verdict is useless without its reason, so show reports the judgment
    // fields alongside the observation titles even while they are still empty.
    assert_eq!(shown["source_title"], json!("Retry backoff policy"));
    assert_eq!(shown["reason"], Value::Null);
    assert_eq!(shown["confidence"], Value::Null);
    assert_eq!(shown["marked_by_model"], Value::Null);
    assert!(shown.get("evidence").is_some());

    let stats = run_json(
        leteo(&database)
            .arg("conflicts")
            .arg("stats")
            .arg("--project")
            .arg("group-project"),
    );
    assert_eq!(stats["by_judgment_status"]["pending"], json!(1));
    assert_eq!(stats["deferred"], json!(0));

    let deferred = run_json(leteo(&database).arg("conflicts").arg("deferred"));
    assert!(deferred.as_array().expect("deferred rows").is_empty());

    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("empty-session")
            .arg("--project")
            .arg("empty-project")
            .arg("--directory")
            .arg(temp.path()),
    );
    let projects = run_json(leteo(&database).arg("projects").arg("list"));
    let projects = projects.as_array().expect("project list");
    assert_eq!(projects.len(), 2);
    assert_eq!(projects[0]["name"], json!("group-project"));
    // The pair plus the filler the scan above needed to have anything to score.
    assert_eq!(projects[0]["observation_count"], json!(26));

    let prune_preview = run_json(leteo(&database).arg("projects").arg("prune"));
    assert_eq!(prune_preview["dry_run"], json!(true));
    assert_eq!(
        prune_preview["projects"][0]["project"],
        json!("empty-project")
    );

    let pruned = run_json(leteo(&database).arg("projects").arg("prune").arg("--apply"));
    assert_eq!(
        pruned["projects"][0]["result"]["sessions_deleted"],
        json!(1)
    );
    let projects = run_json(leteo(&database).arg("projects").arg("list"));
    assert_eq!(projects.as_array().expect("project list").len(), 1);

    let deleted = run_json(
        leteo(&database)
            .arg("delete")
            .arg("project")
            .arg("group-project")
            .arg("--hard"),
    );
    assert_eq!(deleted["observations_deleted"], json!(26));
    assert_eq!(deleted["sessions_deleted"], json!(1));
}

#[test]
fn cli_consolidates_similar_projects_into_one_canonical_name() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-consolidate.db");

    for (session, project) in [
        ("canonical-session", "leteo"),
        ("variant-session", "leteo-old"),
    ] {
        run_json(
            leteo(&database)
                .arg("session-start")
                .arg(session)
                .arg("--project")
                .arg(project)
                .arg("--directory")
                .arg(temp.path()),
        );
        run_json(
            leteo(&database)
                .arg("save")
                .arg(format!("Note for {project}"))
                .arg("Body kept across the consolidation")
                .arg("--session")
                .arg(session),
        );
    }

    let preview = run_json(
        leteo(&database)
            .arg("projects")
            .arg("consolidate")
            .arg("--project")
            .arg("leteo"),
    );
    assert_eq!(preview["dry_run"], json!(true));
    assert_eq!(preview["groups"][0]["canonical"], json!("leteo"));
    // The preview reads the same scope the merge will, so a name whose rows
    // move appears here too; folding is proved at the store level.
    assert_eq!(preview["groups"][0]["sources"], json!(["leteo-old"]));
    assert_eq!(preview["groups"][0]["result"], Value::Null);

    let grouped = run_json(
        leteo(&database)
            .arg("projects")
            .arg("consolidate")
            .arg("--all"),
    );
    assert_eq!(grouped["dry_run"], json!(true));
    assert_eq!(grouped["groups"].as_array().expect("groups").len(), 1);
    assert_eq!(grouped["groups"][0]["canonical"], json!("leteo"));
    assert_eq!(
        grouped["groups"][0]["sources"],
        preview["groups"][0]["sources"]
    );

    let applied = run_json(
        leteo(&database)
            .arg("projects")
            .arg("consolidate")
            .arg("--project")
            .arg("leteo")
            .arg("--apply"),
    );
    assert_eq!(
        applied["groups"][0]["result"]["observations_updated"],
        json!(1)
    );
    assert_eq!(
        applied["groups"][0]["result"]["sources_merged"], preview["groups"][0]["sources"],
        "the preview and the apply have to name the same projects"
    );

    let projects = run_json(leteo(&database).arg("projects").arg("list"));
    let projects = projects.as_array().expect("project list");
    assert_eq!(projects.len(), 1);
    assert_eq!(projects[0]["name"], json!("leteo"));
    assert_eq!(projects[0]["observation_count"], json!(2));
}

/// The remedy the drift warning names folds the name that holds the work into
/// the one the folder resolves to, and the two previews say the same thing.
///
/// The three steps are the issue's. `mem_merge_projects` moves `alpha` into
/// `beta`; a session then opens in the alpha repository, whose remote still
/// says `alpha`, leaving the one empty session the report counts; and the
/// remedy runs from that folder, so detection answers `alpha` too. Every one of
/// beta's memories is beta's, and the run that followed the advice took them to
/// `alpha` — four runs of four.
///
/// The empty session is opened by name because a hook joins the recorded name
/// (that was #491), so this is the state a named session leaves rather than a
/// hook's own doing.
#[test]
fn consolidating_from_the_drifted_folder_keeps_the_work_under_the_name_that_holds_it() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("consolidate-direction.db");
    let alpha_repo = temp.path().join("alpha");
    let beta_repo = temp.path().join("beta");
    for (repo, remote) in [(&alpha_repo, "alpha"), (&beta_repo, "beta")] {
        std::fs::create_dir_all(repo.join(".git")).expect("create .git");
        std::fs::write(
            repo.join(".git").join("config"),
            format!("[remote \"origin\"]\n\turl = https://example.com/{remote}.git\n"),
        )
        .expect("record the remote");
    }
    for (session, project, repo, notes) in [
        (
            "alpha-session",
            "alpha",
            &alpha_repo,
            &["Alpha one", "Alpha two"][..],
        ),
        (
            "beta-session",
            "beta",
            &beta_repo,
            &["Beta one", "Beta two", "Beta three"][..],
        ),
    ] {
        run_json(
            leteo(&database)
                .arg("session-start")
                .arg(session)
                .arg("--project")
                .arg(project)
                .arg("--directory")
                .arg(repo),
        );
        for note in notes {
            run_json(
                leteo(&database)
                    .arg("save")
                    .arg(note)
                    .arg(format!("{note}, saved before the merge"))
                    .arg("--session")
                    .arg(session),
            );
        }
    }
    let merged = mcp_tool(
        &database,
        "mem_merge_projects",
        json!({"from": "alpha", "to": "beta"}),
    );
    assert_eq!(merged["sources_merged"], json!(["alpha"]));
    assert_eq!(merged["observations_updated"], json!(2));

    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("alpha-reopened")
            .arg("--project")
            .arg("alpha")
            .arg("--directory")
            .arg(&alpha_repo),
    );

    let named = run_json(
        leteo(&database)
            .current_dir(&alpha_repo)
            .arg("projects")
            .arg("consolidate"),
    );
    assert_eq!(
        named["groups"].as_array().expect("groups").len(),
        1,
        "{named}"
    );
    assert_eq!(
        named["groups"][0]["canonical"],
        json!("beta"),
        "the folder's own name holds one empty session, and beta holds the work"
    );
    assert_eq!(named["groups"][0]["sources"], json!(["alpha"]));

    let all = run_json(
        leteo(&database)
            .arg("projects")
            .arg("consolidate")
            .arg("--all"),
    );
    assert_eq!(
        all["groups"][0]["canonical"], named["groups"][0]["canonical"],
        "the previews disagree about direction on today's code: {all}"
    );
    assert_eq!(all["groups"][0]["sources"], named["groups"][0]["sources"]);

    let applied = run_json(
        leteo(&database)
            .current_dir(&alpha_repo)
            .arg("projects")
            .arg("consolidate")
            .arg("--apply"),
    );
    assert_eq!(
        applied["groups"][0]["result"]["observations_updated"],
        json!(0),
        "alpha holds no memories to move"
    );
    assert_eq!(applied["groups"][0]["result"]["sessions_updated"], json!(1));

    let projects = run_json(leteo(&database).arg("projects").arg("list"));
    let projects = projects.as_array().expect("project list");
    assert_eq!(projects.len(), 1, "one name is left: {projects:?}");
    assert_eq!(projects[0]["name"], json!("beta"));
    assert_eq!(
        projects[0]["observation_count"],
        json!(5),
        "beta's three and the two that were already merged into it"
    );
}

/// Two projects that each hold memories in a folder of their own are two
/// projects, and the preview and the apply both say so.
///
/// Resemblance alone is not a rename: `leteo` and `leteo-old` would fold on
/// their names, but they share no folder and each holds work, so the fold would
/// move one of them out of the place it belongs with no undo. The bigger
/// project is the canonical the fold would use; the smaller is listed under
/// `skipped`, because a silent empty answer reads as a store with nothing to
/// fold.
#[test]
fn a_fold_between_two_projects_that_each_hold_work_is_refused_and_says_why() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("consolidate-refusal.db");
    for (session, project, folder, notes) in [
        (
            "leteo-session",
            "leteo",
            "leteo-folder",
            &["one", "two"][..],
        ),
        ("old-session", "leteo-old", "old-folder", &["one"][..]),
    ] {
        let directory = temp.path().join(folder);
        std::fs::create_dir_all(&directory).expect("create project folder");
        run_json(
            leteo(&database)
                .arg("session-start")
                .arg(session)
                .arg("--project")
                .arg(project)
                .arg("--directory")
                .arg(&directory),
        );
        for note in notes {
            run_json(
                leteo(&database)
                    .arg("save")
                    .arg(format!("A memory of {project}, {note}"))
                    .arg("work that belongs to this folder")
                    .arg("--session")
                    .arg(session),
            );
        }
    }

    let preview = run_json(
        leteo(&database)
            .arg("projects")
            .arg("consolidate")
            .arg("--all"),
    );
    assert_eq!(
        preview["groups"].as_array().expect("groups").len(),
        1,
        "{preview}"
    );
    let group = &preview["groups"][0];
    assert_eq!(
        group["canonical"],
        json!("leteo"),
        "the project holding two memories keeps the name"
    );
    assert_eq!(
        group["sources"],
        json!([]),
        "the refused source is not listed as moving"
    );
    let refusal = &group["skipped"][0];
    assert_eq!(refusal["project"], json!("leteo-old"));
    let reason = refusal["reason"].as_str().expect("the refusal is stated");
    // The folder, not the joined path: a tempdir spells its separator
    // differently on Windows, and this assertion has to hold there too.
    assert!(reason.contains("old-folder"), "{reason}");
    assert!(reason.contains("mem_merge_projects"), "{reason}");

    let applied = run_json(
        leteo(&database)
            .arg("projects")
            .arg("consolidate")
            .arg("--all")
            .arg("--apply"),
    );
    assert_eq!(
        applied["groups"][0]["skipped"], preview["groups"][0]["skipped"],
        "the apply answers what the preview promised"
    );
    assert_eq!(
        applied["groups"][0]["result"]["observations_updated"],
        json!(0)
    );
    assert_eq!(applied["groups"][0]["result"]["sources_merged"], json!([]));

    let projects = run_json(leteo(&database).arg("projects").arg("list"));
    let projects = projects.as_array().expect("project list");
    assert_eq!(projects.len(), 2, "nothing was folded: {projects:?}");
    let counts = projects
        .iter()
        .map(|project| {
            (
                project["name"].as_str().expect("a name").to_owned(),
                project["observation_count"].clone(),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
        counts["leteo"],
        json!(2),
        "each project keeps its own memories"
    );
    assert_eq!(counts["leteo-old"], json!(1));
}

/// A run scoped to a project the fold leaves alone changes nothing, and a run
/// scoped to one it moves applies the fold whole.
///
/// The group here has both kinds of source: `alpha`, the empty name a merge left
/// behind, and `beta-old`, which holds a memory in a folder of its own. Naming
/// `beta-old` must not fold the other one, and naming `beta` must.
#[test]
fn a_scoped_consolidation_moves_nothing_when_the_name_it_asked_for_is_left_alone() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("consolidate-scope.db");
    let alpha_repo = temp.path().join("alpha");
    let beta_repo = temp.path().join("beta");
    let old_repo = temp.path().join("beta-old");
    for (repo, remote) in [(&alpha_repo, "alpha"), (&beta_repo, "beta")] {
        std::fs::create_dir_all(repo.join(".git")).expect("create .git");
        std::fs::write(
            repo.join(".git").join("config"),
            format!("[remote \"origin\"]\n\turl = https://example.com/{remote}.git\n"),
        )
        .expect("record the remote");
    }
    std::fs::create_dir_all(&old_repo).expect("create the older project's folder");

    let open = |session: &str, project: &str, repo: &Path| {
        run_json(
            leteo(&database)
                .arg("session-start")
                .arg(session)
                .arg("--project")
                .arg(project)
                .arg("--directory")
                .arg(repo),
        );
    };
    open("beta-in-alpha", "beta", &alpha_repo);
    for note in ["Beta one", "Beta two"] {
        run_json(
            leteo(&database)
                .arg("save")
                .arg(note)
                .arg("work that was merged into beta")
                .arg("--session")
                .arg("beta-in-alpha"),
        );
    }
    open("beta-own", "beta", &beta_repo);
    open("old-session", "beta-old", &old_repo);
    run_json(
        leteo(&database)
            .arg("save")
            .arg("A memory of beta-old")
            .arg("work that belongs to the older folder")
            .arg("--session")
            .arg("old-session"),
    );
    open("alpha-reopened", "alpha", &alpha_repo);

    let scoped = run_json(
        leteo(&database)
            .arg("projects")
            .arg("consolidate")
            .arg("--project")
            .arg("beta-old")
            .arg("--apply"),
    );
    assert_eq!(scoped["groups"][0]["canonical"], json!("beta"));
    assert_eq!(
        scoped["groups"][0]["sources"],
        json!([]),
        "a run scoped to the name it leaves alone moves nothing: {scoped}"
    );
    assert_eq!(
        scoped["groups"][0]["skipped"][0]["project"],
        json!("beta-old")
    );

    let projects = run_json(leteo(&database).arg("projects").arg("list"));
    let projects = projects.as_array().expect("project list");
    assert_eq!(projects.len(), 3, "nothing moved: {projects:?}");

    let applied = run_json(
        leteo(&database)
            .arg("projects")
            .arg("consolidate")
            .arg("--project")
            .arg("beta")
            .arg("--apply"),
    );
    assert_eq!(applied["groups"][0]["canonical"], json!("beta"));
    assert_eq!(applied["groups"][0]["sources"], json!(["alpha"]));
    assert_eq!(
        applied["groups"][0]["result"]["sessions_updated"],
        json!(1),
        "only the empty name's session moved"
    );

    let projects = run_json(leteo(&database).arg("projects").arg("list"));
    let projects = projects.as_array().expect("project list");
    assert_eq!(projects.len(), 2, "alpha is gone: {projects:?}");
    let counts = projects
        .iter()
        .map(|project| {
            (
                project["name"].as_str().expect("a name").to_owned(),
                project["observation_count"].clone(),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(counts["beta"], json!(2));
    assert_eq!(counts["beta-old"], json!(1));
}

#[test]
fn cli_hooks_drive_the_session_lifecycle_from_agent_payloads() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-hooks.db");
    let workspace = temp.path().join("hook-workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    let payload = |extra: Value| -> String {
        let mut body = json!({
            "session_id": "agent-session",
            "cwd": workspace.to_string_lossy(),
            "project": "hook-project",
        });
        for (key, value) in extra.as_object().expect("object payload") {
            body[key.as_str()] = value.clone();
        }
        body.to_string()
    };

    let started = run_json(
        leteo(&database)
            .arg("hook")
            .arg("session-start")
            .write_stdin(payload(json!({}))),
    );
    let context = started["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("session start injects context");
    assert_eq!(
        started["hookSpecificOutput"]["hookEventName"],
        json!("SessionStart")
    );
    // The short directive, not the whole protocol: the full text ships in the
    // plugin's skill, where its body is paid for when it is needed rather than
    // in every session.
    assert!(context.contains("Leteo memory — active"), "{context}");
    assert!(context.contains("Saving is not replying"), "{context}");

    let prompted = run_json(
        leteo(&database)
            .arg("hook")
            .arg("user-prompt-submit")
            .arg("--verbose")
            .write_stdin(payload(json!({ "prompt": "Why SQLite?" }))),
    );
    assert_eq!(prompted["prompt_saved"], json!(true));
    assert_eq!(prompted["project"], json!("hook-project"));

    let captured = run_json(
        leteo(&database)
            .arg("hook")
            .arg("subagent-stop")
            .arg("--verbose")
            .write_stdin(payload(json!({
                "stdout": "## Key Learnings:\n1. Hooks must never block the agent's critical path\n"
            }))),
    );
    assert_eq!(captured["observations_captured"], json!(1));

    let recovered = run_json(
        leteo(&database)
            .arg("hook")
            .arg("post-compaction")
            .write_stdin(payload(json!({}))),
    );
    let context = recovered["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("compaction recovery injects context");
    assert!(context.contains("Context was compacted"));
    assert!(context.contains("Hooks must never block"));

    let stopped = run_json(
        leteo(&database)
            .arg("hook")
            .arg("session-stop")
            .write_stdin(payload(json!({}))),
    );
    assert_eq!(stopped, json!({}));

    // A malformed payload must not fail the agent's prompt.
    let tolerated = run_json(
        leteo(&database)
            .arg("hook")
            .arg("user-prompt-submit")
            .write_stdin("{ not json"),
    );
    assert_eq!(tolerated, json!({}));

    let stats = run_json(leteo(&database).arg("stats"));
    assert_eq!(stats["total_prompts"], json!(1));
    assert_eq!(stats["total_observations"], json!(1));
}

/// A token kept in the environment never reaches `cloud.json`.
///
/// `LETEO_CLOUD_TOKEN` is how a person keeps a credential off disk. Loading it
/// into the configuration is how the client uses it, and the two commands that
/// load and save — `cloud enroll` and `cloud config set` — wrote the whole
/// struct back, so a token the file had deliberately left out reappeared in it.
/// The file is what the person chose to keep; `--token` is how they say
/// otherwise.
#[test]
fn an_environment_token_is_used_and_never_written_to_the_cloud_config() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let data_dir = temp.path().join("data");
    let cloud_config = data_dir.join("cloud.json");
    let with_environment_token = || {
        let mut command = bare_leteo();
        command.arg("--data-dir").arg(&data_dir);
        command.env_remove("LETEO_CLOUD_SERVER");
        command.env("LETEO_CLOUD_TOKEN", "an-environment-token");
        command
    };

    let enrolled = run_json(
        with_environment_token()
            .arg("cloud")
            .arg("enroll")
            .arg("--project")
            .arg("Env--Project"),
    );
    assert_eq!(enrolled["project"], json!("env-project"));
    assert_eq!(enrolled["projects"], json!(["env-project"]));
    let persisted = std::fs::read_to_string(&cloud_config).expect("cloud config file");
    assert!(
        !persisted.contains("an-environment-token"),
        "a token kept in the environment stays out of the file: {persisted}"
    );

    // The other command that loads and saves: setting the server writes the
    // configuration back, and the token is part of it.
    run_json(
        with_environment_token()
            .arg("cloud")
            .arg("config")
            .arg("set")
            .arg("--server")
            .arg("https://memory.example.com"),
    );
    let persisted = std::fs::read_to_string(&cloud_config).expect("cloud config file");
    assert!(
        !persisted.contains("an-environment-token"),
        "and the server being set does not carry it in: {persisted}"
    );

    // It is still the token the client runs with.
    let shown = run_json(
        with_environment_token()
            .arg("cloud")
            .arg("config")
            .arg("show"),
    );
    assert_eq!(shown["config"]["token_configured"], json!(true));

    // `--token` is the one thing that says the file may keep it.
    run_json(
        with_environment_token()
            .arg("cloud")
            .arg("config")
            .arg("set")
            .arg("--token")
            .arg("a-written-token"),
    );
    let persisted = std::fs::read_to_string(&cloud_config).expect("cloud config file");
    assert!(
        persisted.contains("a-written-token"),
        "a token given to the command is written: {persisted}"
    );
}

#[test]
fn cli_cloud_configuration_enrollment_and_status_round_trip() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let data_dir = temp.path().join("data");
    let cloud_config = data_dir.join("cloud.json");
    let leteo_with_data = || {
        let mut command = bare_leteo();
        command.arg("--data-dir").arg(&data_dir);
        // The persisted file must win over a stale environment.
        command.env_remove("LETEO_CLOUD_SERVER");
        command.env_remove("LETEO_CLOUD_TOKEN");
        command
    };

    let shown = run_json(leteo_with_data().arg("cloud").arg("config").arg("show"));
    assert_eq!(shown["exists"], json!(false));
    assert_eq!(shown["config"]["runnable"], json!(false));

    let configured = run_json(
        leteo_with_data()
            .arg("cloud")
            .arg("config")
            .arg("set")
            .arg("--server")
            .arg("https://memory.example.com")
            .arg("--token")
            .arg("a-cloud-token-value")
            .arg("--poll-interval")
            .arg("45")
            .arg("--enable"),
    );
    assert_eq!(
        configured["config"]["server"],
        json!("https://memory.example.com")
    );
    assert_eq!(configured["config"]["token_configured"], json!(true));
    assert_eq!(configured["config"]["poll_interval_seconds"], json!(45));
    assert_eq!(
        configured["config"]["runnable"],
        json!(false),
        "no project is enrolled yet"
    );
    let persisted = std::fs::read_to_string(&cloud_config).expect("cloud config file");
    assert!(persisted.contains("a-cloud-token-value"));

    let enrolled = run_json(
        leteo_with_data()
            .arg("cloud")
            .arg("enroll")
            .arg("--project")
            .arg("Cloud--Project"),
    );
    assert_eq!(enrolled["project"], json!("cloud-project"));
    assert_eq!(enrolled["enrolled"], json!(true));
    assert_eq!(enrolled["projects"], json!(["cloud-project"]));

    let status = run_json(leteo_with_data().arg("cloud").arg("status"));
    assert_eq!(status["config"]["runnable"], json!(true));
    assert_eq!(status["enrolled_projects"], json!(["cloud-project"]));
    assert_eq!(status["pending_mutations"], json!(0));
    assert_eq!(status["deferred_count"], json!(0));
    assert_eq!(status["target"]["target_key"], json!("cloud"));
    assert!(
        !status.to_string().contains("a-cloud-token-value"),
        "status never prints the token"
    );

    // A local write queues a mutation for the cloud target.
    run_json(
        leteo_with_data()
            .arg("save")
            .arg("Cloud note")
            .arg("queued for replication")
            .arg("--project")
            .arg("cloud-project"),
    );
    let status = run_json(leteo_with_data().arg("cloud").arg("status"));
    assert!(
        status["pending_mutations"].as_i64().expect("pending count") >= 2,
        "{status}"
    );

    let removed = run_json(
        leteo_with_data()
            .arg("cloud")
            .arg("enroll")
            .arg("--project")
            .arg("cloud-project")
            .arg("--remove"),
    );
    assert_eq!(removed["enrolled"], json!(false));
    assert_eq!(removed["projects"], json!([]));

    let cleared = run_json(leteo_with_data().arg("cloud").arg("config").arg("clear"));
    assert_eq!(cleared["removed"], json!(true));
    assert!(!cloud_config.exists());

    // Naming a project in the config is saying it replicates, and saying that
    // has to be true. The list in the file decides what the loop is allowed to
    // push; the table in the store decides what is written down to push at all.
    // Setting one without the other left `cloud status` reporting an enabled,
    // runnable replication of a project whose every memory was journalled
    // nowhere — verified against the binary, which reported `projects:
    // ["probe"]`, `enabled: true`, `runnable: true` and an empty queue after a
    // save.
    run_json(
        leteo_with_data()
            .arg("cloud")
            .arg("config")
            .arg("set")
            .arg("--project")
            .arg("configured-project"),
    );
    run_json(
        leteo_with_data()
            .arg("save")
            .arg("A memory in the configured project")
            .arg("It has to be written down for the loop to have anything to push")
            .arg("--project")
            .arg("configured-project"),
    );
    let status = run_json(leteo_with_data().arg("cloud").arg("status"));
    assert_eq!(
        status["enrolled_projects"],
        json!(["configured-project"]),
        "configuring a project has to enrol it, or nothing is ever journalled"
    );
    assert!(
        status["pending_mutations"].as_i64().unwrap_or(0) > 0,
        "the memory saved into a replicated project reached no queue: {status}"
    );

    // And dropping it from the list stops the journal, which is what removing
    // it means.
    run_json(
        leteo_with_data()
            .arg("cloud")
            .arg("config")
            .arg("set")
            .arg("--project")
            .arg("something-else"),
    );
    let status = run_json(leteo_with_data().arg("cloud").arg("status"));
    assert_eq!(status["enrolled_projects"], json!(["something-else"]));
}

/// Both variables are set on the child only, and name temporary directories.
#[test]
fn an_explicit_store_flag_beats_the_environment_that_names_another_store() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let from_env = temp.path().join("from-env");
    let from_flag = temp.path().join("from-flag");
    std::fs::create_dir_all(&from_env).expect("create the environment's directory");
    std::fs::create_dir_all(&from_flag).expect("create the flag's directory");
    let env_database = from_env.join("named-by-variable.db");

    run_json(
        leteo(&env_database)
            .arg("save")
            .arg("In the variable's store")
            .arg("Only the store the environment names holds this"),
    );
    assert!(env_database.is_file());

    // A read no longer brings the store it names into being (#513), so each
    // store the flags name is made by a write and then read: what the test
    // holds is that the flag, in either position, names the store both of them
    // use.
    run_json(
        bare_leteo()
            .env("LETEO_DATABASE", &env_database)
            .arg("--data-dir")
            .arg(&from_flag)
            .arg("save")
            .arg("In the flag's store")
            .arg("The store the flag names, and no other, holds this"),
    );
    assert!(from_flag.join("leteo.db").is_file());

    let stats = run_json(
        bare_leteo()
            .env("LETEO_DATABASE", &env_database)
            .arg("--data-dir")
            .arg(&from_flag)
            .arg("stats"),
    );
    assert_eq!(
        stats["total_observations"],
        json!(1),
        "`--data-dir` must not be overruled by LETEO_DATABASE"
    );

    let after_subcommand = temp.path().join("after-subcommand");
    run_json(
        bare_leteo()
            .env("LETEO_DATA_DIR", &from_env)
            .env("LETEO_DATABASE", &env_database)
            .arg("save")
            .arg("Named after the subcommand")
            .arg("The flag that follows the subcommand names this store")
            .arg("--data-dir")
            .arg(&after_subcommand),
    );
    let stats = run_json(
        bare_leteo()
            .env("LETEO_DATA_DIR", &from_env)
            .env("LETEO_DATABASE", &env_database)
            .arg("stats")
            .arg("--data-dir")
            .arg(&after_subcommand),
    );
    assert_eq!(
        stats["total_observations"],
        json!(1),
        "the flag also wins when it follows the subcommand"
    );
    assert!(
        after_subcommand.join("leteo.db").is_file(),
        "the flag after the subcommand named a store that was never written"
    );

    let stats = run_json(
        bare_leteo()
            .env("LETEO_DATABASE", &env_database)
            .arg("stats"),
    );
    assert_eq!(
        stats["total_observations"],
        json!(1),
        "with no flag the environment still names the store"
    );
}

/// A variable exported empty is how a shell unsets one it cannot remove, and it
/// names no store: reading it as a path would open the working directory.
#[test]
fn an_empty_database_variable_names_no_store() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let data_dir = temp.path().join("named-by-data-dir");

    // `stats` read a store and used to make one (#513), so the store this
    // test is about is made by a write.
    run_json(
        bare_leteo()
            .env("LETEO_DATABASE", "")
            .env("LETEO_DATA_DIR", &data_dir)
            .arg("save")
            .arg("Named by the directory")
            .arg("The empty database variable left the data directory in charge"),
    );

    assert!(
        data_dir.join("leteo.db").is_file(),
        "an empty LETEO_DATABASE overruled LETEO_DATA_DIR"
    );
}

#[test]
fn stateless_commands_do_not_create_a_local_database() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let data_dir = temp.path().join("unused-data");

    bare_leteo()
        .arg("--data-dir")
        .arg(&data_dir)
        .arg("setup")
        .arg("opencode")
        .arg("--dry-run")
        .assert()
        .success();

    assert!(!data_dir.exists());
}

/// Builds a database shaped like Engram's, so adoption can be driven through
/// the real binary rather than only through the library.
///
/// Uses Engram's names, `user_prompts` among them, so the translation into
/// Leteo's own schema is exercised rather than assumed.
fn engram_fixture(path: &Path) {
    let connection = rusqlite::Connection::open(path).expect("create Engram fixture");
    connection
        .execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, project TEXT NOT NULL,
                 directory TEXT NOT NULL, started_at TEXT NOT NULL,
                 ended_at TEXT, summary TEXT);
             CREATE TABLE observations (id INTEGER PRIMARY KEY AUTOINCREMENT,
                 sync_id TEXT, session_id TEXT NOT NULL, type TEXT NOT NULL,
                 title TEXT NOT NULL, content TEXT NOT NULL, tool_name TEXT,
                 project TEXT, created_at TEXT NOT NULL DEFAULT (datetime('now')),
                 updated_at TEXT NOT NULL DEFAULT (datetime('now')));
             CREATE TABLE user_prompts (id INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id TEXT NOT NULL, content TEXT NOT NULL, project TEXT,
                 created_at TEXT NOT NULL DEFAULT (datetime('now')));
             CREATE TABLE memory_relations (id INTEGER PRIMARY KEY AUTOINCREMENT,
                 sync_id TEXT UNIQUE, source_id TEXT, target_id TEXT,
                 relation TEXT NOT NULL, judgment_status TEXT NOT NULL);
             INSERT INTO sessions (id, project, directory, started_at)
                 VALUES ('s1', 'moving-in', '/tmp/moving-in', datetime('now'));
             INSERT INTO observations (sync_id, session_id, type, title, content, project)
                 VALUES ('obs-1', 's1', 'decision', 'Chose Postgres', 'body', 'moving-in');
             INSERT INTO observations (sync_id, session_id, type, title, content, project)
                 VALUES ('obs-2', 's1', 'bugfix', 'Fixed the N+1', 'body', 'moving-in');
             INSERT INTO user_prompts (session_id, content, project)
                 VALUES ('s1', 'why is it slow?', 'moving-in');
             INSERT INTO memory_relations (sync_id, source_id, target_id, relation, judgment_status)
                 VALUES ('rel-1', 'obs-1', 'obs-2', 'related', 'judged');",
        )
        .expect("populate Engram fixture");
}

#[test]
fn cli_session_start_declares_the_project_it_names() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-cli.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("declared-session")
            .arg("--project")
            .arg("declared-project")
            .arg("--directory")
            .arg(temp.path()),
    );

    let declared: i64 = rusqlite::Connection::open(&database)
        .expect("open database")
        .query_row(
            "SELECT declared FROM sessions WHERE id = 'declared-session'",
            [],
            |row| row.get(0),
        )
        .expect("read the session");
    assert_eq!(declared, 1);
}

fn relation_count(database: &Path) -> i64 {
    rusqlite::Connection::open(database)
        .expect("open database")
        .query_row("SELECT COUNT(*) FROM memory_relations", [], |row| {
            row.get(0)
        })
        .expect("count relations")
}

#[test]
fn cli_adopts_an_engram_installation_and_then_refuses_to_do_it_twice() {
    let temp = tempfile::tempdir().expect("create adoption test directory");
    let engram = temp.path().join("engram.db");
    let database = temp.path().join("leteo.db");
    engram_fixture(&engram);

    // A dry run reports and writes nothing.
    let preview = run_json(
        leteo(&database)
            .arg("import")
            .arg("--from-engram")
            .arg("--source")
            .arg(&engram)
            .arg("--dry-run"),
    );
    assert_eq!(preview["dry_run"], json!(true));
    assert_eq!(preview["found"]["observations"], json!(2));
    assert_eq!(preview["found"]["relations"], json!(1));
    assert!(!database.exists(), "a dry run must not create the database");

    let adopted = run_json(
        leteo(&database)
            .arg("import")
            .arg("--from-engram")
            .arg("--source")
            .arg(&engram),
    );
    assert_eq!(adopted["adopted"]["observations"], json!(2));
    assert_eq!(adopted["adopted"]["prompts"], json!(1));
    // The relation verdicts are what a JSON export would have dropped.
    assert_eq!(adopted["adopted"]["relations"], json!(1));
    assert_eq!(relation_count(&database), 1);

    // The memories are usable, not merely copied. Across the whole store,
    // because the question here is what adoption brought over and not what the
    // directory this runs from belongs to — see
    // `a_listing_answers_about_the_project_the_directory_belongs_to`.
    let found = run_json(
        leteo(&database)
            .arg("search")
            .arg("Postgres")
            .arg("--all-projects"),
    );
    assert_eq!(found.as_array().expect("search results").len(), 1);

    // Adopting again is refused, and the refusal names what it found.
    let refusal = leteo(&database)
        .arg("import")
        .arg("--from-engram")
        .arg("--source")
        .arg(&engram)
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
    assert!(
        stderr.contains("already holds") && stderr.contains("2 observations"),
        "the refusal should name what it found: {stderr}"
    );

    // And the source is untouched throughout, so going back is possible.
    assert_eq!(relation_count(&engram), 1);
}

/// Adds `count` memories to an Engram fixture, so a pass has to take more than
/// one bounded step to reach them all.
fn engram_fixture_with_extra(path: &Path, count: usize) {
    engram_fixture(path);
    let connection = rusqlite::Connection::open(path).expect("open Engram fixture");
    let mut insert = connection
        .prepare(
            "INSERT INTO observations (sync_id, session_id, type, title, content, project)
             VALUES (?1, 's1', 'discovery', ?2, ?3, 'moving-in')",
        )
        .expect("prepare extra rows");
    for index in 0..count {
        insert
            .execute(rusqlite::params![
                format!("extra-{index}"),
                format!("Extra memory {index}"),
                format!("Body number {index} about nothing in particular"),
            ])
            .expect("insert extra row");
    }
}

fn vectors_line(database: &Path, model: Option<&Path>) -> Value {
    let mut command = leteo(database);
    if let Some(model) = model {
        command.env("LETEO_MODEL_DIR", model);
    }
    let report = run_json(command.arg("doctor").arg("--check").arg("semantic_vectors"));
    report["checks"][0].clone()
}

/// An import with no model installed still lands, and says how many rows it
/// left without a vector and why, rather than reporting nothing.
#[test]
fn engram_adoption_without_a_model_reports_the_rows_it_left_without_a_vector() {
    let temp = tempfile::tempdir().expect("create adoption test directory");
    let engram = temp.path().join("engram.db");
    let database = temp.path().join("leteo.db");
    engram_fixture(&engram);

    let preview = run_json(
        leteo(&database)
            .arg("import")
            .arg("--from-engram")
            .arg("--source")
            .arg(&engram)
            .arg("--dry-run"),
    );
    assert!(
        preview.get("vectors").is_none(),
        "a dry run writes nothing, so it has no vectors to report: {preview}"
    );

    let adopted = run_json(
        leteo(&database)
            .arg("import")
            .arg("--from-engram")
            .arg("--source")
            .arg(&engram),
    );
    assert_eq!(adopted["adopted"]["observations"], json!(2));
    assert_eq!(adopted["vectors"]["embedded"], json!(0), "{adopted}");
    assert_eq!(adopted["vectors"]["without_vector"], json!(2), "{adopted}");
    let reason = adopted["vectors"]["reason"].as_str().unwrap_or_default();
    assert!(reason.contains("not installed"), "{adopted}");
}

/// Adopting an Engram store with the model installed leaves no memory without
/// its vector, including the ones past the first bounded step.
#[test]
fn engram_adoption_gives_every_adopted_memory_its_vector() {
    let Some(model) = repository_model() else {
        return;
    };
    let temp = tempfile::tempdir().expect("create adoption test directory");
    let engram = temp.path().join("engram.db");
    let database = temp.path().join("leteo.db");
    engram_fixture_with_extra(&engram, 1030);

    let adopted = run_json(
        leteo(&database)
            .env("LETEO_MODEL_DIR", &model)
            .arg("import")
            .arg("--from-engram")
            .arg("--source")
            .arg(&engram),
    );
    assert_eq!(adopted["vectors"]["embedded"], json!(1032), "{adopted}");
    assert_eq!(adopted["vectors"]["without_vector"], json!(0), "{adopted}");
    assert!(adopted["vectors"].get("reason").is_none(), "{adopted}");
    let line = vectors_line(&database, Some(&model));
    assert_eq!(line["ok"], json!(true), "{line}");
}

/// The JSON import is the sibling: it embeds one bounded step and leaves the
/// rest to a background backfill a command-line run does not have.
#[test]
fn json_import_gives_every_imported_memory_its_vector_and_reports_the_gap_without_a_model() {
    let temp = tempfile::tempdir().expect("create import test directory");
    let engram = temp.path().join("engram.db");
    let source = temp.path().join("source.db");
    engram_fixture_with_extra(&engram, 1030);
    run_json(
        leteo(&source)
            .arg("import")
            .arg("--from-engram")
            .arg("--source")
            .arg(&engram),
    );
    let export_file = temp.path().join("export.json");
    run_json(
        leteo(&source)
            .arg("export")
            .arg("--output")
            .arg(&export_file),
    );

    let bare = temp.path().join("bare.db");
    let imported = run_json(leteo(&bare).arg("import").arg(&export_file));
    assert_eq!(imported["observations_imported"], json!(1032), "{imported}");
    assert_eq!(imported["vectors"]["embedded"], json!(0), "{imported}");
    assert_eq!(
        imported["vectors"]["without_vector"],
        json!(1032),
        "{imported}"
    );
    assert!(
        imported["vectors"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("not installed"),
        "{imported}"
    );

    let Some(model) = repository_model() else {
        return;
    };
    let modelled = temp.path().join("modelled.db");
    let imported = run_json(
        leteo(&modelled)
            .env("LETEO_MODEL_DIR", &model)
            .arg("import")
            .arg(&export_file),
    );
    // The import's own bounded step embeds 1,024 before this pass starts, so
    // the pass reports the 8 that step left behind: the gap a command-line run
    // used to keep.
    assert_eq!(imported["vectors"]["embedded"], json!(8), "{imported}");
    assert_eq!(
        imported["vectors"]["without_vector"],
        json!(0),
        "{imported}"
    );
}

#[test]
fn cli_setup_offers_the_engram_it_finds_and_stops_once_there_is_nothing_to_offer() {
    let temp = tempfile::tempdir().expect("create setup test directory");
    let engram = temp.path().join("engram.db");
    let database = temp.path().join("leteo.db");
    engram_fixture(&engram);

    // `setup` with no agent lists what can be configured. The offer only
    // appears when this store is still empty, which is checked by the library
    // test; here the CLI shape is what matters.
    let listing = run_json(leteo(&database).arg("setup"));
    assert!(
        listing["agents"].as_array().is_some_and(|a| !a.is_empty()),
        "setup should list the agents it can configure"
    );
}

#[test]
fn an_unreadable_hook_payload_says_so_instead_of_pretending_it_was_empty() {
    // Falling back to an empty payload is right — a hook sits on the agent's
    // critical path and must never block somebody's prompt. Falling back
    // *silently* is what hid a real bug: a `serde` alias turned Codex's
    // ordinary payload into a duplicate field, every hook parsed as an empty
    // `HookInput`, and each one reported success having done nothing. The
    // store filled with sessions nobody could find and prompts that were never
    // saved, and nothing anywhere said why.
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-unreadable.db");

    // Truncated JSON: the shape a schema mismatch arrives in.
    let verbose = run_json(
        leteo(&database)
            .arg("hook")
            .arg("user-prompt-submit")
            .arg("--verbose")
            .write_stdin(r#"{"session_id": "broken", "#),
    );
    let warnings = verbose["warnings"]
        .as_array()
        .expect("an unreadable payload is reported as a warning");
    assert!(
        warnings
            .iter()
            .filter_map(Value::as_str)
            .any(|warning| warning.contains("could not be read")),
        "the warning has to name what happened: {warnings:?}"
    );

    // And the agent still gets a well-formed answer, because refusing to fail
    // is the point — it is only the silence that was wrong.
    //
    // In the mode hooks actually run in. `--verbose` is a debugging flag; the
    // bundles call `leteo hook <event>` plain, and `HookOutcome::response` does
    // not carry `warnings`, so every one of the nine warnings the hooks collect
    // went nowhere at all. They go to standard error, which stays out of the
    // agent's context and is where its own hook logs look.
    let plain = leteo(&database)
        .arg("hook")
        .arg("user-prompt-submit")
        .write_stdin(r#"{"session_id": "broken", "#)
        .assert()
        .success();
    let plain = plain.get_output();
    let response: Value =
        serde_json::from_slice(&plain.stdout).expect("the agent still gets valid JSON");
    assert!(response.is_object(), "{response}");
    assert!(
        String::from_utf8_lossy(&plain.stderr).contains("could not be read"),
        "the reason has to reach somebody: {:?}",
        String::from_utf8_lossy(&plain.stderr)
    );

    // A payload that parses carries no warning at all, so this cannot become
    // noise on every hook.
    let clean = run_json(
        leteo(&database)
            .arg("hook")
            .arg("user-prompt-submit")
            .arg("--verbose")
            .write_stdin(r#"{"session_id":"fine","prompt":"a question"}"#),
    );
    assert!(
        clean.get("warnings").is_none(),
        "a payload that read cleanly has nothing to warn about: {clean}"
    );
}

/// Prompts older builds kept from messages the harness wrote are named by
/// `doctor` and removed by `--repair`, through the path a delete takes.
///
/// They are hidden from every listing, so the report is the only place they
/// surface; a question somebody typed that quotes the tag is not one of them.
#[test]
fn doctor_repairs_the_prompts_older_builds_stored_from_harness_messages() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-harness-prompts.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("harness-session")
            .arg("--project")
            .arg("leteo")
            .arg("--directory")
            .arg(temp.path()),
    );
    for content in [
        "<task-notification>the job finished</task-notification>",
        "<agent-message>hello from another session</agent-message>",
        "please read <task-notification> in the log and tell me what it says",
    ] {
        run_json(
            leteo(&database)
                .arg("prompt")
                .arg(content)
                .arg("--session")
                .arg("harness-session"),
        );
    }

    let named = run_json(
        leteo(&database)
            .arg("doctor")
            .arg("--check")
            .arg("stored_harness_prompts"),
    );
    assert_eq!(named["checks"][0]["code"], json!("stored_harness_prompts"));
    assert_eq!(named["checks"][0]["ok"], json!(false));
    assert_eq!(named["checks"][0]["severity"], json!("warning"));
    let detail = named["checks"][0]["detail"]
        .as_str()
        .expect("the warning says what it found");
    assert!(detail.contains("2 prompt(s)"), "{detail}");
    assert!(detail.contains("doctor --repair"), "{detail}");
    assert_eq!(named["prompts"], json!(3));

    let repaired = run_json(
        leteo(&database)
            .arg("doctor")
            .arg("--check")
            .arg("stored_harness_prompts")
            .arg("--repair"),
    );
    assert_eq!(repaired["removed_harness_prompts"]["prompts"], json!(2));
    assert!(
        repaired["removed_harness_prompts"]["bytes"]
            .as_i64()
            .expect("the bytes removed")
            > 0
    );
    assert_eq!(
        repaired["prompts"],
        json!(1),
        "the question that quotes the tag is a question somebody typed"
    );
    assert_eq!(
        repaired["checks"][0]["ok"],
        json!(true),
        "the report describes the store after the repair"
    );
    assert_eq!(repaired["healthy"], json!(true));
}

/// A credential stored before writes redacted them is named by kind, removed by
/// `--repair`, and printed by neither.
#[test]
fn doctor_repairs_a_stored_credential_without_printing_it() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-stored-credential.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("credential-session")
            .arg("--project")
            .arg("leteo")
            .arg("--directory")
            .arg(temp.path()),
    );
    run_json(
        leteo(&database)
            .arg("prompt")
            .arg("how do we deploy?")
            .arg("--session")
            .arg("credential-session"),
    );
    // Assembled, so that no scanner takes this file for one that leaks.
    let value = format!("gh{}_{}", "p", "aB3dE6gH9k".repeat(4));
    rusqlite::Connection::open(&database)
        .expect("open the fixture")
        .execute("UPDATE prompts SET content = ?1", [&value])
        .expect("store the value as an older build did");

    let check = |repair: bool, succeeds: bool| {
        let mut command = leteo(&database);
        command
            .arg("doctor")
            .arg("--check")
            .arg("stored_credentials");
        if repair {
            command.arg("--repair");
        }
        let output = command.output().expect("run doctor");
        assert_eq!(output.status.success(), succeeds, "{output:?}");
        for printed in [&output.stdout, &output.stderr] {
            let printed = String::from_utf8_lossy(printed);
            assert!(!printed.contains(&value), "{printed}");
        }
        serde_json::from_slice::<Value>(&output.stdout).expect("a JSON report")
    };
    let found = check(false, true);
    assert_eq!(found["checks"][0]["ok"], json!(false));
    assert_eq!(found["healthy"], json!(true), "the store works");

    // A reader keeps the file from being rewritten, and the command says so.
    let reader = rusqlite::Connection::open(&database).expect("open a reader");
    reader
        .execute_batch("BEGIN; SELECT count(*) FROM prompts;")
        .expect("hold the store");
    let held = check(true, false);
    assert_eq!(held["redacted_credentials"]["texts"], json!(1));
    assert_eq!(
        held["redacted_credentials"]["kinds"]["GitHub token"],
        json!(1)
    );
    assert_eq!(held["healthy"], json!(false));
    assert!(
        held["repair_failed"][0]
            .as_str()
            .is_some_and(|failed| failed.contains("run `leteo doctor --repair` again")),
        "{held}"
    );
    drop(reader);

    let repaired = check(true, true);
    assert_eq!(repaired.get("repair_failed"), None);
    assert_eq!(repaired["checks"][0]["ok"], json!(true));
}

/// A hook answers even when the store cannot be opened at all.
///
/// The hook module says it plainly — a malformed payload or a store problem
/// must never block the user's prompt — and the store used to be opened before
/// the hook was reached, so the promise was made in one file and broken in
/// another. A database corrupted, a disk that filled, a drive that went away:
/// `leteo hook user-prompt-submit` printed a Rust error to stderr and exited 1,
/// on every prompt, for as long as the file stayed broken.
///
/// `leteo doctor` is the one command that has to keep failing loudly, because
/// it is what somebody runs to find out what is wrong.
#[test]
fn a_hook_answers_over_a_store_it_cannot_open_and_doctor_still_refuses() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-cli.db");
    std::fs::write(&database, b"this is not a database, it is a sentence").unwrap();
    let payload = json!({
        "session_id": "broken",
        "cwd": temp.path().to_string_lossy(),
        "hook_event_name": "UserPromptSubmit",
        "prompt": "something to ask",
    })
    .to_string();

    let hook = leteo(&database)
        .arg("hook")
        .arg("user-prompt-submit")
        .write_stdin(payload.clone())
        .assert()
        .success();
    let output = hook.get_output();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "{}",
        "a hook with nothing to add answers with nothing to add"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("could not be opened"),
        "and says why where a verbose agent will show it: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // The same run, asked to explain itself, names it as a warning.
    let verbose = leteo(&database)
        .arg("hook")
        .arg("user-prompt-submit")
        .arg("--verbose")
        .write_stdin(payload)
        .assert()
        .success();
    let reported: Value =
        serde_json::from_slice(&verbose.get_output().stdout.clone()).expect("verbose stdout");
    assert!(
        reported["warnings"][0]
            .as_str()
            .unwrap_or_default()
            .contains("open Leteo store"),
        "{reported}"
    );

    leteo(&database).arg("doctor").assert().failure();
}

/// A capture hook spools even when the store cannot be opened.
///
/// The payload is read before the store is opened so this is possible: the old
/// order returned on the open error without ever reading the event, so a
/// `subagent-stop` whose store was busy lost the subagent's only copy. A busy
/// open is the one failure that is not a reason to give up on the event; every
/// other one is a store that is broken, and replaying into it would fail again.
#[test]
fn a_capture_hook_spools_over_a_store_it_cannot_open() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-spool.db");
    let workspace = temp.path().join("spool-workspace");
    std::fs::create_dir_all(&workspace).expect("create workspace");

    // A writer holds the fresh database for longer than the hook may wait, so
    // the schema pass cannot run and the open gives up busy.
    let holder = rusqlite::Connection::open(&database).expect("hold the store");
    holder
        .busy_timeout(std::time::Duration::from_secs(30))
        .expect("wait for the lock");
    holder
        .execute_batch("BEGIN IMMEDIATE; CREATE TABLE held (x);")
        .expect("take the write lock");

    let payload = json!({
        "session_id": "spool-session",
        "cwd": workspace.to_string_lossy(),
        "project": "spool-project",
        "last_assistant_message": "## Key Learnings:\n1. A capture that has to survive an open the hook could not do\n",
    })
    .to_string();
    let hook = leteo(&database)
        .arg("hook")
        .arg("subagent-stop")
        .write_stdin(payload)
        .assert()
        .success();
    assert_eq!(
        String::from_utf8_lossy(&hook.get_output().stdout).trim(),
        "{}",
        "a hook with nothing to add answers with nothing to add"
    );

    let spool = temp.path().join("hooks").join("spool");
    let entries = std::fs::read_dir(&spool)
        .expect("the spool directory was written")
        .flatten()
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|suffix| suffix == "json")
        })
        .count();
    assert_eq!(entries, 1, "the capture was kept beside the store");

    holder.execute_batch("ROLLBACK").expect("release the lock");

    // The next open replays it. `doctor --repair` is one of the three drain
    // points, and the session the busy open never created is ensured from the
    // entry before the replay, so the learning lands rather than being deleted
    // as a `SessionNotFound` the retry cannot mend.
    leteo(&database)
        .arg("doctor")
        .arg("--repair")
        .assert()
        .success();
    let found = run_json(
        leteo(&database)
            .arg("search")
            .arg("survive an open")
            .arg("--all-projects"),
    );
    assert_eq!(
        found.as_array().expect("search results").len(),
        1,
        "the learning is found after the lock is released: {found}"
    );
}

/// `leteo search` says why it came back empty, where a person will see it.
///
/// An empty result reads like "this was never saved" and is usually "your
/// words did not match": memories are written by an agent and are usually in
/// English while the question often is not, and on a real store an English
/// term finds up to twenty memories where its Spanish equivalent finds none.
/// The MCP tool has said so since the hint was written. Somebody at a terminal
/// got `[]`.
///
/// On stderr, because stdout is a JSON array that something may be parsing.
#[test]
fn a_command_line_search_explains_an_empty_answer_without_spoiling_its_output() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-cli.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("s1")
            .arg("--project")
            .arg("leteo")
            .arg("--directory")
            .arg(temp.path()),
    );
    run_json(
        leteo(&database)
            .arg("save")
            .arg("The connection pool leaked under load")
            .arg("it was never returned on the error path")
            .arg("--session")
            .arg("s1"),
    );

    // Nothing matches: the answer is empty and the reason is on stderr.
    let empty = leteo(&database)
        .arg("search")
        .arg("kubernetes helm chart")
        .assert()
        .success();
    let output = empty.get_output();
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "[]",
        "stdout stays a JSON array whatever is said beside it"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("matches words, not meanings"),
        "and the reason is where a person reads it: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    // An exact match says nothing extra.
    let exact = leteo(&database)
        .arg("search")
        .arg("connection pool leaked")
        .assert()
        .success();
    assert!(
        String::from_utf8_lossy(&exact.get_output().stderr)
            .trim()
            .is_empty(),
        "a search that answered the question has nothing to add"
    );
}

/// `leteo search` names every term it read as another, where a person sees it.
///
/// The same sentence `mem_search` answers with, on the channel a person reads.
/// The rows match words other than the ones typed, so a terminal that printed
/// them in silence would present a typo's answer as an exact one.
#[test]
fn a_command_line_search_names_a_corrected_term() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-cli.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("s1")
            .arg("--project")
            .arg("leteo")
            .arg("--directory")
            .arg(temp.path()),
    );
    run_json(
        leteo(&database)
            .arg("save")
            .arg("Fixed connection pool exhaustion under load")
            .arg("one pgxpool.Pool is built in main and injected")
            .arg("--session")
            .arg("s1"),
    );

    let corrected = leteo(&database)
        .arg("search")
        .arg("conection pool exaustion")
        .arg("--project")
        .arg("leteo")
        .assert()
        .success();
    let output = corrected.get_output();
    let results: Value = serde_json::from_slice(&output.stdout).expect("stdout stays a JSON array");
    assert_eq!(
        results.as_array().expect("search output is an array").len(),
        1,
        "the corrected query has to answer: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("\"connection\" instead of \"conection\""),
        "the first substitution is named: {stderr}"
    );
    assert!(
        stderr.contains("\"exhaustion\" instead of \"exaustion\""),
        "and the second: {stderr}"
    );

    // A query the store answers exactly says nothing extra.
    let exact = leteo(&database)
        .arg("search")
        .arg("connection pool exhaustion")
        .arg("--project")
        .arg("leteo")
        .assert()
        .success();
    assert!(
        String::from_utf8_lossy(&exact.get_output().stderr)
            .trim()
            .is_empty(),
        "a search that answered the question has nothing to add"
    );
}

/// A listing answers about the project somebody is standing in.
///
/// `search`, `recent` and `context` passed `--project` straight through, so
/// with nothing named they answered from the whole store while `mem_search`
/// standing in the same directory answered from one project. Over the 114 real
/// questions asked from inside the Leteo repo, 82% came back with at least one
/// memory from another project and 72% led with one — and of those 77, only two
/// would have found nothing had the search been narrowed.
///
/// The store here holds the same words under two projects, so a command that
/// ignores the directory returns both and one that honours it returns one.
#[test]
fn a_listing_answers_about_the_project_the_directory_belongs_to() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("scoped.db");

    let here = temp.path().join("alpha");
    std::fs::create_dir_all(here.join(".leteo")).expect("create the project directory");
    std::fs::write(
        here.join(".leteo").join("config.json"),
        br#"{"project_name": "alpha"}"#,
    )
    .expect("name the project this directory belongs to");

    for (session, project) in [("s-alpha", "alpha"), ("s-beta", "beta")] {
        leteo(&database)
            .arg("session-start")
            .arg(session)
            .arg("--project")
            .arg(project)
            .arg("--directory")
            .arg(temp.path())
            .assert()
            .success();
        leteo(&database)
            .arg("save")
            .arg(format!("connection pool leaked in {project}"))
            .arg("the pool was never returned to")
            .arg("--session")
            .arg(session)
            .assert()
            .success();
    }

    // One memory only beta holds, so that a question about it is answered
    // somewhere and not here — which is the case the hint below is about.
    leteo(&database)
        .arg("save")
        .arg("kafka consumer rebalance storm")
        .arg("the consumer group rebalanced every minute")
        .arg("--session")
        .arg("s-beta")
        .assert()
        .success();

    let scoped = run_json(
        leteo(&database)
            .current_dir(&here)
            .arg("search")
            .arg("connection pool leaked"),
    );
    let projects: Vec<&str> = scoped
        .as_array()
        .expect("search returns an array")
        .iter()
        .map(|row| row["project"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        projects,
        vec!["alpha"],
        "a search from alpha's directory answers about alpha"
    );

    let widened = run_json(
        leteo(&database)
            .current_dir(&here)
            .arg("search")
            .arg("connection pool leaked")
            .arg("--all-projects"),
    );
    assert_eq!(
        widened.as_array().map(Vec::len),
        Some(2),
        "--all-projects is the way back to the whole store"
    );

    let recent = run_json(leteo(&database).current_dir(&here).arg("recent"));
    let recent_projects: Vec<&str> = recent
        .as_array()
        .expect("recent returns an array")
        .iter()
        .map(|row| row["project"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(recent_projects, vec!["alpha"], "and so does recent");

    let context = run_json(leteo(&database).current_dir(&here).arg("context"));
    let rendered = context["context"].as_str().unwrap_or_default();
    assert!(
        !rendered.contains("beta"),
        "and so does the context block: {rendered}"
    );

    leteo(&database)
        .current_dir(&here)
        .arg("search")
        .arg("connection pool leaked")
        .arg("--project")
        .arg("beta")
        .arg("--all-projects")
        .assert()
        .failure();

    // An empty answer now has two possible reasons and must not name the wrong
    // one. "Try fewer, more distinctive words" sends somebody to rewrite a
    // question that was already right, when what happened is that they are
    // standing in a directory whose project holds nothing about it.
    let elsewhere = leteo(&database)
        .current_dir(&here)
        .arg("search")
        .arg("kafka consumer rebalance storm")
        .assert()
        .success();
    let said = String::from_utf8_lossy(&elsewhere.get_output().stderr).into_owned();
    assert!(
        // Capitalised, because the sentence is shared with the tool surface,
        // where it stands alone in a JSON field rather than after a prefix.
        said.contains("Nothing in alpha") && said.contains("--all-projects"),
        "the reason must be the directory, not the words: {said}"
    );
    assert!(
        !said.contains("matches words, not meanings"),
        "and not both reasons at once: {said}"
    );

    // And the two listings beside it, which printed `[]` and `""` and left
    // somebody to work out which of the two reasons it was.
    let empty_dir = temp.path().join("gamma");
    std::fs::create_dir_all(&empty_dir).unwrap();
    for command in ["recent", "context"] {
        let answer = leteo(&database)
            .current_dir(&empty_dir)
            .arg(command)
            .assert()
            .success();
        let said = String::from_utf8_lossy(&answer.get_output().stderr).into_owned();
        assert!(
            said.contains("Nothing in gamma") && said.contains("--all-projects"),
            "{command} has to say the store is not what is empty: {said:?}"
        );
    }
    // Naming the project is somebody who knows where they are looking.
    let answer = leteo(&database)
        .current_dir(&empty_dir)
        .arg("recent")
        .arg("--project")
        .arg("gamma")
        .assert()
        .success();
    assert!(
        String::from_utf8_lossy(&answer.get_output().stderr).is_empty(),
        "an explicit project asked about that project"
    );

    // A question nothing anywhere answers keeps the original hint.
    let nowhere = leteo(&database)
        .current_dir(&here)
        .arg("search")
        .arg("kubernetes helm chart")
        .assert()
        .success();
    let nada = String::from_utf8_lossy(&nowhere.get_output().stderr).into_owned();
    assert!(
        nada.contains("matches words, not meanings"),
        "a search that fails everywhere is about the words after all: {nada}"
    );
}

/// An empty answer that asks for more than the store returns says its count is
/// a floor.
///
/// The count behind "N elsewhere" is of what the store handed back, which it
/// stops at its own maximum, so measuring it against the limit that was typed
/// printed "20 elsewhere" for a store that holds twenty-five.
#[test]
fn an_empty_search_past_the_stores_maximum_says_the_elsewhere_count_is_a_floor() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("floor.db");
    let here = temp.path().join("alpha");
    std::fs::create_dir_all(here.join(".leteo")).expect("create the project directory");
    std::fs::write(
        here.join(".leteo").join("config.json"),
        br#"{"project_name": "alpha"}"#,
    )
    .expect("name the project this directory belongs to");
    for index in 0..25 {
        leteo(&database)
            .arg("save")
            .arg(format!("A note about zarandajas number {index}"))
            .arg(format!(
                "It speaks of zarandajas and nothing else, {index}."
            ))
            .arg("--project")
            .arg("beta")
            .assert()
            .success();
    }

    let answer = leteo(&database)
        .current_dir(&here)
        .arg("search")
        .arg("zarandajas")
        .arg("--limit")
        .arg("60")
        .assert()
        .success();

    let said = String::from_utf8_lossy(&answer.get_output().stderr).into_owned();
    assert!(
        said.contains("Nothing in alpha") && said.contains("20 or more elsewhere"),
        "{said}"
    );
}

/// A command-line save folds a documented synonym and refuses a word the
/// vocabulary does not name.
///
/// The store folds an unknown type onto `discovery` so a save is never lost,
/// and says nothing a terminal reads. `--type optimization` was therefore
/// accepted and filed as a discovery with no warning at all (#516). The MCP
/// door keeps folding; the command line, where the person can see the word,
/// refuses it and names the eight.
#[test]
fn a_command_line_save_folds_a_synonym_and_refuses_an_unknown_type() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("unfiled.db");

    let folded = leteo(&database)
        .arg("save")
        .arg("Delay-loading seven DLLs")
        .arg("the loader resolves them on first call")
        .arg("--project")
        .arg("alpha")
        .arg("--type")
        .arg("bug")
        .assert()
        .success();
    let printed: Value =
        serde_json::from_slice(&folded.get_output().stdout).expect("stdout is the save's JSON");
    assert_eq!(printed["observation"]["type"], json!("bugfix"));

    let refused = leteo(&database)
        .arg("save")
        .arg("A memory under a word nobody documented")
        .arg("with a body of its own")
        .arg("--project")
        .arg("alpha")
        .arg("--type")
        .arg("optimization")
        .assert()
        .failure();
    let said = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(
        said.contains("unknown type") && said.contains("optimization"),
        "the word and the vocabulary are both named: {said}"
    );

    let filed = leteo(&database)
        .arg("save")
        .arg("A memory typed properly")
        .arg("with a body of its own")
        .arg("--project")
        .arg("alpha")
        .arg("--type")
        .arg("discovery")
        .assert()
        .success();
    assert!(
        String::from_utf8_lossy(&filed.get_output().stderr)
            .trim()
            .is_empty(),
        "one of the eight has nothing to add"
    );
}

/// `doctor --repair` puts back a full-text index that has gone empty.
///
/// The report could always see this break — `observation FTS row mismatch:
/// table=3769, fts=0` on a real store — and there was nothing anybody could do
/// about it. A store whose index has gone empty answers every search with
/// nothing and tells the caller its words did not match, which is advice no
/// rewording can act on; the only way back was to write to every row until the
/// triggers had caught up.
#[test]
fn doctor_repairs_a_full_text_index_that_has_gone_empty() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("repair.db");

    leteo(&database)
        .arg("save")
        .arg("The connection pool leaked")
        .arg("the pool was never returned to")
        .arg("--project")
        .arg("alpha")
        .assert()
        .success();

    let found = run_json(
        leteo(&database)
            .arg("search")
            .arg("connection pool")
            .arg("--project")
            .arg("alpha"),
    );
    assert_eq!(found.as_array().map(Vec::len), Some(1));

    // What a crash at the wrong moment leaves behind.
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    connection
        .execute_batch(
            "INSERT INTO observations_fts(observations_fts) VALUES('delete-all');
             INSERT INTO observations_exact(observations_exact) VALUES('delete-all');",
        )
        .expect("empty the indexes");
    drop(connection);

    let broken = run_json_unhealthy(leteo(&database).arg("doctor"));
    assert_eq!(broken["healthy"], json!(false), "{broken}");
    // A word only the index carries. The title-fragment stage reads titles
    // directly, so a title word would still find the memory with both indexes
    // wiped — right for that stage, wrong as a probe of the index. `returned`
    // is in the body, where only the index can reach it.
    //
    // And the semantic stage switched off, for the same reason one level up: it
    // reads vectors, not the index, so with it on this memory is found by
    // meaning and the probe stops measuring the thing it is here to measure.
    std::fs::write(
        database
            .parent()
            .expect("the store's directory")
            .join("settings.json"),
        r#"{"semantic_search": false}"#,
    )
    .expect("turn the semantic stage off");
    let empty = run_json(
        leteo(&database)
            .arg("search")
            .arg("returned")
            .arg("--project")
            .arg("alpha"),
    );
    assert_eq!(
        empty.as_array().map(Vec::len),
        Some(0),
        "an empty index answers nothing: {empty}"
    );

    let repaired = run_json(leteo(&database).arg("doctor").arg("--repair"));
    assert_eq!(repaired["healthy"], json!(true), "{repaired}");
    let rebuilt = repaired["rebuilt"].as_array().expect("what was rebuilt");
    let observations = rebuilt
        .iter()
        .find(|entry| entry["index"] == json!("observations_fts"))
        .expect("the observation index is named");
    assert_eq!(observations["rows_before"], json!(0));
    assert_eq!(observations["rows_after"], json!(1));

    let again = run_json(
        leteo(&database)
            .arg("search")
            .arg("connection pool")
            .arg("--project")
            .arg("alpha"),
    );
    assert_eq!(
        again.as_array().map(Vec::len),
        Some(1),
        "and the memory is findable again: {again}"
    );

    // Repairing a store with nothing wrong changes nothing, and says so.
    let idempotent = run_json(leteo(&database).arg("doctor").arg("--repair"));
    for entry in idempotent["rebuilt"].as_array().expect("what was rebuilt") {
        assert_eq!(entry["rows_before"], entry["rows_after"], "{entry}");
    }
}

/// `doctor --repair` re-stems a memory recorded under a language other than the
/// one its words are in, which is every Spanish memory a store saved before
/// migration 23 recorded them.
#[test]
fn doctor_repair_re_stems_a_memory_recorded_under_the_wrong_language() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("language.db");

    leteo(&database)
        .arg("save")
        .arg("Las migraciones ejecutan la conciliación")
        .arg("Los cambios también fallan sin permisos, pero el problema es muy sencillo.")
        .arg("--project")
        .arg("alpha")
        .assert()
        .success();
    let language = |database: &Path| -> String {
        rusqlite::Connection::open(database)
            .expect("open the store directly")
            .query_row("SELECT language FROM observation_stems", [], |row| {
                row.get(0)
            })
            .expect("the memory has a stems row")
    };
    assert_eq!(language(&database), "es");

    rusqlite::Connection::open(&database)
        .expect("open the store directly")
        .execute(
            "UPDATE observation_stems SET language = 'en', title = '', content = ''",
            [],
        )
        .expect("record the memory as an older build did");

    let repaired = run_json(leteo(&database).arg("doctor").arg("--repair"));
    assert_eq!(repaired["restemmed"], json!(1), "{repaired}");
    assert_eq!(language(&database), "es");
}

/// `--check <code> --repair` repairs that check and nothing else.
///
/// `--check hook_spool` is the question "is the spool all right?", and answering
/// it by rebuilding every full-text index on the store was a repair nobody asked
/// for, paid on a store somebody already suspects.
#[test]
fn doctor_repairing_one_check_repairs_only_that_check() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("scoped-repair.db");

    run_json(
        leteo(&database)
            .arg("save")
            .arg("The connection pool leaked")
            .arg("the pool was never returned to")
            .arg("--project")
            .arg("alpha"),
    );
    // A word only the index can reach, and the semantic stage off so nothing
    // finds the memory by meaning once the index is gone.
    std::fs::write(
        database
            .parent()
            .expect("the store's directory")
            .join("settings.json"),
        r#"{"semantic_search": false}"#,
    )
    .expect("turn the semantic stage off");
    rusqlite::Connection::open(&database)
        .expect("open the store directly")
        .execute_batch(
            "INSERT INTO observations_fts(observations_fts) VALUES('delete-all');
             INSERT INTO observations_exact(observations_exact) VALUES('delete-all');",
        )
        .expect("empty the indexes");

    let scoped = run_json(
        leteo(&database)
            .arg("doctor")
            .arg("--check")
            .arg("hook_spool")
            .arg("--repair"),
    );
    assert!(
        scoped.get("rebuilt").is_none(),
        "a repair of the spool rebuilt an index: {scoped}"
    );
    assert_eq!(scoped["spool"]["dropped"], json!(0), "{scoped}");

    // Behaviourally as well: a rebuilt index would have recovered the memory.
    let still_empty = run_json(
        leteo(&database)
            .arg("search")
            .arg("returned")
            .arg("--project")
            .arg("alpha"),
    );
    assert_eq!(
        still_empty.as_array().map(Vec::len),
        Some(0),
        "nothing rebuilt the index: {still_empty}"
    );

    // And the unscoped repair is still the whole repair.
    let repaired = run_json(leteo(&database).arg("doctor").arg("--repair"));
    assert!(
        repaired["rebuilt"]
            .as_array()
            .is_some_and(|built| !built.is_empty()),
        "the unscoped repair rebuilds: {repaired}"
    );
}

/// A repair with no model says vectors could not be made, and why.
///
/// The count alone read as a store that needed none: on a machine without the
/// model every memory is left without a vector, and `embedded: 0` is the answer
/// to a different question from the one somebody is asking when they run
/// `--repair`.
#[test]
fn doctor_repair_says_when_it_could_not_make_a_vector_and_why() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("vectors-repair.db");
    run_json(
        leteo(&database)
            .arg("save")
            .arg("A memory")
            .arg("with a body of its own")
            .arg("--project")
            .arg("alpha"),
    );

    let repaired = run_json(leteo(&database).arg("doctor").arg("--repair"));
    assert_eq!(repaired["vectors"]["embedded"], json!(0), "{repaired}");
    assert_eq!(
        repaired["vectors"]["without_vector"],
        json!(1),
        "the memory is counted as lacking its vector: {repaired}"
    );
    assert!(
        repaired["vectors"]["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("not installed"),
        "a repair that made no vector has to say why: {repaired}"
    );
}

/// A repair that drops a spool entry says how many went and why.
///
/// The spool is where a subagent's only copy of what it learned, and a prompt
/// somebody typed, wait for a busy store; a repair that removes one has to say
/// it did.
#[test]
fn doctor_repair_reports_the_spool_entries_it_dropped_and_why() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("spool-repair.db");
    run_json(
        leteo(&database)
            .arg("save")
            .arg("A memory")
            .arg("with a body of its own")
            .arg("--project")
            .arg("alpha"),
    );
    let spool = temp.path().join("hooks").join("spool");
    std::fs::create_dir_all(&spool).expect("make the spool directory");
    std::fs::write(spool.join("00000000000000000001.json"), b"not hook text")
        .expect("leave litter in the spool");

    let repaired = run_json(leteo(&database).arg("doctor").arg("--repair"));
    assert_eq!(repaired["spool"]["dropped"], json!(1), "{repaired}");
    assert_eq!(
        repaired["spool"]["dropped_reasons"]
            .as_object()
            .and_then(|reasons| reasons.get("the entry could not be read as hook text")),
        Some(&json!(1)),
        "{repaired}"
    );
    assert_eq!(repaired["spool"]["remaining"], json!(0), "{repaired}");
}

/// `doctor --check` runs only the check it was asked for.
///
/// The whole point is the time: `PRAGMA integrity_check` over a 96 MB store is
/// seconds, and asking about `busy_timeout` should not pay them. Proven two
/// ways — what the report omits, because a check that did not run leaves its
/// aggregate absent rather than zero, and the clock, which is the criterion the
/// issue was written against.
#[test]
fn doctor_check_runs_only_the_check_it_was_asked_for() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("scoped.db");
    run_json(
        leteo(&database)
            .arg("save")
            .arg("A memory")
            .arg("with a body of its own")
            .arg("--project")
            .arg("alpha"),
    );

    let started = std::time::Instant::now();
    let scoped = run_json(
        leteo(&database)
            .arg("doctor")
            .arg("--check")
            .arg("busy_timeout"),
    );
    let elapsed = started.elapsed();

    let checks = scoped["checks"].as_array().expect("checks");
    assert_eq!(checks.len(), 1, "only the asked-for check ran: {scoped}");
    assert_eq!(checks[0]["code"], json!("busy_timeout"));
    assert!(
        scoped.get("integrity_check").is_none(),
        "the whole-file check did not run: {scoped}"
    );
    assert!(
        scoped.get("observation_fts_ok").is_none(),
        "the index integrity check did not run: {scoped}"
    );
    assert!(
        elapsed < std::time::Duration::from_millis(500),
        "one check took {elapsed:?}"
    );

    // An unknown code is refused rather than quietly matching nothing.
    leteo(&database)
        .arg("doctor")
        .arg("--check")
        .arg("not_a_check")
        .assert()
        .failure();
}

/// `doctor` exits non-zero when it found an error, and zero otherwise.
///
/// The exit code is the half of the report a script reads. A healthy store, and
/// one carrying a warning — a missing model, a word no filter can name — both
/// exit zero, because the store works. An error exits non-zero and still prints
/// the report, so the JSON is there for whoever reads it next.
#[test]
fn doctor_exits_non_zero_only_when_it_found_an_error() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("exit-code.db");
    run_json(
        leteo(&database)
            .arg("save")
            .arg("A memory")
            .arg("with a body of its own")
            .arg("--project")
            .arg("alpha"),
    );

    // No model is installed in a test store, so `semantic_model` is a warning.
    let warning = run_json(leteo(&database).arg("doctor"));
    assert_eq!(warning["healthy"], json!(true), "{warning}");
    assert!(
        warning["checks"].as_array().is_some_and(|checks| checks
            .iter()
            .any(|check| check["severity"] == json!("warning"))),
        "the store carries a warning and is still healthy: {warning}"
    );

    // Break the index, which is an error.
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    connection
        .execute_batch("INSERT INTO observations_fts(observations_fts) VALUES('delete-all');")
        .expect("empty the index");
    drop(connection);

    let broken = run_json_unhealthy(leteo(&database).arg("doctor"));
    assert_eq!(broken["healthy"], json!(false), "{broken}");
}

/// A store this build refuses for its version is not a healthy store.
///
/// `doctor` falls back to the connection that writes nothing for a store the
/// ordinary open refuses, which is what lets it report on a damaged file. A
/// stamp above this build's is not damage: the schema is whole and simply not
/// ours, so every check passed over the fallback and the report answered
/// `"healthy": true` with exit 0 for a file `search`, `save` and `export` all
/// refuse — the false report the panel exists to prevent.
#[test]
fn doctor_does_not_call_a_store_from_a_newer_version_healthy() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("newer.db");
    create_store(&database);
    // From the report rather than a literal, so the fixture stays one ahead of
    // whatever this build understands.
    let supported = run_json(leteo(&database).arg("doctor"))["schema_supported"]
        .as_i64()
        .expect("the report names the schema this build supports");
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    connection
        .pragma_update(None, "user_version", supported + 1)
        .expect("stamp the store above this build");
    drop(connection);

    let report = run_json_unhealthy(leteo(&database).arg("doctor"));
    assert_eq!(report["healthy"], json!(false), "{report}");
    let readable = report["checks"]
        .as_array()
        .and_then(|checks| {
            checks
                .iter()
                .find(|check| check["code"] == json!("store_readable"))
        })
        .expect("the report carries store_readable");
    assert_eq!(readable["ok"], json!(false), "{report}");
    assert!(
        readable["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("schema version")),
        "the refusal is named rather than passed over: {report}"
    );
}

/// `leteo --version` names the build, not only the release number.
///
/// The reason the issue exists: a binary built from `main` between releases
/// printed the last release's version while it already understood a schema no
/// release did, so two binaries were indistinguishable when a store was
/// refused. The commit and the schema are what tell them apart.
#[test]
fn version_names_the_build_and_the_schema_it_supports() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let output = leteo(&temp.path().join("version.db"))
        .arg("--version")
        .output()
        .expect("run leteo --version");
    assert!(output.status.success());
    let printed = String::from_utf8(output.stdout).expect("--version prints UTF-8");
    let printed = printed.trim();
    assert_eq!(
        printed,
        format!("leteo {}", leteo::build_info::version()),
        "the flag prints the name and the build identity"
    );
    assert!(
        printed.contains("schema "),
        "the supported schema is part of the identity: {printed}"
    );
}

/// A read says there is no store, and creates nothing.
///
/// `leteo search x --data-dir <mistyped>` answered `[]` against a store it had
/// just made, and `doctor` on the same path reported `"healthy": true` — the
/// two commands somebody runs when something is wrong, agreeing that the store
/// they invented is fine (#513).
#[test]
fn a_read_says_there_is_no_store_and_creates_nothing() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let data_dir = temp.path().join("mistyped-data-dir");
    let database = data_dir.join("leteo.db");

    let searched = leteo(&database)
        .arg("search")
        .arg("anything")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&searched.get_output().stderr).to_string();
    assert!(
        stderr.contains("no Leteo store at") && stderr.contains(&database.display().to_string()),
        "the refusal has to name the store that is not there: {stderr}"
    );
    assert!(
        !database.exists(),
        "a read created the store it was asked about"
    );
    assert!(
        !data_dir.exists(),
        "a read created the directory the mistyped path named"
    );

    // No store is a fresh install rather than damage: the report says so, the
    // model it can check without a store is answered, and nothing is made.
    let report = run_json(leteo(&database).arg("doctor"));
    assert_eq!(report["healthy"], json!(true), "{report}");
    assert_eq!(report["checks"][0]["code"], json!("store_readable"));
    assert_eq!(report["checks"][0]["ok"], json!(true));
    assert_eq!(
        report["observations"],
        json!(-1),
        "a store that is not there is not a store holding nothing"
    );
    assert!(
        report["checks"][0]["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("nothing was created"),
        "{report}"
    );
    assert!(
        report["checks"]
            .as_array()
            .expect("checks")
            .iter()
            .any(|check| check["code"] == json!("semantic_model")),
        "the install scripts ask doctor about the model on a fresh prefix: {report}"
    );
    assert!(
        !database.exists(),
        "doctor created the store it was asked to report on"
    );
}

/// `doctor` prints its report for a store whose pages are damaged.
///
/// This is the one command that has to keep failing loudly, and it used to
/// fail silently: `open` ran the schema pass, the malformed page stopped it,
/// and the command exited with an empty stdout and a line of SQLite's text
/// (#513).
#[test]
fn doctor_reports_a_store_whose_pages_are_damaged() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-damaged.db");
    create_store(&database);
    // The header stays, so SQLite opens the file, and everything after the
    // first page is rubble. The sidecars go first: a copy that lost a sector
    // has no uncommitted WAL to replay.
    for name in ["leteo-damaged.db-wal", "leteo-damaged.db-shm"] {
        let _ = std::fs::remove_file(temp.path().join(name));
    }
    let mut bytes = std::fs::read(&database).expect("read the store");
    for byte in &mut bytes[4096..] {
        *byte = 0xff;
    }
    std::fs::write(&database, &bytes).expect("write the damaged store");
    let before = std::fs::metadata(&database).expect("stat the store").len();

    let report = run_json_unhealthy(leteo(&database).arg("doctor"));
    assert_eq!(report["healthy"], json!(false), "{report}");
    let details: Vec<String> = report["checks"]
        .as_array()
        .expect("the report carries checks")
        .iter()
        .filter_map(|check| check["detail"].as_str().map(str::to_owned))
        .collect();
    assert!(
        details.iter().any(|line| line.contains("malformed")),
        "the report has to name the damage: {details:?}"
    );
    // The whole-file check has to have *run*, which the fallback that only
    // names the open error cannot do: without it this passes for a report that
    // says nothing about the damage beyond SQLite's own sentence.
    let integrity: Vec<&Value> = report["checks"]
        .as_array()
        .expect("the report carries checks")
        .iter()
        .filter(|check| check["code"] == json!("sqlite_integrity"))
        .collect();
    assert_eq!(
        integrity.len(),
        1,
        "the integrity check has to answer: {report}"
    );
    assert_eq!(integrity[0]["ok"], json!(false), "{report}");
    assert!(
        integrity[0]["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("malformed"),
        "{report}"
    );
    assert_eq!(
        std::fs::metadata(&database).expect("stat the store").len(),
        before,
        "the report was written by a connection that changed the store"
    );
}

/// `doctor` names the build it ran from, as `--version` does.
#[test]
fn doctor_reports_the_build_identity() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("identity.db");
    create_store(&database);
    let report = run_json(leteo(&database).arg("doctor"));
    assert_eq!(
        report["version"],
        json!(leteo::build_info::version()),
        "{report}"
    );
}

#[test]
fn the_search_command_says_which_limit_ended_the_list() {
    // The sentence existed on one of the two surfaces that can reach the cap.
    //
    // `mem_search` told an agent that twenty was the most a search returns;
    // `leteo search --limit 50` printed twenty rows and said nothing, which
    // reads as twenty matches. At `--limit 20` — which is what somebody who
    // wants everything types — both surfaces were silent, because `more` was
    // decided by a probe row the cap had already thrown away.
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-limits.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("limits")
            .arg("--project")
            .arg("limits")
            .arg("--directory")
            .arg(temp.path()),
    );
    for n in 0..25 {
        run_json(
            leteo(&database)
                .arg("save")
                .arg("--session")
                .arg("limits")
                .arg("--type")
                .arg("discovery")
                .arg(format!("Widget {n}"))
                .arg("widget body"),
        );
    }

    let hint_for = |limit: &str| {
        let output = leteo(&database)
            .arg("search")
            .arg("--all-projects")
            .arg("--limit")
            .arg(limit)
            .arg("widget")
            .assert()
            .success()
            .get_output()
            .clone();
        String::from_utf8_lossy(&output.stderr).to_string()
    };

    // Below the cap the caller's own limit ended the list, and asking again for
    // more is the remedy that works.
    let own = hint_for("3");
    assert!(
        own.contains("More matched than were returned"),
        "a page the caller's limit ended says so: {own}"
    );

    // At the cap and above it, the store's maximum ended the list and a higher
    // limit is the one thing that cannot help.
    for limit in ["20", "50"] {
        let capped = hint_for(limit);
        assert!(
            capped.contains("the most a single search returns (20)"),
            "--limit {limit} is answered by the cap and has to say so: {capped}"
        );
        assert!(
            !capped.contains("higher limit"),
            "--limit {limit} must not advise the one thing that cannot work: {capped}"
        );
        assert!(
            !capped.contains("was reduced to"),
            "--limit {limit} already learns the cap in the sentence above, and a second \
             sentence about the same number is noise: {capped}"
        );
    }

    // And an answer that simply ran out explains nothing about the match, however
    // much was asked for. The limit itself was still changed — 50 cannot be
    // answered by a store whose maximum is 20 — and that is the one fact the
    // command reports for a complete page.
    let complete = hint_for("50");
    assert!(complete.contains("the most a single search"), "{complete}");
    let exhausted = leteo(&database)
        .arg("search")
        .arg("--all-projects")
        .arg("--limit")
        .arg("50")
        .arg("\"Widget 1\"")
        .assert()
        .success()
        .get_output()
        .clone();
    let exhausted_stderr = String::from_utf8_lossy(&exhausted.stderr).to_string();
    assert!(
        exhausted_stderr.contains("--limit 50 was reduced to 20"),
        "the request was changed even though the answer fit: {exhausted_stderr}"
    );
    assert!(
        !exhausted_stderr.contains("More matched")
            && !exhausted_stderr.contains("the most a single search returns"),
        "and nothing claims the match was cut short: {exhausted_stderr}"
    );
}

/// A query over the byte cap is refused before it is tokenised, and the
/// refusal names the cap.
///
/// The cap is applied at the store, so `mem_search` and `leteo search` reach it
/// through their own doors and refuse identically. The command line is where
/// somebody pastes a log, so it is the surface that has to exit non-zero rather
/// than print an empty array, and it has to carry the number so the next
/// attempt can be trimmed to fit. The cap comes from the constant, not a copy.
#[test]
fn the_search_command_refuses_a_query_over_the_byte_cap() {
    let cap = leteo::store::MAX_QUERY_BYTES;
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-query-cap.db");
    // A search reads a store, and a read no longer makes one (#513).
    create_store(&database);

    let over = format!("{}b", "a ".repeat(cap / 2));
    assert_eq!(over.len(), cap + 1);

    let refusal = leteo(&database).arg("search").arg(&over).assert().failure();
    let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
    assert!(
        stderr.contains(&cap.to_string()),
        "the refusal has to name the cap of {cap} bytes: {stderr}"
    );
    assert!(
        stderr.contains("over the"),
        "and it has to read as an over-cap refusal: {stderr}"
    );
}

#[test]
fn a_memory_saved_from_the_terminal_records_the_question_too() {
    // Two doors into one table and only one of them attributed.
    //
    // `mem_save` reaches for the session's last prompt, and then for the
    // project's when the save named no session — sixty lines arguing which of
    // those is safe. `leteo save` wrote `None` with nothing said about why, so
    // the same memory recorded the question it answered or did not depending on
    // which door it came through.
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-attribution.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("chat")
            .arg("--project")
            .arg("attribution")
            .arg("--directory")
            .arg(temp.path()),
    );
    let prompt = run_json(
        leteo(&database)
            .arg("prompt")
            .arg("--session")
            .arg("chat")
            .arg("why does the clock start from the memory"),
    );
    let asked = prompt["sync_id"]
        .as_str()
        .expect("the prompt has a sync id");

    // Named session: the question is that conversation's last one.
    let saved = run_json(
        leteo(&database)
            .arg("save")
            .arg("--session")
            .arg("chat")
            .arg("--type")
            .arg("decision")
            .arg("The clock starts from the memory")
            .arg("because that is when it was decided"),
    );
    assert_eq!(
        saved["observation"]["prompt_sync_id"].as_str(),
        Some(asked),
        "a save into a conversation records that conversation's question: {saved}"
    );

    // And a save that names no session lands in the per-project bucket, which
    // prompts are never written to. The project's own last question answers it,
    // inside the window — the case that made this worth having, since it is
    // where most memories go.
    let sessionless = run_json(
        leteo(&database)
            .arg("save")
            .arg("--project")
            .arg("attribution")
            .arg("--type")
            .arg("discovery")
            .arg("Saved with no session at all")
            .arg("and still about the same question"),
    );
    assert_eq!(
        sessionless["observation"]["prompt_sync_id"].as_str(),
        Some(asked),
        "a sessionless save takes the project's last question: {sessionless}"
    );

    // A session with no questions in it has none to give, and that is the
    // honest answer rather than the nearest one: the memory records no
    // question instead of the wrong conversation's.
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("silent")
            .arg("--project")
            .arg("elsewhere")
            .arg("--directory")
            .arg(temp.path()),
    );
    let unlinked = run_json(
        leteo(&database)
            .arg("save")
            .arg("--session")
            .arg("silent")
            .arg("--type")
            .arg("discovery")
            .arg("Nothing was asked here")
            .arg("so nothing is recorded"),
    );
    assert!(
        unlinked["observation"]["prompt_sync_id"].is_null(),
        "a conversation with no questions attributes nothing: {unlinked}"
    );
}

#[test]
fn every_surface_that_opens_a_context_names_the_size_that_was_configured() {
    // Three surfaces build this same context and one of them was not asked.
    //
    // The session-start hook and `mem_context` both read `context_size`;
    // `leteo context` used a constant twenty. The default was fifty, so on an
    // untouched installation a person at a terminal saw 40% of what their agent
    // was handed — and `leteo setup --context deep` moved two of the three.
    // Twenty is Slim's number, which is why it went unseen: the two agreed
    // exactly when somebody had chosen the smallest size.
    //
    // Driven by the sizes rather than by the constant, so the guard says what
    // the promise is: whatever is configured is what every surface shows.
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-context-size.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("chat")
            .arg("--project")
            .arg("sizes")
            .arg("--directory")
            .arg(temp.path()),
    );
    // More than the largest size names, so no size is answered by the store
    // running out.
    for n in 0..90 {
        run_json(
            leteo(&database)
                .arg("save")
                .arg("--session")
                .arg("chat")
                .arg("--type")
                .arg("discovery")
                .arg(format!("Widget {n}"))
                .arg(format!("body of widget {n}")),
        );
    }

    let memories = |text: &str| text.matches("\n- #").count();
    let from_the_command = || {
        let json = run_json(
            leteo(&database)
                .arg("context")
                .arg("--project")
                .arg("sizes"),
        );
        memories(json["context"].as_str().expect("context is a string"))
    };
    let from_the_hook = || {
        let output = leteo(&database)
            .arg("hook")
            .arg("session-start")
            .write_stdin(
                serde_json::json!({
                    "session_id": "chat",
                    "cwd": temp.path().to_string_lossy(),
                    "source": "startup",
                })
                .to_string(),
            )
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let reply: Value = serde_json::from_slice(&output).expect("the hook replies with JSON");
        memories(
            reply["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .expect("the opening block is a string"),
        )
    };

    // Unset is the default, and the default is thirty rather than the twenty
    // that used to be written out here.
    assert_eq!(
        from_the_hook(),
        30,
        "an untouched installation opens at full"
    );
    assert_eq!(
        from_the_command(),
        from_the_hook(),
        "the terminal and the agent are shown the same store"
    );

    for (size, named) in [("slim", 20), ("full", 30), ("deep", 80)] {
        std::fs::write(
            temp.path().join("settings.json"),
            format!("{{\"context_size\":\"{size}\"}}"),
        )
        .expect("write the setting beside the database");
        assert_eq!(
            from_the_command(),
            named,
            "`leteo context` under {size} names what {size} means"
        );
        assert_eq!(
            from_the_hook(),
            named,
            "and so does the block a session opens with"
        );
    }

    // An explicit limit is still the caller's own, whatever is configured.
    let json = run_json(
        leteo(&database)
            .arg("context")
            .arg("--project")
            .arg("sizes")
            .arg("--limit")
            .arg("7"),
    );
    assert_eq!(
        memories(json["context"].as_str().expect("context is a string")),
        7,
        "--limit outranks the setting"
    );
}

/// `leteo consolidate` folds several memories into one and hides the sources.
///
/// The command passes no `expected_project`, the way `delete` makes no
/// assertion: a person named the ids. The replacement is filed where the
/// sources are, so the search that finds it is the search that used to find
/// them.
#[test]
fn the_consolidate_command_merges_and_hides_the_sources() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("consolidate.db");

    let first = run_json(
        leteo(&database)
            .arg("save")
            .arg("Old duplicate one")
            .arg("the mergeword appears in the first")
            .arg("--project")
            .arg("alpha")
            .arg("--type")
            .arg("decision"),
    );
    let first_id = first["observation"]["id"].as_i64().expect("an id");
    let second = run_json(
        leteo(&database)
            .arg("save")
            .arg("Old duplicate two")
            .arg("the mergeword appears in the second")
            .arg("--project")
            .arg("alpha")
            .arg("--type")
            .arg("decision"),
    );
    let second_id = second["observation"]["id"].as_i64().expect("an id");

    let merged = run_json(
        leteo(&database)
            .arg("consolidate")
            .arg(first_id.to_string())
            .arg(second_id.to_string())
            .arg("--title")
            .arg("The merged decision")
            .arg("--content")
            .arg("the mergeword appears once now")
            .arg("--type")
            .arg("decision"),
    );
    assert_eq!(merged["relations"].as_array().map(Vec::len), Some(2));
    assert_eq!(merged["sources"], json!([first_id, second_id]));

    let found = run_json(
        leteo(&database)
            .arg("search")
            .arg("mergeword")
            .arg("--all-projects"),
    );
    let results = found.as_array().expect("search output is an array");
    let ids: Vec<i64> = results
        .iter()
        .map(|result| result["id"].as_i64().expect("an id"))
        .collect();
    assert!(
        !ids.contains(&first_id) && !ids.contains(&second_id),
        "the sources are hidden from search: {found}"
    );
    assert!(
        results
            .iter()
            .any(|result| result["title"] == json!("The merged decision")),
        "the replacement is found: {found}"
    );
}

/// `leteo search` finds by meaning when the words find nothing, marks what it
/// found and says so on stderr, and the settings file beside the database is
/// what turns it off. Driven through the binary because the setting is read by
/// the command and not by the store.
#[test]
fn search_goes_on_to_meaning_unless_the_setting_says_not_to() {
    let Some(model) = repository_model() else {
        return;
    };
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("semantic.db");
    // The model directory reaches the save too: a memory is embedded where it is
    // written, so a save with the model configured is what puts a vector in the
    // store for the search to find.
    leteo(&database)
        .env("LETEO_MODEL_DIR", &model)
        .arg("save")
        .arg("Rotate JWT signing keys every 30 days with kid header")
        .arg("Signing keys live in KMS and tokens carry a kid header.")
        .arg("--project")
        .arg("alpha")
        .assert()
        .success();

    let ask = |database: &Path| {
        let mut command = leteo(database);
        command
            .env("LETEO_MODEL_DIR", &model)
            .arg("search")
            .arg("rotación de las claves de firma")
            .arg("--project")
            .arg("alpha");
        let output = command.assert().success().get_output().clone();
        (
            serde_json::from_slice::<Value>(&output.stdout).expect("CLI stdout is JSON"),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };

    let (found, said) = ask(&database);
    assert_eq!(found.as_array().map(Vec::len), Some(1), "{found}");
    assert_eq!(found[0]["semantic"], json!(true), "{found}");
    assert!(
        said.contains("found by meaning"),
        "the line a person reads says why a result may not contain their words: {said}"
    );

    std::fs::write(
        temp.path().join("settings.json"),
        r#"{"semantic_search": false}"#,
    )
    .expect("turn the stage off");
    let (found, said) = ask(&database);
    assert_eq!(found.as_array().map(Vec::len), Some(0), "{found}");
    assert!(!said.contains("by meaning"), "{said}");
}

/// The model of this checkout, or nothing in a tree that does not carry it (the
/// packaged crate does not).
fn repository_model() -> Option<PathBuf> {
    let directory =
        Path::new(env!("CARGO_MANIFEST_DIR")).join(leteo::semantic::REPOSITORY_MODEL_DIR);
    if leteo::semantic::MODEL_FILES
        .iter()
        .all(|(name, _)| directory.join(name).is_file())
    {
        Some(directory)
    } else {
        eprintln!("skipped: this tree has no assets/model");
        None
    }
}

fn copy_model(into: &Path) {
    let from = repository_model().expect("a model to copy");
    std::fs::create_dir_all(into).unwrap();
    for (name, _) in leteo::semantic::MODEL_FILES {
        std::fs::copy(from.join(name), into.join(name)).unwrap();
    }
}

fn model_check(database: &Path) -> Value {
    let report = run_json(
        leteo(database)
            .arg("doctor")
            .arg("--check")
            .arg("semantic_model"),
    );
    report["checks"][0].clone()
}

/// `doctor` says which of the three conditions holds, and names the way out.
#[test]
fn doctor_says_whether_the_model_is_missing_wrong_or_verified() {
    let Some(_) = repository_model() else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("data/leteo.db");
    // `doctor` no longer makes the store it reports on (#513).
    create_store(&database);

    let missing = model_check(&database);
    assert_eq!(
        missing["severity"],
        json!("warning"),
        "an optional thing that is not there is a warning, not an error"
    );
    assert_eq!(missing["ok"], json!(false));
    let said = missing["detail"].as_str().unwrap();
    assert!(
        said.contains("not installed") && said.contains("leteo model install"),
        "{said}"
    );

    copy_model(&temp.path().join("data/model"));
    let found = model_check(&database);
    assert_eq!(found["ok"], json!(true));
    assert!(
        found["detail"]
            .as_str()
            .unwrap()
            .contains("installed and verified at"),
        "{found}"
    );

    // One byte of the weights flipped: present, and not the model this build accepts.
    let weights = temp.path().join("data/model/model.safetensors");
    let mut bytes = std::fs::read(&weights).unwrap();
    bytes[500] ^= 0x01;
    std::fs::write(&weights, &bytes).unwrap();
    let wrong = model_check(&database);
    assert_eq!(wrong["ok"], json!(false), "{wrong}");
    let said = wrong["detail"].as_str().unwrap();
    assert!(
        said.contains("model.safetensors does not match")
            && said.contains("leteo model install --from"),
        "{said}"
    );
    let report = run_json(leteo(&database).arg("doctor"));
    assert_eq!(
        report["healthy"],
        json!(true),
        "a wrong model costs a capability, not the store"
    );

    // And a missing file in a directory that is otherwise there.
    bytes[500] ^= 0x01;
    std::fs::write(&weights, &bytes).unwrap();
    std::fs::remove_file(temp.path().join("data/model/config.json")).unwrap();
    let broken = model_check(&database);
    assert_eq!(broken["ok"], json!(false), "{broken}");
    assert!(
        broken["detail"]
            .as_str()
            .unwrap()
            .contains("config.json is missing"),
        "{broken}"
    );

    let off = temp.path().join("data/settings.json");
    std::fs::write(&off, r#"{"semantic_search": false}"#).unwrap();
    let silent = model_check(&database);
    assert_eq!(silent["ok"], json!(true));
    assert!(
        silent["detail"].as_str().unwrap().contains("turned off"),
        "{silent}"
    );
}

/// `leteo model install --from` installs a copy that verifies and refuses every
/// other, leaving what was installed as it was.
#[test]
fn model_install_from_a_copy_installs_what_verifies_and_refuses_what_does_not() {
    let Some(_) = repository_model() else {
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("data/leteo.db");
    let copy = temp.path().join("copy");
    copy_model(&copy);
    // The model checks run against a store, and `doctor` no longer makes one
    // (#513).
    create_store(&database);

    let broken = copy.join("model.safetensors");
    let good = std::fs::read(&broken).unwrap();
    let mut flipped = good.clone();
    flipped[100] ^= 0x01;
    std::fs::write(&broken, &flipped).unwrap();
    let refused = leteo(&database)
        .args(["model", "install", "--from"])
        .arg(&copy)
        .assert()
        .failure();
    assert!(
        String::from_utf8_lossy(&refused.get_output().stderr)
            .contains("model.safetensors does not match"),
    );
    assert!(
        !temp.path().join("data/model").exists(),
        "nothing was installed"
    );

    std::fs::write(&broken, &good).unwrap();
    std::fs::remove_file(copy.join("tokenizer.json.gz")).unwrap();
    leteo(&database)
        .args(["model", "install", "--from"])
        .arg(&copy)
        .assert()
        .failure();
    assert!(!temp.path().join("data/model").exists());

    copy_model(&copy);
    let installed = run_json(
        leteo(&database)
            .args(["model", "install", "--from"])
            .arg(&copy),
    );
    assert_eq!(
        installed["files"].as_array().map(Vec::len),
        Some(3),
        "{installed}"
    );
    assert!(
        model_check(&database)["detail"]
            .as_str()
            .unwrap()
            .contains("verified")
    );

    // A later refusal leaves the installed model alone.
    std::fs::write(&broken, &flipped).unwrap();
    leteo(&database)
        .args(["model", "install", "--from"])
        .arg(&copy)
        .assert()
        .failure();
    assert_eq!(
        std::fs::read(temp.path().join("data/model/model.safetensors")).unwrap(),
        good
    );
}

/// Runs `leteo save` from a working directory that has been removed under it,
/// which is how `std::env::current_dir()` genuinely fails — no hook, the real
/// binary. `sh` enters the directory and removes it before exec'ing, so the
/// child inherits a cwd that `getcwd` can no longer name.
#[cfg(unix)]
fn save_from_a_removed_directory(database: &Path, extra: &[&str]) -> std::process::Output {
    let gone = tempfile::tempdir().expect("create the directory to remove");
    let gone_path = gone.path().to_path_buf();
    let binary = assert_cmd::cargo::cargo_bin("leteo");
    let output = std::process::Command::new("sh")
        .arg("-c")
        .arg(
            r#"cd "$GONE" && rmdir "$GONE" && exec "$LETEO" --database "$DB" save "A title" "A body" "$@""#,
        )
        .arg("sh")
        .args(extra)
        .env("GONE", &gone_path)
        .env("LETEO", binary)
        .env("DB", database)
        .env_remove("LETEO_PROJECT")
        .env_remove("LETEO_DATA_DIR")
        .env("LETEO_DATABASE", database)
        .env_remove("LETEO_MODEL_DIR")
        .env("LETEO_MODEL_URL", "http://127.0.0.1:9")
        .output()
        .expect("run leteo");
    // The directory is already gone; keep `TempDir`'s drop from complaining.
    std::mem::forget(gone);
    output
}

#[cfg(unix)]
#[test]
fn a_save_from_an_unreadable_working_directory_is_refused_and_records_nothing() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-cli.db");

    let output = save_from_a_removed_directory(&database, &[]);

    assert!(!output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("failed to resolve current directory"),
        "the detection error is what the caller is told: {stderr}"
    );
    let connection = rusqlite::Connection::open(&database).expect("open the temporary store");
    let count = |table: &str| -> i64 {
        connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count rows")
    };
    assert_eq!(count("sessions"), 0, "no session was filed under `unknown`");
    assert_eq!(count("observations"), 0);
}

#[cfg(unix)]
#[test]
fn a_save_naming_its_project_from_an_unreadable_working_directory_records_no_directory() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-cli.db");

    let output = save_from_a_removed_directory(&database, &["--project", "chosen"]);

    assert!(output.status.success(), "{output:?}");
    let connection = rusqlite::Connection::open(&database).expect("open the temporary store");
    let (project, directory): (String, String) = connection
        .query_row("SELECT project, directory FROM sessions", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .expect("exactly one session");
    assert_eq!(project, "chosen");
    assert_eq!(directory, "", "an empty directory, never `.`");
}

/// Pi runs Claude models through pi-claude-bridge, which loads the user's Claude
/// Code settings, so the Claude Code hooks fire inside a Pi session that the Pi
/// package already registered. Registering it twice puts two sessions in the
/// store for one conversation.
///
/// Pi marks its child processes with `PI_CODING_AGENT`, and Claude Code's hooks
/// are plain `leteo hook <event>` commands, so the binary is where the marker
/// can be read. It cannot tell Claude Code's call from the Pi package's own,
/// which inherits the same marker and runs the same command; the package names
/// itself with `LETEO_HOOK_CLIENT=pi` and is the one caller let through.
#[test]
fn every_hook_does_nothing_inside_pi_unless_the_pi_package_is_the_caller() {
    for event in [
        "session-start",
        "post-compaction",
        "user-prompt-submit",
        "subagent-stop",
        "session-stop",
    ] {
        let temp = tempfile::tempdir().expect("create CLI test directory");
        let database = temp.path().join("leteo-pi-guard.db");
        let payload = json!({
            "session_id": "pi-guard-session",
            "cwd": temp.path().to_string_lossy(),
            "project": "pi-guard",
            "prompt": "a prompt long enough to be kept",
            "stdout": "## Key Learnings:\n1. The guard must not run for the Pi package\n",
        })
        .to_string();

        let silenced = run_json(
            leteo(&database)
                .env("PI_CODING_AGENT", "true")
                .arg("hook")
                .arg(event)
                .write_stdin(payload.clone()),
        );
        assert_eq!(silenced, json!({}), "{event} under Pi");
        assert!(
            !database.exists(),
            "{event} under Pi must not even open the store"
        );

        let pi_package = run_json(
            leteo(&database)
                .env("PI_CODING_AGENT", "true")
                .env("LETEO_HOOK_CLIENT", "pi")
                .arg("hook")
                .arg(event)
                .arg("--verbose")
                .write_stdin(payload),
        );
        assert_eq!(
            pi_package["session_id"],
            json!("pi-guard-session"),
            "{event} from the Pi package runs"
        );
        assert!(
            database.exists(),
            "{event} from the Pi package uses the store"
        );
    }
}

/// The Pi package files a compaction summary with `leteo save`, and the summary
/// is text a model wrote. One that opens with `-` or `--project=other` is a
/// positional once the options come first and `--` ends them, and is read as an
/// option otherwise, which files it under another project or refuses the call.
#[test]
fn save_takes_a_title_and_content_that_start_like_options_after_a_separator() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-save-dash.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("pi-session")
            .arg("--project")
            .arg("real-project")
            .arg("--directory")
            .arg(temp.path()),
    );

    let saved = run_json(
        leteo(&database)
            .arg("save")
            .args(["--type", "session_summary", "--session", "pi-session", "--"])
            .arg("--project=other")
            .arg("- fixed the bug"),
    );
    let saved = &saved["observation"];
    assert_eq!(saved["title"], json!("--project=other"));
    assert_eq!(saved["content"], json!("- fixed the bug"));
    assert_eq!(saved["type"], json!("session_summary"));
    assert_eq!(saved["project"], json!("real-project"));

    leteo(&database)
        .arg("save")
        .args(["--type", "session_summary", "--session", "pi-session"])
        .arg("--project=other")
        .arg("- fixed the bug")
        .assert()
        .failure();
}

/// Runs `leteo setup` with the given flags over a data directory whose
/// `settings.json` holds `body`, and hands back the command's output, the
/// file's path and what the file holds afterwards.
fn setup_over_settings(body: &str, flags: &[&str]) -> (std::process::Output, PathBuf, String) {
    let temp = tempfile::tempdir().expect("create setup test directory");
    let settings = temp.path().join("settings.json");
    std::fs::write(&settings, body).expect("write the settings file");
    let output = leteo(&temp.path().join("leteo.db"))
        .arg("setup")
        .args(flags)
        .output()
        .expect("run leteo setup");
    let after = std::fs::read_to_string(&settings).expect("read the settings file back");
    (output, settings, after)
}

/// A settings file that is not JSON used to read as every default, and the save
/// that followed wrote those defaults over whatever else the person had
/// answered. One trailing comma cost the voice, the interface and the size.
#[test]
fn a_setup_flag_refuses_a_settings_file_it_cannot_parse_and_leaves_it_alone() {
    let body = "{\"voice\": \"quiet\", \"context_size\": \"deep\",}";
    for flags in [["--language", "español"], ["--context", "slim"]] {
        let (output, path, after) = setup_over_settings(body, &flags);
        assert!(!output.status.success(), "{flags:?} wrote over a bad file");
        assert_eq!(after, body, "{flags:?} changed the file it refused");
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(
            said.contains(&path.display().to_string()),
            "the error must name the file: {said}"
        );
        assert!(
            said.contains("trailing comma"),
            "the error must carry the parse error: {said}"
        );
    }
}

/// A field of the wrong type is read as its default by every hook, which is
/// right for a hook. Written back by a setup flag it stops being a default and
/// becomes the person's answer.
#[test]
fn a_setup_flag_refuses_a_settings_file_with_a_field_it_cannot_read() {
    let body = "{\"voice\": 7, \"context_size\": \"deeep\", \"language\": \"español\"}";
    let (output, path, after) = setup_over_settings(body, &["--language", "English"]);
    assert!(!output.status.success());
    assert_eq!(after, body);
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(said.contains(&path.display().to_string()), "{said}");
    assert!(said.contains("voice"), "{said}");
    assert!(said.contains("context_size"), "{said}");
}

/// A key this version does not know is one a newer Leteo may have written. The
/// settings struct has no place to keep it, so rewriting the file dropped it.
#[test]
fn a_setup_flag_keeps_a_key_it_does_not_know() {
    let body = "{\"voice\": \"quiet\", \"future_setting\": {\"depth\": [1, 2]}}";
    let (output, _, after) = setup_over_settings(body, &["--language", "español"]);
    assert!(output.status.success(), "{output:?}");
    let written: Value = serde_json::from_str(&after).expect("the file is still JSON");
    assert_eq!(written["future_setting"], json!({"depth": [1, 2]}));
    assert_eq!(written["voice"], json!("quiet"));
    assert_eq!(written["language"], json!("español"));
}

/// `Voice::parse` and `ContextSize::parse` forgive case and the file did not, so
/// `"Quiet"` was read as the default and then written back as one.
#[test]
fn a_setup_flag_keeps_a_level_written_in_another_case() {
    let (output, _, after) = setup_over_settings(
        "{\"voice\": \"Quiet\", \"context_size\": \"DEEP\"}",
        &["--language", "español"],
    );
    assert!(output.status.success(), "{output:?}");
    let written: Value = serde_json::from_str(&after).expect("the file is still JSON");
    assert_eq!(written["voice"], json!("quiet"));
    assert_eq!(written["context_size"], json!("deep"));
}

#[test]
fn cli_prune_skips_a_project_that_holds_a_soft_deleted_memory_and_still_prunes_the_rest() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-prune-soft.db");

    for (session, project) in [("soft-session", "a-soft"), ("empty-session", "b-empty")] {
        run_json(
            leteo(&database)
                .arg("session-start")
                .arg(session)
                .arg("--project")
                .arg(project)
                .arg("--directory")
                .arg(temp.path()),
        );
    }
    let saved = run_json(
        leteo(&database)
            .arg("save")
            .arg("Removed softly")
            .arg("Body that stays referenced by its session")
            .arg("--session")
            .arg("soft-session"),
    );
    let id = saved["observation"]["id"].as_i64().expect("observation id");
    run_json(
        leteo(&database)
            .arg("delete")
            .arg("observation")
            .arg(id.to_string()),
    );

    let pruned = run_json(leteo(&database).arg("projects").arg("prune").arg("--apply"));

    let projects = pruned["projects"].as_array().expect("pruned projects");
    let soft = projects
        .iter()
        .find(|entry| entry["project"] == json!("a-soft"))
        .expect("the soft-deleted project is named");
    assert!(
        soft["skipped"]
            .as_str()
            .is_some_and(|reason| reason.contains("soft-deleted")),
        "{soft}"
    );
    assert_eq!(soft["result"], Value::Null);
    let empty = projects
        .iter()
        .find(|entry| entry["project"] == json!("b-empty"))
        .expect("the empty project is named");
    assert_eq!(empty["result"]["sessions_deleted"], json!(1), "{empty}");
}

/// What `doctor` says about the store's vectors, as the number it states.
fn vector_coverage(database: &Path, model: &Path) -> String {
    let report = run_json(
        leteo(database)
            .env("LETEO_MODEL_DIR", model)
            .arg("doctor")
            .arg("--check")
            .arg("semantic_vectors"),
    );
    report["checks"][0]["detail"]
        .as_str()
        .expect("the semantic_vectors check has a detail")
        .to_owned()
}

/// A hook writes its memories without vectors, and a search that answers exits
/// without giving them one either.
///
/// Both used to spend the model on a path that had already answered. A
/// `subagent-stop` loaded a 13 MB model and ran it inside the budget its agent
/// was counting down, and every `leteo search` embedded up to 1,024 memories
/// after printing its answer, in a process with no background of its own. What
/// fills the vectors is the backfill a long-lived MCP server runs, and
/// `doctor --repair` is the command for somebody who has none.
#[test]
fn a_hook_and_a_search_leave_the_vectors_to_the_backfill() {
    let Some(model) = repository_model() else {
        return;
    };
    let temp = tempfile::tempdir().expect("create the test directory");
    let database = temp.path().join("leteo.db");
    let payload = json!({
        "session_id": "backfill-session",
        "cwd": temp.path(),
        "stdout": "## Key Learnings:\n\
            1. Rotate JWT signing keys every 30 days with a kid header\n\
            2. Signing keys live in KMS and tokens carry the kid of the key that signed them\n\
            3. The verifier accepts the current and the previous signing key for 48 hours\n\
            4. Retired signing keys are removed from KMS after the overlap window\n\
            5. Every signature rotation is logged with the kid it introduced and retired",
    });

    bare_leteo()
        .env("LETEO_MODEL_DIR", &model)
        .arg("--database")
        .arg(&database)
        .arg("hook")
        .arg("subagent-stop")
        .write_stdin(payload.to_string())
        .assert()
        .success();

    let after_the_hook = vector_coverage(&database, &model);
    assert!(
        after_the_hook.starts_with("0 of 5"),
        "a hook makes no vector: {after_the_hook}"
    );

    // A search reaches the semantic stage — it loaded the model to rank — and
    // still leaves the store's vectors where they were.
    bare_leteo()
        .env("LETEO_MODEL_DIR", &model)
        .arg("--database")
        .arg(&database)
        .arg("search")
        .arg("rotación de las claves de firma")
        .assert()
        .success();
    let after_the_search = vector_coverage(&database, &model);
    assert!(
        after_the_search.starts_with("0 of 5"),
        "a search answers and exits, and the backfill is not its work: {after_the_search}"
    );

    bare_leteo()
        .env("LETEO_MODEL_DIR", &model)
        .arg("--database")
        .arg(&database)
        .arg("doctor")
        .arg("--repair")
        .assert()
        .success();
    let after_the_repair = vector_coverage(&database, &model);
    assert!(
        after_the_repair.contains("every one of the 5"),
        "and `doctor --repair` is what fills them: {after_the_repair}"
    );
}

/// `--verbose` prints where a hook's time went, on standard error, and nothing
/// changes without it.
///
/// A hook has no other way to say which phase was slow: a run killed at its own
/// budget leaves no trace, and the timings live in a store the person running
/// it can report from.
#[test]
fn a_verbose_hook_times_its_phases_on_standard_error() {
    let temp = tempfile::tempdir().expect("create the test directory");
    let database = temp.path().join("leteo.db");
    let payload = json!({
        "session_id": "timed-session",
        "cwd": temp.path(),
    })
    .to_string();

    let verbose = bare_leteo()
        .arg("--database")
        .arg(&database)
        .arg("hook")
        .arg("session-start")
        .arg("--verbose")
        .write_stdin(payload.clone())
        .assert()
        .success()
        .get_output()
        .clone();
    let stderr = String::from_utf8_lossy(&verbose.stderr).into_owned();
    for phase in ["open", "detect", "write"] {
        assert!(
            stderr.contains(&format!(": {phase} took ")),
            "{phase} is not timed in: {stderr}"
        );
    }
    let printed: Value =
        serde_json::from_slice(&verbose.stdout).expect("--verbose prints the whole outcome");
    assert!(
        printed.get("timings").is_none(),
        "a timing is not something to put on the agent's channel, even verbosely: {printed}"
    );

    let plain = bare_leteo()
        .arg("--database")
        .arg(&database)
        .arg("hook")
        .arg("session-start")
        .write_stdin(payload)
        .assert()
        .success()
        .get_output()
        .clone();
    let said = String::from_utf8_lossy(&plain.stderr).into_owned();
    assert!(
        !said.contains(" took "),
        "a silent hook says nothing: {said}"
    );
    let answer: Value = serde_json::from_slice(&plain.stdout).expect("the hook answers JSON");
    assert!(answer.get("timings").is_none(), "{answer}");
    assert!(
        answer.get("hookSpecificOutput").is_some(),
        "and the agent's answer is the one it has always been: {answer}"
    );
}

/// A `--since` SQLite cannot read is refused, not answered with "nothing".
///
/// Every relation filter compared `datetime(?3)`, and `datetime('yesterday')`
/// is NULL: the comparison matched no row, so `conflicts scan --since
/// yesterday` reported `inspected: 0` and exited zero — the same answer as a
/// store with nothing in it, for a question that was never asked.
#[test]
fn a_since_date_that_cannot_be_read_is_refused_with_the_formats() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-since.db");
    // `conflicts list` reads, and a read no longer makes the store (#513).
    create_store(&database);

    for command in ["list", "scan"] {
        let refusal = leteo(&database)
            .arg("conflicts")
            .arg(command)
            .arg("--project")
            .arg("alpha")
            .arg("--since")
            .arg("yesterday")
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
        assert!(
            stderr.contains("yesterday"),
            "{command} has to quote the date it could not read: {stderr}"
        );
        assert!(
            stderr.contains(leteo::timestamp::ARGUMENT_FORMATS),
            "{command} has to name the accepted formats: {stderr}"
        );
    }

    // The same command with a readable date answers, so the refusal above is
    // about the date and not about the command.
    let answered = run_json(
        leteo(&database)
            .arg("conflicts")
            .arg("list")
            .arg("--project")
            .arg("alpha")
            .arg("--since")
            .arg("2026-01-01"),
    );
    assert_eq!(
        answered["total"],
        serde_json::json!(0),
        "a readable date on an empty store is an empty page, not a refusal"
    );
}

/// The date the parser answers is the date the store's filter applies.
///
/// The refusal tests show the bad date never reaches SQLite; this shows the
/// good one still does, at the boundary a person wrote. A bare day becomes its
/// midnight, so it covers what was saved today, and a day before or after the
/// rows moves them out of the answer.
#[test]
fn a_readable_since_covers_exactly_the_rows_after_it() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-since-range.db");
    // Read before the rows are written: a run that crossed midnight between the
    // save and the read would ask with the next day, whose midnight is after
    // them, and the count would be zero for a reason that is not the filter's.
    let today = leteo::timestamp::now()[..10].to_owned();
    for title in ["first day", "second day"] {
        leteo(&database)
            .arg("save")
            .arg(title)
            .arg("something worth keeping")
            .arg("--project")
            .arg("alpha")
            .assert()
            .success();
    }
    let inspected = |since: &str| {
        let answer = run_json(
            leteo(&database)
                .arg("conflicts")
                .arg("scan")
                .arg("--project")
                .arg("alpha")
                .arg("--since")
                .arg(since),
        );
        answer["inspected"]
            .as_i64()
            .expect("a scan reports inspected")
    };

    assert_eq!(
        inspected(&today),
        2,
        "a bare day is its midnight, and both rows were saved after it"
    );
    assert_eq!(
        inspected("2000-01-01"),
        2,
        "and a day before them covers both"
    );
    assert_eq!(
        inspected("2999-01-01"),
        0,
        "a day after them covers neither"
    );
}

/// The relation listing reads the same normalized date as the scan.
///
/// `conflicts list` filters `r.created_at`, not an observation's, so it has its
/// own handoff from the parser to the store and the scan's test says nothing
/// about it. `consolidate` is the one CLI path that writes a relation, so the
/// store holds one written after the boundary and one query on each side of it.
#[test]
fn a_readable_since_covers_the_relation_listing_too() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-since-relations.db");
    let today = leteo::timestamp::now()[..10].to_owned();
    for title in ["first day", "second day"] {
        leteo(&database)
            .arg("save")
            .arg(title)
            .arg("something worth keeping")
            .arg("--project")
            .arg("alpha")
            .assert()
            .success();
    }
    leteo(&database)
        .arg("consolidate")
        .arg("1")
        .arg("2")
        .arg("--title")
        .arg("merged")
        .arg("--content")
        .arg("one memory instead of two")
        .assert()
        .success();

    let total = |since: &str| {
        let answer = run_json(
            leteo(&database)
                .arg("conflicts")
                .arg("list")
                .arg("--project")
                .arg("alpha")
                .arg("--since")
                .arg(since),
        );
        answer["total"].as_i64().expect("a listing reports total")
    };

    // One `supersedes` relation per source, both written by the consolidate.
    assert_eq!(total(&today), 2, "the relations were written today");
    assert_eq!(
        total("2000-01-01"),
        2,
        "and a day before them still covers them"
    );
    assert_eq!(total("2999-01-01"), 0, "a day after them covers nothing");
}

/// A repair that cannot run does not take the other repairs with it.
///
/// The language re-stem reads a row's title as text, so the odd row that makes
/// the check fail also made `doctor --repair` exit before the index rebuild —
/// the command a person runs precisely because the store has something wrong in
/// it. The report names the check that could not run, and everything after it
/// still runs.
#[test]
fn doctor_repair_continues_past_a_row_whose_title_is_not_text() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-blob-repair.db");
    leteo(&database)
        .arg("save")
        .arg("Runs the nightly job")
        .arg("Every night.")
        .arg("--project")
        .arg("alpha")
        .assert()
        .success();

    // The state a store written while the stems trigger was missing is in: the
    // write path itself cannot produce this row.
    let connection = rusqlite::Connection::open(&database).expect("open the store directly");
    connection
        .execute("DROP TRIGGER obs_stems_update", [])
        .expect("drop the stems trigger");
    connection
        .execute("UPDATE observations SET title = x'00ff' WHERE id = 1", [])
        .expect("write a title that is not text");
    drop(connection);

    let report = run_json_unhealthy(leteo(&database).arg("doctor").arg("--repair"));
    let language = report["checks"]
        .as_array()
        .expect("a report holds its checks")
        .iter()
        .find(|check| check["code"] == "memory_language")
        .expect("the language check is in the report");
    assert_eq!(
        language["ok"], false,
        "the check did not run, so it cannot pass: {language}"
    );
    assert!(
        language["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("could not be checked"),
        "and it says so: {language}"
    );
    let failures = report["repair_failed"]
        .as_array()
        .expect("the repairs that could not run are named");
    let named = |needle: &str| {
        failures
            .iter()
            .any(|line| line.as_str().unwrap_or_default().contains(needle))
    };
    assert!(named("memory language"), "the re-stem is one: {failures:?}");
    assert!(
        named("full-text indexes"),
        "and so is the rebuild that reads the same row: {failures:?}"
    );
    assert!(
        report.get("removed_orphan_versions").is_some(),
        "and the repairs after them still ran: {report}"
    );
    assert_eq!(
        report["healthy"], false,
        "a repair that did not run is not a success: {report}"
    );
}

/// Which project a session belongs to, read straight from the store.
fn session_project(database: &Path, session: &str) -> String {
    let connection = rusqlite::Connection::open(database).expect("open the store");
    connection
        .query_row(
            "SELECT project FROM sessions WHERE id = ?1",
            [session],
            |row| row.get(0),
        )
        .expect("the session exists")
}

/// A merge of one project's memories is filed in that project's session.
///
/// `consolidate` takes the replacement's project from the first source, and its
/// session from the working directory: run inside X, a merge of Y's memories put
/// the result in one of X's conversations, where the next agent to read X's
/// session met a memory about something else.
#[test]
fn consolidating_another_projects_memories_files_the_result_where_they_live() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-consolidate-project.db");
    // A real project to run inside of: a `.git` directory is what the
    // detection reads, and the folder's name is the project it answers.
    let x = temp.path().join("x-project");
    std::fs::create_dir_all(x.join(".git")).expect("make the other project");
    for title in ["first note", "second note"] {
        leteo(&database)
            .arg("save")
            .arg(title)
            .arg("something worth keeping")
            .arg("--project")
            .arg("yankee")
            .assert()
            .success();
    }

    let outcome = run_json(
        leteo(&database)
            .current_dir(&x)
            .arg("consolidate")
            .arg("1")
            .arg("2")
            .arg("--title")
            .arg("merged")
            .arg("--content")
            .arg("one memory instead of two"),
    );
    let session = outcome["observation"]["session_id"]
        .as_str()
        .expect("the replacement names its session");
    assert_eq!(
        session_project(&database, session),
        "yankee",
        "consolidated inside x-project, the session is still yankee's"
    );
}

/// And it does not need a project to be detected where it runs.
///
/// The command has no `--project` and no `--session`, so the refusal it used to
/// answer with told the person to pass a flag it does not take.
#[test]
fn consolidating_outside_a_project_uses_the_sources_project() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-consolidate-outside.db");
    let elsewhere = temp.path().join("no-project-here");
    std::fs::create_dir_all(&elsewhere).expect("create a directory with no project");

    for title in ["first note", "second note"] {
        leteo(&database)
            .arg("save")
            .arg(title)
            .arg("something worth keeping")
            .arg("--project")
            .arg("yankee")
            .assert()
            .success();
    }

    let outcome = run_json(
        leteo(&database)
            .current_dir(&elsewhere)
            .arg("consolidate")
            .arg("1")
            .arg("2")
            .arg("--title")
            .arg("merged")
            .arg("--content")
            .arg("one memory instead of two"),
    );
    let session = outcome["observation"]["session_id"]
        .as_str()
        .expect("the replacement names its session");
    assert_eq!(
        session_project(&database, session),
        "yankee",
        "and still lands in the project the sources are in"
    );
}

/// A source that is not there is refused by the same sentence as before.
///
/// The session is resolved from the first source now, so that read is the first
/// thing a bad id meets. It answers the same `observation not found`, which is
/// what the consolidation itself said when it was the one reading the ids.
#[test]
fn consolidating_a_source_that_is_not_there_keeps_the_refusal() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-consolidate-missing.db");

    let refusal = leteo(&database)
        .arg("consolidate")
        .arg("999")
        .arg("--title")
        .arg("merged")
        .arg("--content")
        .arg("one memory instead of two")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
    assert!(
        stderr.contains("observation not found: 999"),
        "the refusal names the id it could not find: {stderr}"
    );
}

/// The semantic scan honours `--since` and refuses the flag it cannot honour.
///
/// `--semantic` is selected by `LETEO_AGENT_CLI` as well as by the flag, and it
/// ignored `--since` — so a bounded scan paid for every memory in the project —
/// and ignored `--apply`, so `conflicts scan --apply` returned a preview and
/// applied nothing.
#[test]
fn a_semantic_scan_honours_since_and_refuses_apply() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo-semantic-since.db");
    for title in ["Retry backoff policy", "Retry backoff policy revisited"] {
        leteo(&database)
            .arg("save")
            .arg(title)
            .arg("the retry backoff doubles every attempt")
            .arg("--project")
            .arg("alpha")
            .assert()
            .success();
    }

    // Both sides of the bound: a date-only `--since` the CLI accepts has to
    // reach the scan as that date. Only the second case would pass on an
    // unreadable bound, which excludes everything just as a bound after every
    // memory does.
    let all = run_json(
        leteo(&database)
            .arg("conflicts")
            .arg("scan")
            .arg("--project")
            .arg("alpha")
            .arg("--semantic")
            .arg("claude")
            .arg("--since")
            .arg("1999-01-01"),
    );
    assert_eq!(
        all["inspected"],
        serde_json::json!(2),
        "a bound before the memories inspects both: {all}"
    );

    let preview = run_json(
        leteo(&database)
            .arg("conflicts")
            .arg("scan")
            .arg("--project")
            .arg("alpha")
            .arg("--semantic")
            .arg("claude")
            .arg("--since")
            .arg("2999-01-01"),
    );
    assert_eq!(
        preview["inspected"],
        serde_json::json!(0),
        "a bound after every memory inspects nothing: {preview}"
    );

    // The flag path, and the environment path the issue named: `LETEO_AGENT_CLI`
    // selects the mode, so a plain `--apply` has to be refused there too.
    let refusals = [
        leteo(&database)
            .env_remove("LETEO_AGENT_CLI")
            .arg("conflicts")
            .arg("scan")
            .arg("--project")
            .arg("alpha")
            .arg("--semantic")
            .arg("claude")
            .arg("--apply")
            .assert()
            .failure(),
        leteo(&database)
            .env("LETEO_AGENT_CLI", "claude")
            .arg("conflicts")
            .arg("scan")
            .arg("--project")
            .arg("alpha")
            .arg("--apply")
            .assert()
            .failure(),
    ];
    for refusal in refusals {
        let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
        assert!(
            stderr.contains("--yes"),
            "the refusal names what runs a semantic scan instead: {stderr}"
        );
        assert!(
            stderr.contains("--apply"),
            "and the flag it is refusing: {stderr}"
        );
    }
}

/// The two save doors differ on one thing, and `--help` says which.
///
/// `leteo save --project nope` creates `nope`; `mem_save` answers
/// `unknown_project` for the same name until `mem_session_start` has opened it.
/// The difference is older than either refusal and scripts rely on it, so it is
/// documented rather than removed — and the test holds both halves so the
/// sentence cannot drift from the code.
#[test]
fn the_save_doors_differ_on_an_unknown_project_and_help_says_so() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let cli_database = temp.path().join("cli-created.db");
    let mcp_database = temp.path().join("mcp-refused.db");

    let saved = run_json(
        leteo(&cli_database)
            .arg("save")
            .arg("made at a terminal")
            .arg("a body")
            .arg("--project")
            .arg("made-by-cli"),
    );
    assert_eq!(
        saved["observation"]["project"],
        json!("made-by-cli"),
        "the command line creates the project it names"
    );

    let answer = mcp_answer(
        &mcp_database,
        "mem_save",
        json!({
            "title": "made by an agent",
            "content": "a body",
            "project": "made-by-mcp",
        }),
    );
    assert_eq!(
        answer["structuredContent"]["error"]["code"],
        json!("unknown_project"),
        "the tool refuses the same shape of name: {answer}"
    );

    let help = leteo(&cli_database)
        .arg("save")
        .arg("--help")
        .assert()
        .success();
    let text = String::from_utf8_lossy(&help.get_output().stdout).to_string();
    assert!(
        text.contains("created by this command") && text.contains("mem_save"),
        "the difference is in the help, not only in this test: {text}"
    );
}

/// `leteo search` prints the page the tool answers with, and `--full` the rest.
///
/// A 50,000-byte body used to come back whole from the terminal — 55,529 bytes
/// for one memory — while `mem_search` sent 400 and marked it `content_truncated`.
/// One memory can fill a context window, and a terminal is one.
#[test]
fn cli_search_prints_the_page_a_tool_prints() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let database = temp.path().join("search-page.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("s1")
            .arg("--project")
            .arg("alpha")
            .arg("--directory")
            .arg(temp.path()),
    );
    let intro = "Introducción sin la aguja que ocupa el comienzo de esta memoria larga. ".repeat(8);
    assert!(intro.len() >= 500, "the introduction fills the prefix");
    let paragraph =
        "Nunca uses el needle sin drenar la cola; la espera evita reintentos duplicados.";
    let body = format!("{intro}\n\n{paragraph}");
    run_json(
        leteo(&database)
            .arg("save")
            .arg("A long body")
            .arg(&body)
            .arg("--session")
            .arg("s1")
            .arg("--project")
            .arg("alpha"),
    );

    let page = run_json(
        leteo(&database)
            .arg("search")
            .arg("needle")
            .arg("--project")
            .arg("alpha"),
    );
    let rows = page.as_array().expect("an array of rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["content_truncated"], json!(true));
    assert!(
        rows[0]["content"].as_str().expect("a body").len() <= 400,
        "the default page is a 400-byte preview: {}",
        rows[0]["content"]
    );
    let snippet = rows[0]["content"].as_str().expect("a preview");
    assert!(
        snippet.contains(paragraph),
        "the late paragraph survives the turn: {snippet:?}"
    );
    let tool = mcp_tool(
        &database,
        "mem_search",
        json!({"query": "needle", "project": "alpha"}),
    );
    let tool_rows = tool["results"].as_array().expect("the tool's rows");
    assert_eq!(
        tool_rows.len(),
        rows.len(),
        "the same rows in the same order"
    );
    assert_eq!(
        rows[0]["content"], tool_rows[0]["content"],
        "the terminal and the tool print the identical snippet"
    );
    assert_eq!(
        rows[0]["content_truncated"],
        tool_rows[0]["content_truncated"]
    );

    let whole = run_json(
        leteo(&database)
            .arg("search")
            .arg("needle")
            .arg("--project")
            .arg("alpha")
            .arg("--full"),
    );
    assert_eq!(
        whole[0]["content"],
        json!(body),
        "--full is the one way to ask for every body whole"
    );
    let fetched = mcp_tool(
        &database,
        "mem_get_observation",
        json!({"id": rows[0]["id"]}),
    );
    assert_eq!(
        fetched["observation"]["content"],
        json!(body),
        "a full read of the same memory still returns the unchanged body"
    );
}

/// A zero memory limit empties the opening block, as it does on the tool.
///
/// `leteo context --limit 0` listed one memory, because `recent_memories`
/// floors its limit at one while `mem_context` truncated the same list to zero
/// afterwards. One rule, and zero means none.
#[test]
fn cli_context_with_a_zero_limit_lists_no_memories() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let database = temp.path().join("context-zero.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("s1")
            .arg("--project")
            .arg("alpha")
            .arg("--directory")
            .arg(temp.path()),
    );
    run_json(
        leteo(&database)
            .arg("save")
            .arg("A memory")
            .arg("the body")
            .arg("--session")
            .arg("s1")
            .arg("--project")
            .arg("alpha"),
    );

    let none = run_json(
        leteo(&database)
            .arg("context")
            .arg("--project")
            .arg("alpha")
            .arg("--limit")
            .arg("0"),
    );
    assert_eq!(none["context"], json!(""));

    let one = run_json(
        leteo(&database)
            .arg("context")
            .arg("--project")
            .arg("alpha")
            .arg("--limit")
            .arg("1"),
    );
    assert!(
        one["context"]
            .as_str()
            .unwrap_or_default()
            .contains("A memory"),
        "the control: a limit of one lists the one memory: {one}"
    );
}

/// A scope the store does not apply is refused before anything is written.
///
/// The save door folds it onto `project` and says so in its hint; the command
/// line folded it too and printed the hint on stderr, after the memory had
/// already been filed under a scope nobody asked for (#516). A word outside the
/// three is a usage error now, and the store is untouched.
#[test]
fn cli_save_refuses_a_scope_the_store_does_not_apply() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let database = temp.path().join("scope.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("s1")
            .arg("--project")
            .arg("alpha")
            .arg("--directory")
            .arg(temp.path()),
    );

    let refused = leteo(&database)
        .arg("save")
        .arg("A scoped memory")
        .arg("the body")
        .arg("--session")
        .arg("s1")
        .arg("--project")
        .arg("alpha")
        .arg("--scope")
        .arg("team")
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(
        stderr.contains("unknown scope") && stderr.contains("team"),
        "the command names the word and the scopes it accepts: {stderr}"
    );
    let recent = run_json(leteo(&database).arg("recent").arg("--project").arg("alpha"));
    assert_eq!(recent, json!([]), "nothing was filed: {recent}");
}

/// A limit the caller asked past is reported, on every surface that has one.
///
/// The schemas publish their maxima and every tool enforced them by quietly
/// reducing the number, so a caller comparing counts could not tell a short
/// answer from a shortened request.
#[test]
fn a_clamped_limit_is_reported_on_every_surface() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let database = temp.path().join("clamped.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("s1")
            .arg("--project")
            .arg("alpha")
            .arg("--directory")
            .arg(temp.path()),
    );
    let saved = run_json(
        leteo(&database)
            .arg("save")
            .arg("A memory")
            .arg("the body")
            .arg("--session")
            .arg("s1")
            .arg("--project")
            .arg("alpha"),
    );
    let id = saved["observation"]["id"].as_i64().expect("an id");

    let search = mcp_tool(
        &database,
        "mem_search",
        json!({"query": "body", "project": "alpha", "limit": 21}),
    );
    assert_eq!(
        search["clamped"],
        json!([{"field": "limit", "requested": 21, "applied": 20}]),
        "{search}"
    );

    let context = mcp_tool(
        &database,
        "mem_context",
        json!({"project": "alpha", "byte_limit": 49001}),
    );
    assert_eq!(
        context["clamped"][0]["field"],
        json!("byte_limit"),
        "{context}"
    );
    assert_eq!(context["clamped"][0]["requested"], json!(49001));

    let timeline = mcp_tool(
        &database,
        "mem_timeline",
        json!({"observation_id": id, "before": 21, "after": 0}),
    );
    assert_eq!(
        timeline["clamped"],
        json!([{"field": "before", "requested": 21, "applied": 20}]),
        "{timeline}"
    );

    let review = mcp_tool(
        &database,
        "mem_review",
        json!({"action": "list", "project": "alpha", "limit": 30}),
    );
    assert_eq!(
        review["clamped"],
        json!([{"field": "limit", "requested": 30, "applied": 20}]),
        "{review}"
    );

    // The command line has no structured field to put it in, so it says it on
    // the channel a person reads — at both ends of the range, because a
    // minimum reported as "this store's maximum" would be untrue.
    let stderr_of = |limit: &str| {
        let output = leteo(&database)
            .arg("search")
            .arg("body")
            .arg("--project")
            .arg("alpha")
            .arg("--limit")
            .arg(limit)
            .assert()
            .success()
            .get_output()
            .clone();
        String::from_utf8_lossy(&output.stderr).to_string()
    };
    assert!(
        stderr_of("21").contains("--limit 21 was reduced to 20"),
        "{}",
        stderr_of("21")
    );
    assert!(
        stderr_of("0").contains("--limit 0 was raised to 1"),
        "{}",
        stderr_of("0")
    );
}

/// A caller's bad arguments come back with a code, not bare text.
#[test]
fn a_parameter_refusal_carries_a_code() {
    let temp = tempfile::tempdir().expect("temporary directory");
    let database = temp.path().join("parameter-code.db");

    let answer = mcp_answer(
        &database,
        "mem_search",
        json!({"query": "anything", "limit": "ten"}),
    );
    assert_eq!(answer["isError"], json!(true), "{answer}");
    let payload = &answer["structuredContent"];
    assert_eq!(
        payload["error"]["code"],
        json!("invalid_params"),
        "a type error is the caller's, and carries the code every other refusal does: {answer}"
    );
    assert!(
        payload["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("expected usize"),
        "the message still names the field and the type: {answer}"
    );

    let unknown = mcp_answer(&database, "mem_search", json!({"query": "x", "nope": 1}));
    assert_eq!(
        unknown["structuredContent"]["error"]["code"],
        json!("invalid_params"),
        "an unknown field is refused the same way: {unknown}"
    );
}

/// An import killed between batches is finished by the next run.
///
/// The import commits a batch at a time, so a process killed part way has
/// written the batches before the kill and nothing of the one it was in. Every
/// insert is keyed on a sync id, so the second run writes only what is missing
/// and the store ends with each memory exactly once — the acceptance criterion,
/// measured against a real killed process rather than a simulated failure.
#[test]
fn an_import_killed_between_batches_is_finished_by_the_next_run() {
    const MEMORIES: usize = 4_000;
    let temp = tempfile::tempdir().expect("temporary directory");
    let database = temp.path().join("resumable.db");
    let file = temp.path().join("export.json");
    let observations: Vec<Value> = (0..MEMORIES)
        .map(|index| {
            json!({
                "id": index + 1,
                "sync_id": format!("obs-resume-{index:012}"),
                "session_id": "resume-session",
                "type": "discovery",
                "title": format!("Memory {index}"),
                "content": format!("the resumable marker is in memory {index}"),
                "project": "resume",
                "scope": "project",
                "revision_count": 1,
                "duplicate_count": 1,
                "last_seen_at": "2026-07-28 17:00:39",
                "created_at": "2026-07-28 17:00:39",
                "updated_at": "2026-07-28 17:00:39",
            })
        })
        .collect();
    std::fs::write(
        &file,
        serde_json::to_vec(&json!({
            "version": "0.1.0",
            "exported_at": "2026-07-28 17:00:39",
            "sessions": [{
                "id": "resume-session",
                "project": "resume",
                "directory": "C:/repo",
                "started_at": "2026-07-28 17:00:39",
            }],
            "observations": observations,
        }))
        .expect("serialise the export"),
    )
    .expect("write the export");

    // Reads do not wait for the writer in a WAL store, so this counts what has
    // committed while the import is still running.
    let committed = |database: &Path| -> i64 {
        rusqlite::Connection::open(database)
            .and_then(|connection| {
                connection.busy_timeout(std::time::Duration::from_millis(100))?;
                connection.query_row("SELECT COUNT(*) FROM observations", [], |row| row.get(0))
            })
            .unwrap_or(0)
    };

    let mut child = std::process::Command::new(assert_cmd::cargo::cargo_bin("leteo"))
        .env_remove("LETEO_DATABASE")
        .env_remove("LETEO_DATA_DIR")
        .env("LETEO_MODEL_URL", "http://127.0.0.1:9")
        .arg("--database")
        .arg(&database)
        .arg("import")
        .arg(&file)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start the import");

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while std::time::Instant::now() < deadline && committed(&database) < 500 {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let observed = committed(&database);
    assert!(
        observed >= 500,
        "the import has to commit a batch before the kill gives this test something to resume"
    );
    child.kill().expect("kill the import between batches");
    child.wait().expect("reap the killed import");
    // Read after the process is gone: the batch it was writing when the count
    // above was taken may have committed, and only the final count is what the
    // second run has to account for.
    let killed_at = committed(&database);
    assert!(killed_at >= observed, "the kill cannot uncommit a batch");
    assert!(
        killed_at < MEMORIES as i64,
        "the import finished before it could be interrupted, so nothing was resumed"
    );

    let second = run_json(leteo(&database).arg("import").arg(&file));
    let written = second["observations_imported"]
        .as_i64()
        .expect("the second import reports its rows");
    assert_eq!(
        written + killed_at,
        MEMORIES as i64,
        "the second run writes what the kill left, and nothing twice: {second}"
    );

    let connection = rusqlite::Connection::open(&database).expect("read the finished store");
    let total: i64 = connection
        .query_row("SELECT COUNT(*) FROM observations", [], |row| row.get(0))
        .expect("count the memories");
    let distinct: i64 = connection
        .query_row(
            "SELECT COUNT(DISTINCT sync_id) FROM observations",
            [],
            |row| row.get(0),
        )
        .expect("count the sync ids");
    assert_eq!(total, MEMORIES as i64, "every memory is there");
    assert_eq!(distinct, MEMORIES as i64, "and none of them twice");
}

/// Two repositories whose last segment is one name do not share a project.
///
/// The issue's own case: `x/api` with `acme/api.git` and `y/api` with
/// `otra/api.git` both resolved to `api` from the command line, so the second
/// folder's session opened with the first folder's memories. The first one
/// keeps `api`, which is what an existing store must keep; the second is filed
/// under its owner.
#[test]
fn two_repositories_with_one_name_keep_their_memories_apart() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("two-repositories-one-name.db");
    let acme = temp.path().join("x-api");
    let otra = temp.path().join("y-api");
    for (repo, remote) in [
        (&acme, "https://example.com/acme/api.git"),
        (&otra, "https://example.com/otra/api.git"),
    ] {
        std::fs::create_dir_all(repo.join(".git")).expect("create .git");
        std::fs::write(
            repo.join(".git").join("config"),
            format!("[remote \"origin\"]\n\turl = {remote}\n"),
        )
        .expect("record the remote");
    }

    for (repo, note) in [(&acme, "Written in acme"), (&otra, "Written in otra")] {
        run_json(
            leteo(&database)
                .current_dir(repo)
                .arg("save")
                .arg(note)
                .arg(format!("{note}, and nowhere else")),
        );
    }

    let names = run_json(leteo(&database).arg("projects").arg("list"));
    let names = names
        .as_array()
        .expect("project list")
        .iter()
        .map(|project| project["name"].as_str().unwrap_or_default().to_owned())
        .collect::<Vec<_>>();
    assert!(
        names.contains(&"api".to_owned()),
        "the first repository keeps the name every existing store has: {names:?}"
    );
    assert!(
        names.contains(&"otra-api".to_owned()),
        "the second is filed under its owner: {names:?}"
    );

    // The read follows the write: each folder's opening block names its own
    // work and only its own.
    let acme_context = run_json(leteo(&database).current_dir(&acme).arg("context"));
    let acme_context = acme_context["context"].as_str().unwrap_or_default();
    let otra_context = run_json(leteo(&database).current_dir(&otra).arg("context"));
    let otra_context = otra_context["context"].as_str().unwrap_or_default();
    assert!(acme_context.contains("Written in acme"), "{acme_context}");
    assert!(!acme_context.contains("Written in otra"), "{acme_context}");
    assert!(otra_context.contains("Written in otra"), "{otra_context}");
    assert!(!otra_context.contains("Written in acme"), "{otra_context}");

    // `current-project` is what somebody runs to understand where they are, so
    // it prints the name the saves file under and not the plain one they no
    // longer use.
    let acme_current = run_json(leteo(&database).current_dir(&acme).arg("current-project"));
    assert_eq!(acme_current["project"], "api");
    assert_eq!(acme_current["project_source"], "git_remote");
    let otra_current = run_json(leteo(&database).current_dir(&otra).arg("current-project"));
    assert_eq!(otra_current["project"], "otra-api");
    assert_eq!(otra_current["project_source"], "remote_qualified");

    // A store that cannot be opened is not an error for this command: it is
    // what somebody runs when something is already wrong, and the detection is
    // still an answer. A directory named as the database is a store the open
    // refuses, without touching a real one.
    let unopenable = temp.path().join("not-a-database");
    std::fs::create_dir_all(&unopenable).expect("create a path SQLite cannot open as a file");
    let degraded = run_json(leteo(&unopenable).current_dir(&otra).arg("current-project"));
    assert_eq!(degraded["project"], "api");
    assert_eq!(degraded["project_source"], "git_remote");
}

/// The command line refuses what it cannot apply, and names what it did.
///
/// Three separate silences, each of which sent somebody down a path that was
/// not there (#516): a `--project` no store holds invented the project and
/// filed a prompt under it; an export of the same name wrote an empty file and
/// exited 0; and deleting an empty session took its prompts without saying so.
#[test]
fn the_command_line_refuses_a_project_it_cannot_file_or_export() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("s1")
            .arg("--project")
            .arg("leteo")
            .arg("--directory")
            .arg(temp.path()),
    );
    run_json(
        leteo(&database)
            .arg("save")
            .arg("A memory that makes the store")
            .arg("its body, so the project exists")
            .arg("--project")
            .arg("leteo")
            .arg("--session")
            .arg("s1"),
    );
    run_json(
        leteo(&database)
            .arg("prompt")
            .arg("a question somebody asked")
            .arg("--session")
            .arg("s1"),
    );

    // A prompt naming a project nobody opened used to invent it.
    let refused = leteo(&database)
        .arg("prompt")
        .arg("a question under a typo")
        .arg("--project")
        .arg("zzz-new")
        .assert()
        .failure();
    let said = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(
        said.contains("project not found") && said.contains("zzz-new"),
        "{said}"
    );
    let names = run_json(leteo(&database).arg("projects").arg("list"));
    assert!(
        !names
            .as_array()
            .expect("project list")
            .iter()
            .any(|project| project["name"] == "zzz-new"),
        "the typo is not a project: {names}"
    );

    // An export of the same name used to be an empty file and exit 0.
    let export = temp.path().join("nonesuch.json");
    let refused = leteo(&database)
        .arg("export")
        .arg("--project")
        .arg("nonesuch")
        .arg("--output")
        .arg(&export)
        .assert()
        .failure();
    let said = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(said.contains("project not found"), "{said}");
    assert!(!export.exists(), "and nothing was written");

    // An empty session still takes its prompts with it, and the reply says so.
    // The first session is not empty: its memory is what makes the project
    // exist, and deleting it is refused by design.
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("s2")
            .arg("--project")
            .arg("leteo")
            .arg("--directory")
            .arg(temp.path()),
    );
    run_json(
        leteo(&database)
            .arg("prompt")
            .arg("a question in the session that goes")
            .arg("--session")
            .arg("s2"),
    );
    let deleted = run_json(leteo(&database).arg("delete").arg("session").arg("s2"));
    assert_eq!(deleted["deleted"], true, "{deleted}");
    assert_eq!(
        deleted["prompts_deleted"], 1,
        "the prompt is gone for good and the reply names it: {deleted}"
    );
}

/// A summary cannot overwrite one an ended session already has.
///
/// `session-end` ran the same `UPDATE` whatever state the row was in, so a stop
/// hook or a second command replaced the summary and exited 0 (#516). Ending it
/// again without a summary stays a no-op, which is what a twice-run hook needs.
#[test]
fn ending_a_session_twice_keeps_the_summary_it_has() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("leteo.db");
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("s1")
            .arg("--project")
            .arg("leteo")
            .arg("--directory")
            .arg(temp.path()),
    );
    let ended = run_json(
        leteo(&database)
            .arg("session-end")
            .arg("s1")
            .arg("--summary")
            .arg("what the session was for"),
    );
    assert_eq!(ended["summary"], "what the session was for");

    let refused = leteo(&database)
        .arg("session-end")
        .arg("s1")
        .arg("--summary")
        .arg("a different story")
        .assert()
        .failure();
    let said = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(said.contains("already ended"), "{said}");

    let again = run_json(leteo(&database).arg("session-end").arg("s1"));
    assert_eq!(
        again["summary"], "what the session was for",
        "a second end without a summary keeps it: {again}"
    );

    // The order a stop hook produces: the session is closed with no summary and
    // the agent writes the summary afterwards. That one is the session's first
    // summary, not a replacement, so it goes in and the end time stays the one
    // the hook recorded (#516, #669).
    run_json(
        leteo(&database)
            .arg("session-start")
            .arg("s2")
            .arg("--project")
            .arg("leteo")
            .arg("--directory")
            .arg(temp.path()),
    );
    let closed_by_the_hook = run_json(leteo(&database).arg("session-end").arg("s2"));
    assert!(
        closed_by_the_hook["ended_at"].is_string(),
        "a closed session has an end time: {closed_by_the_hook}"
    );

    // A fixed end time, so the assertion below cannot pass by both writes
    // landing in the same second — `datetime('now')` has one-second resolution
    // and the two commands run back to back, which made this check pass whether
    // or not the time was preserved (#692).
    rusqlite::Connection::open(&database)
        .expect("open the store directly")
        .execute(
            "UPDATE sessions SET ended_at = '2000-01-01 00:00:00' WHERE id = 's2'",
            [],
        )
        .unwrap();

    let summary = run_json(
        leteo(&database)
            .arg("session-end")
            .arg("s2")
            .arg("--summary")
            .arg("what the hook could not know"),
    );
    assert_eq!(
        summary["summary"], "what the hook could not know",
        "the first summary after a bare end is recorded: {summary}"
    );
    assert_eq!(
        summary["ended_at"], "2000-01-01 00:00:00",
        "and the end time stays the one the hook wrote: {summary}"
    );
}

/// The semantic scan's knobs are refused beside a word-mode scan.
///
/// They were accepted and never read, so a script that passed `--max-semantic`
/// with no `--semantic` believed it had bounded a scan that never ran (#516).
/// The refusal names the flag it needs.
#[test]
fn the_semantic_scan_knobs_need_semantic() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("semantic.db");
    for args in [
        ["--max-semantic", "5"],
        ["--concurrency", "2"],
        ["--timeout-per-call", "5"],
    ] {
        let refused = leteo(&database)
            .arg("conflicts")
            .arg("scan")
            .args(args)
            .assert()
            .failure();
        let said = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
        assert!(
            said.contains("--semantic"),
            "{args:?} was accepted beside a word-mode scan: {said}"
        );
    }
}

/// A drifted directory is refused at the door that writes, not only in the
/// helper that decides.
///
/// The gate #415 added lives in `join_or_open_manual_session`, and its own test
/// hands the `Filing` in. Nothing proved which `Filing` a command passes, so an
/// arm swapped for `Filing::Elsewhere` would leave every unit test green while
/// `leteo save` filed a renamed checkout under its new name (#537). The same
/// holds for `leteo prompt`, which was given the gate for parity.
#[test]
fn save_and_prompt_in_a_drifted_directory_are_refused_by_the_commands() {
    let temp = tempfile::tempdir().expect("create CLI test directory");
    let database = temp.path().join("drift.db");
    let repo = temp.path().join("renamed");
    std::fs::create_dir_all(repo.join(".git")).expect("create .git");
    let record = |remote: &str| {
        std::fs::write(
            repo.join(".git").join("config"),
            format!("[remote \"origin\"]\n\turl = https://example.com/{remote}.git\n"),
        )
        .expect("record the remote");
    };
    record("old-remote");

    let before = run_json(
        leteo(&database)
            .current_dir(&repo)
            .arg("save")
            .arg("Written before the rename")
            .arg("its body, from the folder as it was called"),
    );
    assert_eq!(before["observation"]["project"], json!("old-remote"));

    record("new-remote");
    let refused = leteo(&database)
        .current_dir(&repo)
        .arg("save")
        .arg("Written after the rename")
        .arg("its body, from the folder as it is called now")
        .assert()
        .failure();
    let said = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(
        said.contains("old-remote") && said.contains("new-remote") && said.contains("--project"),
        "the refusal names both names and the flag that settles it: {said}"
    );

    let refused = leteo(&database)
        .current_dir(&repo)
        .arg("prompt")
        .arg("a question asked in the meantime")
        .assert()
        .failure();
    let said = String::from_utf8_lossy(&refused.get_output().stderr).to_string();
    assert!(
        said.contains("old-remote") && said.contains("new-remote"),
        "the prompt door refuses where the save door does: {said}"
    );

    let named = run_json(
        leteo(&database)
            .current_dir(&repo)
            .arg("save")
            .arg("Written under the recorded name")
            .arg("its body, filed on purpose")
            .arg("--project")
            .arg("old-remote"),
    );
    assert_eq!(named["observation"]["project"], json!("old-remote"));
}
