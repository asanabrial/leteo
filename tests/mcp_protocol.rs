//! The MCP wire surface, driven through the real binary over stdio.
//!
//! The tool-list result carries two fields that SEP-2549 (protocol revision
//! `2026-07-28`) makes required, and a client speaking that revision rejects
//! the whole list — and therefore the connection — without them. That is a
//! contract between processes, so these tests speak the protocol rather than
//! calling handler methods: the negotiated revision lives in the session, not
//! in any type a unit test can hold.

use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::json;

/// The initialize/tools/list exchange the issue reproduced by hand, against
/// `--tools=agent`, with the store in a temporary directory. Both results
/// come back: what the server answered about itself, and the tool list.
fn exchange_at(protocol_version: &str) -> (serde_json::Value, serde_json::Value) {
    let temp = tempfile::tempdir().expect("create temporary store directory");
    let mut child = Command::new(env!("CARGO_BIN_EXE_leteo"))
        .arg("--database")
        .arg(temp.path().join("mcp-protocol.db"))
        .arg("mcp")
        .arg("--tools=agent")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn leteo mcp");

    let requests = json!([
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": protocol_version,
                "capabilities": {},
                "clientInfo": {"name": "mcp-protocol-test", "version": "1"}
            }
        },
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}
    ]);
    let stdin = child.stdin.as_mut().expect("open stdin");
    for line in requests.as_array().expect("three requests") {
        writeln!(stdin, "{line}").expect("write MCP request");
    }
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("read MCP server output");
    let stdout = String::from_utf8(output.stdout).expect("MCP stdout is UTF-8");
    let messages: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("each MCP line is JSON"))
        .collect();
    let result = |id: i64| {
        messages
            .iter()
            .find(|message| message.get("id") == Some(&json!(id)))
            .expect("response arrived")
            .get("result")
            .expect("response carries a result")
            .clone()
    };
    temp.close().expect("temporary store removed");
    (result(1), result(2))
}

fn list_tools_at(protocol_version: &str) -> serde_json::Value {
    exchange_at(protocol_version).1
}

/// A session knows what revision it is on only if the server echoed it back:
/// the cache fields below are keyed on the negotiated version, so the echo is
/// what ties each assertion to its cause.
fn assert_echo(requested: &str, initialize: &serde_json::Value) {
    assert_eq!(
        initialize.get("protocolVersion").and_then(|v| v.as_str()),
        Some(requested),
        "initialize did not echo the requested protocol revision"
    );
}

#[test]
fn a_2026_07_28_session_gets_both_cache_fields_on_the_tool_list() {
    let (initialize, listing) = exchange_at("2026-07-28");
    assert_echo("2026-07-28", &initialize);

    let keys = listing
        .as_object()
        .expect("tools/list result is an object")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        keys.contains(&"ttlMs".to_owned()) && keys.contains(&"cacheScope".to_owned()),
        "top-level keys {keys:?} must carry both SEP-2549 cache fields"
    );

    let ttl_ms = listing.get("ttlMs").expect("ttlMs is present");
    let ttl_ms = ttl_ms.as_u64().unwrap_or_else(|| {
        panic!("ttlMs is a non-negative integer, got {ttl_ms}");
    });
    assert!(
        ttl_ms > 0,
        "a zero TTL tells clients the list is never fresh"
    );
    assert_eq!(
        listing.get("cacheScope").and_then(|scope| scope.as_str()),
        Some("public"),
        "the list depends on the --tools flag alone, never on who is asking"
    );
}

#[test]
fn older_revisions_still_get_a_tool_list_without_the_cache_fields() {
    // The fields did not exist before 2026-07-28, so they are absent there
    // rather than published for every legacy client to tolerate. Every
    // revision rmcp knows below it is exercised, 2025-11-25 included — that
    // one is also the fallback for a version the server has never heard of.
    for revision in ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"] {
        let (initialize, listing) = exchange_at(revision);
        assert_echo(revision, &initialize);
        let keys = listing
            .as_object()
            .expect("tools/list result is an object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        assert!(
            !keys.contains(&"ttlMs".to_owned()) && !keys.contains(&"cacheScope".to_owned()),
            "{revision} answered {keys:?}; its schema names neither cache field"
        );
        assert_eq!(
            listing
                .get("tools")
                .and_then(|tools| tools.as_array())
                .map(Vec::len),
            Some(leteo::mcp::PROFILE_AGENT.len()),
            "{revision} still lists the agent profile"
        );
    }
}

#[test]
fn the_cache_fields_are_the_only_change_the_tool_list_gains() {
    // The list itself is byte-identical between a new-revision session and an
    // old one: same tools, same names, same schemas, same descriptions. What
    // changed is the envelope, and only the envelope.
    let current = list_tools_at("2026-07-28");
    let legacy = list_tools_at("2025-06-18");

    let current_tools = current.get("tools").expect("tools in the new listing");
    let legacy_tools = legacy.get("tools").expect("tools in the legacy listing");
    assert_eq!(
        serde_json::to_string(current_tools).expect("serialise new tool list"),
        serde_json::to_string(legacy_tools).expect("serialise legacy tool list"),
        "the added cache fields must not reach into the list itself"
    );
    assert_eq!(
        current_tools.as_array().map(Vec::len),
        Some(leteo::mcp::PROFILE_AGENT.len())
    );
}

#[test]
fn the_list_publishes_no_name_twice() {
    let listing = list_tools_at("2025-06-18");
    let tools = listing
        .get("tools")
        .and_then(|tools| tools.as_array())
        .expect("tool array");
    assert_eq!(tools.len(), leteo::mcp::PROFILE_AGENT.len());
    let names = tools
        .iter()
        .map(|tool| {
            tool.get("name")
                .and_then(|name| name.as_str())
                .expect("tool name")
        })
        .collect::<Vec<_>>();
    let unique = names
        .iter()
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(unique.len(), names.len(), "no name is published twice");
}

#[test]
fn an_unknown_revision_falls_back_to_the_ceiling_and_gets_no_cache_fields() {
    // 2025-11-25 is the server's real ceiling: a client asking for a version
    // nobody knows is answered there, and that revision names neither cache
    // field — the same shape the known legacy revisions get.
    let (initialize, listing) = exchange_at("9999-99-99");
    assert_echo("2025-11-25", &initialize);
    let keys = listing
        .as_object()
        .expect("tools/list result is an object")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        !keys.contains(&"ttlMs".to_owned()) && !keys.contains(&"cacheScope".to_owned()),
        "a fallback session answered {keys:?}; its revision names neither cache field"
    );
    assert_eq!(
        listing
            .get("tools")
            .and_then(|tools| tools.as_array())
            .map(Vec::len),
        Some(leteo::mcp::PROFILE_AGENT.len())
    );
}

/// A refusal the parameters never got past carries the same code as any other:
/// a caller's bad arguments are a refusal, and a caller that reads `error.code`
/// had nothing to read when rmcp worded it as bare text.
#[test]
fn a_parameter_refusal_carries_the_code_every_refusal_does() {
    for revision in ["2024-11-05", "2025-06-18", "2025-11-25", "2026-07-28"] {
        let reply = call_tool_at(revision, "mem_doctor", json!({"bogus": 1}));
        assert_eq!(
            reply["isError"].as_bool(),
            Some(true),
            "{revision} should refuse parameters the tool does not take: {reply}"
        );
        let structured = reply.get("structuredContent").unwrap_or_else(|| {
            panic!("{revision} refused parameters without a structured half: {reply}")
        });
        assert_eq!(
            structured["error"]["code"],
            json!("invalid_params"),
            "{revision} gave a parameter refusal a different code: {reply}"
        );
        let message = structured["error"]["message"]
            .as_str()
            .unwrap_or_else(|| panic!("{revision} dropped the refusal message: {reply}"));
        assert!(
            message.contains("unknown field `bogus`"),
            "{revision} replaced the refusal message with a pointer: {message}"
        );
        let text = reply["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{revision} dropped the refusal text: {reply}"));
        assert!(
            text.contains("unknown field `bogus`"),
            "{revision} replaced the refusal text with a pointer: {text}"
        );
    }
}

/// One `tools/call`, driven through the real binary over stdio at a revision.
///
/// The reply a session receives is built from the negotiated revision, which
/// lives in the session rather than in any type a unit test can hold, so the
/// text half is read where the client reads it: over the protocol.
fn call_tool_at(
    protocol_version: &str,
    name: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let temp = tempfile::tempdir().expect("create temporary store directory");
    let mut child = Command::new(env!("CARGO_BIN_EXE_leteo"))
        .arg("--database")
        .arg(temp.path().join("mcp-protocol.db"))
        .arg("mcp")
        .arg("--tools=agent")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn leteo mcp");

    let requests = json!([
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": protocol_version,
                "capabilities": {},
                "clientInfo": {"name": "mcp-protocol-test", "version": "1"}
            }
        },
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }
    ]);
    let stdin = child.stdin.as_mut().expect("open stdin");
    for line in requests.as_array().expect("three requests") {
        writeln!(stdin, "{line}").expect("write MCP request");
    }
    drop(child.stdin.take());

    let output = child.wait_with_output().expect("read MCP server output");
    let stdout = String::from_utf8(output.stdout).expect("MCP stdout is UTF-8");
    let messages: Vec<serde_json::Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("each MCP line is JSON"))
        .collect();
    let result = messages
        .iter()
        .find(|message| message.get("id") == Some(&json!(2)))
        .expect("response arrived")
        .get("result")
        .expect("response carries a result")
        .clone();
    temp.close().expect("temporary store removed");
    result
}

/// Every revision reads the whole answer as text, `structuredContent` beside it.
///
/// The protocol says a tool returning structured content SHOULD also return the
/// serialized JSON in a text block; it says SHOULD, not MUST, so a client that
/// reads only `content` is conformant and would otherwise render nothing. No
/// measurement has shown a client that feeds `structuredContent` to its model
/// and ignores the text, so the JSON is sent to every client rather than kept
/// from one on a revision guess. The server's ceiling is `2025-11-25`, so a
/// version it does not know is exercised through that revision.
///
/// `mem_doctor` takes no parameters and always answers, so the shape of the
/// reply is the only thing under test.
#[test]
fn every_revision_reads_the_whole_answer_as_text() {
    for revision in [
        "2024-11-05",
        "2025-03-26",
        "2025-06-18",
        "2025-11-25",
        "2026-07-28",
        "9999-99-99",
    ] {
        let reply = call_tool_at(revision, "mem_doctor", json!({}));
        let text = reply["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{revision} answered with no text block: {reply}"));
        let parsed: serde_json::Value = serde_json::from_str(text)
            .unwrap_or_else(|error| panic!("{revision} text is not JSON: {error}: {text}"));
        assert_eq!(
            parsed, reply["structuredContent"],
            "{revision} must read the whole answer as text"
        );
    }
}

/// A refusal carries its code as text at every revision.
///
/// The recovery flows — an ambiguous directory offering `available_projects`
/// and a `recovery_token`, a store that is busy and says so — are read from the
/// text block by a client that cannot read `structuredContent`, so a refusal
/// shortened to a pointer sentence would leave them unusable.
#[test]
fn a_refusal_carries_its_code_as_text_at_every_revision() {
    for revision in ["2024-11-05", "2025-06-18", "2025-11-25", "2026-07-28"] {
        let reply = call_tool_at(revision, "mem_get_observation", json!({"id": 999999}));
        assert_eq!(
            reply["isError"].as_bool(),
            Some(true),
            "{revision} should refuse an observation that does not exist: {reply}"
        );
        let text = reply["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{revision} refusal lost its text: {reply}"));
        let parsed: serde_json::Value = serde_json::from_str(text)
            .unwrap_or_else(|error| panic!("{revision} refusal text is not JSON: {error}: {text}"));
        assert_eq!(
            parsed["error"]["code"].as_str(),
            Some("observation_not_found"),
            "{revision} refusal must carry its code as text: {parsed}"
        );
    }
}

/// What one tool answers, asked by a server started in `directory`.
fn tool_result_in(
    database: &std::path::Path,
    directory: &std::path::Path,
    tool: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    let mut child = Command::new(env!("CARGO_BIN_EXE_leteo"))
        .arg("--database")
        .arg(database)
        .arg("mcp")
        .arg("--tools=agent")
        .current_dir(directory)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn leteo mcp");
    let requests = json!([
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "mcp-protocol-test", "version": "1"}
            }
        },
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}
        }
    ]);
    let stdin = child.stdin.as_mut().expect("open stdin");
    for line in requests.as_array().expect("three requests") {
        writeln!(stdin, "{line}").expect("write MCP request");
    }
    drop(child.stdin.take());
    let output = child.wait_with_output().expect("read MCP server output");
    let stdout = String::from_utf8(output.stdout).expect("MCP stdout is UTF-8");
    stdout
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("each line is JSON"))
        .find(|message| message.get("id") == Some(&json!(2)))
        .expect("response arrived")["result"]
        .clone()
}

/// A directory whose project cannot be detected names none, and the review
/// queue then reads the whole store as it did before it narrowed to the project
/// it was started in. Narrowing to nothing instead would list nothing, which a
/// person would read as an empty queue.
///
/// The directory is one whose project configuration is refused, because that is
/// a detection failure a test can build without a repository.
#[test]
fn the_review_queue_of_a_directory_with_no_project_is_the_whole_store() {
    let temp = tempfile::tempdir().expect("create temporary directory");
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(workspace.join(".leteo")).expect("create the configuration directory");
    std::fs::write(
        workspace.join(".leteo").join("config.json"),
        br#"{"project_name": "../other"}"#,
    )
    .expect("write a configuration detection refuses");
    let database = temp.path().join("review.db");
    for project in ["alpha", "beta"] {
        let output = Command::new(env!("CARGO_BIN_EXE_leteo"))
            .arg("--database")
            .arg(&database)
            .args([
                "save",
                &format!("A decision of {project}"),
                "A body worth rereading",
            ])
            .args(["--project", project])
            .output()
            .expect("run leteo save");
        assert!(output.status.success(), "{output:?}");
    }
    rusqlite::Connection::open(&database)
        .expect("open the seeded store")
        .execute(
            "UPDATE observations SET review_after = datetime('now', '-1 day')",
            [],
        )
        .expect("make both memories due");

    let reply = tool_result_in(
        &database,
        &workspace,
        "mem_review",
        json!({"action": "list"}),
    );

    assert_ne!(reply["isError"], json!(true), "{reply}");
    assert_eq!(
        reply["structuredContent"]["count"],
        json!(2),
        "both projects' memories are due and no project narrows the list: {reply}"
    );
}

/// The hint on a direct read of memory `id`, asked by a server started in
/// `directory`.
fn hint_of(database: &std::path::Path, directory: &std::path::Path, id: i64) -> Option<String> {
    let reply = tool_result_in(
        database,
        directory,
        "mem_get_observation",
        json!({"id": id}),
    );
    let answer = &reply["structuredContent"];
    assert_eq!(answer["observation"]["id"], json!(id), "{reply}");
    answer["hint"].as_str().map(str::to_owned)
}

#[test]
fn an_opened_memory_names_the_files_it_cites_that_the_repository_removed() {
    let temp = tempfile::tempdir().expect("create temporary directory");
    let repository = temp.path().join("alpha");
    std::fs::create_dir_all(repository.join("src/deep")).expect("create the repository");
    let git = |arguments: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&repository)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/nowhere",
            ])
            .args(arguments)
            .status()
            .expect("run git");
        assert!(status.success());
    };
    git(&["init", "--quiet"]);
    std::fs::write(repository.join("src/kept.rs"), "").unwrap();
    std::fs::write(repository.join("src/inner.rs"), "inner").unwrap();
    std::fs::write(repository.join("src/.gitignore"), "build/\n").unwrap();
    let gone = ["a", "b", "c", "d", "e", "gone", "y", "z"].map(|name| format!("src/{name}.rs"));
    for path in &gone {
        std::fs::write(repository.join(path), path).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "everything"]);
    git(&["mv", "src/e.rs", "src/deep/e.rs"]);
    std::fs::remove_file(repository.join("src/inner.rs")).unwrap();
    std::fs::write(repository.join("src/deep/inner.rs"), "rewritten").unwrap();
    for path in gone.iter().filter(|path| *path != "src/e.rs") {
        std::fs::remove_file(repository.join(path)).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "less"]);
    std::fs::write(repository.join("src/before.rs"), "renamed").unwrap();
    git(&["add", "."]);
    git(&["commit", "--quiet", "-m", "one more"]);
    git(&["mv", "src/before.rs", "src/after.rs"]);
    git(&["commit", "--quiet", "-m", "renamed"]);
    git(&["rm", "--quiet", "src/after.rs"]);
    git(&["commit", "--quiet", "-m", "and removed"]);

    let database = temp.path().join("citations.db");
    let save = |title: &str, body: &str, more: &[&str]| -> i64 {
        let output = Command::new(env!("CARGO_BIN_EXE_leteo"))
            .arg("--database")
            .arg(&database)
            .args(["save", title, body])
            .args(more)
            .output()
            .expect("run leteo save");
        assert!(output.status.success(), "{output:?}");
        rusqlite::Connection::open(&database)
            .unwrap()
            .query_row("SELECT MAX(id) FROM observations", [], |row| row.get(0))
            .unwrap()
    };
    let here = ["--project", "alpha"];
    let whole = save(
        "All of it is here",
        "See `src/kept.rs:12`, `inner.rs`, `deep/inner.rs`, `src/build/out.rs`, `src/never.rs` and `and/or`.",
        &here,
    );
    let moved = save(
        "Some of it moved",
        "`src/kept.rs` calls `src/e.rs`, `src/b.rs:3`, `c.rs`, `src/never.rs`, `src/d.rs` and `src/a.rs`.",
        &here,
    );
    let one = save(
        "The cache lives in `src/gone.rs`",
        "It expires hourly.",
        &here,
    );
    let renamed = save("A rename", "`src/before.rs` became `src/after.rs`.", &here);
    let elsewhere = save(
        "Another repository",
        "See `src/z.rs`.",
        &["--project", "beta"],
    );
    let personal = save(
        "A habit",
        "See `src/y.rs`.",
        &["--project", "alpha", "--scope", "personal"],
    );

    let ask = |id| hint_of(&database, &repository, id);
    // A git slower than the limit costs the sentence, and a loaded machine has
    // such a moment: what must be said is asked for again.
    let told = |id| {
        (0..20)
            .find_map(|_| ask(id))
            .expect("the removed files are named")
    };
    assert_eq!(ask(whole), None);
    let said = told(moved);
    assert!(
        said.contains("in this repository: src/e.rs, src/b.rs, c.rs and 2 more."),
        "{said}"
    );
    let said = told(one);
    assert!(said.contains("in this repository: src/gone.rs."), "{said}");
    let said = told(renamed);
    assert!(
        said.contains("in this repository: src/before.rs, src/after.rs."),
        "both names of a rename are cited and both are gone: {said}"
    );
    assert_eq!(
        ask(elsewhere),
        None,
        "another project's files are not looked for here"
    );
    assert_eq!(ask(personal), None);
    assert_eq!(
        hint_of(&database, temp.path(), one),
        None,
        "outside the repository there is nothing to look in"
    );

    // A git that cannot answer: an unread listing would pass for an empty one.
    std::fs::write(repository.join(".git/index"), "not an index").unwrap();
    assert_eq!(ask(one), None);
}
