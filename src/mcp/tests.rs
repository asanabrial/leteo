use std::collections::BTreeSet;

use super::*;

#[test]
fn every_reply_satisfies_the_output_schema_the_tool_declares() {
    // A tool that answers with less than its own schema demands is a tool
    // that fails on any client which validates — OpenCode rejected every
    // `mem_search` and `mem_context` with `data must have required property
    // 'project_path'`. The cause is a Rust distinction that vanishes on the
    // wire: `#[serde(skip_serializing_if = "String::is_empty")]` omits the
    // field while `schemars`, seeing a plain `String`, marks it required.
    // Only `Option` says "may be absent" to both halves.
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(crate::memory::model::AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: "Chose SQLite".to_owned(),
            content: "one writer, many readers".to_owned(),
            tool_name: None,
            project: Some("leteo".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap();
    for index in 0..4 {
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: format!("A neighbour on the timeline {index}"),
                content: format!("with a body of its own {index}"),
                tool_name: Some("probe".to_owned()),
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    store
        .add_prompt(crate::memory::model::AddPrompt {
            session_id: "s1".to_owned(),
            content: "why sqlite?".to_owned(),
            project: None,
        })
        .unwrap();

    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());
    let schemas: std::collections::HashMap<String, serde_json::Value> = server
        .router
        .list_all()
        .into_iter()
        .filter_map(|tool| {
            let schema = tool.output_schema.as_ref()?;
            Some((
                tool.name.to_string(),
                serde_json::Value::Object((**schema).clone()),
            ))
        })
        .collect();

    let search = |project: Option<&str>, all_projects: bool| {
        let Json(output) = server
            .mem_search(Parameters(SearchParams {
                query: "sqlite".to_owned(),
                kind: None,
                project: project.map(str::to_owned),
                all_projects,
                scope: None,
                limit: None,
                match_mode: MatchMode::All,
            }))
            .expect("the search succeeds");
        serde_json::to_value(output).unwrap()
    };
    let call = |value: serde_json::Value| value;
    let saved: i64 = 1;
    let replies = [
        ("mem_search", search(Some("leteo"), false)),
        ("mem_search", search(None, true)),
        (
            "mem_context",
            call(
                serde_json::to_value(
                    server
                        .mem_context(Parameters(
                            serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
                        ))
                        .expect("the context succeeds")
                        .0,
                )
                .unwrap(),
            ),
        ),
        (
            "mem_get_observation",
            call(
                serde_json::to_value(
                    server
                        .mem_get_observation(Parameters(
                            serde_json::from_value(json!({ "id": saved })).unwrap(),
                        ))
                        .expect("the read succeeds")
                        .0,
                )
                .unwrap(),
            ),
        ),
        (
            "mem_timeline",
            call(
                serde_json::to_value(
                    server
                        .mem_timeline(Parameters(
                            serde_json::from_value(json!({ "observation_id": saved })).unwrap(),
                        ))
                        .expect("the timeline succeeds")
                        .0,
                )
                .unwrap(),
            ),
        ),
    ];

    for (tool, reply) in replies {
        let schema = &schemas[tool];
        let mut faults = Vec::new();
        check_against_schema(&reply, schema, schema, tool, &mut faults);
        assert!(
            faults.is_empty(),
            "{tool}: {faults:?}
{reply}"
        );
    }
}

fn check_against_schema(
    value: &serde_json::Value,
    schema: &serde_json::Value,
    root: &serde_json::Value,
    path: &str,
    faults: &mut Vec<String>,
) {
    if let Some(reference) = schema.get("$ref").and_then(serde_json::Value::as_str) {
        let name = reference.trim_start_matches("#/$defs/");
        if let Some(target) = root.get("$defs").and_then(|defs| defs.get(name)) {
            check_against_schema(value, target, root, path, faults);
        }
        return;
    }
    let kinds: Vec<&str> = match schema.get("type") {
        Some(serde_json::Value::String(one)) => vec![one.as_str()],
        Some(serde_json::Value::Array(many)) => {
            many.iter().filter_map(serde_json::Value::as_str).collect()
        }
        _ => Vec::new(),
    };
    if !kinds.is_empty() {
        let actual = match value {
            serde_json::Value::Null => "null",
            serde_json::Value::Bool(_) => "boolean",
            serde_json::Value::Number(number) => {
                if number.is_f64() {
                    "number"
                } else {
                    "integer"
                }
            }
            serde_json::Value::String(_) => "string",
            serde_json::Value::Array(_) => "array",
            serde_json::Value::Object(_) => "object",
        };
        let fits = kinds.contains(&actual) || (actual == "integer" && kinds.contains(&"number"));
        if !fits {
            faults.push(format!("{path} is {actual}, declared {kinds:?}"));
            return;
        }
    }
    if value.is_null() {
        return;
    }
    if let Some(object) = value.as_object() {
        for key in schema
            .get("required")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
        {
            if !object.contains_key(key) {
                faults.push(format!("{path} omitted required {key}"));
            }
        }
        if let Some(properties) = schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
        {
            for (key, sub) in object {
                if let Some(declared) = properties.get(key) {
                    check_against_schema(sub, declared, root, &format!("{path}.{key}"), faults);
                }
            }
        }
    }
    if let (Some(list), Some(items)) = (value.as_array(), schema.get("items")) {
        for (index, entry) in list.iter().enumerate() {
            check_against_schema(entry, items, root, &format!("{path}[{index}]"), faults);
        }
    }
}

/// The model is sent each tool's input schema, and the dialect URI is bytes it
/// pays for on every tool and never uses. The raw router still carries it,
/// which is what makes this a check of the server's own pass and not of
/// schemars.
#[test]
fn no_input_schema_carries_the_dialect_uri() {
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(
            Store::open(crate::store::StoreConfig::new(
                tempfile::tempdir().unwrap().path().join("mcp.db"),
            ))
            .unwrap(),
        )),
        McpOptions::default(),
    );
    assert!(
        LeteoMcpServer::router()
            .list_all()
            .iter()
            .any(|tool| tool.input_schema.contains_key("$schema")),
        "schemars no longer stamps the dialect, so this test checks nothing"
    );
    let carrying: Vec<_> = server
        .router
        .list_all()
        .into_iter()
        .filter(|tool| tool.input_schema.contains_key("$schema"))
        .map(|tool| tool.name)
        .collect();
    assert!(carrying.is_empty(), "{carrying:?}");
}

/// The three fields a model is sent for each tool, in the unit
/// `session_cost.py` falls back to when `tiktoken` is absent.
///
/// `outputSchema` is left out for the reason `model_visible_tool()` leaves it
/// out: a client hands the model a tool's name, description and input schema,
/// and the reply's structure is not described to it.
fn model_visible_tokens(server: &LeteoMcpServer) -> usize {
    server
        .router
        .list_all()
        .iter()
        .map(|tool| {
            let bytes = serde_json::to_vec(&serde_json::json!({
                "name": tool.name,
                "description": tool.description.as_deref().unwrap_or(""),
                "inputSchema": &*tool.input_schema,
            }))
            .expect("a published tool serialises")
            .len();
            bytes.div_ceil(4)
        })
        .sum()
}

/// The agent profile's `tools/list` may not grow past what it costs today.
///
/// The list is paid on every session of every user before any memory is used, so
/// a `///` sentence added for one caller is a permanent tax on every other. The
/// ceiling is this guard's own measurement of the same three fields in compact
/// wire bytes rounded up per tool, which is what a client actually receives; on
/// the tree that set it, `session_cost.py`'s spaced-JSON count read 5,332 for
/// the same tools, against 6,008 on 0.6.1. Raising the ceiling is a deliberate
/// edit beside the change that needs it, never an accident of prose.
///
/// It went from 5,125 to 5,140 for `match_mode`, whose old sentence read as if
/// the default gave up when one word was missing: agents sent `any` in 48 of 86
/// recorded searches, and that mode ranked worse.
const MODEL_VISIBLE_TOOLS_CEILING: usize = 5_140;

#[test]
fn the_model_visible_tool_list_stays_under_its_recorded_ceiling() {
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(
            Store::open(crate::store::StoreConfig::new(
                tempfile::tempdir().unwrap().path().join("mcp.db"),
            ))
            .unwrap(),
        )),
        McpOptions {
            tools: Some("agent".to_owned()),
            ..McpOptions::default()
        },
    );
    // A sum over an empty list is 0, and `0 <= ceiling` passes: a profile name
    // that stopped resolving would make this guard green having measured
    // nothing. The count it must be measuring is the profile's own length.
    assert_eq!(
        server.router.list_all().len(),
        PROFILE_AGENT.len(),
        "the guard measures the agent profile, not an empty or other list"
    );
    let measured = model_visible_tokens(&server);
    assert!(
        measured <= MODEL_VISIBLE_TOOLS_CEILING,
        "the model-visible tools/list is {measured} bytes/4-tokens, past the recorded ceiling of \
         {MODEL_VISIBLE_TOOLS_CEILING}; cut a description or raise the ceiling in the same commit"
    );
}

#[test]
fn tool_schemas_carry_no_format_json_schema_has_never_defined() {
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(
            Store::open(crate::store::StoreConfig::new(
                tempfile::tempdir().unwrap().path().join("mcp.db"),
            ))
            .unwrap(),
        )),
        McpOptions::default(),
    );

    let mut offenders = Vec::new();
    for tool in server.router.list_all() {
        let schemas = [
            ("input", Some(tool.input_schema.clone())),
            ("output", tool.output_schema.clone()),
        ];
        for (half, schema) in schemas {
            let Some(schema) = schema else { continue };
            let schema = serde_json::Value::Object((*schema).clone());
            let mut found = Vec::new();
            collect_formats(&schema, &mut found);
            for format in found {
                if RUST_NUMERIC_FORMATS.contains(&format.as_str()) {
                    offenders.push(format!("{} {half}: {format}", tool.name));
                }
            }
        }
    }
    assert!(offenders.is_empty(), "{offenders:?}");

    let search = server
        .router
        .list_all()
        .into_iter()
        .find(|tool| tool.name == "mem_search")
        .expect("mem_search is exposed");
    let limit = &search.input_schema["properties"]["limit"];
    assert!(
        limit["minimum"]
            .as_i64()
            .is_some_and(|minimum| minimum >= 0),
        "{limit}"
    );
    assert!(
        limit["type"]
            .as_array()
            .is_some_and(|types| types.contains(&serde_json::json!("integer"))),
        "{limit}"
    );
}

fn collect_formats(value: &serde_json::Value, found: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(format) = map.get("format").and_then(serde_json::Value::as_str) {
                found.push(format.to_owned());
            }
            for nested in map.values() {
                collect_formats(nested, found);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_formats(item, found);
            }
        }
        _ => {}
    }
}

#[test]
fn exposes_exactly_twenty_seven_tools_with_output_schemas() {
    let tools = LeteoMcpServer::router().list_all();
    let names: BTreeSet<_> = tools.iter().map(|tool| tool.name.as_ref()).collect();

    assert_eq!(tools.len(), 27);
    assert_eq!(
        names,
        BTreeSet::from([
            "mem_capture_passive",
            "mem_compare",
            "mem_consolidate",
            "mem_context",
            "mem_current_project",
            "mem_delete",
            "mem_doctor",
            "mem_get_observation",
            "mem_judge",
            "mem_merge_projects",
            "mem_pin",
            "mem_projects",
            "mem_recent",
            "mem_review",
            "mem_save",
            "mem_save_prompt",
            "mem_search",
            "mem_session_end",
            "mem_session_start",
            "mem_session_summary",
            "mem_stats",
            "mem_suggest_topic_key",
            "mem_timeline",
            "mem_unpin",
            "mem_update",
            "settings_get",
            "settings_set",
        ])
    );
    assert!(tools.iter().all(|tool| tool.output_schema.is_some()));
}

/// The README badge's tool count is the router's, not a number typed beside it.
///
/// It said 22 while the router served 23: the count was written when the badge
/// was added, and nothing held it to the list it names — the same way three
/// README sentences about the benchmarks described a table the page no longer
/// held. Both halves of the badge carry the count, the `alt` text a screen
/// reader gets and the shields URL that draws the picture, so both are read: a
/// change that fixes one and not the other is the copy this exists to catch.
#[test]
fn the_readme_badge_names_the_tools_the_router_registers() {
    let served = LeteoMcpServer::router().list_all().len();
    let readme =
        std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("README.md"))
            .expect("read README.md");
    let badge = readme
        .lines()
        .find(|line| line.contains("img.shields.io/badge/MCP-"))
        .expect("README.md should carry the MCP badge");

    let alt = badge
        .split_once("alt=\"MCP: ")
        .and_then(|(_, rest)| rest.split_once(" tools\""))
        .map(|(count, _)| count)
        .expect("the MCP badge's alt text should say `MCP: N tools`");
    let url = badge
        .split_once("badge/MCP-")
        .and_then(|(_, rest)| rest.split_once("%20tools-"))
        .map(|(count, _)| count)
        .expect("the MCP badge's shields URL should say `MCP-N%20tools`");

    assert_eq!(
        alt.parse::<usize>()
            .expect("the alt text's count is not a number"),
        served,
        "README.md's badge says {alt} tools and the router serves {served}"
    );
    assert_eq!(
        url.parse::<usize>()
            .expect("the shields URL's count is not a number"),
        served,
        "README.md's badge draws {url} tools and the router serves {served}"
    );
}

#[test]
fn initialize_metadata_identifies_leteo_package() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(crate::store::StoreConfig::new(
        temp.path().join("metadata.db"),
    ))
    .unwrap();
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());

    let info = ServerHandler::get_info(&server);

    assert_eq!(info.server_info.name, "leteo");
    assert_eq!(info.server_info.title.as_deref(), Some("Leteo"));
    assert_eq!(info.server_info.version, crate::build_info::version());
    assert!(info.capabilities.tools.is_some());
    let instructions = info.instructions.expect("server instructions");
    assert!(
        instructions
            .starts_with("Local-first persistent memory tools backed by the Leteo SQLite store.")
    );
    assert!(instructions.contains("ambiguous_project"));
    assert!(instructions.contains(SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT));
    assert!(instructions.contains("unknown_project"));
}

#[test]
fn applies_tool_defaults() {
    let save: SaveParams = serde_json::from_value(json!({
        "title": "title",
        "content": "content"
    }))
    .unwrap();
    let search: SearchParams = serde_json::from_value(json!({ "query": "sqlite" })).unwrap();
    let review: ReviewParams = serde_json::from_value(json!({ "action": "list" })).unwrap();
    let delete: DeleteParams =
        serde_json::from_value(json!({ "id": 1, "expected_project": "leteo" })).unwrap();
    let timeline: TimelineParams = serde_json::from_value(json!({ "observation_id": 1 })).unwrap();
    let capture: CapturePassiveParams = serde_json::from_value(json!({
        "content": "## Key Learnings:\n- Prefer transactions"
    }))
    .unwrap();

    assert_eq!(save.session_id, None);
    assert_eq!(save.content.as_deref(), Some("content"));
    assert_eq!(save.kind, "manual");
    assert_eq!(save.scope, "project");
    assert_eq!(search.match_mode, MatchMode::All);
    assert!(!search.all_projects);
    assert_eq!(SearchMode::from(MatchMode::Any), SearchMode::Any);
    assert_eq!(review.limit, 10);
    assert!(!delete.hard_delete);
    assert_eq!((timeline.before, timeline.after), (5, 5));
    assert_eq!(capture.source, "mcp-passive");
    assert_eq!(manual_session_id("leteo"), "manual-save-leteo");
    assert!(is_manual_session_id(&manual_session_id("leteo")));
    assert!(is_manual_session_id(&manual_session_id("")));
    assert!(!is_manual_session_id("manual-savings"));
    assert!(!is_manual_session_id("0d9e7c1a-agent"));
}

/// The prompt a saved memory is linked to, read from the store: the save reply
/// no longer carries the record, only its identity.
fn stored_prompt(server: &LeteoMcpServer, id: i64) -> Option<String> {
    server
        .lock_store()
        .unwrap()
        .get_observation(id)
        .unwrap()
        .prompt_sync_id
}

fn test_server(options: McpOptions) -> (tempfile::TempDir, LeteoMcpServer) {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), options);
    (temp, server)
}

fn ambiguous_detection() -> ProjectDetection {
    ProjectDetection {
        project: String::new(),
        source: crate::project::SOURCE_AMBIGUOUS.to_owned(),
        path: "C:/workspace".to_owned(),
        available_projects: vec!["alpha".to_owned(), "beta".to_owned()],
        warning: None,
        error_hint: Some("multiple repositories found".to_owned()),
    }
}

fn error_payload(result: &CallToolResult) -> serde_json::Value {
    result
        .structured_content
        .clone()
        .expect("structured error payload")
}

/// A title is a name, and the save says when its bound cut one.
///
/// It used to share the body's fifty thousand bytes, so `mem_save` with a
/// 60,000-character title answered with 50,319 bytes and nothing said the title
/// had been touched.
#[test]
fn a_long_title_is_cut_and_the_save_says_so() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("long-title", "leteo", "C:/workspace")
            .unwrap();
    }
    let long = "palabra".repeat(10_000);
    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "long-title",
                "title": long,
                "content": "body",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let cut = saved
        .title_storage_truncation
        .expect("the save says the title was cut");
    assert_eq!(cut.original_bytes, long.len());
    assert_eq!(cut.stored_bytes, saved.observation.title.len());
    assert!(
        saved.observation.title.len() <= crate::memory::normalize::TITLE_MAX_BYTES,
        "{}",
        saved.observation.title.len()
    );
    assert!(
        saved.observation.title.ends_with("... [truncated]"),
        "{}",
        saved.observation.title
    );
}

/// The update door reports a title cut the way the save door does.
///
/// `mem_update` is the other full-body write, and it had the same body-only
/// bound on the field beside the body. A reply that cut a title and said
/// nothing leaves the caller believing the name it sent is the name stored.
#[test]
fn a_long_title_is_cut_on_update_and_the_reply_says_so() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("update-title", "leteo", "C:/workspace")
            .unwrap();
    }
    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "update-title",
                "title": "A short name",
                "content": "body",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let long = "palabra".repeat(10_000);
    let updated = server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "id": saved.observation.id,
                "expected_project": "leteo",
                "title": long,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let cut = updated
        .title_storage_truncation
        .expect("the update says the title was cut");
    assert_eq!(cut.original_bytes, long.len());
    assert_eq!(cut.stored_bytes, updated.observation.memory.title.len());
    assert!(
        updated.observation.memory.title.len() <= crate::memory::normalize::TITLE_MAX_BYTES,
        "{}",
        updated.observation.memory.title.len()
    );
}

/// Characters nobody can see are removed from every write, and every write
/// says so.
///
/// The reply is the only thing that tells a caller its text was changed before
/// it was stored: the body is not echoed, and a zero-width space or a bidi
/// override leaves the visible words identical. The counts are for the fields
/// that were written in this call, so an update that changes only the title
/// does not report characters in the body it left alone.
#[test]
fn invisible_characters_are_stripped_and_every_write_says_so() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("invisible", "leteo", "C:/workspace")
            .unwrap();
    }

    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "invisible",
                "title": "zero\u{200B}width",
                "content": "body\u{202E}text",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(saved.observation.title, "zerowidth");
    assert!(
        saved.hint.as_deref().is_some_and(
            |hint| hint.contains("2 invisible or bidirectional characters were removed")
        ),
        "{:?}",
        saved.hint
    );
    {
        let store = server.lock_store().unwrap();
        let stored = store.get_observation(saved.observation.id).unwrap();
        assert_eq!(stored.title, "zerowidth");
        assert_eq!(stored.content, "bodytext");
    }

    let updated = server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "id": saved.observation.id,
                "expected_project": "leteo",
                "title": "second\u{2067}name",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(updated.observation.memory.title, "secondname");
    assert!(
        updated
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("1 invisible or bidirectional character was removed")),
        "{:?}",
        updated.hint
    );

    let summary = server
        .mem_session_summary(Parameters(
            serde_json::from_value(json!({
                "session_id": "invisible",
                "content": "## Goal\nKeep the \u{2066}ordering of chunks\n",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        summary
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("1 invisible or bidirectional character was removed")),
        "{:?}",
        summary.hint
    );
    {
        let store = server.lock_store().unwrap();
        let stored = store.get_observation(summary.observation.id).unwrap();
        assert!(!stored.content.contains('\u{2066}'), "{:?}", stored.content);
    }

    let prompt = server
        .mem_save_prompt(Parameters(
            serde_json::from_value(json!({
                "session_id": "invisible",
                "content": "why\u{FEFF} now",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        prompt
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("1 invisible or bidirectional character was removed")),
        "{:?}",
        prompt.hint
    );
    {
        let store = server.lock_store().unwrap();
        let stored = store.get_prompt(prompt.prompt.id).unwrap();
        assert_eq!(stored.content, "why now");
    }

    let ended = server
        .mem_session_end(Parameters(
            serde_json::from_value(json!({
                "id": "invisible",
                "summary": "done\u{200B}now",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        ended
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("1 invisible or bidirectional character was removed")),
        "{:?}",
        ended.hint
    );
}

/// Every tool that stores a text takes a known credential out of it, says which
/// kind, and never says the value.
#[test]
fn a_credential_is_redacted_by_every_writing_tool_and_named_by_kind() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("credentials", "leteo", "C:/workspace")
            .unwrap();
    }
    let kind = "Slack webhook";
    let value = crate::memory::secrets::sample(kind);
    let text = format!("The alerts are sent to {value} from the nightly job");
    let told = |tool: &str, hint: Option<&str>| {
        let hint = hint.unwrap_or_default();
        assert!(
            hint.contains(&format!("Redacted before storing: {kind}.")),
            "{tool}: {hint:?}"
        );
        assert!(!hint.contains(&value), "{tool} repeats the value");
    };

    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "credentials", "title": "Alert channel", "content": text,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    told("mem_save", saved.hint.as_deref());

    let id = saved.observation.id;
    for change in [
        json!({"id": id, "expected_project": "leteo", "title": text}),
        json!({"id": id, "expected_project": "leteo", "find": "nightly job", "replace": value}),
        json!({"id": id, "expected_project": "leteo", "content": text}),
    ] {
        let updated = server
            .mem_update(Parameters(serde_json::from_value(change).unwrap()))
            .unwrap()
            .0;
        told("mem_update", updated.hint.as_deref());
    }

    // The fragment alone is no credential; with the words already there it is.
    let (start, end) = value.split_at(value.len() - 20);
    for (stored, edit) in [
        (
            format!("The alerts go to {start}"),
            json!({"find": start, "replace": value}),
        ),
        (
            format!("The alerts go to {start}HERE"),
            json!({"find": "HERE", "replace": end}),
        ),
    ] {
        let prepared = server
            .mem_update(Parameters(
                serde_json::from_value(json!({
                    "id": id, "expected_project": "leteo", "content": stored,
                }))
                .unwrap(),
            ))
            .unwrap()
            .0;
        assert!(
            !prepared.hint.unwrap_or_default().contains("Redacted"),
            "half an address is not one"
        );
        let mut edit = edit;
        edit["id"] = json!(id);
        edit["expected_project"] = json!("leteo");
        let edited = server
            .mem_update(Parameters(serde_json::from_value(edit).unwrap()))
            .unwrap()
            .0;
        told("mem_update by fragment", edited.hint.as_deref());
    }

    let other = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "credentials", "title": "Second note", "content": "Nothing in it",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let merged = server
        .mem_consolidate(Parameters(
            serde_json::from_value(json!({
                "expected_project": "leteo",
                "source_ids": [id, other.observation.id],
                "title": "Both notes",
                "content": text,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    told("mem_consolidate", merged.hint.as_deref());

    let prompt = server
        .mem_save_prompt(Parameters(
            serde_json::from_value(json!({"session_id": "credentials", "content": text})).unwrap(),
        ))
        .unwrap()
        .0;
    told("mem_save_prompt", prompt.hint.as_deref());

    let summary = server
        .mem_session_summary(Parameters(
            serde_json::from_value(json!({"session_id": "credentials", "content": text})).unwrap(),
        ))
        .unwrap()
        .0;
    told("mem_session_summary", summary.hint.as_deref());

    let ended = server
        .mem_session_end(Parameters(
            serde_json::from_value(json!({"id": "credentials", "summary": text})).unwrap(),
        ))
        .unwrap()
        .0;
    told("mem_session_end", ended.hint.as_deref());

    let exported = serde_json::to_string(&server.lock_store().unwrap().export().unwrap()).unwrap();
    assert!(!exported.contains(&value), "a stored text holds the value");
    assert!(exported.contains(&format!("[REDACTED: {kind}]")));
}

/// An id that cannot name a row is refused with the bound in the message.
#[test]
fn a_session_id_past_its_bound_is_refused_by_session_start() {
    let (_temp, server) = test_server(McpOptions::default());
    let long = "s".repeat(5_000);
    let refused = match server.mem_session_start(Parameters(
        serde_json::from_value(json!({ "id": long })).unwrap(),
    )) {
        Ok(_) => panic!("a 5,000-character session id was accepted"),
        Err(refused) => refused,
    };
    let payload = error_payload(&refused);
    let said = payload.to_string();
    assert!(
        said.contains("at most 128 bytes"),
        "the refusal names the bound: {said}"
    );
}

/// A listing carries what an agent can act on from it, and the record keeps
/// the rest.
///
/// The memory here carries a prompt link, a session and the default scope.
/// `mem_search` and `mem_context` used to send every one of them, plus the
/// memory's `sync_id`; no tool takes any of them back, and `mem_context` is the
/// reply a session opens with. `mem_get_observation` still answers with the
/// whole record. A save names its candidates once, in `candidates`, rather
/// than again in three fields that restated the first of them.
#[test]
fn listings_and_saves_carry_no_field_no_tool_takes_back() {
    let (_temp, server) = test_server(McpOptions::default());
    let id = {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("lean", "leteo", "C:/workspace")
            .unwrap();
        store
            .add_observation(AddObservation {
                session_id: "lean".to_owned(),
                kind: "decision".to_owned(),
                title: "Keyset pagination for the orders list".to_owned(),
                content: "A cursor makes page N cost what page 1 costs.".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: Some("prompt-lean".to_owned()),
            })
            .unwrap()
            .observation
            .id
    };
    let dropped = [
        "sync_id",
        "session_id",
        "prompt_sync_id",
        "project",
        "scope",
    ];

    let searched = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "keyset pagination", "project": "leteo" }))
                .unwrap(),
        ))
        .unwrap()
        .0;
    let hit = serde_json::to_value(&searched.results[0].observation).unwrap();
    assert_eq!(hit["id"], json!(id));
    let context = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
        ))
        .unwrap()
        .0;
    let entry = serde_json::to_value(&context.observations[0]).unwrap();
    assert_eq!(entry["id"], json!(id));
    for (surface, row) in [("mem_search", &hit), ("mem_context", &entry)] {
        for field in dropped {
            assert!(row.get(field).is_none(), "{surface} sends {field}: {row}");
        }
    }

    let whole = server
        .mem_get_observation(Parameters(
            serde_json::from_value(json!({ "id": id })).unwrap(),
        ))
        .unwrap()
        .0;
    let record = serde_json::to_value(&whole).unwrap();
    assert_eq!(
        record["observation"]["prompt_sync_id"],
        json!("prompt-lean"),
        "the whole record keeps what a listing leaves out: {record}"
    );

    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "lean",
                "title": "Keyset pagination for the orders list, again",
                "content": "A cursor makes page N cost what page 1 costs, as decided.",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let reply = serde_json::to_value(&saved).unwrap();
    for field in ["judgment_required", "judgment_status", "judgment_id"] {
        assert!(
            reply.get(field).is_none(),
            "mem_save sends {field}: {reply}"
        );
    }
    assert!(reply.get("candidates").is_some(), "{reply}");
}

#[test]
fn listings_preview_the_body_and_only_mem_get_observation_returns_it_whole() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("preview", "leteo", "C:/workspace")
            .unwrap();
    }

    let long = format!("needle {}", "a lot of body text. ".repeat(200))
        .trim()
        .to_owned();
    assert!(long.len() > PREVIEW_BYTES * 4);
    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "preview",
                "title": "A memory with a long body",
                "content": long,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let id = saved.observation.id;

    let searched = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "needle", "project": "leteo" })).unwrap(),
        ))
        .unwrap()
        .0;
    let hit = &searched.results[0].observation;
    assert!(hit.content_truncated);
    assert!(hit.content.len() < PREVIEW_BYTES + 32);
    assert!(hit.content.starts_with("needle"));
    assert!(hit.content.ends_with("... [truncated]"));
    assert_eq!(hit.title, "A memory with a long body");

    let context = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
        ))
        .unwrap()
        .0;
    assert!(context.observations[0].content_truncated);
    assert!(context.observations[0].content.len() < PREVIEW_BYTES + 32);

    let whole = server
        .mem_get_observation(Parameters(
            serde_json::from_value(json!({ "id": id })).unwrap(),
        ))
        .unwrap()
        .0;
    assert!(!whole.observation.content_truncated);
    assert_eq!(whole.observation.content, long);

    server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "preview",
                "title": "A short one",
                "content": "needle, briefly",
            }))
            .unwrap(),
        ))
        .unwrap();
    let searched = server
        .mem_search(Parameters(
            serde_json::from_value(json!({
                "query": "briefly", "project": "leteo"
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(!searched.results[0].observation.content_truncated);
    let payload = serde_json::to_value(&searched).unwrap();
    assert!(payload["results"][0].get("content_truncated").is_none());
}

/// A full search page carries bodies for its leading rows and titles for the
/// rest, and the JSON says which is which.
///
/// The body on every row was the largest thing this tool sent — a full page of
/// ten 400-byte previews, measured at 1,049 tokens per search on a real store.
/// The rows below the cut keep everything an agent needs to choose one: title,
/// type and id. `content` is absent rather than empty, so a client that reads
/// the schema knows the body is elsewhere.
#[test]
fn a_full_search_page_previews_only_its_leading_rows() {
    let (_temp, server) = test_server(McpOptions::default());
    let total = SEARCH_PREVIEW_ROWS + 3;
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("page", "leteo", "C:/workspace")
            .unwrap();
        for n in 0..total {
            store
                .add_observation(AddObservation {
                    session_id: "page".to_owned(),
                    kind: "decision".to_owned(),
                    title: format!("Paging needle {n}"),
                    content: format!("needle in body {n}. {}", "text. ".repeat(150)),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        }
    }

    let searched = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "needle", "project": "leteo", "limit": 10 }))
                .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(searched.results.len(), total, "the fixture fills one page");
    for (rank, result) in searched.results.iter().enumerate() {
        let hit = &result.observation;
        if rank < SEARCH_PREVIEW_ROWS {
            assert!(
                hit.content_truncated,
                "row {rank} is one of the page's leading rows"
            );
            assert!(hit.content.len() < PREVIEW_BYTES + 32, "row {rank}");
        } else {
            assert!(hit.content.is_empty(), "row {rank} is a title row");
            assert!(!hit.content_truncated, "row {rank}");
            assert!(hit.title.starts_with("Paging needle"), "row {rank}");
        }
    }

    let payload = serde_json::to_value(&searched).unwrap();
    let rows = payload["results"].as_array().unwrap();
    assert!(
        rows[SEARCH_PREVIEW_ROWS - 1].get("content").is_some(),
        "the last previewed row carries its body"
    );
    assert!(
        rows[SEARCH_PREVIEW_ROWS].get("content").is_none(),
        "the first title row omits it rather than sending an empty string"
    );

    // The published schema has to say the same, or a client that validates
    // against it would refuse the reply this tool just sent.
    let schema = serde_json::to_value(schemars::schema_for!(SearchOutput)).unwrap();
    let row = &schema["$defs"]["SearchResultOutput"];
    let required = row["required"].as_array().cloned().unwrap_or_default();
    assert!(
        !required.iter().any(|field| field == "content"),
        "a title row carries no `content`, so the schema cannot require one: {row}"
    );
    assert_eq!(
        row["properties"]["content"]["type"], "string",
        "when it is there, it is the same 400-byte-preview string as before"
    );
}

fn search_result_for_preview(content: String, semantic: bool) -> SearchResult {
    SearchResult {
        observation: crate::memory::model::Observation {
            id: 1,
            sync_id: "preview-row".to_owned(),
            session_id: "s1".to_owned(),
            kind: "discovery".to_owned(),
            title: "Preview fixture row".to_owned(),
            content,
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
            created_at: "2026-01-01 00:00:00".to_owned(),
            updated_at: "2026-01-01 00:00:00".to_owned(),
            deleted_at: None,
        },
        rank: -1.0,
        partial: false,
        semantic,
    }
}

/// A literal match past the opening cut still shows up in a leading row, as
/// the complete paragraph that carries it.
#[test]
fn late_paragraph_survives_search_preview() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("late", "leteo", "C:/workspace")
            .unwrap();
    }
    let intro = "Introducción de relleno que habla de otras cosas sin nombrar el tema. ".repeat(8);
    assert!(
        intro.len() >= 500,
        "the introduction must fill the prefix: {}",
        intro.len()
    );
    let overhead =
        SEARCH_OMITTED_PREFIX.len() + 1 + crate::memory::normalize::TRUNCATED_MARKER.len();
    let mut paragraph =
        "Nunca uses la memoria tardía sin drenar la cola; la espera evita reintentos duplicados."
            .to_owned();
    while paragraph.len() + " La señal 🐈 sigue aquí.".len() + overhead <= PREVIEW_BYTES {
        paragraph.push_str(" La señal 🐈 sigue aquí.");
    }
    while paragraph.len() + " 🐈".len() + overhead <= PREVIEW_BYTES {
        paragraph.push_str(" 🐈");
    }
    while paragraph.len() + "ñ".len() + overhead <= PREVIEW_BYTES {
        paragraph.push('ñ');
    }
    assert!(
        !paragraph.is_ascii(),
        "the excerpt has to exercise multibyte text"
    );
    assert_eq!(
        SEARCH_OMITTED_PREFIX.len()
            + paragraph.len()
            + 1
            + crate::memory::normalize::TRUNCATED_MARKER.len(),
        PREVIEW_BYTES,
        "the complete paragraph and both markers must fit the budget exactly"
    );
    let body = format!("{intro}\n\n{paragraph}");
    let prefix_today = crate::memory::normalize::truncate_content(body.clone(), PREVIEW_BYTES);
    assert!(
        !prefix_today.contains(&paragraph),
        "the matching paragraph has to be absent from today's prefix"
    );

    server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "late",
                "title": "La respuesta vive al final",
                "content": body,
            }))
            .unwrap(),
        ))
        .unwrap();
    let searched = server
        .mem_search(Parameters(
            serde_json::from_value(json!({
                "query": "tardía duplicados",
                "project": "leteo",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let hit = &searched.results[0].observation;
    assert!(hit.content_truncated);
    assert!(
        hit.content.len() <= PREVIEW_BYTES,
        "the excerpt and both omission markers stay in the published budget: {}",
        hit.content
    );
    assert!(
        hit.content.starts_with(SEARCH_OMITTED_PREFIX),
        "the leading omission marker marks the skipped introduction: {:?}",
        hit.content
    );
    assert!(
        hit.content
            .ends_with(crate::memory::normalize::TRUNCATED_MARKER),
        "the trailing omission marker marks the skipped tail: {:?}",
        hit.content
    );
    assert!(
        hit.content.contains(&paragraph),
        "the complete paragraph, negation and all, survives verbatim: {:?}",
        hit.content
    );
    assert_eq!(
        hit.content,
        format!(
            "{SEARCH_OMITTED_PREFIX}{paragraph} {}",
            crate::memory::normalize::TRUNCATED_MARKER
        ),
        "both omission markers bracket the complete paragraph"
    );
}

/// A winning paragraph longer than the budget keeps the prefix rather than
/// being cut or passed over for a shorter, less relevant paragraph.
#[test]
fn an_oversized_winning_paragraph_keeps_the_search_prefix() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("late-oversized", "leteo", "C:/workspace")
            .unwrap();
    }
    let intro = format!(
        "{}ñ{}",
        "a".repeat(PREVIEW_BYTES - crate::memory::normalize::TRUNCATED_MARKER.len() - 1),
        "b".repeat(200)
    );
    let paragraph = format!(
        "Nunca uses latecache {} sin drenar la cola; la espera evita duplicados.",
        "de verdad ".repeat(60)
    );
    assert!(
        SEARCH_OMITTED_PREFIX.len()
            + paragraph.len()
            + 1
            + crate::memory::normalize::TRUNCATED_MARKER.len()
            > PREVIEW_BYTES,
        "the winning paragraph has to be oversized"
    );
    let body = format!("{intro}\n\n{paragraph}");
    server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "late-oversized",
                "title": "Un párrafo ganador demasiado largo",
                "content": body.clone(),
            }))
            .unwrap(),
        ))
        .unwrap();
    let searched = server
        .mem_search(Parameters(
            serde_json::from_value(json!({
                "query": "latecache duplicados",
                "project": "leteo",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let hit = &searched.results[0].observation;
    assert!(hit.content_truncated);
    assert_eq!(
        hit.content,
        crate::memory::normalize::truncate_content(body, PREVIEW_BYTES),
        "an oversized winning paragraph keeps the exact prefix fallback"
    );
    assert!(hit.content.len() <= PREVIEW_BYTES);
    assert!(!hit.content.contains("latecache"));
    assert!(
        !hit.content.contains('\u{fffd}'),
        "the prefix cut lands on a character boundary"
    );
}

/// A row found by meaning carries no lexical promise, so the prefix stands even
/// when a late paragraph happens to contain the queried words.
#[test]
fn a_semantic_search_row_keeps_the_prefix_preview() {
    let intro = "Introducción de relleno que habla de otras cosas sin nombrar el tema. ".repeat(8);
    let paragraph =
        "Nunca uses la memoria tardía sin drenar la cola; la espera evita reintentos duplicados.";
    let body = format!("{intro}\n\n{paragraph}");
    let rows = crate::mcp::search_page(
        vec![search_result_for_preview(body.clone(), true)],
        "tardía duplicados",
    );
    let row = &rows[0];
    assert_eq!(
        row["content"],
        json!(crate::memory::normalize::truncate_content(
            body,
            PREVIEW_BYTES
        )),
        "a semantic row falls back to the prefix preview"
    );
    assert_eq!(row["content_truncated"], json!(true));
    assert_eq!(row["semantic"], json!(true));
}

/// Every timestamp in a reply, by the path that reaches it.
fn timestamps(value: &serde_json::Value, path: &str, found: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::Object(fields) => {
            for (name, field) in fields {
                timestamps(field, &format!("{path}.{name}"), found);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                timestamps(item, path, found);
            }
        }
        serde_json::Value::String(text)
            if path.ends_with("_at") || path.ends_with("_after") || path.ends_with("_activity") =>
        {
            found.push((path.to_owned(), text.clone()));
        }
        _ => {}
    }
}

/// No reply spells a second, and a memory touched within its minute says so.
///
/// The opening block cut them long ago and its siblings here did not, so the
/// same instant arrived in two spellings and the longer one was paid for on
/// every row of every search.
#[test]
fn every_reply_sends_its_timestamps_to_the_minute() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    let mut replies: Vec<(&str, serde_json::Value)> = Vec::new();
    macro_rules! ask {
        ($name:ident, $arguments:tt) => {{
            let reply = server
                .$name(Parameters(
                    serde_json::from_value(json!($arguments)).unwrap(),
                ))
                .unwrap()
                .0;
            let reply = serde_json::to_value(reply).unwrap();
            replies.push((stringify!($name), reply.clone()));
            reply
        }};
    }

    ask!(mem_session_start, { "id": "minutes", "project": "leteo", "directory": "C:/repo" });
    ask!(mem_save_prompt, { "session_id": "minutes", "content": "why the collector stalls" });
    let saved = ask!(mem_save, {
        "session_id": "minutes", "title": "Zarandajas of the collector",
        "content": "The first body.", "type": "decision",
    });
    let id = saved["observation"]["id"]
        .as_i64()
        .expect("the id of the save");
    ask!(mem_update, { "id": id, "expected_project": "leteo", "content": "The second body." });
    ask!(mem_save, {
        "session_id": "minutes", "title": "Garambainas of the scheduler",
        "content": "What the timeline lists after the first.", "type": "decision",
    });
    server
        .lock_store()
        .unwrap()
        .connection()
        .execute(
            "UPDATE observations
                SET created_at = '2026-12-14 00:12:24', updated_at = '2026-12-14 00:12:51',
                    last_seen_at = '2026-12-14 00:12:59', review_after = '2027-06-14 00:12:24'",
            [],
        )
        .unwrap();

    let found = ask!(mem_search, { "query": "zarandajas" });
    let fetched = ask!(mem_get_observation, { "id": id, "include_history": true });
    ask!(mem_timeline, { "observation_id": id });
    ask!(mem_context, {});
    ask!(mem_review, { "action": "mark_reviewed", "expected_project": "leteo", "observation_id": id });
    ask!(mem_session_end, { "id": "minutes", "summary": "What the collector was for" });
    ask!(mem_timeline, { "observation_id": id });
    ask!(mem_context, {});
    ask!(mem_stats, {});
    ask!(mem_projects, {});
    ask!(mem_delete, { "id": id, "expected_project": "leteo" });
    let deleted = ask!(mem_get_observation, { "id": id });
    assert!(
        deleted["observation"]["deleted_at"].is_string(),
        "{deleted}"
    );

    for row in [&found["results"][0], &fetched["observation"]] {
        assert_eq!(row["created_at"], "2026-12-14 00:12", "{row}");
        assert_eq!(
            row["updated_at"], "2026-12-14 00:12",
            "a revision within the minute is still said: {row}"
        );
        assert_eq!(row["last_seen_at"], "2026-12-14 00:12", "{row}");
        assert_eq!(row["review_after"], "2027-06-14 00:12", "{row}");
    }

    let mut walked = std::collections::BTreeSet::new();
    for (tool, reply) in &replies {
        let mut found = Vec::new();
        timestamps(reply, tool, &mut found);
        for (path, sent) in found {
            assert_eq!(sent.len(), 16, "{path} is {sent:?}");
            walked.insert(path);
        }
    }
    // Most of these are left out of a reply that has no value for them, so a
    // fixture that stopped giving one would leave its conversion unwatched.
    for path in [
        "mem_context.prompts.created_at",
        "mem_context.sessions.ended_at",
        "mem_context.sessions.last_activity",
        "mem_get_observation.observation.created_at",
        "mem_get_observation.observation.deleted_at",
        "mem_get_observation.observation.last_seen_at",
        "mem_get_observation.observation.review_after",
        "mem_get_observation.observation.updated_at",
        "mem_get_observation.versions.replaced_at",
        "mem_projects.projects.last_activity",
        "mem_save_prompt.prompt.created_at",
        "mem_session_end.ended_at",
        "mem_session_start.session.started_at",
        "mem_stats.projects.last_activity",
        "mem_timeline.after.created_at",
        "mem_timeline.after.last_seen_at",
        "mem_timeline.after.updated_at",
        "mem_timeline.session_info.ended_at",
        "mem_update.observation.review_after",
    ] {
        assert!(walked.contains(path), "{path} was not sent: {walked:#?}");
    }
}

/// The preview of a body whose opening is unrelated and whose second paragraph
/// is `paragraph`, without its two markers.
fn excerpt_of(paragraph: &str, query: &str) -> Option<String> {
    let intro = "Introducción de relleno que habla de otras cosas sin nombrar el tema. ".repeat(8);
    let body = format!("{intro}\n\n{paragraph}");
    let rows = crate::mcp::search_page(vec![search_result_for_preview(body.clone(), false)], query);
    let content = rows[0]["content"].as_str().expect("a preview");
    assert!(content.len() <= PREVIEW_BYTES, "{}", content.len());
    assert_eq!(rows[0]["content_truncated"], json!(true));
    let excerpt = content
        .strip_prefix(SEARCH_OMITTED_PREFIX)?
        .strip_suffix(crate::memory::normalize::TRUNCATED_MARKER)
        .expect("both markers")
        .trim_end();
    assert!(
        body.contains(excerpt),
        "a verbatim slice of the body: {excerpt:?}"
    );
    Some(excerpt.to_owned())
}

/// A paragraph too long to show gives the sentences that matched.
///
/// It used to give nothing: the row kept the opening, which for 94 of 224
/// previews in recorded searches covered fewer of the words asked for.
#[test]
fn an_oversized_winning_paragraph_shows_its_best_sentences() {
    let filler = "Una frase larga de contexto que no dice nada de lo que se preguntó aquí. ";
    let before = "No lo apagues mientras queden trabajos en la cola.";
    let wanted = "El latecache pierde los duplicados si se vacía a medias: ñandú.";
    let long = filler.repeat(6);

    let excerpt = excerpt_of(
        &format!("{long}{before} {wanted} {long}"),
        "latecache duplicados",
    )
    .expect("the sentence that matched");
    assert!(
        excerpt.contains(&format!("{before} {wanted}")),
        "the sentence before it holds the negation: {excerpt:?}"
    );
    assert!(
        excerpt.ends_with('.') && excerpt.starts_with("No lo"),
        "whole sentences only: {excerpt:?}"
    );

    let listed = excerpt_of(
        &format!("{long}\n- latecache drena duplicados\n- otra cosa\n{long}"),
        "latecache duplicados",
    )
    .expect("a list item is a sentence");
    assert!(
        listed.contains("- latecache drena duplicados\n- otra cosa"),
        "{listed:?}"
    );

    // The sentence before leaves no room for the second of the pair, so a run
    // of one sentence would show that context and lose half the question.
    let first = "El latecache se vacía por completo cada noche antes de la copia de seguridad.";
    let second = "Después se eliminan los duplicados que hayan quedado en la tabla de trabajo.";
    let roomy = format!("{}.", "contexto previo ".repeat(16).trim_end());
    let pair = excerpt_of(
        &format!("{long}{roomy} {first} {second} {long}"),
        "latecache duplicados",
    )
    .expect("the two sentences that matched");
    assert!(
        pair.contains(&format!("{first} {second}")),
        "one word in each of two adjacent sentences: {pair:?}"
    );

    let split = excerpt_of(
        &format!("{long}Aquí latecache. {long}Aquí latecache con duplicados. {long}"),
        "latecache duplicados",
    )
    .expect("the run that covers both words");
    assert!(
        split.contains("Aquí latecache con duplicados."),
        "more words beat an earlier sentence: {split:?}"
    );

    assert_eq!(
        excerpt_of(
            &format!("latecache {} duplicados.", "de verdad ".repeat(60)),
            "latecache duplicados"
        ),
        None,
        "no whole sentence fits, so the opening stands"
    );
}

/// The sentences have to beat the opening, not equal it.
#[test]
fn sentences_that_only_tie_the_opening_leave_it_in_place() {
    let filler = "Una frase larga de contexto que no dice nada de lo que se preguntó aquí. ";
    let long = filler.repeat(6);
    let opening = format!("El latecache abre la memoria. {long}");
    let paragraph = format!("{long}Aquí latecache. {long}Y aquí duplicados. {long}");
    let body = format!("{opening}\n\n{paragraph}");
    let rows = crate::mcp::search_page(
        vec![search_result_for_preview(body.clone(), false)],
        "latecache duplicados",
    );
    assert_eq!(
        rows[0]["content"],
        json!(crate::memory::normalize::truncate_content(
            body,
            PREVIEW_BYTES
        ))
    );
}

/// Equal coverage is not an improvement to choose on, and among paragraphs the
/// earliest one wins the tie.
#[test]
fn late_paragraph_preview_prefers_the_earliest_tie() {
    let intro = "Introducción de relleno que habla de otras cosas sin nombrar el tema. ".repeat(8);
    let first = "Primero: no uses latecache sin drenar la cola.";
    let second = "Segundo: tampoco uses latecache sin drenar la cola.";
    let body = format!("{intro}\n\n{first}\n\n{second}");
    let rows = crate::mcp::search_page(
        vec![search_result_for_preview(body, false)],
        "latecache cola",
    );
    let content = rows[0]["content"].as_str().expect("a preview");
    assert!(
        content.contains(first) && !content.contains(second),
        "the earliest matching paragraph wins the tie: {content:?}"
    );
    assert_eq!(
        content,
        format!(
            "{SEARCH_OMITTED_PREFIX}{first} {}",
            crate::memory::normalize::TRUNCATED_MARKER
        )
    );
}

/// The prefix also stands when the query has no content terms to compare on or
/// a late paragraph only ties what the prefix already shows.
#[test]
fn late_paragraph_preview_needs_greater_lexical_coverage() {
    let later = format!(
        "Nunca uses la memoria tardía sin drenar la cola.\n\n{}",
        "filler ".repeat(100)
    );
    let body_without_terms = format!("Una entrada corta.\n\n{later}");
    for (body, query) in [
        (body_without_terms.clone(), "the and"),
        (body_without_terms, "ausente"),
    ] {
        assert!(
            body.len() > PREVIEW_BYTES,
            "the body has to exceed the preview"
        );
        let rows =
            crate::mcp::search_page(vec![search_result_for_preview(body.clone(), false)], query);
        assert_eq!(
            rows[0]["content"],
            json!(crate::memory::normalize::truncate_content(
                body,
                PREVIEW_BYTES
            )),
            "no lexical evidence keeps the prefix for {query:?}"
        );
    }

    let prefix_term = "needle";
    let body_with_equal_coverage = format!(
        "{prefix_term} short intro.\n\n{prefix_term} later paragraph.\n\n{}",
        "filler ".repeat(100)
    );
    assert!(
        crate::memory::normalize::truncate_content(body_with_equal_coverage.clone(), PREVIEW_BYTES)
            .contains(prefix_term),
        "the fixture has to put the term in the prefix"
    );
    let rows = crate::mcp::search_page(
        vec![search_result_for_preview(
            body_with_equal_coverage.clone(),
            false,
        )],
        prefix_term,
    );
    assert_eq!(
        rows[0]["content"],
        json!(crate::memory::normalize::truncate_content(
            body_with_equal_coverage,
            PREVIEW_BYTES
        )),
        "equal coverage is not an improvement and keeps the prefix"
    );
}

#[test]
fn every_listing_previews_not_just_search_and_context() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("wide", "leteo", "C:/workspace")
            .unwrap();
    }
    let long = "a lot of body text. ".repeat(200).trim().to_owned();
    let mut ids = Vec::new();
    for n in 0..3 {
        let saved = server
            .mem_save(Parameters(
                serde_json::from_value(json!({
                    "session_id": "wide",
                    "title": format!("A memory with a long body {n}"),
                    "content": long,
                }))
                .unwrap(),
            ))
            .unwrap()
            .0;
        ids.push(saved.observation.id);
    }

    let timeline = server
        .mem_timeline(Parameters(
            serde_json::from_value(json!({ "observation_id": ids[1] })).unwrap(),
        ))
        .unwrap()
        .0;
    assert!(timeline.focus.content_truncated);
    assert!(timeline.focus.content.len() < PREVIEW_BYTES + 32);
    let neighbours = timeline.before.iter().chain(timeline.after.iter());
    assert!(neighbours.clone().count() >= 2);
    for entry in neighbours {
        assert!(entry.content_truncated);
        assert!(entry.content.len() < PREVIEW_BYTES + 32);
    }

    let stored = server
        .lock_store()
        .unwrap()
        .get_observation(ids[0])
        .unwrap();
    let review = ReviewOutput::listing(vec![stored], &Default::default(), 1);
    assert_eq!(review.observations.len(), 1);
    assert!(review.observations[0].content_truncated);
}

#[test]
fn tool_profiles_select_the_registered_tools() {
    assert_eq!(resolve_tools("").unwrap(), None);
    assert_eq!(resolve_tools(" all ").unwrap(), None);
    assert_eq!(resolve_tools("agent,all").unwrap(), None);
    assert_eq!(
        resolve_tools("mem_save, mem_search").unwrap(),
        Some(BTreeSet::from([
            "mem_save".to_owned(),
            "mem_search".to_owned()
        ]))
    );
    assert_eq!(
        resolve_tools("agent").unwrap().map(|tools| tools.len()),
        Some(PROFILE_AGENT.len())
    );
    assert_eq!(
        resolve_tools("agent,admin")
            .unwrap()
            .map(|tools| tools.len()),
        Some(PROFILE_AGENT.len() + PROFILE_ADMIN.len())
    );

    for wrong in [
        "agnet",
        "AGENT",
        "no_existe",
        "agent,no_existe",
        "mem_serch",
    ] {
        let refusal =
            resolve_tools(wrong).expect_err(&format!("{wrong} is not a profile and not a tool"));
        assert!(
            refusal.contains("unknown tool or profile")
                && refusal.contains("agent, admin and all")
                && refusal.contains("mem_search"),
            "the refusal has to name what there is: {refusal}"
        );
    }
    assert_eq!(resolve_tools("  ,  ,  ").unwrap(), None);

    // A removal takes one tool out of what the rest of the list names, in any
    // order, and never widens it back to every tool.
    let hooked = resolve_tools("agent,-mem_save_prompt,-mem_session_end").unwrap();
    let mut expected: BTreeSet<String> = PROFILE_AGENT.iter().map(|t| (*t).to_owned()).collect();
    expected.remove("mem_save_prompt");
    expected.remove("mem_session_end");
    assert_eq!(hooked, Some(expected.clone()));
    assert_eq!(
        resolve_tools("-mem_session_end,agent,-mem_save_prompt").unwrap(),
        Some(expected)
    );
    let all_but_one = resolve_tools("all,-mem_stats").unwrap().unwrap();
    assert_eq!(
        all_but_one.len(),
        PROFILE_AGENT.len() + PROFILE_ADMIN.len() - 1
    );
    assert!(!all_but_one.contains("mem_stats"));
    assert_eq!(
        resolve_tools("mem_save,-mem_save").unwrap(),
        Some(BTreeSet::new()),
        "removing the last tool leaves none, not every tool"
    );
    for wrong in ["-mem_save", "agent,-mem_serch"] {
        assert!(resolve_tools(wrong).is_err(), "{wrong} is refused");
    }

    let (_temp, agent) = test_server(McpOptions {
        tools: Some("agent".to_owned()),
        ..McpOptions::default()
    });
    let names: BTreeSet<_> = agent
        .router
        .list_all()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert_eq!(names.len(), PROFILE_AGENT.len());
    assert!(names.contains("mem_save"));
    assert!(!names.contains("mem_delete"));

    let (_temp, admin) = test_server(McpOptions {
        tools: Some("admin,mem_search".to_owned()),
        ..McpOptions::default()
    });
    let names: BTreeSet<_> = admin
        .router
        .list_all()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    assert_eq!(names.len(), PROFILE_ADMIN.len() + 1);
    assert!(names.contains("mem_delete"));
    assert!(names.contains("mem_search"));
    assert!(!names.contains("mem_save"));
}

#[test]
fn every_tool_declares_behavior_annotations() {
    let tools = LeteoMcpServer::router().list_all();
    let read_only = BTreeSet::from([
        "mem_context",
        "mem_current_project",
        "mem_doctor",
        "mem_get_observation",
        "mem_projects",
        "mem_recent",
        "mem_search",
        "mem_stats",
        "mem_suggest_topic_key",
        "mem_timeline",
        "settings_get",
    ]);
    let destructive = BTreeSet::from([
        "mem_consolidate",
        "mem_delete",
        "mem_merge_projects",
        "mem_save",
        "mem_update",
    ]);

    for tool in &tools {
        let annotations = tool
            .annotations
            .as_ref()
            .unwrap_or_else(|| panic!("{} declares annotations", tool.name));
        assert!(
            annotations.title.is_some(),
            "{} declares a title",
            tool.name
        );
        assert_eq!(annotations.open_world_hint, Some(false), "{}", tool.name);
        assert_eq!(
            annotations.read_only_hint,
            Some(read_only.contains(tool.name.as_ref())),
            "{}",
            tool.name
        );
        assert_eq!(
            annotations.destructive_hint,
            Some(destructive.contains(tool.name.as_ref())),
            "{}",
            tool.name
        );
    }
}

/// The name and source a settled write answers with.
///
/// The tests here are about which project a door picks, not about the sentence
/// that explains a qualified one; this keeps them reading as before.
fn pair(settled: crate::project::SettledProject) -> (String, String) {
    (settled.project, settled.source)
}

fn explicit_project_resolution(
    server: &LeteoMcpServer,
    store: &Store,
    requested: &str,
) -> Result<(String, String), CallToolResult> {
    let detection = ProjectDetection {
        project: "leteo".to_owned(),
        source: crate::project::SOURCE_GIT_ROOT.to_owned(),
        path: "C:/workspace".to_owned(),
        available_projects: Vec::new(),
        warning: None,
        error_hint: None,
    };
    server
        .resolve_write_project(
            store,
            Some(requested.to_owned()),
            &detection,
            ProjectChoice::default(),
        )
        .map(pair)
}

#[test]
fn a_name_only_an_empty_hook_session_carries_is_refused_as_unknown() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    store.create_session("hook", "tmp", "C:/elsewhere").unwrap();

    let error = explicit_project_resolution(&server, &store, "tmp")
        .expect_err("an empty session a hook opened is not a project");
    assert_eq!(error_payload(&error)["error"]["code"], "unknown_project");
}

#[test]
fn a_name_an_empty_session_recorded_for_this_directory_resolves() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    store
        .create_session("hook", "recorded-here", "C:/workspace")
        .unwrap();

    assert_eq!(
        explicit_project_resolution(&server, &store, "recorded-here").unwrap(),
        ("recorded-here".to_owned(), SOURCE_KNOWN_PROJECT.to_owned())
    );
}

#[test]
fn a_name_an_empty_session_recorded_for_another_directory_is_refused() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    store
        .create_session("hook", "recorded-there", "C:/elsewhere")
        .unwrap();

    let error = explicit_project_resolution(&server, &store, "recorded-there")
        .expect_err("a name only another directory carries is not known here");
    assert_eq!(error_payload(&error)["error"]["code"], "unknown_project");
}

#[test]
fn a_project_opened_with_mem_session_start_is_accepted_before_it_holds_anything() {
    let (_temp, server) = test_server(McpOptions::default());
    server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({"session_id": "s1", "project": "fresh"})).unwrap(),
        ))
        .unwrap();
    let store = server.lock_store().unwrap();

    assert_eq!(
        explicit_project_resolution(&server, &store, "fresh").unwrap(),
        ("fresh".to_owned(), SOURCE_KNOWN_PROJECT.to_owned())
    );
}

#[test]
fn mem_session_start_naming_a_project_declares_a_session_a_hook_opened() {
    let (_temp, server) = test_server(McpOptions::default());
    server
        .lock_store()
        .unwrap()
        .create_session("s1", "tmp", "C:/elsewhere")
        .unwrap();
    assert!(
        explicit_project_resolution(&server, &server.lock_store().unwrap(), "tmp").is_err(),
        "undeclared until the caller names it"
    );

    server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({"session_id": "s1", "project": "tmp"})).unwrap(),
        ))
        .unwrap();

    assert!(explicit_project_resolution(&server, &server.lock_store().unwrap(), "tmp").is_ok());
}

#[test]
fn mem_session_start_without_a_project_declares_nothing() {
    let (_temp, server) = test_server(McpOptions::default());
    server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({"session_id": "s1", "directory": "C:/elsewhere/quiet"}))
                .unwrap(),
        ))
        .unwrap();
    let store = server.lock_store().unwrap();
    let session = store.get_session("s1").unwrap();

    assert!(!store.project_exists(&session.project).unwrap());
}

#[test]
fn explicit_projects_must_be_backed_by_known_context() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    // Recorded in another directory on purpose: a session under this project in
    // *this* directory would make the directory drift, and the point of this
    // test is the known-project path, not the drift gate that has its own test
    // below.
    store
        .create_declared_session("known", "known-project", "C:/elsewhere")
        .unwrap();
    let detection = ProjectDetection {
        project: "leteo".to_owned(),
        source: crate::project::SOURCE_GIT_ROOT.to_owned(),
        path: "C:/workspace".to_owned(),
        available_projects: Vec::new(),
        warning: None,
        error_hint: None,
    };

    assert_eq!(
        server
            .resolve_write_project(&store, None, &detection, ProjectChoice::default())
            .map(pair)
            .unwrap(),
        (
            "leteo".to_owned(),
            crate::project::SOURCE_GIT_ROOT.to_owned()
        )
    );
    assert_eq!(
        server
            .resolve_write_project(
                &store,
                Some("LETEO".to_owned()),
                &detection,
                ProjectChoice::default()
            )
            .map(pair)
            .unwrap(),
        (
            "leteo".to_owned(),
            crate::project::SOURCE_GIT_ROOT.to_owned()
        )
    );
    assert_eq!(
        server
            .resolve_write_project(
                &store,
                Some("known-project".to_owned()),
                &detection,
                ProjectChoice::default()
            )
            .map(pair)
            .unwrap(),
        ("known-project".to_owned(), SOURCE_KNOWN_PROJECT.to_owned())
    );

    let error = server
        .resolve_write_project(
            &store,
            Some("invented".to_owned()),
            &detection,
            ProjectChoice::default(),
        )
        .map(pair)
        .expect_err("invented projects are refused");
    let payload = error_payload(&error);
    assert_eq!(payload["error"]["code"], "unknown_project");
    assert_eq!(payload["detected_project"], "leteo");

    let error = server
        .resolve_write_project(
            &store,
            Some("   ".to_owned()),
            &detection,
            ProjectChoice::default(),
        )
        .map(pair)
        .expect_err("blank projects are refused");
    assert_eq!(error_payload(&error)["error"]["code"], "invalid_project");
}

/// A directory whose sessions were recorded under another project does not
/// silently take the name detection now resolves to.
///
/// Adding a remote to a repository named by its directory, renaming the remote,
/// or pointing it at a fork changes what `origin` says, and Leteo used to file
/// the next memory under the new name with nothing said — the earlier memories
/// stayed under the old one, and the two halves of the project could no longer
/// see each other. The ambiguity the directory already knows how to report is
/// reused: the same error code, the same candidate list, the same recovery
/// token. Only the silent pick is refused; a caller that names a side has made
/// the choice the ambiguity was asking for and resolves it on its own, because
/// the tools that share this path cannot all send a token — `mem_update` has
/// neither a reason nor a token, and `mem_capture_passive` has no project at
/// all. That half is held by `a_drifted_directory_lets_mem_update_move_a_memory`
/// and `a_passive_capture_in_a_drifted_directory_keeps_the_project_whole`.
#[test]
fn a_remote_that_changed_makes_the_write_ask_which_project() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    store
        .create_session("old", "old-remote", "C:/repo")
        .unwrap();
    let detection = ProjectDetection {
        project: "new-remote".to_owned(),
        source: crate::project::SOURCE_GIT_REMOTE.to_owned(),
        path: "C:/repo".to_owned(),
        available_projects: Vec::new(),
        warning: None,
        error_hint: None,
    };

    let error = server
        .resolve_write_project(&store, None, &detection, ProjectChoice::default())
        .map(pair)
        .expect_err("a silent pick would split the project in two");
    let payload = error_payload(&error);
    assert_eq!(payload["error"]["code"], "ambiguous_project");
    assert_eq!(
        payload["available_projects"],
        json!(["old-remote", "new-remote"]),
        "both names are offered: the recorded one first, then what it resolves to now"
    );
    assert!(
        payload["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("projects consolidate")),
        "and the message points at the command that folds them: {}",
        payload["error"]["message"]
    );
    assert!(
        payload["recovery_token"]
            .as_str()
            .is_some_and(|token| !token.is_empty()),
        "the refusal still carries a token, for the tools that can send one: {:?}",
        payload["recovery_token"]
    );

    // Naming either side of the drift resolves it, with no reason and no token:
    // that is the only shape `mem_update` can send, and it must not be left
    // holding an error it cannot clear. The recorded side is a project the store
    // already knows; the detected side is simply detection's own answer.
    assert_eq!(
        server
            .resolve_write_project(
                &store,
                Some("old-remote".to_owned()),
                &detection,
                ProjectChoice::default()
            )
            .map(pair)
            .unwrap(),
        ("old-remote".to_owned(), SOURCE_KNOWN_PROJECT.to_owned())
    );
    assert_eq!(
        server
            .resolve_write_project(
                &store,
                Some("new-remote".to_owned()),
                &detection,
                ProjectChoice::default()
            )
            .map(pair)
            .unwrap(),
        (
            "new-remote".to_owned(),
            crate::project::SOURCE_GIT_REMOTE.to_owned()
        )
    );
}

/// The session door is gated the same way the write path is.
///
/// `SERVER_INSTRUCTIONS` tells an agent to open a session with
/// `mem_session_start` before it saves anything, and the session owns its
/// project for the rest of the conversation: `create_session` is
/// `INSERT OR IGNORE`, so a later `mem_save` carrying that id returns the
/// session's project without looking at detection again. A gate only on the
/// write path is therefore bypassed by the door the brief names first, filing a
/// whole conversation under the new name in silence.
#[test]
fn a_remote_that_changed_makes_the_session_door_ask_too() {
    let (temp, server) = test_server(McpOptions::default());
    let workspace = temp.path().join("new-remote");
    std::fs::create_dir_all(&workspace).unwrap();
    // The raw temp spelling on purpose, not `canonicalize`: on macOS the temp
    // directory is `/var/...` while detection resolves it to `/private/var/...`,
    // and the session recorded here has to be found from that resolved form. The
    // spelling alone would not match, which is the symlink case the directory
    // comparison resolves.
    let directory = workspace.to_string_lossy().into_owned();
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("old", "old-remote", &directory)
            .unwrap();
    }

    let error = server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({
                "id": "s-drift",
                "directory": directory.clone(),
            }))
            .unwrap(),
        ))
        .err()
        .expect("the documented session door must not file under the new name in silence");
    let payload = error_payload(&error);
    assert_eq!(payload["error"]["code"], "ambiguous_project");
    assert_eq!(
        payload["available_projects"],
        json!(["old-remote", "new-remote"]),
        "both sides are named"
    );
    // `SessionStartParams` is `deny_unknown_fields` and has no
    // `project_choice_reason` or `recovery_token`, so the instructions have to
    // match what this door accepts. A token here would be a recovery no caller
    // could send.
    assert!(
        payload.get("recovery_token").is_none(),
        "the session door has no field for a token, so it must not demand one: {:?}",
        payload.get("recovery_token")
    );
    assert!(
        payload["recovery_instructions"]
            .as_str()
            .is_some_and(|instructions| instructions.contains("project=<choice>")
                && instructions.contains("no recovery_token")),
        "and it says the retry takes the project directly: {:?}",
        payload["recovery_instructions"]
    );

    // An explicit project is the agent having chosen, and it still wins.
    let chosen = server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({
                "id": "s-drift",
                "project": "old-remote",
                "directory": directory,
            }))
            .unwrap(),
        ))
        .expect("an explicit project is the choice the gate is asking for");
    assert_eq!(chosen.0.session.project, "old-remote");
}

/// A session opened for another project must not put the directory under two
/// names.
///
/// The reproduction is the documented way to create a project: save, then
/// `mem_session_start` for the new project, then save again. The declared
/// session recorded the directory, so from then on the directory resolved to
/// one name and held a session under another, and every silent write was
/// refused as a rename nobody had made. The four tools that can write here have
/// to agree afterwards, and the session has to keep its project.
#[test]
fn a_session_started_for_another_project_leaves_the_directory_to_its_own() {
    let (_temp, server) = test_server(McpOptions::default());
    let detection = crate::project::detect_current_project();
    let detected = detection.project.clone();
    assert!(!detected.is_empty(), "the fixture needs a detected project");

    let first = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "title": "before the other session",
                "content": "a memory in this directory's own project",
            }))
            .unwrap(),
        ))
        .expect("the ordinary save resolves the directory")
        .0;
    assert_eq!(first.project_context.project, detected);

    let started = server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({
                "id": "k-side",
                "project": "side-quest",
                "directory": detection.path,
            }))
            .unwrap(),
        ))
        .expect("naming a project is a valid start")
        .0;
    assert_eq!(started.session.project, "side-quest");
    assert_eq!(
        started.session.directory, "",
        "a conversation about another project records no claim to this directory"
    );

    let second = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "title": "after the other session",
                "content": "the directory is still its own project",
            }))
            .unwrap(),
        ))
        .expect("the stray session is not a rename")
        .0;
    assert_eq!(second.project_context.project, detected);

    let prompt = server
        .mem_save_prompt(Parameters(
            serde_json::from_value(json!({ "content": "why did the directory stay" })).unwrap(),
        ))
        .expect("a prompt is filed where a save is")
        .0;
    assert_eq!(prompt.project_context.project, detected);

    let summary = server
        .mem_session_summary(Parameters(
            serde_json::from_value(json!({ "content": "the directory kept its name" })).unwrap(),
        ))
        .expect("a summary is filed where a save is")
        .0;
    assert_eq!(summary.project_context.project, detected);

    let captured = server
        .mem_capture_passive(Parameters(
            serde_json::from_value(json!({
                "content": "## Key Learnings\n- the stray session changed nothing",
            }))
            .unwrap(),
        ))
        .expect("passive capture files where the directory's history lives")
        .0;
    assert_eq!(
        captured.project_context.project, detected,
        "all four doors answer with one project"
    );
}

/// A directory already holding the stray session is not in drift: the bucket a
/// silent save lands in is there, which is the directory saying it is used under
/// its own name. #405 stopped new stray rows; stores written before it still
/// hold one.
#[test]
fn a_directory_that_holds_the_detected_project_is_not_drifted() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    // The bucket a silent save joins, which is the directory saying it is used
    // under this name.
    store
        .create_session(&manual_session_id("here"), "here", "C:/repo")
        .unwrap();
    // Newer than the row above, and the shape #405 stopped writing.
    store
        .create_session("stray", "side-quest", "C:/repo")
        .unwrap();
    let detection = ProjectDetection {
        project: "here".to_owned(),
        source: crate::project::SOURCE_GIT_REMOTE.to_owned(),
        path: "C:/repo".to_owned(),
        available_projects: Vec::new(),
        warning: None,
        error_hint: None,
    };

    let (project, _) = server
        .resolve_write_project(&store, None, &detection, ProjectChoice::default())
        .map(pair)
        .expect("the directory's own project is already recorded here");
    assert_eq!(project, "here");

    // A visit does not clear a rename the same way: `new-remote` is only a
    // hook session there, and the question still has to be asked.
    store
        .create_session(&manual_session_id("old-remote"), "old-remote", "C:/other")
        .unwrap();
    store
        .create_session("hook-visit", "new-remote", "C:/other")
        .unwrap();
    // The same project's bucket, in another checkout. It says nothing about
    // this directory, which is what the directory comparison is for.
    store
        .create_session(
            &manual_session_id("new-remote"),
            "new-remote",
            "C:/elsewhere",
        )
        .unwrap();
    let renamed = ProjectDetection {
        project: "new-remote".to_owned(),
        source: crate::project::SOURCE_GIT_REMOTE.to_owned(),
        path: "C:/other".to_owned(),
        available_projects: Vec::new(),
        warning: None,
        error_hint: None,
    };
    let error = server
        .resolve_write_project(&store, None, &renamed, ProjectChoice::default())
        .map(pair)
        .expect_err("a visit is not an answer to the rename");
    assert_eq!(error_payload(&error)["error"]["code"], "ambiguous_project");
}

/// A session whose recorded directory is relative names no place, so it is
/// never evidence of drift.
///
/// `.` was recorded once, after a failed `current_dir`, and the comparison
/// resolved it against the reading process: every repository an MCP server was
/// started in then offered the phantom project as a candidate. The detection
/// path here is this process's own directory, which is where `.` resolves.
#[test]
fn a_relative_recorded_directory_is_not_offered_as_a_candidate() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    for (id, project, directory) in [("dot", "unknown", "."), ("nested", "stray", "src/mcp")] {
        store.create_session(id, project, "C:/placeholder").unwrap();
        store
            .connection()
            .execute(
                "UPDATE sessions SET directory = ?1 WHERE id = ?2",
                rusqlite::params![directory, id],
            )
            .unwrap();
    }
    let here = std::env::current_dir().unwrap();
    let detection = ProjectDetection {
        project: "real-repo".to_owned(),
        source: crate::project::SOURCE_GIT_REMOTE.to_owned(),
        path: here.to_string_lossy().into_owned(),
        available_projects: Vec::new(),
        warning: None,
        error_hint: None,
    };

    let (project, _) = server
        .resolve_write_project(&store, None, &detection, ProjectChoice::default())
        .map(pair)
        .expect("a relative spelling is not a drifted directory");
    assert_eq!(project, "real-repo");
}

/// A working directory that cannot be read refuses the write with the
/// detection error, rather than filing the memory under `unknown` at `.`.
#[test]
fn a_write_from_an_unreadable_working_directory_is_refused() {
    let (_temp, server) = test_server(McpOptions::default());
    let store = server.lock_store().unwrap();
    let detection =
        crate::project::detection_for_working_directory(Err(std::io::Error::other("gone")));

    let error = server
        .resolve_write_project(&store, None, &detection, ProjectChoice::default())
        .map(pair)
        .expect_err("there is no project to file the memory under");
    let payload = error_payload(&error);
    assert_eq!(payload["error"]["code"], "project_detection_failed");
    assert!(
        payload["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("gone")),
        "{payload}"
    );
}

/// The process override wins over the drift gate, as it wins over detection.
///
/// The override is the operator's answer for this process, given before any
/// directory was seen. Asking it to replay a choice the operator already made
/// would be a prompt nobody can answer, and it is why the gate sits after the
/// override on the write path rather than before it.
#[test]
fn the_process_override_wins_over_the_drift_gate() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("old-remote".to_owned()),
        ..McpOptions::default()
    });
    let mut store = server.lock_store().unwrap();
    store
        .create_session("old", "old-remote", "C:/repo")
        .unwrap();
    let detection = ProjectDetection {
        project: "new-remote".to_owned(),
        source: crate::project::SOURCE_GIT_REMOTE.to_owned(),
        path: "C:/repo".to_owned(),
        available_projects: Vec::new(),
        warning: None,
        error_hint: None,
    };

    // Naming the override, which is also a drift candidate, and taking the
    // silent path that would otherwise have used it: both are the override.
    for requested in [Some("old-remote".to_owned()), None] {
        assert_eq!(
            server
                .resolve_write_project(&store, requested, &detection, ProjectChoice::default())
                .map(pair)
                .unwrap(),
            (
                "old-remote".to_owned(),
                crate::project::SOURCE_PROCESS_OVERRIDE.to_owned()
            )
        );
    }
}

/// The same override wins on the session door.
#[test]
fn the_process_override_wins_over_the_drift_gate_on_the_session_door() {
    let (temp, server) = test_server(McpOptions {
        default_project: Some("old-remote".to_owned()),
        ..McpOptions::default()
    });
    let workspace = temp.path().join("new-remote");
    std::fs::create_dir_all(&workspace).unwrap();
    let directory = std::fs::canonicalize(&workspace)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("old", "old-remote", &directory)
            .unwrap();
    }

    let started = server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({ "id": "s-override", "directory": directory })).unwrap(),
        ))
        .expect("the process override is the operator's answer, not a choice to replay");
    assert_eq!(started.0.session.project, "old-remote");
}

/// A directory whose sessions agree with detection is not asked about.
///
/// The interception is only for a drift; the ordinary case must pay no extra
/// prompt and gain no new fields, which is the half a fix like this loses when
/// the lookup is done and its emptiness is not checked.
#[test]
fn a_directory_whose_sessions_agree_is_not_asked_which_project() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    store.create_session("here", "leteo", "C:/repo").unwrap();
    let detection = ProjectDetection {
        project: "leteo".to_owned(),
        source: crate::project::SOURCE_GIT_REMOTE.to_owned(),
        path: "C:/repo".to_owned(),
        available_projects: Vec::new(),
        warning: None,
        error_hint: None,
    };

    assert_eq!(
        server
            .resolve_write_project(&store, None, &detection, ProjectChoice::default())
            .map(pair)
            .unwrap(),
        (
            "leteo".to_owned(),
            crate::project::SOURCE_GIT_REMOTE.to_owned()
        ),
        "the recorded project is the detected one, so nothing is asked"
    );
}

/// `mem_update` can name a project but has no reason or token to send.
///
/// It shares `resolve_write_project` with `mem_save`, but `UpdateParams` is
/// `deny_unknown_fields` and carries neither `project_choice_reason` nor
/// `recovery_token`. When the write path held an explicit retry to the drift's
/// replay, moving a memory into either side of a drift returned an
/// `ambiguous_project` error whose token the tool could never send — an error no
/// caller could clear. The drift gate belongs on the silent pick; an explicit
/// project resolves on its own, and this drives the real tool to prove it.
#[test]
fn a_drifted_directory_lets_mem_update_move_a_memory() {
    let (_temp, server) = test_server(McpOptions::default());
    let detection = crate::project::detect_current_project();
    let detected = detection.project.clone();
    let recorded = "old-remote";
    assert_ne!(detected, recorded, "the fixture needs a real drift");

    let id = {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("s1", &detected, &detection.path)
            .unwrap();
        // The same directory, already used under another name.
        store
            .create_session("old", recorded, &detection.path)
            .unwrap();
        store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: "A memory to move".to_owned(),
                content: "the directory has drifted since this was written".to_owned(),
                tool_name: None,
                project: Some(detected.clone()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation
            .id
    };

    let moved = server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "id": id,
                "expected_project": detected,
                "project": recorded,
            }))
            .unwrap(),
        ))
        .expect("mem_update has no reason or token, so a drift must not ask it for one")
        .0;
    assert_eq!(moved.observation.project.as_deref(), Some(recorded));
}

/// Passive capture cannot name a project, so it must not be blocked by a drift.
///
/// `mem_capture_passive` takes no project and has nobody to prompt: an agent
/// ends with a Key Learnings block and the hook hands it over. Refusing would
/// drop the learnings, and taking the detected name would split the project the
/// directory's history is already under, so it files under the recorded project
/// instead.
#[test]
fn a_passive_capture_in_a_drifted_directory_keeps_the_project_whole() {
    let (_temp, server) = test_server(McpOptions::default());
    let detection = crate::project::detect_current_project();
    let detected = detection.project.clone();
    let recorded = "old-remote";
    assert_ne!(detected, recorded, "the fixture needs a real drift");

    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("old", recorded, &detection.path)
            .unwrap();
    }

    let captured = server
        .mem_capture_passive(Parameters(
            serde_json::from_value(json!({
                "content": "## Key Learnings\n- the drift is filed under the name the directory already used",
            }))
            .unwrap(),
        ))
        .expect("passive capture has no project to name and nobody to prompt")
        .0;
    assert_eq!(captured.project_context.project, recorded);
    assert_eq!(captured.saved, 1);
}

/// A capture that names an existing session files under that session's project.
///
/// `passive_capture_project` resolves the drift for a capture that opens a
/// fresh manual session, but an existing session already owns its project:
/// handing `write_session` the recorded name instead would make the two
/// disagree and refuse the capture with `session_project_mismatch`, dropping
/// the learnings. So a named session that exists must be left to
/// `write_session`, which returns the session's own project.
#[test]
fn a_passive_capture_naming_a_session_files_under_that_sessions_project() {
    let (_temp, server) = test_server(McpOptions::default());
    let detection = crate::project::detect_current_project();
    let detected = detection.project.clone();
    let recorded = "old-remote";
    assert_ne!(detected, recorded, "the fixture needs a real drift");

    {
        let mut store = server.lock_store().unwrap();
        // The drift: this directory's history is under another name.
        store
            .create_session("old", recorded, &detection.path)
            .unwrap();
        // The session the capture names, opened under the detected project.
        store
            .create_session("mine", &detected, &detection.path)
            .unwrap();
    }

    let captured = server
        .mem_capture_passive(Parameters(
            serde_json::from_value(json!({
                "content": "## Key Learnings\n- a named session owns its project",
                "session_id": "mine",
            }))
            .unwrap(),
        ))
        .expect("a session that exists owns its project, so the capture must not be refused")
        .0;
    assert_eq!(
        captured.project_context.project, detected,
        "the capture files under the session's project, not the recorded drift"
    );
    assert_eq!(captured.saved, 1);
}

/// `mem_session_start` is published as "create a session, or return it
/// unchanged if its identifier exists", and the drift gate must not stand in
/// front of that: a second start with the same id in a drifted directory
/// returns the session already opened rather than an ambiguity about a choice
/// already made.
#[test]
fn a_repeated_session_start_in_a_drifted_directory_returns_the_session_unchanged() {
    let (_temp, server) = test_server(McpOptions::default());
    let detection = crate::project::detect_current_project();
    let detected = detection.project.clone();
    let recorded = "old-remote";
    assert_ne!(detected, recorded, "the fixture needs a real drift");

    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("old", recorded, &detection.path)
            .unwrap();
        store
            .create_session("s-repeat", recorded, &detection.path)
            .unwrap();
    }

    let started = server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({
                "id": "s-repeat",
                "directory": detection.path,
            }))
            .unwrap(),
        ))
        .expect("an existing session comes back unchanged, before the drift gate")
        .0;
    assert_eq!(started.session.id, "s-repeat");
    assert_eq!(
        started.session.project, recorded,
        "the session that already exists is returned, not re-resolved under a drift"
    );
}

/// A second start naming another project is the case the write door refuses,
/// and this door answers it the same way.
///
/// The session owns its project for the rest of the conversation. Returning the
/// row while dropping the name the caller gave told an agent it had opened a
/// session where none was opened, and its saves then went to the session's
/// project — the silent mismatch `session_project_mismatch` exists to stop.
#[test]
fn a_session_start_naming_another_project_is_refused_like_a_write() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("shared-id", "alpha", "C:/alpha")
            .unwrap();
    }

    let Err(refused) = server.mem_session_start(Parameters(
        serde_json::from_value(json!({"id": "shared-id", "project": "beta"})).unwrap(),
    )) else {
        panic!("a session that belongs to alpha is not beta's");
    };
    assert_eq!(
        error_payload(&refused)["error"]["code"],
        "session_project_mismatch"
    );

    let started = server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({"id": "shared-id", "project": "alpha"})).unwrap(),
        ))
        .expect("the same project is the repeat the description publishes")
        .0;
    assert_eq!(started.session.id, "shared-id");
    assert_eq!(started.session.project, "alpha");
}

/// Ending a session is the same case `mem_pin`, `mem_update` and `mem_delete`
/// answer: an id from another project is a misattribution, not a close.
#[test]
fn a_session_end_names_the_project_it_expects() {
    let (_temp, server) = test_server(McpOptions::default());
    server
        .lock_store()
        .unwrap()
        .create_session("s-end", "alpha", "C:/alpha")
        .unwrap();

    let Err(refused) = server.mem_session_end(Parameters(
        serde_json::from_value(json!({"id": "s-end", "expected_project": "beta"})).unwrap(),
    )) else {
        panic!("beta cannot close alpha's session");
    };
    assert_eq!(error_payload(&refused)["error"]["code"], "project_mismatch");
    assert!(
        server
            .lock_store()
            .unwrap()
            .get_session("s-end")
            .unwrap()
            .ended_at
            .is_none(),
        "a refused end leaves the session open"
    );

    let ended = server
        .mem_session_end(Parameters(
            serde_json::from_value(json!({"id": "s-end", "expected_project": "alpha"})).unwrap(),
        ))
        .expect("the project the session belongs to may close it")
        .0;
    assert!(ended.ended_at.is_some());
}

/// The compatibility names are aliases, and an alias that is also sent as
/// itself is refused rather than resolved by whichever the code read first.
#[test]
fn an_input_named_twice_under_two_names_is_refused() {
    let both = serde_json::from_value::<SaveParams>(json!({
        "title": "Two bodies",
        "content": "the first body",
        "observation": "the second body",
    }));
    assert!(
        both.is_err(),
        "content and observation are one input, and sending both asks which to keep"
    );

    let aliased = serde_json::from_value::<SaveParams>(json!({
        "title": "One body",
        "observation": "the body under its Engram name",
    }))
    .expect("the old name still works");
    assert_eq!(
        aliased.content.as_deref(),
        Some("the body under its Engram name")
    );

    let both = serde_json::from_value::<ReviewParams>(json!({
        "action": "mark_reviewed",
        "observation_id": 1,
        "id": 2,
    }));
    assert!(
        both.is_err(),
        "observation_id and id are one input, and sending both asks which to review"
    );

    let aliased = serde_json::from_value::<ReviewParams>(json!({
        "action": "mark_reviewed",
        "id": 7,
    }))
    .expect("the old name still works");
    assert_eq!(aliased.observation_id, Some(7));
}

/// A project listing that failed is not a store that holds no projects.
#[test]
fn a_failed_project_listing_is_reported_as_failed() {
    let failed = super::unknown_project_error(
        "missing",
        "here",
        Err(crate::store::StoreError::Database(
            rusqlite::Error::InvalidQuery,
        )),
    );
    let payload = error_payload(&failed);
    assert_eq!(payload["error"]["code"], "store_error");
    assert!(
        payload.get("available_projects").is_none(),
        "an unread listing must not be published as an empty one: {payload}"
    );

    let listed = super::unknown_project_error("missing", "here", Ok(vec!["alpha".to_owned()]));
    let payload = error_payload(&listed);
    assert_eq!(payload["error"]["code"], "unknown_project");
    assert_eq!(payload["available_projects"][0], "alpha");
}

#[test]
fn ambiguous_projects_require_a_replayed_recovery_token() {
    let (_temp, server) = test_server(McpOptions::default());
    let store = server.lock_store().unwrap();
    let detection = ambiguous_detection();

    let error = server
        .resolve_write_project(&store, None, &detection, ProjectChoice::default())
        .map(pair)
        .expect_err("ambiguous directories block writes");
    let payload = error_payload(&error);
    assert_eq!(payload["error"]["code"], "ambiguous_project");
    assert_eq!(payload["available_projects"], json!(["alpha", "beta"]));
    let token = payload["recovery_token"]
        .as_str()
        .expect("recovery token")
        .to_owned();
    assert!(!token.is_empty());

    let error = server
        .resolve_write_project(
            &store,
            Some("alpha".to_owned()),
            &detection,
            ProjectChoice::default(),
        )
        .map(pair)
        .expect_err("a bare choice is not enough");
    assert_eq!(error_payload(&error)["error"]["code"], "ambiguous_project");

    let error = server
        .resolve_write_project(
            &store,
            Some("alpha".to_owned()),
            &detection,
            ProjectChoice {
                reason: Some(SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT.to_owned()),
                recovery_token: None,
            },
        )
        .map(pair)
        .expect_err("the token is required");
    assert_eq!(
        error_payload(&error)["error"]["code"],
        "recovery_token_required"
    );

    let error = server
        .resolve_write_project(
            &store,
            Some("alpha".to_owned()),
            &detection,
            ProjectChoice {
                reason: Some(SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT.to_owned()),
                recovery_token: Some("rec-0000000000000000".to_owned()),
            },
        )
        .map(pair)
        .expect_err("unknown tokens are refused");
    assert_eq!(
        error_payload(&error)["error"]["code"],
        "invalid_recovery_token"
    );

    let error = server
        .resolve_write_project(
            &store,
            Some("gamma".to_owned()),
            &detection,
            ProjectChoice {
                reason: Some(SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT.to_owned()),
                recovery_token: Some(token.clone()),
            },
        )
        .map(pair)
        .expect_err("projects outside the candidate list are refused");
    assert_eq!(
        error_payload(&error)["error"]["code"],
        "invalid_project_choice"
    );

    assert_eq!(
        server
            .resolve_write_project(
                &store,
                Some("alpha".to_owned()),
                &detection,
                ProjectChoice {
                    reason: Some(SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT.to_owned()),
                    recovery_token: Some(token.clone()),
                }
            )
            .map(pair)
            .unwrap(),
        (
            "alpha".to_owned(),
            SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT.to_owned()
        )
    );
    let error = server
        .resolve_write_project(
            &store,
            Some("beta".to_owned()),
            &detection,
            ProjectChoice {
                reason: Some(SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT.to_owned()),
                recovery_token: Some(token),
            },
        )
        .map(pair)
        .expect_err("a redeemed token cannot switch projects");
    assert_eq!(
        error_payload(&error)["error"]["code"],
        "invalid_recovery_token"
    );
}

#[test]
fn recovery_tokens_expire_and_stay_bound_to_their_context() {
    let mut tokens = RecoveryTokens::default();
    let detection = ambiguous_detection();
    let token = tokens.issue(&detection);

    let mut moved = detection.clone();
    moved.path = "C:/elsewhere".to_owned();
    assert!(!tokens.redeem(&token, "alpha", &moved));

    let mut changed = detection.clone();
    changed.available_projects.push("gamma".to_owned());
    assert!(!tokens.redeem(&token, "alpha", &changed));

    assert!(tokens.redeem(&token, "alpha", &detection));
    assert!(tokens.redeem(&token, "alpha", &detection));
    assert!(!tokens.redeem(&token, "beta", &detection));

    tokens
        .entries
        .get_mut(&token)
        .expect("issued token")
        .expires_at = chrono::Utc::now() - chrono::TimeDelta::seconds(1);
    assert!(!tokens.redeem(&token, "alpha", &detection));
    assert!(tokens.entries.is_empty());
}

#[test]
fn the_process_override_resolves_writes_and_current_project() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("Override--Project".to_owned()),
        ..McpOptions::default()
    });
    let detection = ambiguous_detection();
    {
        let store = server.lock_store().unwrap();
        assert_eq!(
            server
                .resolve_write_project(&store, None, &detection, ProjectChoice::default())
                .map(pair)
                .unwrap(),
            (
                "override-project".to_owned(),
                crate::project::SOURCE_PROCESS_OVERRIDE.to_owned()
            )
        );
    }

    let current = server
        .mem_current_project(Parameters(NoParams {}))
        .unwrap()
        .0;
    assert_eq!(current.project, "override-project");
    assert_eq!(
        current.project_source,
        crate::project::SOURCE_PROCESS_OVERRIDE.to_owned()
    );
}

/// The MCP answer to "which project is this?" is the name a write would file
/// under, not the plain one another repository already recorded.
#[test]
fn current_project_settles_a_name_another_repository_holds() {
    let (_temp, server) = test_server(McpOptions::default());
    let detection = crate::project::detect_current_project();
    assert_eq!(
        detection.source,
        crate::project::SOURCE_GIT_REMOTE,
        "the fixture needs a checkout whose name comes from its remote"
    );
    let remote = crate::project::detected_remote(&detection).expect("read this origin");
    let owner = remote.owner.clone().expect("this origin names an owner");
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session_with_remote(
                "foreign",
                &detection.project,
                "/elsewhere/the-same-name",
                &format!("example.com/other-owner/{}", remote.name),
            )
            .unwrap();
    }

    let current = server
        .mem_current_project(Parameters(NoParams {}))
        .unwrap()
        .0;
    assert_eq!(current.project, format!("{owner}-{}", remote.name));
    assert_eq!(
        current.project_source,
        crate::project::SOURCE_REMOTE_QUALIFIED
    );
    assert!(
        current
            .warning
            .as_deref()
            .is_some_and(|warning| warning.contains("already recorded for another repository")),
        "the answer has to say why the name changed: {:?}",
        current.warning
    );
}

/// A store that cannot be reached does not fail this tool and does not present
/// the plain name as settled either: the detection is what is left.
#[test]
fn current_project_answers_the_plain_name_when_the_store_cannot_be_read() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    let shared = Arc::new(Mutex::new(store));
    let envenenar = Arc::clone(&shared);
    let _ = std::thread::spawn(move || {
        let _guard = envenenar.lock().unwrap();
        panic!("the store failed while the lock was held");
    })
    .join();
    assert!(
        shared.is_poisoned(),
        "the store's lock has to stay poisoned"
    );
    let server = LeteoMcpServer::with_options(shared, McpOptions::default());
    let detection = crate::project::detect_current_project();

    let current = server
        .mem_current_project(Parameters(NoParams {}))
        .unwrap()
        .0;
    assert_eq!(current.project, detection.project);
    assert_eq!(current.project_source, detection.source);
}

#[test]
fn a_save_records_the_prompt_this_process_is_answering() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("linked", "leteo", "C:/workspace")
            .unwrap();
    }

    let orphan = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "linked",
                "title": "Saved before any prompt",
                "content": "no request preceded this",
            }))
            .unwrap(),
        ))
        .unwrap();
    assert_eq!(stored_prompt(&server, orphan.0.observation.id), None);

    let prompt = server
        .mem_save_prompt(Parameters(
            serde_json::from_value(json!({
                "session_id": "linked",
                "content": "why is the login slow?",
            }))
            .unwrap(),
        ))
        .unwrap();
    assert_eq!(prompt.0.prompt.session_id, "linked");
    // No tool hands a prompt's sync id back any more; the store is where the
    // link is made from, and this is the row that link names.
    let prompt_sync_id = server
        .lock_store()
        .unwrap()
        .latest_session_prompt_sync_id("linked")
        .unwrap()
        .expect("the prompt was just written");

    let linked = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "linked",
                "title": "Fixed the slow login",
                "content": "root cause was an N+1 query",
            }))
            .unwrap(),
        ))
        .unwrap();
    assert_eq!(
        stored_prompt(&server, linked.0.observation.id).as_deref(),
        Some(prompt_sync_id.as_str()),
        "a save should record the request it answered"
    );

    let automated = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "linked",
                "title": "Pipeline artefact",
                "content": "written by a job, not by a request",
                "capture_prompt": false,
            }))
            .unwrap(),
        ))
        .unwrap();
    assert_eq!(stored_prompt(&server, automated.0.observation.id), None);

    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("elsewhere", "leteo", "C:/workspace")
            .unwrap();
    }
    let other = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "elsewhere",
                "title": "Unrelated work",
                "content": "another conversation entirely",
            }))
            .unwrap(),
        ))
        .unwrap();
    assert_eq!(
        stored_prompt(&server, other.0.observation.id),
        None,
        "a prompt from one session must not attach to another"
    );
}

#[test]
fn every_project_scoped_response_reports_which_project_it_used() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("envelope", "leteo", "C:/workspace")
            .unwrap();
    }

    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "envelope",
                "title": "Envelope memory",
                "content": "the response says where this landed",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(saved.project_context.project, "leteo");
    assert_eq!(saved.project_context.project_source, SOURCE_SESSION_PROJECT);
    assert_eq!(
        saved.project_context.project_path.as_deref(),
        Some("C:/workspace")
    );

    let prompt = server
        .mem_save_prompt(Parameters(
            serde_json::from_value(json!({
                "session_id": "envelope",
                "content": "why did we do that?",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(
        prompt.project_context.project_source,
        SOURCE_SESSION_PROJECT
    );

    let searched = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "envelope", "project": "Leteo" })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(searched.project_context.project, "leteo");
    assert_eq!(searched.project_context.project_source, SOURCE_REQUEST);

    let all = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "envelope", "all_projects": true })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(all.project_context.project_source, SOURCE_ALL_PROJECTS);
    assert!(all.project_context.project.is_empty());

    let context = server
        .mem_context(Parameters(serde_json::from_value(json!({})).unwrap()))
        .unwrap()
        .0;
    let standing = server
        .mem_current_project(Parameters(serde_json::from_value(json!({})).unwrap()))
        .unwrap()
        .0;
    assert_eq!(
        context.project_context.project_source,
        standing.project_source
    );
    assert_eq!(context.project_context.project, standing.project);
    assert!(
        !context.project_context.project.is_empty(),
        "a read that names no project still narrows to one"
    );

    let everything = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "all_projects": true })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(
        everything.project_context.project_source,
        SOURCE_ALL_PROJECTS
    );
    assert!(everything.project_context.project.is_empty());

    let payload = serde_json::to_value(&saved).unwrap();
    assert_eq!(payload["project"], "leteo");
    assert_eq!(payload["project_source"], SOURCE_SESSION_PROJECT);
    assert_eq!(payload["project_path"], "C:/workspace");
}

#[test]
fn the_override_is_reported_as_the_authority_on_reads() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("Override--Project".to_owned()),
        ..McpOptions::default()
    });

    let context = server
        .mem_context(Parameters(serde_json::from_value(json!({})).unwrap()))
        .unwrap()
        .0;

    assert_eq!(context.project_context.project, "override-project");
    assert_eq!(
        context.project_context.project_source,
        crate::project::SOURCE_PROCESS_OVERRIDE
    );
}

/// The three reads refuse a project the store does not hold.
///
/// A write has always been refused one; a read answered as though the name were
/// an empty project, so a mistyped project came back as "nothing matched" and
/// sent the agent to rephrase a query that was never the problem. The refusal
/// names the projects the store does hold, and a name that exists is still read.
#[test]
fn a_read_refuses_a_project_the_store_does_not_hold() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    store
        .add_observation(crate::memory::model::AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: "Chose SQLite".to_owned(),
            content: "one writer, many readers".to_owned(),
            tool_name: None,
            project: Some("leteo".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap();
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());

    let search = server.mem_search(Parameters(
        serde_json::from_value(json!({"query": "sqlite", "project": "invented"})).unwrap(),
    ));
    let Err(search) = search else {
        panic!("a read naming an unknown project answered about an empty one");
    };
    let payload = error_payload(&search);
    assert_eq!(payload["error"]["code"], "unknown_project");
    assert_eq!(
        payload["available_projects"],
        json!(["leteo"]),
        "the refusal says what does exist: {payload}"
    );

    let context = server.mem_context(Parameters(
        serde_json::from_value(json!({"project": "invented"})).unwrap(),
    ));
    let Err(context) = context else {
        panic!("a context naming an unknown project answered about an empty one");
    };
    assert_eq!(error_payload(&context)["error"]["code"], "unknown_project");

    let review = server.mem_review(Parameters(
        serde_json::from_value(json!({"action": "list", "project": "invented"})).unwrap(),
    ));
    let Err(review) = review else {
        panic!("a review naming an unknown project answered about an empty one");
    };
    assert_eq!(error_payload(&review)["error"]["code"], "unknown_project");

    // And the name the store does hold is read, so this is the project that is
    // refused and not the act of naming one.
    let found = server
        .mem_search(Parameters(
            serde_json::from_value(json!({"query": "sqlite", "project": "leteo"})).unwrap(),
        ))
        .expect("a project the store holds is readable")
        .0;
    assert_eq!(found.count, 1);
}

/// A limit of zero is a request for none of a section, not a finding that the
/// project is empty.
///
/// With all three at zero the store was never asked about this project, and the
/// answer said "Nothing in proj-alpha … but 1 elsewhere" — telling a caller who
/// had just switched the listing off to widen the project, which answers a
/// question it never asked.
#[test]
fn a_zero_limit_is_not_reported_as_an_empty_project() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store.create_session("s1", "eleven", "C:/eleven").unwrap();
    for index in 0..12 {
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: format!("Something in eleven {index}"),
                content: format!("a memory in the project the caller asked about {index}"),
                tool_name: None,
                project: Some("eleven".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    store.create_session("s2", "twelve", "C:/twelve").unwrap();
    store
        .add_observation(crate::memory::model::AddObservation {
            session_id: "s2".to_owned(),
            kind: "discovery".to_owned(),
            title: "Somewhere else".to_owned(),
            content: "a memory in another project".to_owned(),
            tool_name: None,
            project: Some("twelve".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap();
    // The project is inferred rather than named, which is the shape the
    // sentence about another project belongs to.
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("empty-project".to_owned()),
            ..McpOptions::default()
        },
    );

    let answered = |value: serde_json::Value| {
        server
            .mem_context(Parameters(serde_json::from_value(value).unwrap()))
            .expect("a context read is not refused for its limits")
            .0
            .hint
            .unwrap_or_default()
    };

    let full = answered(json!({}));
    assert!(
        full.contains("elsewhere"),
        "the control: an empty project with memories elsewhere says so: {full:?}"
    );

    let nothing_asked = answered(json!({"limit": 0, "session_limit": 0, "prompt_limit": 0}));
    assert!(
        !nothing_asked.contains("elsewhere"),
        "a zero limit must not be read as an empty store: {nothing_asked:?}"
    );
}

/// A blank project reads the project the reply names.
///
/// Agents send `""` for an optional field. The envelope resolved it to the
/// detected project and the reply said so, but the project handed to the store
/// was `Some("")`: the read narrowed to a project named nothing, found nothing,
/// and answered that nothing matched. The search, the context and the review
/// list each took that path.
#[test]
fn a_blank_project_reads_the_project_the_reply_names() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    let memory = {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("blank", "leteo", "C:/workspace")
            .unwrap();
        store
            .add_observation(AddObservation {
                session_id: "blank".to_owned(),
                kind: "decision".to_owned(),
                title: "The caching decision".to_owned(),
                content: "cache sentinel".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation
    };

    let searched = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "caching", "project": "" })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(searched.project_context.project, "leteo");
    // Blank is not a request: the envelope says the project came from where an
    // absent field would have taken it.
    assert_eq!(
        searched.project_context.project_source,
        crate::project::SOURCE_PROCESS_OVERRIDE
    );
    assert_eq!(
        searched
            .results
            .iter()
            .map(|result| result.observation.id)
            .collect::<Vec<_>>(),
        vec![memory.id],
        "a blank project is the detected one, not an empty one: {:?}",
        searched.hint
    );

    let context = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "project": "" })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(context.project_context.project, "leteo");
    assert!(
        context
            .observations
            .iter()
            .any(|observation| observation.id == memory.id),
        "the context narrowed to the empty name"
    );

    make_due(&server, memory.id);
    let due = server
        .mem_review(Parameters(
            serde_json::from_value(json!({ "action": "list", "project": "" })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(due.count, 1);
    assert_eq!(due.observations[0].id, memory.id);

    // A whitespace-only project is the same field sent blank.
    let spaced = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "caching", "project": "  " })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(spaced.project_context.project, "leteo");
    assert_eq!(spaced.results.len(), 1);
}

#[test]
fn context_includes_recent_sessions_and_prompts() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("context", "leteo", "C:/workspace")
            .unwrap();
        store
            .add_observation(AddObservation {
                session_id: "context".to_owned(),
                kind: "decision".to_owned(),
                title: "Context observation".to_owned(),
                content: "body".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
        store
            .add_prompt(AddPrompt {
                session_id: "context".to_owned(),
                content: "What did we decide?".to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
        // The session line prints a summary; a session without one has no line
        // and does not take a row of the section.
        store
            .end_session("context", Some("What the context was for"))
            .unwrap();
    }

    let params: ContextParams = serde_json::from_value(json!({ "project": "leteo" })).unwrap();
    assert_eq!((params.session_limit, params.prompt_limit), (5, 10));
    let context = server.mem_context(Parameters(params)).unwrap().0;

    assert_eq!(context.count, 1);
    assert_eq!(context.observations[0].title, "Context observation");
    assert_eq!(context.sessions.len(), 1);
    assert_eq!(context.sessions[0].id, "context");
    assert_eq!(context.sessions[0].observation_count, 1);
    assert_eq!(context.prompts.len(), 1);
    assert_eq!(context.prompts[0].content, "What did we decide?");
    // Minutes, as the markdown block prints them: `YYYY-MM-DD HH:MM`.
    assert_eq!(context.sessions[0].last_activity.len(), 16);
    assert_eq!(context.prompts[0].created_at.len(), 16);
}

#[test]
fn returns_machine_readable_store_errors() {
    let result = store_error(StoreError::ObservationNotFound(42));
    let error = result.structured_content.unwrap();

    assert_eq!(error["error"]["code"], "observation_not_found");
    assert_eq!(error["error"]["message"], "observation not found: 42");
    assert_eq!(result.is_error, Some(true));
}

#[test]
fn a_callers_mistake_is_not_reported_as_a_store_failure() {
    let result = store_error(StoreError::InvalidParameter(
        "unknown check \"bogus\"".to_owned(),
    ));
    let error = result.structured_content.unwrap();
    assert_eq!(error["error"]["code"], "invalid_params");
    assert_eq!(error["error"]["message"], "unknown check \"bogus\"");

    let result = store_error(StoreError::PromptNotFound(7));
    let error = result.structured_content.unwrap();
    assert_eq!(error["error"]["code"], "prompt_not_found");
    assert_eq!(error["error"]["message"], "prompt not found: 7");
}

#[test]
fn reading_an_overturned_memory_in_full_still_says_it_was_overturned() {
    let (_temp, server) = test_server(McpOptions::default());
    let (older, newer) = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        let memory = |title: &str| AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: title.to_owned(),
            content: format!("the body of {title}"),
            tool_name: None,
            project: Some("leteo".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        };
        let older = store
            .add_observation(memory("We indent with tabs"))
            .unwrap()
            .observation;
        let newer = store
            .add_observation(memory("We indent with spaces now"))
            .unwrap()
            .observation;
        let relation = store
            .save_relation(crate::memory::model::SaveRelationParams {
                sync_id: crate::memory::normalize::sync_id("rel"),
                source_id: newer.sync_id.clone(),
                target_id: older.sync_id.clone(),
            })
            .unwrap();
        store
            .judge_relation(crate::memory::model::JudgeRelationParams {
                judgment_id: relation.sync_id,
                relation: crate::store::RELATION_SUPERSEDES.to_owned(),
                marked_by_actor: "agent".to_owned(),
                marked_by_kind: "agent".to_owned(),
                superseding_id: Some(newer.id),
                ..Default::default()
            })
            .unwrap();
        (older, newer)
    };

    let read = |id: i64| {
        let params: GetObservationParams = serde_json::from_value(json!({ "id": id })).unwrap();
        server.mem_get_observation(Parameters(params)).unwrap().0
    };

    let overturned = read(older.id);
    assert_eq!(overturned.observation.caveats.len(), 1);
    assert_eq!(overturned.observation.caveats[0].relation, "superseded_by");
    assert_eq!(overturned.observation.caveats[0].other_id, newer.id);
    assert_eq!(
        overturned.observation.caveats[0].other_title,
        "We indent with spaces now"
    );

    let rendered = serde_json::to_value(&overturned).unwrap();
    assert!(
        rendered["observation"].get("caveats").is_some(),
        "{rendered}"
    );

    let standing = read(newer.id);
    assert!(standing.observation.caveats.is_empty());
    let rendered = serde_json::to_value(&standing).unwrap();
    assert!(
        rendered["observation"].get("caveats").is_none(),
        "{rendered}"
    );
}

#[test]
fn a_project_with_as_many_pins_as_the_budget_still_hears_about_recent_work() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        let memory = |title: &str| AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: title.to_owned(),
            content: "body".to_owned(),
            tool_name: None,
            project: Some("leteo".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        };
        for index in 0..20 {
            let saved = store
                .add_observation(memory(&format!("Pinned {index}")))
                .unwrap()
                .observation;
            store.pin_observation(saved.id, None).unwrap();
        }
        for index in 0..20 {
            store
                .add_observation(memory(&format!("Recent {index}")))
                .unwrap();
        }
    }

    let params: ContextParams = serde_json::from_value(json!({ "project": "leteo" })).unwrap();
    let out = server.mem_context(Parameters(params)).unwrap().0;

    let named = |prefix: &str| {
        out.observations
            .iter()
            .filter(|observation| observation.title.starts_with(prefix))
            .count()
            + out
                .also_remembered
                .iter()
                .filter(|line| line.title.starts_with(prefix))
                .count()
    };
    assert_eq!(named("Pinned"), 20, "every pin is still listed");
    assert_eq!(
        named("Recent"),
        20,
        "and so is a budget's worth of recent work"
    );
    assert_eq!(out.count, 40);
}

#[test]
fn the_budget_still_bounds_the_recent_memories_it_governs() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        for index in 0..10 {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "decision".to_owned(),
                    title: format!("Recent {index}"),
                    content: "body".to_owned(),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        }
    }

    let params: ContextParams =
        serde_json::from_value(json!({ "project": "leteo", "limit": 3 })).unwrap();
    let out = server.mem_context(Parameters(params)).unwrap().0;

    assert_eq!(
        out.count, 3,
        "with nothing pinned the budget is the whole answer"
    );
}

#[test]
fn every_tool_belongs_to_exactly_one_profile() {
    let (_temp, server) = test_server(McpOptions::default());
    let declared: BTreeSet<String> = server
        .router
        .list_all()
        .iter()
        .map(|tool| tool.name.to_string())
        .collect();
    let agent: BTreeSet<String> = PROFILE_AGENT
        .iter()
        .map(|tool| (*tool).to_owned())
        .collect();
    let admin: BTreeSet<String> = PROFILE_ADMIN
        .iter()
        .map(|tool| (*tool).to_owned())
        .collect();
    let profiled: BTreeSet<String> = agent.union(&admin).cloned().collect();

    let unreachable: Vec<&String> = declared.difference(&profiled).collect();
    assert!(
        unreachable.is_empty(),
        "no profile offers these, so only `--tools all` reaches them: {unreachable:?}"
    );
    let phantom: Vec<&String> = profiled.difference(&declared).collect();
    assert!(
        phantom.is_empty(),
        "these profiles name tools that do not exist: {phantom:?}"
    );
    let both: Vec<&String> = agent.intersection(&admin).collect();
    assert!(
        both.is_empty(),
        "a tool in both profiles makes the split meaningless: {both:?}"
    );
}

#[test]
fn an_empty_search_explains_itself_and_a_full_one_does_not() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("hint", "leteo", "C:/workspace")
            .unwrap();
    }
    server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "hint",
                "title": "Line coverage measured after the split",
                "content": "The suite reached 77.1% of lines.",
            }))
            .unwrap(),
        ))
        .unwrap();

    let search = |query: &str| {
        server
            .mem_search(Parameters(
                serde_json::from_value(json!({ "query": query })).unwrap(),
            ))
            .unwrap()
            .0
    };

    let found = search("coverage");
    assert_eq!(found.count, 1);
    assert!(
        found.hint.is_none(),
        "a search that matched should not spend tokens on advice: {:?}",
        found.hint
    );

    let missed = search("cobertura");
    assert_eq!(missed.count, 0);
    let hint = missed.hint.expect("an empty search carries the hint");
    assert!(
        hint.contains("mem_context"),
        "the hint has to name the tool that needs no query: {hint}"
    );

    let widened = search("coverage measured cobertura");
    assert_eq!(widened.count, 1, "{widened:?}");
    assert!(
        widened.results[0].partial,
        "the row that half-matched says so"
    );
    let hint = widened
        .hint
        .expect("a widened search says it did not match every word");
    assert!(
        hint.contains("every word"),
        "the hint has to say what was relaxed: {hint}"
    );
}

/// A search that read a term as another word names every substitution.
///
/// The rows that come back match words other than the ones typed, so an agent
/// that does not read the substitution will take a typo's answer for an exact
/// one. Both surfaces share the sentence; this is the tool's half.
#[test]
fn a_search_names_every_term_it_read_as_another() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("typo", "leteo", "C:/workspace")
            .unwrap();
    }
    server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "typo",
                "title": "Fixed connection pool exhaustion under load",
                "content": "one pgxpool.Pool is built in main and injected",
            }))
            .unwrap(),
        ))
        .unwrap();

    let search = |query: &str| {
        server
            .mem_search(Parameters(
                serde_json::from_value(json!({ "query": query })).unwrap(),
            ))
            .unwrap()
            .0
    };

    let found = search("conection pool exaustion");
    assert_eq!(found.count, 1, "{found:?}");
    let hint = found.hint.expect("a corrected search says so");
    assert!(
        hint.contains("\"connection\" instead of \"conection\""),
        "the hint has to name the first substitution: {hint}"
    );
    assert!(
        hint.contains("\"exhaustion\" instead of \"exaustion\""),
        "and the second: {hint}"
    );

    // A query the store answers exactly spends nothing on the sentence.
    let exact = search("connection pool exhaustion");
    assert_eq!(exact.count, 1, "{exact:?}");
    assert!(exact.hint.is_none(), "{:?}", exact.hint);
}

#[test]
fn mem_context_spends_its_budget_on_memories_the_way_the_session_opening_does() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        let mut save = |kind: &str, title: &str, scope: &str| {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: kind.to_owned(),
                    title: title.to_owned(),
                    content: format!("the body of {title}"),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: scope.to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        };
        for n in 0..4 {
            save("decision", &format!("A real memory {n}"), "project");
        }
        for n in 0..8 {
            save(
                "session_summary",
                &format!("Session summary {n}"),
                "project",
            );
        }
        save("decision", "A personal note", "personal");
    }

    let context = |value: serde_json::Value| {
        server
            .mem_context(Parameters(serde_json::from_value(value).unwrap()))
            .unwrap()
            .0
    };

    let out = context(json!({ "project": "leteo", "limit": 4 }));
    let titles: Vec<&str> = out
        .observations
        .iter()
        .map(|observation| observation.title.as_str())
        .collect();
    assert!(
        titles
            .iter()
            .all(|title| !title.starts_with("Session summary")),
        "the memory list has to be memories: {titles:?}"
    );
    assert_eq!(titles.len(), 4, "and it has to be full: {titles:?}");

    let personal = context(json!({ "project": "leteo", "scope": "personal", "limit": 4 }));
    assert_eq!(
        personal
            .observations
            .iter()
            .map(|observation| observation.title.as_str())
            .collect::<Vec<_>>(),
        ["A personal note"],
        "a narrowed request has to reach past the rows it filtered out"
    );
}

#[test]
fn a_search_says_when_its_own_maximum_is_what_ended_the_list() {
    let (_temp, server) = test_server(McpOptions::default());
    let cap = server.lock_store().unwrap().max_search_results();
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        for n in 0..(cap + 5) {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "decision".to_owned(),
                    title: format!("Migration note {n}"),
                    content: "the body".to_owned(),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        }
    }
    let search = |value: serde_json::Value| {
        server
            .mem_search(Parameters(serde_json::from_value(value).unwrap()))
            .unwrap()
            .0
    };

    let capped = search(json!({ "query": "migration", "limit": cap + 30 }));
    assert_eq!(capped.count, cap);
    let hint = capped.hint.expect("a clamped search says it was clamped");
    assert!(
        hint.contains(&cap.to_string()),
        "the hint has to name the number that stopped it: {hint}"
    );

    let capped_by_caller = search(json!({ "query": "migration", "limit": 3 }));
    assert_eq!(capped_by_caller.count, 3);
    let hint = capped_by_caller
        .hint
        .expect("a page the caller's own limit ended says so too");
    assert!(
        hint.contains("More matched than were returned"),
        "and says which limit it was: {hint}"
    );

    let short = search(json!({ "query": "\"Migration note 1\"", "limit": cap + 30 }));
    assert!(short.count < cap, "{}", short.count);
    assert!(short.hint.is_none(), "{:?}", short.hint);

    let at_the_cap = search(json!({ "query": "migration", "limit": cap }));
    assert_eq!(at_the_cap.count, cap);
    let hint = at_the_cap
        .hint
        .expect("a page the store's own maximum ended says so at the cap too");
    assert!(
        hint.contains(&cap.to_string()) && !hint.contains("higher limit"),
        "at the cap a higher limit is not the remedy: {hint}"
    );

    {
        let mut store = server.lock_store().unwrap();
        for row in store
            .search(
                "migration",
                crate::SearchOptions {
                    limit: Some(cap + 30),
                    ..crate::SearchOptions::default()
                },
            )
            .unwrap()
            .into_iter()
            .take(5)
        {
            store
                .delete_observation(row.observation.id, None, true)
                .unwrap();
        }
    }
    let exactly = search(json!({ "query": "migration", "limit": cap + 30 }));
    assert_eq!(exactly.count, cap, "five of the {} are gone", cap + 5);
    assert!(
        exactly.hint.is_none(),
        "a complete answer that happens to fill the page explains nothing: {:?}",
        exactly.hint
    );
}

#[test]
fn a_memory_saved_without_a_session_still_records_the_question() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("agent-conversation", "leteo", "C:/workspace")
            .unwrap();
        store
            .add_prompt(AddPrompt {
                session_id: "agent-conversation".to_owned(),
                content: "why does passive capture file the same learning twice?".to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
        // Ended, because an open session this recent is exactly what a save
        // with no session_id now joins instead of the manual one.
        store.end_session("agent-conversation", None).unwrap();
    }

    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "title": "The hash was taken before the redaction",
                "content": "So the duplicate check could never match what the store held.",
                "project": "leteo",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;

    let store = server.lock_store().unwrap();
    let observation = store.get_observation(saved.observation.id).unwrap();
    assert!(
        observation.session_id.starts_with("manual-save-"),
        "the path this is about: {}",
        observation.session_id
    );
    let prompt = store
        .latest_session_prompt_sync_id("agent-conversation")
        .unwrap()
        .expect("the hook's prompt is there");
    assert_eq!(
        observation.prompt_sync_id.as_deref(),
        Some(prompt.as_str()),
        "a memory saved the ordinary way records no question at all"
    );
    drop(store);

    {
        let store = server.lock_store().unwrap();
        store
            .connection()
            .execute(
                "UPDATE prompts SET created_at = datetime('now', '-1 day')",
                [],
            )
            .unwrap();
    }
    let stale = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "title": "Something learned much later",
                "content": "the same project, a different sitting entirely",
                "project": "leteo",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(
        stored_prompt(&server, stale.observation.id),
        None,
        "a memory was hung on a question from another day"
    );
}

#[test]
fn a_memory_records_the_question_that_produced_it_even_across_processes() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("linked", "leteo", "C:/workspace")
            .unwrap();
        store
            .add_prompt(AddPrompt {
                session_id: "linked".to_owned(),
                content: "why did the search get slow?".to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
    }

    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "linked",
                "title": "The CROSS JOIN that made search fast again",
                "content": "SQLite planned the join the other way round.",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;

    let store = server.lock_store().unwrap();
    let observation = store.get_observation(saved.observation.id).unwrap();
    let prompt = store
        .latest_session_prompt_sync_id("linked")
        .unwrap()
        .expect("the hook's prompt is there");
    assert_eq!(
        observation.prompt_sync_id.as_deref(),
        Some(prompt.as_str()),
        "the memory has to name the question it answers"
    );

    drop(store);
    let unlinked = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "linked",
                "title": "An automated save answering nobody",
                "content": "body",
                "capture_prompt": false,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        server
            .lock_store()
            .unwrap()
            .get_observation(unlinked.observation.id)
            .unwrap()
            .prompt_sync_id
            .is_none()
    );
}

#[test]
fn a_session_summary_is_titled_by_what_the_session_was_for() {
    let (_temp, server) = test_server(McpOptions::default());
    server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({
                "id": "s-headline",
                "project": "leteo",
                "directory": "H:/REPO/leteo",
            }))
            .unwrap(),
        ))
        .unwrap();
    let summarize = |content: &str| -> String {
        server
            .mem_session_summary(Parameters(
                serde_json::from_value(json!({
                    "session_id": "s-headline",
                    "project": "leteo",
                    "content": content,
                }))
                .unwrap(),
            ))
            .unwrap()
            .0
            .observation
            .title
    };

    let title = summarize("## Goal\nRestore deterministic chunk ordering after a rebuild\n");
    assert_eq!(
        title, "Restore deterministic chunk ordering after a rebuild",
        "the title is what the session was for, with nothing in front of it"
    );

    assert_eq!(summarize("## Goal\n2026-08-02\n"), "Session summary: leteo");

    let found = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "deterministic chunk ordering" })).unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        found.results.iter().any(|result| result
            .observation
            .title
            .contains("deterministic chunk ordering")),
        "a summary titled by its goal has to come back for it: {:?}",
        found
            .results
            .iter()
            .map(|r| &r.observation.title)
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_save_naming_an_ended_session_is_refused() {
    let (_temp, server) = test_server(McpOptions::default());
    server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({
                "id": "s-ended",
                "project": "leteo",
                "directory": "H:/REPO/leteo",
            }))
            .unwrap(),
        ))
        .unwrap();
    server
        .mem_session_end(Parameters(
            serde_json::from_value(json!({ "id": "s-ended" })).unwrap(),
        ))
        .unwrap();

    // A write naming the closed session is refused rather than filed under it,
    // so the session's history and its summary cannot drift apart afterwards.
    let error = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "s-ended",
                "project": "leteo",
                "title": "Too late",
                "content": "a memory for a session that already closed",
            }))
            .unwrap(),
        ))
        .err()
        .expect("a write naming an ended session is refused");
    assert_eq!(
        error_payload(&error)["error"]["code"],
        "session_already_ended"
    );

    // The manual session a save without an id lands in never ends, so that door
    // stays open.
    server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "project": "leteo",
                "title": "Still accepted",
                "content": "a memory with no session id",
            }))
            .unwrap(),
        ))
        .unwrap();
}

/// Asserts a storage-cut report names the bound and the length kept.
///
/// The kept length is pinned rather than bounded: `stored_bytes < original_bytes`
/// passes for any wrong value below the original, which is how a regression in
/// "by how much" survives a suite that only ever asserts the original.
fn assert_storage_cut(cut: Option<crate::mcp::output::Truncation>, bound: usize, surface: &str) {
    let cut = cut.unwrap_or_else(|| panic!("{surface} reports the cut"));
    assert_eq!(cut.original_bytes, bound + 1, "{surface} original length");
    assert_eq!(cut.stored_bytes, bound, "{surface} stored length");
}

/// Every tool that reports the bound says when it cut what it stored.
///
/// A body over the bound is kept short and the tail is not kept, and the reply
/// said nothing: the caller saw a memory saved and believed it whole.
/// `content_truncated` and its siblings describe the 400-byte preview, which is
/// a different cut, so this needs a field of its own.
#[test]
fn every_write_surface_reports_the_storage_cut() {
    let (_temp, server) = test_server(McpOptions::default());
    let bound = server.lock_store().unwrap().max_observation_length();
    let over = "x".repeat(bound + 1);
    server
        .mem_session_start(Parameters(
            serde_json::from_value(json!({
                "id": "s-cut",
                "project": "leteo",
                "directory": "H:/REPO/leteo",
            }))
            .unwrap(),
        ))
        .unwrap();

    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "s-cut",
                "title": "Over the bound",
                "content": over.clone(),
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_storage_cut(saved.storage_truncation, bound, "save");

    // A body under the bound is stored whole and reports nothing.
    let short = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "s-cut",
                "title": "Under the bound",
                "content": "short",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(short.storage_truncation.is_none());

    let updated = server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "id": saved.observation.id,
                "expected_project": "leteo",
                "content": over.clone(),
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_storage_cut(updated.storage_truncation, bound, "update");

    // The merge is the fifth full-body write and reported no cut at all: a
    // 40 kB replacement was stored short with the reply saying nothing.
    let long_title = "palabra".repeat(10_000);
    let merged = server
        .mem_consolidate(Parameters(
            serde_json::from_value(json!({
                "expected_project": "leteo",
                "source_ids": [saved.observation.id, short.observation.id],
                "type": "note",
                "title": long_title,
                "content": over.clone(),
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_storage_cut(merged.storage_truncation, bound, "consolidate");
    let cut = merged
        .title_storage_truncation
        .expect("the merge says the title was cut");
    assert_eq!(cut.original_bytes, long_title.len());

    let prompt = server
        .mem_save_prompt(Parameters(
            serde_json::from_value(json!({
                "session_id": "s-cut",
                "project": "leteo",
                "content": over.clone(),
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_storage_cut(prompt.storage_truncation, bound, "prompt save");

    let summary = server
        .mem_session_summary(Parameters(
            serde_json::from_value(json!({
                "session_id": "s-cut",
                "project": "leteo",
                "content": over.clone(),
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_storage_cut(summary.storage_truncation, bound, "session summary");

    // Redaction is not a storage cut. This body arrives over the bound and the
    // bound sees it after the private span is gone, so it is stored whole, and
    // a report here would send the caller splitting a memory it kept entire.
    let private = format!(
        "{}<private>{}</private>",
        "x".repeat(bound / 2),
        "y".repeat(bound / 2)
    );
    assert!(private.len() > bound);
    let private_saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "s-cut",
                "title": "Mostly private",
                "content": private,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        private_saved.storage_truncation.is_none(),
        "a private span the bound never saw is not a storage cut"
    );

    let ended = server
        .mem_session_end(Parameters(
            serde_json::from_value(json!({ "id": "s-cut", "summary": over.clone() })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_storage_cut(ended.storage_truncation, bound, "session end");
}

/// A server with session `echo` and two memories in `leteo`, for the five
/// replies that must not repeat the text they were given.
fn echo_fixture() -> (tempfile::TempDir, LeteoMcpServer, i64, i64, String) {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("echo", "leteo", "C:/workspace")
            .unwrap();
    }
    let body = format!(
        "the-sent-text-must-not-come-back {}",
        "words that were already typed. ".repeat(40)
    );
    assert!(body.len() > PREVIEW_BYTES);
    let save = |title: &str, content: &str| {
        server
            .mem_save(Parameters(
                serde_json::from_value(json!({
                    "session_id": "echo",
                    "type": "decision",
                    "title": title,
                    "content": content,
                }))
                .unwrap(),
            ))
            .unwrap()
            .0
            .observation
            .id
    };
    // The second memory holds the marker itself, so the reply to marking it is
    // the one that would show a body it was not sent.
    let first = save("The first", "seed");
    let second = save("The second", &body);
    (_temp, server, first, second, body)
}

/// Asserts a write reply carries none of the text it was sent, and stays a
/// reply rather than a record.
fn assert_no_echo<T: serde::Serialize>(reply: &T, marker: &str, surface: &str) {
    let bytes = serde_json::to_vec(reply).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(
        !text.contains(marker),
        "the {surface} reply spent {} bytes echoing the request: {text}",
        bytes.len()
    );
    assert!(
        bytes.len() <= 400,
        "the {surface} reply is a record again at {} bytes: {text}",
        bytes.len()
    );
}

/// A write answers with the name of what it wrote, not the text it was given.
///
/// `mem_save` has answered that way since its reply was bounded; the five other
/// write tools each sent back a preview of the caller's own words. Measured on
/// a one-line update: 550 bytes, every one of them text already in the agent's
/// context, and a marked memory came back at 5,499 bytes.
#[test]
fn an_update_does_not_echo_the_text_it_was_given() {
    let (_temp, server, first, _, body) = echo_fixture();
    let updated = server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "id": first,
                "expected_project": "leteo",
                "content": body,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(updated.observation.memory.id, first);
    assert_no_echo(&updated, "the-sent-text-must-not-come-back", "update");
}

#[test]
fn saving_a_prompt_does_not_echo_the_text_it_was_given() {
    let (_temp, server, _, _, body) = echo_fixture();
    let prompt = server
        .mem_save_prompt(Parameters(
            serde_json::from_value(json!({
                "session_id": "echo",
                "project": "leteo",
                "content": body,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(prompt.prompt.session_id, "echo");
    assert_no_echo(&prompt, "the-sent-text-must-not-come-back", "prompt save");
}

#[test]
fn marking_a_memory_reviewed_does_not_echo_its_body() {
    let (_temp, server, _, second, _) = echo_fixture();
    let marked = server
        .mem_review(Parameters(
            serde_json::from_value(json!({
                "action": "mark_reviewed",
                "observation_id": second,
                "expected_project": "leteo",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let memory = marked
        .observation
        .as_ref()
        .expect("the memory that was marked");
    assert_eq!(memory.memory.id, second);
    assert!(memory.review_after.is_some(), "marking winds the clock");
    assert_no_echo(&marked, "the-sent-text-must-not-come-back", "review");
}

#[test]
fn a_consolidation_does_not_echo_the_text_or_ids_it_was_given() {
    let (_temp, server, first, second, body) = echo_fixture();
    let merged = server
        .mem_consolidate(Parameters(
            serde_json::from_value(json!({
                "expected_project": "leteo",
                "source_ids": [first, second],
                "type": "note",
                "title": "Both of them",
                "content": body,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(merged.observation.memory.title, "Both of them");
    assert_no_echo(&merged, "the-sent-text-must-not-come-back", "consolidate");
    let reply = serde_json::to_value(&merged).unwrap();
    assert!(
        reply.get("source_ids").is_none(),
        "the reply lists the sources it was given: {reply}"
    );
    assert!(
        reply.get("relations").is_none(),
        "the reply carries the relation records at {} bytes: {reply}",
        serde_json::to_vec(&merged).unwrap().len()
    );
}

#[test]
fn ending_a_session_does_not_echo_its_summary() {
    let (_temp, server, _, _, body) = echo_fixture();
    let ended = server
        .mem_session_end(Parameters(
            serde_json::from_value(json!({ "id": "echo", "summary": body })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(ended.id, "echo");
    assert_no_echo(&ended, "the-sent-text-must-not-come-back", "session end");
}

/// And so does a judgment, for both texts it stores.
#[test]
fn a_judgment_reports_the_storage_cut_on_both_texts() {
    let (_temp, server) = test_server(McpOptions::default());
    let bound = server.lock_store().unwrap().max_observation_length();
    let over = "x".repeat(bound + 1);
    let (first, second) = {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let mut save = |title: &str| {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "bugfix".to_owned(),
                    title: title.to_owned(),
                    content: format!("the body of {title}"),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
        };
        (save("The pool leaked"), save("The pool no longer leaks"))
    };
    let judgment = server
        .mem_compare(Parameters(
            serde_json::from_value(json!({
                "memory_id_a": second.id, "memory_id_b": first.id, "relation": "related",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0
        .sync_id;

    let verdict = server
        .mem_judge(Parameters(
            serde_json::from_value(json!({
                "judgment_id": judgment,
                "relation": "supersedes",
                "superseding_id": second.id,
                "reason": over.clone(),
                "evidence": over.clone(),
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_storage_cut(verdict.reason_storage_truncation, bound, "judgment reason");
    assert_storage_cut(
        verdict.evidence_storage_truncation,
        bound,
        "judgment evidence",
    );
}

#[test]
fn mem_context_carries_the_language_memories_are_written_in() {
    let (temp, server) = test_server(McpOptions::default());
    let context = || -> String {
        server
            .mem_context(Parameters(
                serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
            ))
            .unwrap()
            .0
            .memory_language
    };

    let directive = context();
    assert!(
        directive.contains("the language the user is writing in"),
        "auto has to say so: {directive}"
    );

    let data_dir = temp.path();
    crate::settings::save(
        data_dir,
        &crate::settings::Settings {
            language: Some("español".to_owned()),
            ..crate::settings::load(data_dir)
        },
    )
    .unwrap();
    let directive = context();
    assert!(
        directive.contains("español"),
        "a pinned language has to be named: {directive}"
    );
}

#[test]
fn the_server_instructions_name_real_tools_and_describe_real_behaviour() {
    let instructions = super::SERVER_INSTRUCTIONS;

    let declared: std::collections::BTreeSet<String> = crate::mcp::PROFILE_AGENT
        .iter()
        .chain(crate::mcp::PROFILE_ADMIN.iter())
        .map(|tool| (*tool).to_owned())
        .collect();
    let mut named = 0;
    for word in instructions.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if word.starts_with("mem_") {
            let tool = word;
            named += 1;
            assert!(
                declared.contains(tool),
                "the server instructions name {tool}, which is not a tool"
            );
        }
    }
    assert!(named >= 5, "the instructions stopped naming tools at all");

    assert!(
        instructions.contains("first line") && instructions.contains("not a heading"),
        "the summary contract is no longer stated: {instructions}"
    );
    assert_eq!(
        crate::memory::normalize::headline(
            "## Goal\nRetire the duplicated chunk writer\n",
            crate::store::SUMMARY_HEADLINE_CHARS
        )
        .as_deref(),
        Some("Retire the duplicated chunk writer"),
        "the instructions promise a behaviour the code no longer has"
    );
}

/// The server instructions fit the length a client will actually deliver.
///
/// Claude Code cuts them at `SERVER_INSTRUCTIONS_LIMIT` and appends
/// `… [truncated]`, so a block that runs past it reaches the agent with its
/// last rules missing and nothing saying so: the whole SUMMARIES paragraph was
/// lost this way. Counted in Unicode scalar values, which is what the client
/// counts, and held against the one constant the production code defines.
#[test]
fn the_server_instructions_fit_the_limit_a_client_will_deliver() {
    let instructions = super::SERVER_INSTRUCTIONS;
    let length = instructions.chars().count();
    assert!(
        length <= super::SERVER_INSTRUCTIONS_LIMIT,
        "the server instructions render to {length} characters, past the {} a \
         client truncates at; shorten them, or move a rule into the tool \
         description it belongs to",
        super::SERVER_INSTRUCTIONS_LIMIT
    );
}

/// Enough neighbours that a new memory about the passive capture hash is asked
/// about its likeliest ones, as a real store would.
fn seed_candidate_fillers(server: &LeteoMcpServer) {
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("filler", "leteo", "C:/workspace")
            .unwrap();
        for index in 0..40 {
            store
                .add_observation(AddObservation {
                    session_id: "filler".to_owned(),
                    kind: "discovery".to_owned(),
                    title: format!("Unrelated note {index} on deployment windows"),
                    content: format!("Body {index}: staged rollout, canaries, rollback."),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        }
        for (index, ending) in [
            "was kept",
            "the store held",
            "had been stored",
            "was on disk",
        ]
        .into_iter()
        .enumerate()
        {
            store
                .add_observation(AddObservation {
                    session_id: "filler".to_owned(),
                    kind: "bugfix".to_owned(),
                    title: format!(
                        "The passive capture hash was taken before the redaction {index}"
                    ),
                    content: format!("So the duplicate check could never match what {ending}."),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        }
    }
}

#[test]
fn saving_the_same_memory_again_asks_no_new_questions() {
    let (_temp, server) = test_server(McpOptions::default());
    seed_candidate_fillers(&server);

    let save = |title: &str| {
        server
            .mem_save(Parameters(
                serde_json::from_value(json!({
                    "title": title,
                    "content": "The duplicate check therefore never matched what the store kept.",
                    "project": "leteo",
                }))
                .unwrap(),
            ))
            .unwrap()
            .0
    };

    let first = save("The passive capture hash was taken before the redaction ran");
    assert_eq!(first.status, "inserted");
    assert!(!first.candidates.is_empty(), "a new memory is asked about");

    let again = save("The passive capture hash was taken before the redaction ran");
    assert_eq!(again.status, "deduplicated");
    assert!(
        again.candidates.is_empty(),
        "the same memory asked again: {:?}",
        again.candidates
    );

    let store = server.lock_store().unwrap();
    let rows: i64 = store
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM memory_relations WHERE source_id = ?1",
            [&store.get_observation(first.observation.id).unwrap().sync_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows as usize, first.candidates.len());
}

#[test]
fn the_context_leaves_out_the_memories_a_later_one_overturned() {
    let (_temp, server) = test_server(McpOptions::default());
    let (old, new) = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let old = store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: "The store is one SQLite file".to_owned(),
                content: "One writer, many readers.".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation;
        let new = store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: "The cloud half is PostgreSQL".to_owned(),
                content: "The single file is the local half only.".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation;
        let relation = store
            .save_relation(crate::memory::model::SaveRelationParams {
                sync_id: crate::memory::normalize::sync_id("rel"),
                source_id: new.sync_id.clone(),
                target_id: old.sync_id.clone(),
            })
            .unwrap();
        store
            .judge_relation(crate::memory::model::JudgeRelationParams {
                judgment_id: relation.sync_id,
                relation: "supersedes".to_owned(),
                marked_by_actor: "agent".to_owned(),
                superseding_id: Some(new.id),
                ..Default::default()
            })
            .unwrap();
        (old, new)
    };

    let Json(context) = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
        ))
        .expect("the context is built");
    assert!(
        context
            .observations
            .iter()
            .all(|observation| observation.id != old.id),
        "a decision that was overturned is not handed over as though it still held: {:?}",
        context.observations
    );
    let current = context
        .observations
        .iter()
        .find(|observation| observation.id == new.id)
        .expect("the newer memory is listed");
    assert!(current.caveats.is_empty());

    // Hidden from the listing, not from a direct read: the caveat still reaches
    // the id an agent may already be holding.
    let Json(fetched) = server
        .mem_get_observation(Parameters(GetObservationParams {
            id: old.id,
            include_history: false,
        }))
        .expect("a superseded memory is still readable by id");
    assert_eq!(
        fetched
            .observation
            .caveats
            .iter()
            .map(|caveat| (caveat.relation.as_str(), caveat.other_id))
            .collect::<Vec<_>>(),
        [("superseded_by", new.id)],
        "a fetch by id still says what overturned it"
    );
}

/// The crate-implementation word a published description carries, if it carries
/// one.
///
/// Whole words, because the substring test is wrong three times over the
/// surface as it stands: `Option` is inside "Optional" on twelve legitimate
/// descriptions, `impl` is inside a word in `SaveParams::kind`'s vocabulary
/// list, and `struct` is inside "instructions" in `mem_session_summary`'s own
/// tool description. Measured against all 172 published strings, the whole-word
/// form has no false positive and the substring form has three.
///
/// `#[` is the exception and is read as a substring, because it holds no
/// alphanumeric character and no split can yield it as a word.
fn maintainer_vocabulary(description: &str) -> Option<&'static str> {
    const TERMS: [&str; 9] = [
        "serde", "schemars", "Option", "String", "struct", "enum", "impl", "trait", "Vec",
    ];
    if description.contains("#[") {
        return Some("#[");
    }
    description
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .find_map(|word| TERMS.into_iter().find(|term| *term == word))
}

/// What a published *field* description may weigh.
///
/// Measured on this tree rather than chosen: the longest legitimate field
/// description is 340 bytes, `SaveParams::kind`'s vocabulary of the eight types
/// and what happens outside them, and the paragraph this guard exists for is
/// 478. Nothing at all sits between them, so the ceiling had a 138-byte band to
/// sit in, and it leaves `SaveParams::kind` 60 bytes of that band — six more
/// types' worth of growth — before it needs revisiting. A field ceiling and not
/// a tool one: the longest tool description is `mem_save`'s at 401 bytes, and
/// it earns them.
const PUBLISHED_FIELD_DESCRIPTION_CEILING: usize = 400;

/// A tool's own description is written for the agent choosing between tools.
///
/// These are `#[tool(description = ...)]` literals rather than `///`, and they
/// are not summarised, so the two formatting checks below can still fire on
/// them. That is why they are here and not in the field guard, where the same
/// two could not fire and are gone. The vocabulary check is what asks the
/// question the guard's name asks.
#[test]
fn no_tool_describes_itself_with_the_source_it_was_written_in() {
    let mut offenders = Vec::new();
    for tool in LeteoMcpServer::router().list_all() {
        let Some(description) = tool.description.as_ref() else {
            continue;
        };
        if let Some(term) = maintainer_vocabulary(description) {
            offenders.push(format!("{}: carries `{term}`: {description:?}", tool.name));
        } else if description.lines().count() > 1 || description.contains("  ") {
            offenders.push(format!("{}: {description:?}", tool.name));
        }
    }
    assert!(
        offenders.is_empty(),
        "these descriptions carry their own source code:\n{}",
        offenders.join("\n")
    );
}

/// No published field description is written to a maintainer rather than to the
/// agent that must fill the field in.
///
/// Three formatting checks were the whole guard until #94, and two of them
/// could not fire from any source: `summary_of` runs over every description in
/// the schema before this test sees one, and it ends in
/// `split_whitespace().join(" ")`, so neither a newline nor a double space
/// survives to be found — an attribute-written description no more than a
/// `///`. Two checks that cannot fire are the defect this guard was written
/// about, so they are gone from here; they still hold the tool guard above,
/// which reads the router raw. The intra-doc link survives `summary_of` and
/// stays. What was missing is the question the name asks, and the answer is the
/// vocabulary and the weight: the 478-byte serde/schemars postmortem on
/// `ProjectEnvelope::project_path` shipped six times a session, through a guard
/// that was green, because it is one line with single spaces like every
/// legitimate description beside it.
#[test]
fn no_field_describes_itself_to_an_agent_in_rust() {
    let mut offenders = Vec::new();
    for tool in LeteoMcpServer::with_options(
        Arc::new(Mutex::new(
            Store::open(crate::store::StoreConfig::new(
                tempfile::tempdir().unwrap().path().join("mcp.db"),
            ))
            .unwrap(),
        )),
        McpOptions::default(),
    )
    .router
    .list_all()
    {
        for (half, schema) in [
            ("input", Some(tool.input_schema.clone())),
            ("output", tool.output_schema.clone()),
        ] {
            let Some(schema) = schema else { continue };
            let schema = serde_json::Value::Object((*schema).clone());
            let mut found = Vec::new();
            collect_descriptions(&schema, &mut found);
            for description in found {
                if let Some(term) = maintainer_vocabulary(&description) {
                    offenders.push(format!(
                        "{} {half}: carries `{term}`: {description:?}",
                        tool.name
                    ));
                } else if description.len() > PUBLISHED_FIELD_DESCRIPTION_CEILING {
                    offenders.push(format!(
                        "{} {half}: {} bytes, over the {PUBLISHED_FIELD_DESCRIPTION_CEILING} a field description may weigh: {description:?}",
                        tool.name,
                        description.len()
                    ));
                } else if description.contains("[`") {
                    offenders.push(format!("{} {half}: {description:?}", tool.name));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these field descriptions are written to a maintainer:\n{}",
        offenders.join("\n")
    );
}

fn collect_descriptions(value: &serde_json::Value, found: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(description) = map.get("description").and_then(serde_json::Value::as_str) {
                found.push(description.to_owned());
            }
            for nested in map.values() {
                collect_descriptions(nested, found);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_descriptions(item, found);
            }
        }
        _ => {}
    }
}

#[test]
fn a_preview_is_no_longer_than_the_number_the_description_publishes() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: "A memory far longer than any preview".to_owned(),
                content: "cabaña ".repeat(4_000),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }

    let Json(found) = server
        .mem_search(Parameters(SearchParams {
            query: "cabaña".to_owned(),
            kind: None,
            project: Some("leteo".to_owned()),
            all_projects: false,
            scope: None,
            limit: None,
            match_mode: MatchMode::All,
        }))
        .expect("the search succeeds");
    let result = serde_json::to_value(found).unwrap();
    let content = result["results"][0]["content"]
        .as_str()
        .expect("the result carries a preview");
    assert!(
        result["results"][0]["content_truncated"]
            .as_bool()
            .unwrap_or(false),
        "the fixture has to be long enough to be cut"
    );
    assert!(
        content.len() <= PREVIEW_BYTES,
        "the preview is {} bytes against the {PREVIEW_BYTES} the description promises: {}",
        content.len(),
        &content[content.len().saturating_sub(40)..]
    );
    assert!(
        content.chars().count() < PREVIEW_BYTES,
        "the cut is on bytes, so this non-ASCII body arrives in {} characters, fewer than the {PREVIEW_BYTES} bytes the description promises: {content:?}",
        content.chars().count()
    );
    assert!(content.ends_with("[truncated]"), "{content:?}");
}

#[test]
fn only_the_newest_memories_are_quoted_and_the_rest_are_named() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        for index in 0..20 {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "discovery".to_owned(),
                    title: format!("Memoria número {index}"),
                    content: "Un cuerpo cualquiera, con bastantes palabras dentro para que \
                              recitarlo entero costase algo."
                        .to_owned(),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        }
    }

    let params: ContextParams = serde_json::from_value(json!({ "project": "leteo" })).unwrap();
    let out = server.mem_context(Parameters(params)).unwrap().0;

    assert_eq!(
        out.observations.len(),
        crate::recall::DETAILED,
        "only the newest few are quoted"
    );
    assert_eq!(
        out.also_remembered.len(),
        20 - crate::recall::DETAILED,
        "and the rest are named, not dropped"
    );
    assert_eq!(out.count, 20, "the count is of everything handed over");
    assert!(
        out.also_remembered
            .iter()
            .all(|line| line.id > 0 && !line.title.is_empty()),
        "a named memory has to be fetchable"
    );
    assert!(
        out.observations[0].title.contains("19"),
        "the newest is quoted first: {}",
        out.observations[0].title
    );
}

#[test]
fn the_other_tools_spelling_of_an_identifier_is_accepted() {
    let fetched: GetObservationParams =
        serde_json::from_value(json!({"observation_id": 7})).expect("mem_get_observation");
    assert_eq!(fetched.id, 7);
    let deleted: DeleteParams =
        serde_json::from_value(json!({"observation_id": 7, "expected_project": "leteo"}))
            .expect("mem_delete");
    assert_eq!(deleted.id, 7);
    let pinned: PinParams =
        serde_json::from_value(json!({"observation_id": 7, "expected_project": "leteo"}))
            .expect("mem_pin");
    assert_eq!(pinned.id, 7);
    let updated: UpdateParams =
        serde_json::from_value(json!({"observation_id": 7, "expected_project": "leteo"}))
            .expect("mem_update");
    assert_eq!(updated.id, 7);

    let timeline: TimelineParams = serde_json::from_value(json!({"id": 7})).unwrap();
    assert_eq!(timeline.observation_id, 7);

    let started: SessionStartParams = serde_json::from_value(json!({"session_id": "s1"})).unwrap();
    assert_eq!(started.id, "s1");
    let ended: SessionEndParams = serde_json::from_value(json!({"session_id": "s1"})).unwrap();
    assert_eq!(ended.id, "s1");
}

#[test]
fn a_superseded_memory_is_left_out_of_search_results() {
    let (_temp, server) = test_server(McpOptions::default());
    let (old, new) = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let memory = |title: &str, content: &str| AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: title.to_owned(),
            content: content.to_owned(),
            tool_name: None,
            project: Some("leteo".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        };
        let old = store
            .add_observation(memory(
                "Decisión vieja sobre ornitorrincos",
                "Usamos el método antiguo.",
            ))
            .unwrap()
            .observation;
        let new = store
            .add_observation(memory(
                "Decisión nueva sobre ornitorrincos",
                "Cambiamos de método.",
            ))
            .unwrap()
            .observation;
        let proposed = store
            .save_relation(crate::memory::model::SaveRelationParams {
                sync_id: "rel-prueba".to_owned(),
                source_id: new.sync_id.clone(),
                target_id: old.sync_id.clone(),
            })
            .unwrap();
        store
            .judge_relation(crate::memory::model::JudgeRelationParams {
                judgment_id: proposed.sync_id,
                relation: "supersedes".to_owned(),
                reason: Some("la nueva sustituye a la vieja".to_owned()),
                superseding_id: Some(new.id),
                ..Default::default()
            })
            .unwrap();
        (old, new)
    };

    let params: SearchParams =
        serde_json::from_value(json!({ "query": "ornitorrincos", "all_projects": true })).unwrap();
    let out = server.mem_search(Parameters(params)).unwrap().0;

    assert!(
        out.results
            .iter()
            .all(|result| result.observation.id != old.id),
        "a memory a later one overturned is not a search result: {:?}",
        out.results
    );
    let newer = out
        .results
        .iter()
        .find(|result| result.observation.id == new.id)
        .expect("the newer decision is the one that stands");
    assert!(
        newer
            .observation
            .caveats
            .iter()
            .all(|caveat| caveat.relation != "superseded_by"),
        "the newer decision still holds"
    );

    // Hidden from search, not from a direct read.
    let Json(fetched) = server
        .mem_get_observation(Parameters(GetObservationParams {
            id: old.id,
            include_history: false,
        }))
        .expect("a superseded memory is still readable by id");
    assert_eq!(fetched.observation.caveats.len(), 1);
    assert_eq!(fetched.observation.caveats[0].other_id, new.id);
}

/// Stores `old` and a memory that supersedes it in one live session of
/// `leteo`, and returns both. One session only: a session-less save joins the
/// most recently active live one, so two would make the target depend on a
/// clock tick.
fn an_overturned_memory(
    server: &LeteoMcpServer,
    kind: &str,
    title: &str,
    content: &str,
) -> (Observation, Observation) {
    let mut store = server.lock_store().unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let memory = |kind: &str, title: &str, content: &str| AddObservation {
        session_id: "s1".to_owned(),
        kind: kind.to_owned(),
        title: title.to_owned(),
        content: content.to_owned(),
        tool_name: None,
        project: Some("leteo".to_owned()),
        scope: "project".to_owned(),
        topic_key: None,
        prompt_sync_id: None,
    };
    let old = store
        .add_observation(memory(kind, title, content))
        .unwrap()
        .observation;
    let new = store
        .add_observation(memory("decision", "The newer decision", "Changed course."))
        .unwrap()
        .observation;
    let proposed = store
        .save_relation(crate::memory::model::SaveRelationParams {
            sync_id: "rel-overturn".to_owned(),
            source_id: new.sync_id.clone(),
            target_id: old.sync_id.clone(),
        })
        .unwrap();
    store
        .judge_relation(crate::memory::model::JudgeRelationParams {
            judgment_id: proposed.sync_id,
            relation: "supersedes".to_owned(),
            reason: None,
            superseding_id: Some(new.id),
            ..Default::default()
        })
        .unwrap();
    (old, new)
}

#[test]
fn saving_a_duplicate_of_an_overturned_memory_says_it_was_overturned() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    let (old, new) = an_overturned_memory(
        &server,
        "decision",
        "The method we used before",
        "We used the old method.",
    );

    let Json(saved) = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "title": "The method we used before",
                "content": "We used the old method.",
                "type": "decision",
            }))
            .unwrap(),
        ))
        .unwrap();
    assert_eq!(saved.status, "inserted", "{saved:?}");
    assert_ne!(saved.observation.id, old.id, "{saved:?}");
    assert_eq!(saved.caveats.len(), 1, "{saved:?}");
    assert_eq!(saved.caveats[0].relation, "superseded_by");
    assert_eq!(saved.caveats[0].other_id, new.id);

    let rendered = serde_json::to_value(&saved).unwrap();
    assert!(rendered.get("caveats").is_some(), "{rendered}");
}

#[test]
fn a_fresh_save_carries_no_caveats_field() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    let Json(saved) = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "title": "Something new",
                "content": "Nothing has overturned this.",
                "type": "decision",
            }))
            .unwrap(),
        ))
        .unwrap();
    assert_eq!(saved.status, "inserted", "{saved:?}");
    assert!(saved.caveats.is_empty());
    let rendered = serde_json::to_value(&saved).unwrap();
    assert!(rendered.get("caveats").is_none(), "{rendered}");
}

#[test]
fn a_repeated_session_summary_of_an_overturned_one_says_it_was_overturned() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    let summary = "Worked out the old method";
    let (old, new) = an_overturned_memory(&server, "session_summary", summary, summary);

    let Json(saved) = server
        .mem_session_summary(Parameters(
            serde_json::from_value(json!({ "content": summary })).unwrap(),
        ))
        .unwrap();
    assert_ne!(saved.observation.id, old.id, "{saved:?}");
    assert_eq!(saved.caveats.len(), 1, "{saved:?}");
    assert_eq!(saved.caveats[0].other_id, new.id);
}

#[test]
fn an_untouched_memory_does_not_repeat_itself() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: "Una memoria recién escrita".to_owned(),
                content: "Cuerpo.".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }

    let params: SearchParams =
        serde_json::from_value(json!({ "query": "recién escrita", "all_projects": true })).unwrap();
    let out = server.mem_search(Parameters(params)).unwrap().0;
    let payload = serde_json::to_value(&out).unwrap();
    let result = &payload["results"][0];

    for quiet in [
        "revision_count",
        "duplicate_count",
        "state",
        "pinned",
        "updated_at",
        "last_seen_at",
    ] {
        assert!(
            result.get(quiet).is_none(),
            "{quiet} at its default says nothing and is sent on every memory: {result}"
        );
    }
    assert!(result["id"].is_number());
    assert!(result["created_at"].is_string());
}

#[test]
fn a_search_that_names_no_project_does_not_answer_from_the_others() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        for project in ["leteo", "another-thing"] {
            store.enroll_project(project).unwrap();
            store
                .create_session(project, project, &format!("C:/{project}"))
                .unwrap();
            store
                .add_observation(AddObservation {
                    session_id: project.to_owned(),
                    kind: "decision".to_owned(),
                    title: format!("The retry budget in {project}"),
                    content: "three attempts and then it stops".to_owned(),
                    tool_name: None,
                    project: Some(project.to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        }
    }
    let search = |value: serde_json::Value| {
        server
            .mem_search(Parameters(serde_json::from_value(value).unwrap()))
            .unwrap()
            .0
    };

    let narrowed = search(json!({ "query": "retry budget" }));
    assert_eq!(narrowed.count, 1, "{:?}", narrowed.results);
    assert_eq!(
        narrowed.results[0].observation.project, None,
        "the envelope already names the project"
    );
    assert_eq!(narrowed.project_context.project, "leteo");

    let widened = search(json!({ "query": "retry budget", "all_projects": true }));
    assert_eq!(widened.count, 2, "{:?}", widened.results);
    let asked_for = search(json!({ "query": "retry budget", "project": "another-thing" }));
    assert_eq!(asked_for.count, 1);
    assert_eq!(asked_for.project_context.project, "another-thing");
    assert_eq!(asked_for.results[0].observation.project, None);
    let mut named = widened
        .results
        .iter()
        .filter_map(|hit| hit.observation.project.as_deref())
        .collect::<Vec<_>>();
    named.sort_unstable();
    assert_eq!(
        named,
        ["another-thing", "leteo"],
        "an answer across projects has no project of its own, so each result names its own"
    );
}

#[test]
fn a_capture_that_extracted_nothing_says_what_shape_it_reads() {
    let (_temp, server) = test_server(McpOptions::default());
    let capture = |content: &str| {
        server
            .mem_capture_passive(Parameters(
                serde_json::from_value(json!({ "content": content })).unwrap(),
            ))
            .unwrap()
            .0
    };

    let inline = capture("Key learnings: the pool was never returned on the error path.");
    assert_eq!(inline.extracted, 0);
    let hint = inline
        .hint
        .expect("a capture that saved nothing has to say why");
    assert!(hint.contains("## Key Learnings"), "{hint}");
    assert!(
        hint.contains("mem_save"),
        "and where to go with one fact: {hint}"
    );

    let worked = capture("## Key Learnings\n- the pool was never returned on the error path");
    assert_eq!(worked.extracted, 1);
    assert_eq!(worked.saved, 1);
    assert!(worked.hint.is_none(), "{:?}", worked.hint);
}

#[test]
fn comparing_two_memories_asks_only_for_what_the_store_keeps() {
    let (_temp, server) = test_server(McpOptions::default());
    let (first, second) = {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let save = |store: &mut crate::store::Store, title: &str, body: &str| {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "decision".to_owned(),
                    title: title.to_owned(),
                    content: body.to_owned(),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
                .id
        };
        let first = save(&mut store, "Three retries", "three attempts, two seconds");
        let second = save(&mut store, "Five retries", "five attempts, two seconds");
        (first, second)
    };
    let compare = |value: serde_json::Value| {
        server.mem_compare(Parameters(serde_json::from_value(value).unwrap()))
    };

    let full = compare(json!({
        "memory_id_a": second, "memory_id_b": first, "relation": "supersedes",
        "confidence": 0.9, "reasoning": "the later one changes the number",
    }))
    .expect("a complete verdict is accepted");
    assert!(full.0.sync_id.is_some());

    let bare = compare(json!({
        "memory_id_a": second, "memory_id_b": first, "relation": "supersedes",
    }))
    .expect("a verdict with no confidence and no reason is still a verdict");
    assert_eq!(
        bare.0.sync_id, full.0.sync_id,
        "the same pair is the same relation, rewritten"
    );

    let refused = |value: serde_json::Value| -> String {
        let Err(error) = compare(value) else {
            panic!("this call has to be refused");
        };
        error_payload(&error)["error"]["code"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        refused(json!({ "memory_id_a": second, "memory_id_b": first, "relation": "maybe" })),
        "invalid_relation",
        "a verb the graph cannot read"
    );
    assert_eq!(
        refused(json!({
            "memory_id_a": second, "memory_id_b": first,
            "relation": "related", "confidence": 7.5,
        })),
        "invalid_params",
        "a confidence outside 0..=1 is not a probability"
    );
    assert_eq!(
        refused(json!({ "memory_id_a": second, "memory_id_b": 9999, "relation": "related" })),
        "observation_not_found",
        "a pair needs two memories that exist"
    );

    let nothing = compare(json!({
        "memory_id_a": second, "memory_id_b": first, "relation": "not_conflict",
    }))
    .expect("not_conflict is a successful no-op");
    assert!(
        nothing.0.sync_id.is_none(),
        "nothing to file: {:?}",
        nothing.0.sync_id
    );
    assert!(
        serde_json::to_value(&nothing.0)
            .unwrap()
            .get("sync_id")
            .is_none(),
        "a no-op reply does not carry an empty id either"
    );
}

#[test]
fn a_memory_cannot_be_moved_into_a_project_that_does_not_exist() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
    }
    let save = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "s1",
                "title": "A memory of leteo",
                "content": "it belongs to this project and to no other",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let id = save.observation.id;
    let update = |value: serde_json::Value| {
        server.mem_update(Parameters(serde_json::from_value(value).unwrap()))
    };

    let Err(error) = update(
        json!({ "id": id, "expected_project": "leteo", "project": "a-project-that-is-not-here" }),
    ) else {
        panic!("a memory cannot be moved somewhere that does not exist");
    };
    let payload = error_payload(&error);
    assert_eq!(payload["error"]["code"], "unknown_project");
    assert_eq!(
        payload["detected_project"], "leteo",
        "and the refusal says where it is, the way a save's does"
    );

    let renamed = update(json!({
        "id": id,
        "expected_project": "leteo",
        "title": "A memory of leteo, retitled",
    }))
    .expect("an ordinary edit is not a move")
    .0;
    assert_eq!(renamed.observation.project.as_deref(), Some("leteo"));

    server
        .mem_session_start(Parameters(
            serde_json::from_value(
                json!({ "id": "s2", "project": "somewhere-real", "directory": "C:/elsewhere" }),
            )
            .unwrap(),
        ))
        .unwrap();
    let moved =
        update(json!({ "id": id, "expected_project": "leteo", "project": "somewhere-real" }))
            .expect("a project the store knows is a place a memory can move to")
            .0;
    assert_eq!(moved.observation.project.as_deref(), Some("somewhere-real"));
}

/// A server holding one enrolled memory in `alpha`, for the ownership refusals.
///
/// The project is enrolled so a permitted write would queue a sync mutation:
/// with nothing in the queue, "the queue is untouched" would hold whether the
/// check ran or not.
fn ownership_fixture() -> (tempfile::TempDir, LeteoMcpServer, i64, String) {
    let (temp, server) = test_server(McpOptions::default());
    let saved = {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("alpha").unwrap();
        store.create_session("s1", "alpha", "C:/alpha").unwrap();
        store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: "A memory of alpha".to_owned(),
                content: "the body only alpha may change".to_owned(),
                tool_name: None,
                project: Some("alpha".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation
    };
    (temp, server, saved.id, saved.sync_id)
}

fn pending_mutations(server: &LeteoMcpServer, sync_id: &str) -> i64 {
    server
        .lock_store()
        .unwrap()
        .connection()
        .query_row(
            "SELECT COUNT(*) FROM sync_mutations WHERE entity_key = ?1",
            [sync_id],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn mem_update_refuses_a_memory_filed_under_another_project() {
    let (_temp, server, id, sync_id) = ownership_fixture();
    let before = server.lock_store().unwrap().get_observation(id).unwrap();
    let queued = pending_mutations(&server, &sync_id);

    let Err(error) = server.mem_update(Parameters(
        serde_json::from_value(json!({
            "id": id,
            "expected_project": "beta",
            "title": "rewritten by the wrong project",
        }))
        .unwrap(),
    )) else {
        panic!("a memory of alpha must not be revised as a memory of beta");
    };
    assert_eq!(error_payload(&error)["error"]["code"], "project_mismatch");

    let after = server.lock_store().unwrap().get_observation(id).unwrap();
    assert_eq!(after.title, before.title, "the body was rewritten anyway");
    assert_eq!(
        after.revision_count, before.revision_count,
        "a refused update still counted as a revision"
    );
    assert_eq!(
        pending_mutations(&server, &sync_id),
        queued,
        "a refused update still queued a sync mutation"
    );
}

#[test]
fn mem_update_refuses_an_unknown_type_and_reports_a_folded_scope() {
    let (_temp, server) = test_server(McpOptions::default());
    let (id, sync_id) = {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let saved = store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: "Rotate the tokens quarterly".to_owned(),
                content: "the old ones stay valid for a week after the roll".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation;
        (saved.id, saved.sync_id)
    };
    let before = server.lock_store().unwrap().get_observation(id).unwrap();
    assert!(before.review_after.is_some(), "{before:?}");
    let queued = pending_mutations(&server, &sync_id);

    let update = |value: serde_json::Value| {
        server.mem_update(Parameters(serde_json::from_value(value).unwrap()))
    };

    let Err(error) = update(json!({
        "id": id,
        "expected_project": "leteo",
        "type": "banana",
    })) else {
        panic!("an unknown type on an existing memory has to be refused");
    };
    let payload = error_payload(&error);
    assert_eq!(payload["error"]["code"], "invalid_params");
    let message = payload["error"]["message"].as_str().unwrap();
    assert!(message.contains("banana"), "{message}");
    assert!(message.contains("decision"), "{message}");
    assert!(message.contains("bug"), "{message}");

    let after = server.lock_store().unwrap().get_observation(id).unwrap();
    assert_eq!(after.kind, "decision", "the refusal changed the type");
    assert_eq!(
        after.review_after, before.review_after,
        "a decision keeps the review date that brings it back"
    );
    assert_eq!(after.revision_count, before.revision_count);
    assert_eq!(after.title, before.title, "and nothing else moved");
    assert_eq!(
        pending_mutations(&server, &sync_id),
        queued,
        "a refused update queued nothing"
    );

    // The scope answer `mem_save` gives, on the door that did not give it.
    let refiled = update(json!({
        "id": id,
        "expected_project": "leteo",
        "scope": "team",
    }))
    .expect("an unknown scope is folded, not refused")
    .0;
    assert_eq!(
        server
            .lock_store()
            .unwrap()
            .get_observation(id)
            .unwrap()
            .scope,
        "project",
        "an unknown scope is filed where almost all of them belong"
    );
    let hint = refiled.hint.expect("the caller is told where it went");
    assert!(hint.contains("\"team\""), "{hint}");
    assert!(hint.contains("filed as project"), "{hint}");

    // And an update that asks for what is already stored says so instead of
    // counting a revision nobody performed.
    let noop = update(json!({
        "id": id,
        "expected_project": "leteo",
        "title": "Rotate the tokens quarterly",
        "type": "decision",
    }))
    .expect("asking for what is stored is not an error")
    .0;
    assert_eq!(
        noop.hint.as_deref(),
        Some(crate::mcp::output::UNCHANGED_UPDATE_HINT),
        "the reply says nothing moved"
    );
    let unchanged = server.lock_store().unwrap().get_observation(id).unwrap();
    assert_eq!(unchanged.revision_count, before.revision_count);
    assert_eq!(unchanged.updated_at, before.updated_at);
    assert_eq!(pending_mutations(&server, &sync_id), queued);
}

#[test]
fn mem_delete_refuses_a_memory_filed_under_another_project() {
    let (_temp, server, id, sync_id) = ownership_fixture();
    let before = server.lock_store().unwrap().get_observation(id).unwrap();
    let queued = pending_mutations(&server, &sync_id);

    let Err(error) = server.mem_delete(Parameters(DeleteParams {
        id,
        expected_project: "beta".to_owned(),
        hard_delete: true,
    })) else {
        panic!("a memory of alpha must not be hard-deleted as a memory of beta");
    };
    assert_eq!(error_payload(&error)["error"]["code"], "project_mismatch");

    let after = server.lock_store().unwrap().get_observation(id).unwrap();
    assert_eq!(after.state(), "active", "the memory was deleted anyway");
    assert_eq!(after.revision_count, before.revision_count);
    assert_eq!(
        pending_mutations(&server, &sync_id),
        queued,
        "a refused delete still queued a sync mutation"
    );
}

#[test]
fn mem_pin_refuses_a_memory_filed_under_another_project() {
    let (_temp, server, id, sync_id) = ownership_fixture();
    let queued = pending_mutations(&server, &sync_id);

    let Err(error) = server.mem_pin(Parameters(PinParams {
        id,
        expected_project: "beta".to_owned(),
    })) else {
        panic!("a memory of alpha must not be pinned as a memory of beta");
    };
    assert_eq!(error_payload(&error)["error"]["code"], "project_mismatch");
    assert!(
        !server
            .lock_store()
            .unwrap()
            .get_observation(id)
            .unwrap()
            .pinned,
        "the memory was pinned anyway"
    );
    assert_eq!(pending_mutations(&server, &sync_id), queued);
}

#[test]
fn mem_unpin_refuses_a_memory_filed_under_another_project() {
    let (_temp, server, id, sync_id) = ownership_fixture();
    server
        .lock_store()
        .unwrap()
        .pin_observation(id, None)
        .unwrap();
    let queued = pending_mutations(&server, &sync_id);

    let Err(error) = server.mem_unpin(Parameters(PinParams {
        id,
        expected_project: "beta".to_owned(),
    })) else {
        panic!("a memory of alpha must not be unpinned as a memory of beta");
    };
    assert_eq!(error_payload(&error)["error"]["code"], "project_mismatch");
    assert!(
        server
            .lock_store()
            .unwrap()
            .get_observation(id)
            .unwrap()
            .pinned,
        "the memory was unpinned anyway"
    );
    assert_eq!(pending_mutations(&server, &sync_id), queued);
}

#[test]
fn the_mutating_tools_refuse_a_missing_expected_project() {
    for (tool, error) in [
        (
            "mem_update",
            serde_json::from_value::<UpdateParams>(json!({ "id": 1 })).err(),
        ),
        (
            "mem_delete",
            serde_json::from_value::<DeleteParams>(json!({ "id": 1 })).err(),
        ),
        (
            "mem_pin",
            serde_json::from_value::<PinParams>(json!({ "id": 1 })).err(),
        ),
        (
            "mem_unpin",
            serde_json::from_value::<PinParams>(json!({ "id": 1 })).err(),
        ),
        (
            "mem_consolidate",
            serde_json::from_value::<ConsolidateParams>(json!({
                "source_ids": [1],
                "title": "t",
                "content": "c",
            }))
            .err(),
        ),
    ] {
        let error = error.unwrap_or_else(|| panic!("{tool} parsed without expected_project"));
        assert!(
            error.to_string().contains("expected_project"),
            "{tool} refused without naming the missing field: {error}"
        );
    }
}

#[test]
fn the_mutating_tools_publish_expected_project_as_required() {
    for name in [
        "mem_update",
        "mem_delete",
        "mem_pin",
        "mem_unpin",
        "mem_consolidate",
    ] {
        let tool = LeteoMcpServer::router()
            .list_all()
            .into_iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("{name} is exposed"));
        let required = tool.input_schema["required"]
            .as_array()
            .unwrap_or_else(|| panic!("{name} publishes no required list"));
        assert!(
            required.iter().any(|field| field == "expected_project"),
            "{name} does not require expected_project: {required:?}"
        );
    }
}

#[test]
fn judging_a_pair_replaces_the_verdict_and_refuses_what_the_graph_cannot_read() {
    let (_temp, server) = test_server(McpOptions::default());
    let (first, second) = {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let mut save = |title: &str| {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "bugfix".to_owned(),
                    title: title.to_owned(),
                    content: format!("the body of {title}"),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
        };
        (save("The pool leaked"), save("The pool no longer leaks"))
    };
    let judgment = server
        .mem_compare(Parameters(
            serde_json::from_value(json!({
                "memory_id_a": second.id, "memory_id_b": first.id, "relation": "related",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0
        .sync_id;

    let judge = |value: serde_json::Value| {
        server.mem_judge(Parameters(serde_json::from_value(value).unwrap()))
    };
    let verdict = judge(json!({
        "judgment_id": judgment, "relation": "supersedes", "superseding_id": second.id,
        "reason": "the later one replaces it", "confidence": 0.8,
    }))
    .expect("a verdict on a pair that exists")
    .0;
    assert_eq!(verdict.relation, "supersedes");
    assert_eq!(verdict.status, "judged");
    // The direction the agent asked for, in the ids it holds: the saved memory
    // replaces the one it was a candidate against.
    assert_eq!(verdict.superseding_id, Some(second.id));
    assert_eq!(verdict.superseded_id, Some(first.id));

    let revised = judge(json!({ "judgment_id": judgment, "relation": "related" }))
        .expect("a pair can be judged again")
        .0;
    assert_eq!(revised.relation, "related");
    assert_eq!(
        (revised.superseding_id, revised.superseded_id),
        (None, None),
        "a verdict with no direction names no direction"
    );

    let refused = |value: serde_json::Value| -> String {
        let Err(error) = judge(value) else {
            panic!("this verdict has to be refused");
        };
        error_payload(&error)["error"]["code"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        refused(json!({ "judgment_id": judgment, "relation": "maybe" })),
        "invalid_relation"
    );
    assert_eq!(
        refused(json!({ "judgment_id": judgment, "relation": "related", "confidence": 9.9 })),
        "invalid_params"
    );
    assert_eq!(
        refused(json!({ "judgment_id": "rel-nothing", "relation": "related" })),
        "relation_not_found"
    );

    {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("somewhere-else").unwrap();
        store
            .update_observation(
                first.id,
                None,
                UpdateObservation {
                    project: Some("somewhere-else".to_owned()),
                    ..UpdateObservation::default()
                },
            )
            .unwrap();
    }
    assert_eq!(
        refused(json!({ "judgment_id": judgment, "relation": "related" })),
        "cross_project_relation"
    );
}

/// A `supersedes` verdict answers in the direction it recorded, in the integer
/// ids the agent sent, in a reply worth the call.
///
/// It used to answer with the whole relation record — 430 to 600 bytes that
/// repeated the request, named both memories by sync ids the agent never holds,
/// and could not show which memory a reversed direction had hidden.
#[test]
fn a_supersedes_verdict_answers_the_direction_it_recorded_and_fits_in_a_line() {
    let (_temp, server) = test_server(McpOptions::default());
    let (first, second) = {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let mut save = |title: &str| {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "bugfix".to_owned(),
                    title: title.to_owned(),
                    content: format!("the body of {title}"),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
        };
        (save("The pool leaked"), save("The pool no longer leaks"))
    };
    let judgment = server
        .mem_compare(Parameters(
            serde_json::from_value(json!({
                "memory_id_a": second.id, "memory_id_b": first.id, "relation": "related",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0
        .sync_id;

    // The candidate replaces the memory that was just saved: the opposite side
    // from the other test, so a reply that echoed the row's order unchanged
    // would name the wrong one.
    let verdict = server
        .mem_judge(Parameters(
            serde_json::from_value(json!({
                "judgment_id": judgment, "relation": "supersedes", "superseding_id": first.id,
            }))
            .unwrap(),
        ))
        .expect("a verdict on a pair that exists")
        .0;
    assert_eq!(verdict.relation, "supersedes");
    assert_eq!(verdict.status, "judged");
    assert_eq!(verdict.superseding_id, Some(first.id));
    assert_eq!(verdict.superseded_id, Some(second.id));

    let bytes = serde_json::to_vec(&verdict).unwrap();
    assert!(
        bytes.len() <= 130,
        "the verdict answered {} bytes: {}",
        bytes.len(),
        String::from_utf8_lossy(&bytes)
    );
}

#[test]
fn a_supersedes_verdict_without_superseding_id_says_exactly_what_to_send() {
    let (_temp, server) = test_server(McpOptions::default());
    let (first, second) = {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let mut save = |title: &str| {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "bugfix".to_owned(),
                    title: title.to_owned(),
                    content: format!("the body of {title}"),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
        };
        (save("The pool leaked"), save("The pool no longer leaks"))
    };
    let judgment = server
        .mem_compare(Parameters(
            serde_json::from_value(json!({
                "memory_id_a": first.id, "memory_id_b": second.id, "relation": "related",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0
        .sync_id;

    let Err(error) = server.mem_judge(Parameters(
        serde_json::from_value(json!({ "judgment_id": judgment, "relation": "supersedes" }))
            .unwrap(),
    )) else {
        panic!("a supersedes verdict that names no direction has to be refused");
    };
    let payload = error_payload(&error);
    assert_eq!(payload["error"]["code"], "invalid_params");
    let message = payload["error"]["message"].as_str().unwrap();
    assert!(
        message.contains(&format!("superseding_id={}", first.id))
            && message.contains(&format!("superseding_id={}", second.id)),
        "{message}"
    );

    // Every text that tells an agent how to call the tool names the parameter.
    let tools = LeteoMcpServer::router().list_all();
    let judge = tools.iter().find(|tool| tool.name == "mem_judge").unwrap();
    assert!(
        judge.input_schema["properties"]["superseding_id"]["description"]
            .as_str()
            .is_some_and(|text| text.contains("supersedes")),
        "the parameter is published with its rule"
    );
    assert!(
        judge
            .description
            .as_deref()
            .unwrap()
            .contains("superseding_id")
    );
    assert!(super::SERVER_INSTRUCTIONS.contains("superseding_id"));
}

#[test]
fn reviewing_a_memory_moves_its_date_and_answers_one_shape() {
    let (_temp, server) = test_server(McpOptions::default());
    let saved = {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: "Which store to use".to_owned(),
                content: "sqlite, and this is worth looking at again".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation
    };
    assert!(
        saved.review_after.is_some(),
        "a decision is one of the three that come due"
    );
    let review = |value: serde_json::Value| {
        server.mem_review(Parameters(serde_json::from_value(value).unwrap()))
    };

    let listed = review(json!({ "action": "list" })).unwrap().0;
    assert_eq!(listed.count, listed.observations.len());
    assert_eq!(
        listed.count, 0,
        "nothing is due yet, which is not the same as nothing working"
    );

    {
        let store = server.lock_store().unwrap();
        store
            .connection()
            .execute(
                "UPDATE observations SET review_after = '2020-01-01 00:00:00' WHERE id = ?1",
                [saved.id],
            )
            .unwrap();
    }
    let due = review(json!({ "action": "list" })).unwrap().0;
    assert_eq!(due.count, 1, "a memory past its date is due");
    assert_eq!(due.count, due.observations.len());

    let marked = review(json!({
        "action": "mark_reviewed",
        "observation_id": saved.id,
        "expected_project": "leteo",
    }))
    .unwrap()
    .0;
    assert_eq!(
        marked.count,
        marked.observations.len(),
        "count says how many memories this answer carries, whatever was asked"
    );
    let looked_at = marked
        .observation
        .expect("the memory that was marked comes back");
    assert!(
        looked_at.review_after.as_deref() > Some("2020-01-01 00:00:00"),
        "the clock restarts from the day somebody looked: {:?}",
        looked_at.review_after
    );
    assert_eq!(
        review(json!({ "action": "list" })).unwrap().0.count,
        0,
        "and it stops being due"
    );

    let refused = |value: serde_json::Value| -> String {
        let Err(error) = review(value) else {
            panic!("this call has to be refused");
        };
        error_payload(&error)["error"]["code"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        refused(json!({
            "action": "mark_reviewed",
            "observation_id": 9999,
            "expected_project": "leteo",
        })),
        "observation_not_found"
    );
    assert_eq!(refused(json!({ "action": "sharpen" })), "invalid_params");
    assert_eq!(
        refused(json!({ "action": "mark_reviewed", "expected_project": "leteo" })),
        "invalid_params",
        "marking needs to say which memory"
    );
}

#[test]
fn a_save_that_met_another_writer_says_to_ask_again() {
    let (_temp, server) = test_server(McpOptions::default());
    let database = {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store.database_path().to_path_buf()
    };
    let holder = rusqlite::Connection::open(&database).unwrap();
    holder
        .busy_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    holder
        .execute_batch("BEGIN IMMEDIATE; UPDATE sessions SET directory = 'held';")
        .unwrap();

    let save = |title: &str| {
        server.mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "s1", "title": title, "content": "the body of it",
            }))
            .unwrap(),
        ))
    };
    let Err(error) = save("While somebody else was writing") else {
        panic!("a write cannot land while another process holds the lock");
    };
    let payload = error_payload(&error);
    assert_eq!(payload["error"]["code"], "store_busy");
    let message = payload["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("Try the same call again"),
        "a refusal with a remedy has to say the remedy: {message}"
    );
    assert!(
        !message.contains("  "),
        "the source's own indentation is not part of the sentence: {message:?}"
    );

    holder.execute_batch("ROLLBACK").unwrap();
    assert!(
        save("While somebody else was writing").is_ok(),
        "the remedy the message names has to be the remedy"
    );
}

#[test]
fn the_skill_says_what_to_do_with_a_busy_store() {
    for bundle in [
        "plugin/claude-code/skills/memory/SKILL.md",
        "plugin/codex/skills/memory/SKILL.md",
    ] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(bundle);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert!(
            text.contains("store_busy"),
            "{bundle} never names the code an agent is meant to retry"
        );
        assert!(
            text.contains("Make the same call again"),
            "{bundle} names the code without saying what to do about it"
        );
    }
}

#[test]
fn no_sentence_an_agent_reads_carries_the_source_it_was_written_in() {
    let settings = crate::settings::Settings::default();
    let sentences: Vec<(&str, String)> = vec![
        ("server instructions", SERVER_INSTRUCTIONS.to_owned()),
        (
            "no match hint",
            crate::mcp::output::NO_MATCH_HINT.to_owned(),
        ),
        (
            "partial match hint",
            crate::mcp::output::PARTIAL_MATCH_HINT.to_owned(),
        ),
        (
            "semantic match hint",
            crate::mcp::output::SEMANTIC_MATCH_HINT.to_owned(),
        ),
        (
            "nothing extracted hint",
            crate::mcp::output::NOTHING_EXTRACTED_HINT.to_owned(),
        ),
        ("due hint", crate::mcp::output::DUE_HINT.to_owned()),
        (
            "unnamed summary hint",
            crate::mcp::output::UNNAMED_SUMMARY_HINT.to_owned(),
        ),
        (
            "memory directive",
            crate::setup::MEMORY_DIRECTIVE.to_owned(),
        ),
        ("language directive", settings.language_directive()),
    ];
    let mut offenders = Vec::new();
    for (name, sentence) in sentences {
        for line in sentence.lines() {
            if line.trim_start().contains("   ") {
                offenders.push(format!("{name}: {line:?}"));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these sentences carry their own source code:\n{}",
        offenders.join("\n")
    );
}

#[test]
fn a_summary_with_no_headline_is_reported_rather_than_quietly_unnamed() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
    }
    let summarise = |content: &str| {
        server
            .mem_session_summary(Parameters(
                serde_json::from_value(json!({ "session_id": "s1", "content": content })).unwrap(),
            ))
            .unwrap()
            .0
    };

    let nameless = summarise("## Objetivo\n2026-08-05");
    assert_eq!(
        nameless.observation.title, "Session summary: leteo",
        "there was nothing in it to take a name from"
    );
    let hint = nameless
        .hint
        .expect("a memory nobody can find has to say so");
    assert!(hint.contains("mem_update"), "{hint}");
    assert!(
        !hint.contains("   "),
        "and the sentence is a sentence: {hint:?}"
    );

    // A line that is neither a heading nor a date, and was still refused. The
    // hint used to name only the two rules this line passes, so a caller had to
    // guess the third; the issue that filed it reports exactly this line.
    let short = summarise("## Objective\nRotate tokens work.");
    assert_eq!(short.observation.title, "Session summary: leteo");
    let hint = short.hint.expect("a short line still leaves no headline");
    assert!(
        hint.contains("four words"),
        "the hint names the rule that rejected the line: {hint}"
    );
    assert!(hint.contains("not a heading"), "{hint}");
    assert!(hint.contains("date"), "{hint}");

    let named = summarise("## Goal\nTeach the opening block to fold summaries onto sessions\n");
    assert_eq!(
        named.observation.title,
        "Teach the opening block to fold summaries onto sessions"
    );
    assert!(named.hint.is_none(), "{:?}", named.hint);
}

#[test]
fn a_suggested_topic_key_is_the_key_a_search_looks_for() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
    }
    let title = "Una decisión sobre almacenamiento";
    let suggested = server
        .mem_suggest_topic_key(Parameters(
            serde_json::from_value(json!({ "title": title, "type": "decision" })).unwrap(),
        ))
        .unwrap()
        .0
        .topic_key;
    assert!(
        !suggested.contains("decisi-n"),
        "an accent keeps its letter: {suggested}"
    );

    server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "s1", "title": title, "type": "decision",
                "content": "we chose sqlite and this is the note about it",
                "topic_key": suggested,
            }))
            .unwrap(),
        ))
        .unwrap();
    let found = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": suggested })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(
        found.count, 1,
        "the key the tool gave has to be the key the search normalises to"
    );
    assert_eq!(found.results[0].observation.title, title);
}

/// A key suggested for one script cannot revise a memory written in another.
///
/// Every non-Latin title was suggested `decision/general` because the key
/// alphabet was ASCII, so saving the second under the key the tool gave revised
/// the first: the tool that exists to make upserts safe was the one losing the
/// memory. Distinct keys are only half of it — the save has to keep the key the
/// tool returned, which is why both are asserted here.
#[test]
fn a_topic_key_suggested_in_one_script_does_not_revise_another() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
    }

    let mut saved = Vec::new();
    for (title, body) in [
        ("数据库迁移", "the store moved to a new schema"),
        ("ترحيل قاعدة البيانات", "the same work described in Arabic"),
        ("🚀🔥", "an emoji-only title"),
    ] {
        let key = server
            .mem_suggest_topic_key(Parameters(
                serde_json::from_value(json!({ "title": title, "type": "decision" })).unwrap(),
            ))
            .unwrap()
            .0
            .topic_key;
        let saved_now = server
            .mem_save(Parameters(
                serde_json::from_value(json!({
                    "session_id": "s1", "title": title, "type": "decision",
                    "content": body, "topic_key": key,
                }))
                .unwrap(),
            ))
            .unwrap()
            .0;
        assert_eq!(saved_now.status, "inserted", "{title}: {saved_now:?}");
        saved.push(saved_now.observation.id);
    }

    let distinct: std::collections::BTreeSet<_> = saved.iter().collect();
    assert_eq!(distinct.len(), saved.len(), "each title is its own memory");
}

/// The description names how many rows carry a body, and the constant is the
/// number it names. A literal in a `#[tool]` attribute cannot read the
/// constant, so this test is the one place the two are held together.
#[test]
fn the_search_description_publishes_the_row_count_the_reply_previews() {
    let tool = LeteoMcpServer::router()
        .list_all()
        .into_iter()
        .find(|tool| tool.name == "mem_search")
        .expect("mem_search is published");
    let description = tool.description.expect("mem_search has a description");
    assert!(
        description.contains(&format!("first {SEARCH_PREVIEW_ROWS} rows")),
        "the description has to say how many rows carry a body, and it says {description:?}"
    );
}

#[test]
fn the_descriptions_publish_the_preview_length_the_code_cuts_at() {
    let published = format!("{PREVIEW_BYTES}-byte preview");
    let mut saying = 0;
    for tool in LeteoMcpServer::router().list_all() {
        let Some(description) = tool.description.as_ref() else {
            continue;
        };
        assert!(
            !description.contains("character preview"),
            "{} promises a unit the cut does not use; the preview is cut in bytes and it says {description:?}",
            tool.name
        );
        if !description.contains("preview marked") {
            continue;
        }
        assert!(
            description.contains(&published),
            "{} promises a preview of a length the code does not cut at; it says {description:?}",
            tool.name
        );
        saying += 1;
    }
    for expected in ["mem_search", "mem_context", "mem_timeline", "mem_review"] {
        assert!(
            LeteoMcpServer::router().list_all().iter().any(|tool| {
                tool.name == expected
                    && tool
                        .description
                        .as_ref()
                        .is_some_and(|text| text.contains(&published))
            }),
            "{expected} returns previews and does not say so"
        );
    }
    assert_eq!(
        saying, 4,
        "a tool started or stopped previewing and the list above did not move"
    );
}

#[test]
fn a_type_outside_the_vocabulary_is_filed_where_a_filter_can_reach_it() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("unfiled", "leteo", "C:/workspace")
            .unwrap();
    }

    let folded = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "unfiled",
                "title": "Delay-loading seven DLLs",
                "content": "the loader resolves them on first call",
                "type": "optimization",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(
        folded.observation.kind, "discovery",
        "a word no filter can name folds onto one it can"
    );
    assert_eq!(
        folded.hint, None,
        "and there is nothing to warn about: the memory is reachable"
    );

    for (kind, stored) in [
        ("discovery", "discovery"),
        ("bug", "bugfix"),
        ("implementation", "discovery"),
    ] {
        let filed = server
            .mem_save(Parameters(
                serde_json::from_value(json!({
                    "session_id": "unfiled",
                    "title": format!("A memory typed {kind}"),
                    "content": "with a body of its own",
                    "type": kind,
                }))
                .unwrap(),
            ))
            .unwrap()
            .0;
        assert_eq!(filed.observation.kind, stored);
        assert_eq!(filed.hint, None, "{kind} is reachable by filter");
    }

    let summary = server
        .mem_session_summary(Parameters(
            serde_json::from_value(json!({
                "session_id": "unfiled",
                "content": "What the session was for\n\nand what it did",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(summary.observation.kind, "session_summary");
    assert_eq!(summary.hint, None);
}

#[test]
fn the_opening_context_dates_a_session_by_its_activity_and_quotes_a_prompt_plainly() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("old", "leteo", "C:/workspace")
            .unwrap();
        store
            .connection()
            .execute(
                "UPDATE sessions SET started_at = '2026-07-28 12:51:33' WHERE id = 'old'",
                [],
            )
            .unwrap();
        store
            .add_observation(crate::AddObservation {
                session_id: "old".to_owned(),
                kind: "discovery".to_owned(),
                title: "A memory saved much later".to_owned(),
                content: "and it is what dates the session".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
        store
            .add_prompt(crate::AddPrompt {
                session_id: "old".to_owned(),
                content: "why does the widened stage cost so much".to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
        store
            .end_session("old", Some("Why the widened stage costs so much"))
            .unwrap();
    }

    let context = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
        ))
        .unwrap()
        .0;

    let session = context.sessions.first().expect("the session is listed");
    assert_ne!(
        session.last_activity, "2026-07-28 12:51:33",
        "a session that saved a memory today is not a session from July"
    );

    let listed = serde_json::to_value(context.prompts.first().expect("the prompt is listed"))
        .expect("a prompt serialises");
    let fields: Vec<&str> = listed
        .as_object()
        .expect("a prompt is an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        fields,
        vec!["content", "created_at"],
        "no tool takes a prompt's id, sync_id, session_id or project"
    );
}

#[test]
fn the_warning_against_a_memory_is_in_the_same_place_everywhere() {
    let (_temp, server) = test_server(McpOptions::default());
    let (older, newer) = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        let memory = |title: &str, content: &str| AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: title.to_owned(),
            content: content.to_owned(),
            tool_name: None,
            project: Some("leteo".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        };
        let older = store
            .add_observation(memory("Tabs everywhere", "the indentation decision"))
            .unwrap()
            .observation;
        let newer = store
            .add_observation(memory(
                "Spaces everywhere",
                "the indentation decision again",
            ))
            .unwrap()
            .observation;
        let relation = store
            .save_relation(crate::memory::model::SaveRelationParams {
                sync_id: crate::memory::normalize::sync_id("rel"),
                source_id: newer.sync_id.clone(),
                target_id: older.sync_id.clone(),
            })
            .unwrap();
        store
            .judge_relation(crate::memory::model::JudgeRelationParams {
                judgment_id: relation.sync_id,
                relation: crate::store::RELATION_SUPERSEDES.to_owned(),
                marked_by_actor: "agent".to_owned(),
                marked_by_kind: "agent".to_owned(),
                superseding_id: Some(newer.id),
                ..Default::default()
            })
            .unwrap();
        (older, newer)
    };
    let _ = newer;

    let searched = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "Tabs everywhere", "project": "leteo" }))
                .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        searched
            .results
            .iter()
            .all(|result| result.observation.id != older.id),
        "mem_search hands back no superseded memory to warn about: {:?}",
        searched.results
    );

    let read = server
        .mem_get_observation(Parameters(
            serde_json::from_value(json!({ "id": older.id })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(read.observation.caveats.len(), 1, "mem_get_observation");

    let updated = server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "id": older.id,
                "expected_project": "leteo",
                "content": "revised body",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(updated.observation.caveats.len(), 1, "mem_update");

    {
        let store = server.lock_store().unwrap();
        store
            .connection()
            .execute(
                "UPDATE observations SET review_after = datetime('now', '-1 day') WHERE id = ?1",
                rusqlite::params![older.id],
            )
            .unwrap();
    }
    let queued = server
        .mem_review(Parameters(
            serde_json::from_value(json!({ "action": "list", "limit": 20 })).unwrap(),
        ))
        .unwrap()
        .0;
    let due = queued
        .observations
        .iter()
        .find(|observation| observation.id == older.id)
        .expect("the overturned decision is due for rereading");
    assert_eq!(due.caveats.len(), 1, "mem_review");

    let timeline = server
        .mem_timeline(Parameters(
            serde_json::from_value(json!({ "observation_id": older.id })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(timeline.focus.caveats.len(), 1, "mem_timeline");

    for (tool, rendered) in [
        ("mem_get_observation", serde_json::to_value(&read).unwrap()),
        ("mem_update", serde_json::to_value(&updated).unwrap()),
    ] {
        assert!(
            rendered["observation"].get("caveats").is_some(),
            "{tool} must carry the caveat on the memory: {rendered}"
        );
        assert!(
            rendered.get("caveats").is_none(),
            "{tool} must not carry it beside the memory too: {rendered}"
        );
    }
}

#[test]
fn a_prompt_or_a_summary_listed_as_context_is_previewed_like_the_rest() {
    let (_temp, server) = test_server(McpOptions::default());
    let pasted = format!(
        "why does this fail {}",
        "and a long tail of pasted log ".repeat(200)
    );
    assert!(pasted.len() > PREVIEW_BYTES * 4);
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        store
            .add_prompt(crate::AddPrompt {
                session_id: "s1".to_owned(),
                content: pasted.clone(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
        store
            .add_observation(crate::AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: "Something to make the context non-empty".to_owned(),
                content: "a body".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }

    let context = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
        ))
        .unwrap()
        .0;

    let listed = context.prompts.first().expect("the prompt is listed");
    assert!(
        listed.content.len() <= PREVIEW_BYTES,
        "a pasted prompt must not be quoted whole: {} bytes",
        listed.content.len()
    );
    assert!(
        listed.content.starts_with("why does this fail"),
        "and it is still the question that was asked: {}",
        listed.content
    );
    assert!(
        listed.content.contains("truncated"),
        "and it says it was cut: {}",
        listed.content
    );

    {
        let mut store = server.lock_store().unwrap();
        store
            .add_prompt(crate::AddPrompt {
                session_id: "s1".to_owned(),
                content: "a short question".to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
    }
    let context = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        context
            .prompts
            .iter()
            .any(|prompt| prompt.content == "a short question"),
        "{:?}",
        context
            .prompts
            .iter()
            .map(|p| &p.content)
            .collect::<Vec<_>>()
    );

    {
        let mut store = server.lock_store().unwrap();
        store.end_session("s1", Some(&pasted)).unwrap();
    }
    let context = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
        ))
        .unwrap()
        .0;
    let session = context
        .sessions
        .iter()
        .find(|session| session.id == "s1")
        .expect("the session is listed");
    let summary = session.summary.as_deref().expect("it kept a summary");
    assert!(
        summary.len() <= PREVIEW_BYTES,
        "a pasted summary must not be quoted whole: {} bytes",
        summary.len()
    );
    assert!(
        summary.contains("truncated"),
        "and it says it was cut: {summary}"
    );
}

#[test]
fn the_project_list_is_bounded_and_says_what_it_left_out() {
    let temp = tempfile::tempdir().unwrap();
    let mut config = crate::store::StoreConfig::new(temp.path().join("mcp.db"));
    config.max_context_results = 3;
    let mut store = Store::open(config).unwrap();
    for index in 0..5 {
        let project = format!("project-{index}");
        store
            .create_session(&format!("s{index}"), &project, "C:/repo")
            .unwrap();
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: format!("s{index}"),
                kind: "decision".to_owned(),
                title: "Una memoria".to_owned(),
                content: "el cuerpo".to_owned(),
                tool_name: None,
                project: Some(project),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());
    let Json(stats) = server.mem_stats(Parameters(NoParams {})).unwrap();
    assert_eq!(stats.projects.len(), 3, "the ceiling is applied: {stats:?}");
    assert_eq!(
        stats.projects_omitted, 2,
        "and what it cut is counted, so a bounded list is not read as the whole store: {stats:?}"
    );
    assert_eq!(
        stats.total_observations, 5,
        "the totals still count the whole store: {stats:?}"
    );
    assert!(
        stats
            .projects
            .iter()
            .all(|project| project.observation_count == 1 && project.session_count == 1),
        "each listed project carries its own counts: {stats:?}"
    );
}

#[test]
fn the_seven_tools_that_had_no_test_of_their_own_answer_what_they_promise() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let saved = |store: &mut Store, title: &str| {
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: title.to_owned(),
                content: format!("el cuerpo de {title}"),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation
            .id
    };
    let first = saved(&mut store, "Una decision");
    let second = saved(&mut store, "Otra decision");
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("leteo".to_owned()),
            ..McpOptions::default()
        },
    );

    let owned = || "leteo".to_owned();
    let Json(pinned) = server
        .mem_pin(Parameters(PinParams {
            id: first,
            expected_project: owned(),
        }))
        .unwrap();
    assert!(pinned.pinned, "{pinned:?}");
    server
        .mem_pin(Parameters(PinParams {
            id: first,
            expected_project: owned(),
        }))
        .unwrap();
    let Json(unpinned) = server
        .mem_unpin(Parameters(PinParams {
            id: first,
            expected_project: owned(),
        }))
        .unwrap();
    assert!(!unpinned.pinned, "{unpinned:?}");
    assert!(
        server
            .mem_pin(Parameters(PinParams {
                id: 9_999,
                expected_project: owned(),
            }))
            .is_err(),
        "pinning a memory that does not exist has to fail"
    );

    let Json(stats) = server.mem_stats(Parameters(NoParams {})).unwrap();
    assert_eq!(stats.total_observations, 2, "{stats:?}");
    assert_eq!(stats.total_sessions, 1, "{stats:?}");
    assert_eq!(stats.projects.len(), 1, "{stats:?}");
    assert_eq!(stats.projects[0].name, "leteo", "{stats:?}");
    assert_eq!(stats.projects[0].observation_count, 2, "{stats:?}");
    assert_eq!(stats.projects[0].session_count, 1, "{stats:?}");
    assert_eq!(stats.projects_omitted, 0, "{stats:?}");

    let Json(report) = server
        .mem_doctor(Parameters(DoctorParams {
            project: None,
            check: None,
        }))
        .unwrap();
    assert!(report.healthy, "{report:?}");
    assert_eq!(
        report.checks.len(),
        crate::memory::model::DoctorCheck::CODES.len()
            - crate::memory::model::DoctorCheck::OPT_IN.len()
    );
    assert!(
        server
            .mem_doctor(Parameters(DoctorParams {
                project: None,
                check: Some("no_es_una_comprobacion".to_owned()),
            }))
            .is_err()
    );

    let Json(ended) = server
        .mem_session_end(Parameters(SessionEndParams {
            id: "s1".to_owned(),
            summary: Some("Cerrada. <private>secreto</private> Fin.".to_owned()),
            expected_project: None,
        }))
        .unwrap();
    let summary = server
        .lock_store()
        .unwrap()
        .get_session("s1")
        .unwrap()
        .summary
        .unwrap_or_default();
    assert!(!summary.contains("secreto"), "{summary:?}");
    assert!(ended.ended_at.is_some(), "{ended:?}");

    assert!(
        server
            .mem_merge_projects(Parameters(MergeProjectsParams {
                from: "  ,  ".to_owned(),
                to: "leteo".to_owned(),
            }))
            .is_err(),
        "a list of nothing is a caller's mistake, not a merge of nothing"
    );

    let Json(soft) = server
        .mem_delete(Parameters(DeleteParams {
            id: second,
            expected_project: owned(),
            hard_delete: false,
        }))
        .unwrap();
    assert_eq!(soft.status, "soft_deleted");
    let Json(found) = server
        .mem_get_observation(Parameters(GetObservationParams {
            id: second,
            include_history: false,
        }))
        .unwrap();
    assert_eq!(
        found.observation.state, "deleted",
        "{:?}",
        found.observation
    );
    assert!(
        server
            .mem_delete(Parameters(DeleteParams {
                id: second,
                expected_project: owned(),
                hard_delete: false,
            }))
            .is_err()
    );
    let Json(hard) = server
        .mem_delete(Parameters(DeleteParams {
            id: second,
            expected_project: owned(),
            hard_delete: true,
        }))
        .unwrap();
    assert_eq!(hard.status, "deleted");
}

#[test]
fn an_empty_search_says_whether_the_words_or_the_directory_emptied_it() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store
        .create_session("s1", "otro-proyecto", "C:/otro")
        .unwrap();
    store
        .add_observation(crate::memory::model::AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: "Elegimos zurriagazo".to_owned(),
            content: "por lo del zurriagazo".to_owned(),
            tool_name: None,
            project: Some("otro-proyecto".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap();

    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("leteo".to_owned()),
            ..McpOptions::default()
        },
    );
    let ask = |query: &str| {
        let Json(output) = server
            .mem_search(Parameters(SearchParams {
                query: query.to_owned(),
                kind: None,
                project: None,
                all_projects: false,
                scope: None,
                limit: None,
                match_mode: MatchMode::default(),
            }))
            .unwrap();
        (output.count, output.hint.unwrap_or_default())
    };

    let (count, hint) = ask("zurriagazo");
    assert_eq!(count, 0, "the memory is in another project");
    assert!(
        hint.contains("elsewhere") && hint.contains("all_projects"),
        "the directory is what emptied this, and the hint has to say so: {hint:?}"
    );
    assert!(
        hint.contains("leteo"),
        "and name the project it looked in: {hint:?}"
    );

    let (count, hint) = ask("garrapinada");
    assert_eq!(count, 0);
    assert!(
        !hint.contains("elsewhere"),
        "a question that comes back empty either way is not a directory problem: {hint:?}"
    );
    assert!(hint.contains("Full-text search"), "{hint:?}");
}

/// `mem_search` reaches the semantic stage through the setting, labels what it
/// finds, and the retry that counts "elsewhere" runs the stage as well — so the
/// number it reports is the number `all_projects` would return, which is the
/// promise the sentence makes.
#[test]
fn mem_search_labels_what_was_found_by_meaning_and_the_setting_turns_it_off() {
    let Some(model) = crate::semantic::tests::repository_model() else {
        eprintln!("skipped: this tree has no assets/model");
        return;
    };
    let temp = tempfile::tempdir().unwrap();
    let mut config = crate::store::StoreConfig::new(temp.path().join("mcp.db"));
    config.model_dir = Some(model);
    let mut store = Store::open(config).unwrap();
    store
        .create_session("s1", "otro-proyecto", "C:/otro")
        .unwrap();
    store
        .add_observation(crate::memory::model::AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: "Rotate JWT signing keys every 30 days with kid header".to_owned(),
            content: "Signing keys live in KMS and tokens carry a kid header.".to_owned(),
            tool_name: None,
            project: Some("otro-proyecto".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap();
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("leteo".to_owned()),
            ..McpOptions::default()
        },
    );
    let ask = |all_projects: bool| {
        let Json(output) = server
            .mem_search(Parameters(SearchParams {
                query: "rotación de las claves de firma".to_owned(),
                kind: None,
                project: None,
                all_projects,
                scope: None,
                limit: None,
                match_mode: MatchMode::default(),
            }))
            .unwrap();
        output
    };

    let everywhere = ask(true);
    assert_eq!(everywhere.count, 1);
    assert!(everywhere.results[0].semantic, "{:?}", everywhere.results);
    assert_eq!(
        everywhere.hint.as_deref(),
        Some(crate::mcp::output::SEMANTIC_MATCH_HINT)
    );

    let here = ask(false);
    assert_eq!(here.count, 0, "the memory is in another project");
    let hint = here.hint.clone().unwrap_or_default();
    assert_eq!(
        hint,
        crate::mcp::output::NO_MATCH_HINT,
        "the words matched nothing: the row `all_projects` finds is one the stage guessed, \
         and the elsewhere count is the strict pass only, so it counts no other project"
    );

    let database = server.lock_store().unwrap().database_path().to_owned();
    std::fs::write(
        database.parent().unwrap().join("settings.json"),
        r#"{"semantic_search": false}"#,
    )
    .unwrap();
    let off = ask(true);
    assert_eq!(off.count, 0, "the setting is read on every search");
    assert!(
        off.hint.unwrap_or_default().contains("Full-text search"),
        "and an empty answer is the lexical one"
    );
}

/// On a `nearest` page the words found some rows and the stage added others, and
/// the one sentence on the page has to be true of both: it must not say the rows
/// the words found were found by meaning.
#[test]
fn a_mixed_page_is_not_told_that_every_row_was_found_by_meaning() {
    let (_temp, server) = test_server(McpOptions::default());
    let store = server.lock_store().unwrap();
    let observation = |id: i64, partial: bool, semantic: bool| crate::memory::model::SearchResult {
        observation: crate::memory::model::Observation {
            id,
            sync_id: format!("obs-{id}"),
            session_id: "s".to_owned(),
            kind: "discovery".to_owned(),
            title: format!("t{id}"),
            content: "c".to_owned(),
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
            created_at: "2026-01-01 00:00:00".to_owned(),
            updated_at: "2026-01-01 00:00:00".to_owned(),
            deleted_at: None,
        },
        rank: -0.01,
        partial,
        semantic,
    };
    drop(store);
    let output = crate::mcp::output::SearchOutput::new(
        vec![observation(1, true, false), observation(2, false, true)],
        ProjectEnvelope::default(),
        "",
        crate::mcp::output::SearchEnd::Complete,
        &Default::default(),
        None,
        Vec::new(),
    );
    let hint = output.hint.expect("a page the stage touched says so");
    assert!(
        !hint.contains("these were found by meaning"),
        "that is false of the row the words found: {hint}"
    );
    assert!(
        hint.contains("marked semantic") && hint.contains("any other matched only some"),
        "{hint}"
    );
}

#[test]
fn an_empty_context_says_whether_the_store_or_the_directory_is_empty() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store
        .create_session("s1", "otro-proyecto", "C:/otro")
        .unwrap();
    store
        .add_observation(crate::memory::model::AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: "Vive en otro proyecto".to_owned(),
            content: "y este directorio no es ese".to_owned(),
            tool_name: None,
            project: Some("otro-proyecto".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap();
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("leteo".to_owned()),
            ..McpOptions::default()
        },
    );
    let context = |project: Option<&str>, all_projects: bool| {
        let Json(output) = server
            .mem_context(Parameters(ContextParams {
                project: project.map(str::to_owned),
                all_projects,
                scope: None,
                limit: None,
                session_limit: 5,
                prompt_limit: 5,
                byte_limit: None,
            }))
            .unwrap();
        output
    };

    let empty = context(None, false);
    assert_eq!(empty.count, 0, "leteo holds nothing in this store");
    let hint = empty.hint.clone().unwrap_or_default();
    assert!(
        hint.contains("elsewhere") && hint.contains("leteo"),
        "an empty context has to say which of its two reasons it is: {hint:?}"
    );

    assert!(context(Some("leteo"), false).hint.is_none());
    assert!(context(None, true).hint.is_none());

    let answered = context(Some("otro-proyecto"), false);
    assert_eq!(answered.count, 1);
    assert!(answered.hint.is_none(), "{:?}", answered.hint);
}

#[test]
fn a_page_that_ended_because_the_caller_asked_for_that_many_says_so() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for index in 0..6 {
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: format!("Zurriagazo numero {index}"),
                content: format!("el cuerpo del zurriagazo {index}"),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("leteo".to_owned()),
            ..McpOptions::default()
        },
    );
    let ask = |limit: Option<usize>| {
        let Json(output) = server
            .mem_search(Parameters(SearchParams {
                query: "zurriagazo".to_owned(),
                kind: None,
                project: None,
                all_projects: false,
                scope: None,
                limit,
                match_mode: MatchMode::default(),
            }))
            .unwrap();
        (output.count, output.hint.unwrap_or_default())
    };

    let (count, hint) = ask(Some(4));
    assert_eq!(count, 4);
    assert!(
        hint.contains("More matched than were returned"),
        "a page cut by the caller's own limit has to say so: {hint:?}"
    );

    let (count, hint) = ask(Some(6));
    assert_eq!(count, 6);
    assert!(hint.is_empty(), "{hint:?}");

    let (count, hint) = ask(Some(20));
    assert_eq!(count, 6);
    assert!(hint.is_empty(), "{hint:?}");
}

#[test]
fn every_field_called_count_says_which_question_it_answers() {
    let mut offenders = Vec::new();
    let mut examined = 0;
    for tool in LeteoMcpServer::with_options(
        Arc::new(Mutex::new(
            Store::open(crate::store::StoreConfig::new(
                tempfile::tempdir().unwrap().path().join("mcp.db"),
            ))
            .unwrap(),
        )),
        McpOptions::default(),
    )
    .router
    .list_all()
    {
        let Some(schema) = tool.output_schema.clone() else {
            continue;
        };
        let schema = serde_json::Value::Object((*schema).clone());
        let Some(properties) = schema.get("properties").and_then(|value| value.as_object()) else {
            continue;
        };
        for (name, property) in properties {
            if name != "count" {
                continue;
            }
            examined += 1;
            let described = property
                .get("description")
                .and_then(|value| value.as_str())
                .is_some_and(|value| !value.trim().is_empty());
            if !described {
                offenders.push(tool.name.to_string());
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these tools answer with a bare `count` and never say what it counts: {offenders:?}"
    );
    assert!(
        examined >= 3,
        "only {examined} `count` fields were examined, so this guard is checking nothing"
    );
}

#[test]
fn no_tool_answers_with_the_whole_of_what_it_was_given() {
    const HUGE: usize = 20_000;
    const ROOM: usize = 8_000;

    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let long = "una frase larga que se repite ".repeat(HUGE / 30);
    let saved = store
        .add_observation(crate::memory::model::AddObservation {
            session_id: "s1".to_owned(),
            kind: "decision".to_owned(),
            title: "Zurriagazo".to_owned(),
            content: long.clone(),
            tool_name: None,
            project: Some("leteo".to_owned()),
            scope: "project".to_owned(),
            topic_key: None,
            prompt_sync_id: None,
        })
        .unwrap()
        .observation
        .id;
    store
        .add_prompt(crate::memory::model::AddPrompt {
            session_id: "s1".to_owned(),
            content: long.clone(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("leteo".to_owned()),
            ..McpOptions::default()
        },
    );

    let mut sizes: Vec<(&str, usize)> = Vec::new();
    let mut note = |name: &'static str, value: serde_json::Value| {
        // The reply as the server sends it, which is the answer twice: the JSON
        // in `structuredContent` and the same JSON again in the text block, so
        // a client that reads only text still gets it. Weighed here rather than
        // in a copy of the reply written for this test, so a surface that
        // starts echoing what it was given fails on the shape production uses.
        let entero = rmcp::model::CallToolResult::structured(value);
        sizes.push((
            name,
            serde_json::to_string(&entero).unwrap_or_default().len(),
        ));
    };

    note(
        "mem_save",
        serde_json::to_value(
            server
                .mem_save(Parameters(
                    serde_json::from_value(json!({
                        "title": "otra", "content": long, "type": "decision",
                    }))
                    .unwrap(),
                ))
                .unwrap()
                .0,
        )
        .unwrap(),
    );
    note(
        "mem_update",
        serde_json::to_value(
            server
                .mem_update(Parameters(
                    serde_json::from_value(json!({
                        "id": saved,
                        "expected_project": "leteo",
                        "title": "nuevo",
                    }))
                    .unwrap(),
                ))
                .unwrap()
                .0,
        )
        .unwrap(),
    );
    note(
        "mem_save_prompt",
        serde_json::to_value(
            server
                .mem_save_prompt(Parameters(
                    serde_json::from_value(json!({ "session_id": "s1", "content": long })).unwrap(),
                ))
                .unwrap()
                .0,
        )
        .unwrap(),
    );
    note(
        "mem_session_end",
        serde_json::to_value(
            server
                .mem_session_end(Parameters(
                    serde_json::from_value(json!({ "id": "s1", "summary": long })).unwrap(),
                ))
                .unwrap()
                .0,
        )
        .unwrap(),
    );
    note(
        "mem_search",
        serde_json::to_value(
            server
                .mem_search(Parameters(
                    serde_json::from_value(json!({ "query": "zurriagazo" })).unwrap(),
                ))
                .unwrap()
                .0,
        )
        .unwrap(),
    );
    note(
        "mem_context",
        serde_json::to_value(
            server
                .mem_context(Parameters(serde_json::from_value(json!({})).unwrap()))
                .unwrap()
                .0,
        )
        .unwrap(),
    );
    note(
        "mem_timeline",
        serde_json::to_value(
            server
                .mem_timeline(Parameters(
                    serde_json::from_value(json!({ "observation_id": saved })).unwrap(),
                ))
                .unwrap()
                .0,
        )
        .unwrap(),
    );

    let offenders: Vec<&(&str, usize)> = sizes.iter().filter(|(_, size)| *size > ROOM).collect();
    assert!(
        offenders.is_empty(),
        "these answered with what they were given rather than a preview of it: {offenders:?}"
    );

    let whole = server
        .mem_get_observation(Parameters(
            serde_json::from_value(json!({ "id": saved })).unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        whole.observation.content.len() > ROOM,
        "mem_get_observation is the one tool that hands a body over whole"
    );
}

#[test]
fn no_write_door_lets_a_private_marker_reach_the_database() {
    const SECRET: &str = "zurriagazoindiscreto";
    let hidden = |field: &str| format!("{field} <private>{SECRET}</private> visible");

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("mcp.db");
    let mut store = Store::open(crate::store::StoreConfig::new(path.clone())).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("leteo".to_owned()),
            ..McpOptions::default()
        },
    );

    let first = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "s1",
                "title": hidden("uno"),
                "content": hidden("cuerpo uno"),
                "type": "decision",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let second = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "s1",
                "title": hidden("dos"),
                "content": hidden("cuerpo dos"),
                "type": "decision",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let third = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "s1",
                "title": hidden("tres"),
                "content": hidden("cuerpo tres"),
                "type": "decision",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "id": first.observation.id,
                "expected_project": "leteo",
                "title": hidden("revisado"),
                "content": hidden("cuerpo revisado"),
            }))
            .unwrap(),
        ))
        .unwrap();
    server
        .mem_save_prompt(Parameters(
            serde_json::from_value(json!({ "session_id": "s1", "content": hidden("pregunta") }))
                .unwrap(),
        ))
        .unwrap();
    server
        .mem_session_summary(Parameters(
            serde_json::from_value(json!({ "session_id": "s1", "content": hidden("resumen") }))
                .unwrap(),
        ))
        .unwrap();
    server
        .mem_capture_passive(Parameters(
            serde_json::from_value(json!({
                "session_id": "s1",
                "content": hidden("captura"),
                "source": "prueba",
            }))
            .unwrap(),
        ))
        .unwrap();
    let compared = server
        .mem_compare(Parameters(
            serde_json::from_value(json!({
                "memory_id_a": first.observation.id,
                "memory_id_b": third.observation.id,
                "relation": "related",
                "reasoning": hidden("porque"),
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let other = server
        .mem_compare(Parameters(
            serde_json::from_value(json!({
                "memory_id_a": first.observation.id,
                "memory_id_b": second.observation.id,
                "relation": "related",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    server
        .mem_judge(Parameters(
            serde_json::from_value(json!({
                "judgment_id": other.sync_id,
                "relation": "related",
                "reason": hidden("razon juzgada"),
                "evidence": hidden("evidencia juzgada"),
            }))
            .unwrap(),
        ))
        .unwrap();
    let _ = &compared;
    server
        .mem_session_end(Parameters(
            serde_json::from_value(json!({ "id": "s1", "summary": hidden("cierre") })).unwrap(),
        ))
        .unwrap();

    let reader = rusqlite::Connection::open(&path).unwrap();
    let tables: Vec<String> = reader
        .prepare("SELECT name FROM sqlite_master WHERE type IN ('table')")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|name| !name.starts_with("sqlite_"))
        .collect();
    let carrying = |needle: &str| -> Vec<String> {
        let mut found = Vec::new();
        for table in &tables {
            let Ok(mut statement) = reader.prepare(&format!("SELECT * FROM {table}")) else {
                continue;
            };
            let columns = statement.column_count();
            let Ok(rows) = statement.query_map([], |row| {
                let mut carried = false;
                for index in 0..columns {
                    if let Ok(text) = row.get::<_, String>(index)
                        && text.contains(needle)
                    {
                        carried = true;
                    }
                }
                Ok(carried)
            }) else {
                continue;
            };
            if rows.filter_map(Result::ok).any(|carried| carried) {
                found.push(table.clone());
            }
        }
        found
    };

    assert!(
        carrying(SECRET).is_empty(),
        "the private marker reached these tables: {:?}",
        carrying(SECRET)
    );
    let visible = carrying("visible");
    assert!(
        visible.len() >= 3,
        "the scan found the surviving half of the text in only {visible:?}, so it would not have \
         found the private half either"
    );
    assert!(
        tables.len() >= 8,
        "only {} tables were read: {tables:?}",
        tables.len()
    );
}

#[test]
fn no_read_tool_answers_from_a_project_nobody_asked_about() {
    const HERE: &str = "aqui";
    const THERE: &str = "alla";
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    for (session, project) in [("s-aqui", HERE), ("s-alla", THERE)] {
        store.create_session(session, project, "C:/repo").unwrap();
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: session.to_owned(),
                kind: "decision".to_owned(),
                title: format!("Zurriagazo de {project}"),
                content: format!("el cuerpo del zurriagazo de {project}"),
                tool_name: None,
                project: Some(project.to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
        store
            .add_prompt(crate::memory::model::AddPrompt {
                session_id: session.to_owned(),
                content: format!("una pregunta sobre zurriagazo en {project}"),
                project: Some(project.to_owned()),
            })
            .unwrap();
    }
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some(HERE.to_owned()),
            ..McpOptions::default()
        },
    );

    let search = |value: serde_json::Value| {
        serde_json::to_string(
            &server
                .mem_search(Parameters(serde_json::from_value(value).unwrap()))
                .unwrap()
                .0,
        )
        .unwrap()
    };
    let context = |value: serde_json::Value| {
        serde_json::to_string(
            &server
                .mem_context(Parameters(serde_json::from_value(value).unwrap()))
                .unwrap()
                .0,
        )
        .unwrap()
    };

    let narrowed = [search(json!({ "query": "zurriagazo" })), context(json!({}))];
    for answer in &narrowed {
        assert!(
            answer.contains(HERE),
            "the project standing here has to answer: {answer}"
        );
        assert!(
            !answer.contains(THERE),
            "and the other one must not: {answer}"
        );
    }

    for answer in [
        search(json!({ "query": "zurriagazo", "all_projects": true })),
        context(json!({ "all_projects": true })),
        search(json!({ "query": "zurriagazo", "project": THERE })),
        context(json!({ "project": THERE })),
    ] {
        assert!(
            answer.contains(THERE),
            "an explicit widening has to reach the other project: {answer}"
        );
    }
}

#[test]
fn the_verbs_a_tool_offers_are_the_verbs_the_store_accepts() {
    let described: Vec<String> = LeteoMcpServer::router()
        .list_all()
        .into_iter()
        .filter(|tool| tool.name == "mem_judge" || tool.name == "mem_compare")
        .filter_map(|tool| {
            let schema = serde_json::Value::Object((*tool.input_schema).clone());
            schema
                .get("properties")?
                .get("relation")?
                .get("description")?
                .as_str()
                .map(str::to_owned)
        })
        .collect();
    assert_eq!(described.len(), 2, "both judging tools describe a relation");
    for description in &described {
        for verb in crate::memory::rules::RELATION_VERBS {
            assert!(
                description.contains(verb),
                "a tool offers no way to say {verb}: {description}"
            );
        }
    }

    let refused = crate::store::StoreError::InvalidRelationVerb {
        given: "supersedes_maybe".to_owned(),
    }
    .to_string();
    for verb in crate::memory::rules::RELATION_VERBS {
        assert!(
            refused.contains(verb),
            "the refusal hides {verb}: {refused}"
        );
    }
    assert!(refused.contains("supersedes_maybe"), "{refused}");
}

#[test]
fn every_tool_that_takes_a_vocabulary_names_it() {
    let mut checked = 0;
    for tool in LeteoMcpServer::router().list_all() {
        let schema = serde_json::Value::Object((*tool.input_schema).clone());
        let Some(properties) = schema.get("properties").and_then(|v| v.as_object()) else {
            continue;
        };
        for (field, expected) in [
            ("type", crate::memory::rules::KINDS),
            ("scope", &["project", "personal"][..]),
        ] {
            let Some(described) = properties
                .get(field)
                .and_then(|v| v.get("description"))
                .and_then(|v| v.as_str())
            else {
                continue;
            };
            for word in expected {
                assert!(
                    described.contains(word),
                    "{}.{field} takes a closed vocabulary and never names {word}: {described}",
                    tool.name
                );
            }
            checked += 1;
        }
    }
    assert!(
        checked >= 7,
        "only {checked} vocabulary fields were examined"
    );
}

#[test]
fn an_output_description_says_what_the_value_cannot() {
    let mut described: std::collections::BTreeMap<String, String> = Default::default();
    fn walk(node: &serde_json::Value, into: &mut std::collections::BTreeMap<String, String>) {
        if let Some(properties) = node.get("properties").and_then(|v| v.as_object()) {
            for (name, field) in properties {
                if let Some(text) = field.get("description").and_then(|v| v.as_str()) {
                    into.insert(name.clone(), text.to_owned());
                }
            }
        }
        match node {
            serde_json::Value::Object(map) => map.values().for_each(|v| walk(v, into)),
            serde_json::Value::Array(list) => list.iter().for_each(|v| walk(v, into)),
            _ => {}
        }
    }
    for tool in LeteoMcpServer::router().list_all() {
        if let Some(schema) = tool.output_schema.clone() {
            walk(
                &serde_json::Value::Object((*schema).clone()),
                &mut described,
            );
        }
    }
    assert!(!described.is_empty(), "no output schema was read");

    for name in [
        "pinned",
        "revision_count",
        "duplicate_count",
        "updated_at",
        "content_truncated",
    ] {
        assert!(
            !described.contains_key(name),
            "{name} is described to every agent and the value says it: {:?}",
            described.get(name)
        );
    }
    for name in ["state", "caveats", "count"] {
        let text = described
            .get(name)
            .unwrap_or_else(|| panic!("{name} needs its description: the value cannot say it"));
        assert!(!text.trim().is_empty(), "{name}");
    }
    assert!(
        described["state"].contains("needs_review"),
        "{:?}",
        described["state"]
    );
}

#[test]
fn a_memory_is_attributed_to_a_question_or_to_none() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    for (session, project) in [("a", "leteo"), ("b", "leteo"), ("c", "otro")] {
        store.create_session(session, project, "C:/repo").unwrap();
    }
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("leteo".to_owned()),
            ..McpOptions::default()
        },
    );

    let ask = |session: &str, text: &str| {
        server
            .mem_save_prompt(Parameters(
                serde_json::from_value(json!({ "session_id": session, "content": text })).unwrap(),
            ))
            .unwrap();
        server
            .lock_store()
            .unwrap()
            .latest_session_prompt_sync_id(session)
            .unwrap()
            .expect("the prompt was just written")
    };
    let save = |value: serde_json::Value| {
        server
            .mem_save(Parameters(serde_json::from_value(value).unwrap()))
            .unwrap()
            .0
            .observation
            .id
    };

    let asked_in_a = ask("a", "por que la busqueda ensancha");
    let answered = save(json!({
        "session_id": "a", "title": "Porque una palabra tumba la pregunta entera",
        "content": "el cuerpo", "type": "discovery",
    }));
    assert_eq!(
        stored_prompt(&server, answered).as_deref(),
        Some(asked_in_a.as_str()),
        "a memory saved answering a question says which"
    );

    let elsewhere = save(json!({
        "session_id": "b", "title": "Otra cosa", "content": "otro cuerpo", "type": "discovery",
    }));
    assert_eq!(
        stored_prompt(&server, elsewhere),
        None,
        "a memory in another conversation must not borrow its question"
    );
    // A save that names no session joins the most recently active live session
    // of the project, and activity is read to the second, so which of "a" and
    // "b" that is used to depend on whether a clock tick fell between their
    // writes. Landing in "a" attributes the save to its in-memory prompt with
    // no window at all, which failed the last assertion now and then. Making
    // "b" the older one here is the unlucky ordering, every time; ending both
    // sessions below is what makes it irrelevant.
    {
        let store = server.store.lock().unwrap();
        for statement in [
            "UPDATE observations SET created_at = datetime('now', '-1 minute')
             WHERE session_id = 'b'",
            "UPDATE sessions SET started_at = datetime('now', '-1 minute') WHERE id = 'b'",
        ] {
            store.connection().execute(statement, []).unwrap();
        }
    }

    let unattributed = save(json!({
        "session_id": "a", "title": "Automatica", "content": "sin pregunta detras",
        "type": "discovery", "capture_prompt": false,
    }));
    assert_eq!(stored_prompt(&server, unattributed), None);

    let asked_loose = ask("a", "una pregunta reciente del proyecto");
    {
        let mut store = server.store.lock().unwrap();
        for session in ["a", "b"] {
            store.end_session(session, None).unwrap();
        }
    }
    let bucketed = save(json!({
        "title": "Sin sesion", "content": "guardada en el cubo del proyecto", "type": "discovery",
    }));
    assert_eq!(
        stored_prompt(&server, bucketed).as_deref(),
        Some(asked_loose.as_str()),
        "a session-less save may answer the project's last question"
    );

    {
        let store = server.store.lock().unwrap();
        store
            .connection()
            .execute(
                "UPDATE prompts SET created_at = datetime('now', '-2 days')",
                [],
            )
            .unwrap();
    }
    let stale = save(json!({
        "title": "Sin sesion y tarde", "content": "otro cuerpo", "type": "discovery",
    }));
    assert_eq!(
        stored_prompt(&server, stale),
        None,
        "a question asked two days ago is not what this memory answers"
    );
}

#[test]
fn a_recovery_token_is_good_for_one_choice_from_one_directory() {
    let detection = crate::project::ProjectDetection {
        project: String::new(),
        source: "ambiguous".to_owned(),
        path: "C:/repo".to_owned(),
        available_projects: vec!["alpha".to_owned(), "beta".to_owned()],
        warning: None,
        error_hint: None,
    };
    let mut tokens = RecoveryTokens::default();
    let token = tokens.issue(&detection);

    assert!(tokens.redeem(&token, "alpha", &detection));
    assert!(tokens.redeem(&token, "alpha", &detection));
    assert!(!tokens.redeem(&token, "beta", &detection));
    let fresh = tokens.issue(&detection);
    assert!(
        !tokens.redeem(&fresh, "gamma", &detection),
        "a token must not admit a project it was never issued over"
    );
    let moved = crate::project::ProjectDetection {
        path: "C:/otro".to_owned(),
        ..detection.clone()
    };
    let changed = crate::project::ProjectDetection {
        available_projects: vec!["alpha".to_owned(), "gamma".to_owned()],
        ..detection.clone()
    };
    let again = tokens.issue(&detection);
    assert!(!tokens.redeem(&again, "alpha", &moved));
    assert!(!tokens.redeem(&again, "alpha", &changed));
    assert!(!tokens.redeem("rec-nada", "alpha", &detection));
}

#[test]
fn no_description_names_part_of_a_vocabulary() {
    let headings: Vec<&str> = crate::memory::normalize::LEARNING_HEADINGS
        .iter()
        .filter(|(code, _)| *code != "en")
        .flat_map(|(_, headings)| headings.iter().copied())
        .collect();
    assert!(headings.len() > 10, "{headings:?}");
    let scopes: Vec<&str> = crate::memory::normalize::SCOPES.to_vec();
    assert_eq!(scopes.len(), 3, "{scopes:?}");
    let verbs: Vec<&str> = crate::memory::rules::RELATION_VERBS.to_vec();
    assert_eq!(verbs.len(), 6, "{verbs:?}");

    let mut sentences: Vec<(String, String)> = Vec::new();
    for tool in LeteoMcpServer::router().list_all() {
        if let Some(description) = tool.description.as_ref() {
            sentences.push((tool.name.to_string(), description.to_string()));
        }
        let Some(properties) = tool.input_schema.get("properties") else {
            continue;
        };
        let Some(properties) = properties.as_object() else {
            continue;
        };
        for (field, schema) in properties {
            if let Some(description) = schema.get("description").and_then(|d| d.as_str()) {
                sentences.push((format!("{}.{field}", tool.name), description.to_owned()));
            }
        }
    }
    assert!(sentences.len() > 60, "only found {}", sentences.len());

    for (vocabulary, whole, about, from) in [
        (headings, "twelve", None, 1),
        (scopes, "three", Some("scope"), 1),
        (verbs, "six", None, 2),
    ] {
        for (where_it_is, sentence) in &sentences {
            if about.is_some_and(|word| !sentence.contains(word)) {
                continue;
            }
            let named: Vec<&&str> = vocabulary
                .iter()
                .filter(|word| sentence.contains(**word))
                .collect();
            assert!(
                named.len() < from || named.len() == vocabulary.len(),
                "{where_it_is} names {named:?} and not the rest of the {whole}"
            );
        }
    }
}

#[test]
fn no_field_the_reply_may_omit_is_declared_required() {
    let source = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/mcp/output.rs"),
    )
    .expect("read output.rs");
    let mut offenders = Vec::new();
    let mut checked = 0;
    for (number, line) in source.lines().enumerate() {
        if !line.contains("skip_serializing_if") {
            continue;
        }
        checked += 1;
        if !line.contains("default") {
            offenders.push(format!("output.rs:{}: {}", number + 1, line.trim()));
        }
    }
    assert!(
        checked > 30,
        "the scan found only {checked}, so it has stopped matching output.rs"
    );
    assert!(
        offenders.is_empty(),
        "these fields are left out of the reply and declared required by the schema that same \
         reply advertises, so a validating client rejects it. Add `default` beside the skip:
{}",
        offenders.join(
            "
"
        )
    );
}

#[test]
fn no_tool_that_replaces_stored_text_calls_itself_additive() {
    let (_temp, server) = test_server(McpOptions::default());
    server
        .lock_store()
        .unwrap()
        .create_session("chat", "leteo", "C:/workspace")
        .unwrap();

    let body = "the text that was here before anybody called anything";
    let write = |title: &str, content: &str, topic_key: Option<&str>| {
        server
            .mem_save(Parameters(
                serde_json::from_value(json!({
                    "session_id": "chat",
                    "title": title,
                    "content": content,
                    "type": "decision",
                    "topic_key": topic_key,
                }))
                .unwrap(),
            ))
            .unwrap()
            .0
    };
    let survives = |server: &LeteoMcpServer| {
        server
            .lock_store()
            .unwrap()
            .search(
                "\"anybody called anything\"",
                crate::SearchOptions::default(),
            )
            .map(|found| !found.is_empty())
            .unwrap_or(false)
    };

    let destructive: BTreeSet<&str> = LeteoMcpServer::router()
        .list_all()
        .iter()
        .filter(|tool| tool.annotations.as_ref().and_then(|a| a.destructive_hint) == Some(true))
        .map(|tool| tool.name.to_string().leak() as &str)
        .collect();

    let saved = write("Replaced by an update", body, None);
    assert!(survives(&server), "the body is there to begin with");
    server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "observation_id": saved.observation.id,
                "expected_project": "leteo",
                "content": "something else entirely",
            }))
            .unwrap(),
        ))
        .unwrap();
    assert!(
        !survives(&server),
        "if this still finds it, the guard below has stopped meaning anything"
    );
    assert!(
        destructive.contains("mem_update"),
        "mem_update replaced a stored body and declares only additive updates"
    );

    write("First under the key", body, Some("audit/replacement"));
    assert!(survives(&server), "the body is there to begin with");
    let revised = write(
        "Second under the key",
        "a different body, which is the whole point of a revision",
        Some("audit/replacement"),
    );
    assert_eq!(revised.status, "revised", "the key is what makes it revise");
    assert!(
        !survives(&server),
        "if this still finds it, the guard below has stopped meaning anything"
    );
    assert!(
        destructive.contains("mem_save"),
        "mem_save replaced a stored body under a topic key and declares only \
         additive updates"
    );
}

#[test]
fn zero_leaves_a_section_out_and_the_schema_says_which_zero_it_is() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        for index in 0..30 {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "decision".to_owned(),
                    title: format!("Memory {index}"),
                    content: "a body".to_owned(),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        }
        store
            .add_prompt(crate::AddPrompt {
                session_id: "s1".to_owned(),
                content: "una pregunta".to_owned(),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
        store
            .end_session("s1", Some("Para que servia la sesion"))
            .unwrap();
    }
    let context = |value: serde_json::Value| {
        server
            .mem_context(Parameters(serde_json::from_value(value).unwrap()))
            .unwrap()
            .0
    };

    let whole = context(json!({ "project": "leteo" }));
    assert!(!whole.observations.is_empty(), "{whole:?}");
    assert!(!whole.sessions.is_empty(), "{whole:?}");
    assert!(!whole.prompts.is_empty(), "{whole:?}");

    let trimmed = context(json!({
        "project": "leteo",
        "limit": 0,
        "session_limit": 0,
        "prompt_limit": 0,
    }));
    assert!(trimmed.observations.is_empty(), "{trimmed:?}");
    assert!(trimmed.sessions.is_empty(), "{trimmed:?}");
    assert!(trimmed.prompts.is_empty(), "{trimmed:?}");

    let no_prompts = context(json!({ "project": "leteo", "prompt_limit": 0 }));
    assert!(no_prompts.prompts.is_empty(), "{no_prompts:?}");
    assert!(!no_prompts.sessions.is_empty(), "and only that one");
    assert!(!no_prompts.observations.is_empty(), "and only that one");

    let focus = server
        .lock_store()
        .unwrap()
        .recent_memories(Some("leteo"), None, 30)
        .unwrap()[15]
        .id;
    let timeline = server
        .mem_timeline(Parameters(
            serde_json::from_value(json!({
                "observation_id": focus,
                "before": 0,
                "after": 0,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        timeline.before.is_empty() && timeline.after.is_empty(),
        "{timeline:?}"
    );
    assert!(timeline.before_total > 0, "{timeline:?}");

    let ceiling = server.lock_store().unwrap().max_context_results();
    let wide = server
        .mem_timeline(Parameters(
            serde_json::from_value(json!({
                "observation_id": focus,
                "before": 1_000_000,
                "after": 1_000_000,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        wide.before.len() <= ceiling && wide.after.len() <= ceiling,
        "a window past the ceiling is the ceiling: {} and {}",
        wide.before.len(),
        wide.after.len()
    );
    let published = LeteoMcpServer::router()
        .list_all()
        .into_iter()
        .find(|tool| tool.name == "mem_timeline")
        .expect("mem_timeline is exposed")
        .input_schema["properties"]["before"]["maximum"]
        .as_u64();
    assert_eq!(
        published,
        Some(ceiling as u64),
        "the ceiling it applies is the ceiling it publishes"
    );

    let floors: Vec<(String, i64)> = LeteoMcpServer::router()
        .list_all()
        .iter()
        .flat_map(|tool| {
            let name = tool.name.to_string();
            tool.input_schema
                .get("properties")
                .and_then(|properties| properties.as_object())
                .map(|properties| {
                    properties
                        .iter()
                        .filter_map(|(field, schema)| {
                            schema
                                .get("minimum")
                                .and_then(|minimum| minimum.as_i64())
                                .map(|minimum| (format!("{name}.{field}"), minimum))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        })
        .collect();
    assert!(floors.len() >= 5, "{floors:?}");
    for (field, minimum) in &floors {
        let expected = match field.as_str() {
            "mem_search.limit" | "mem_review.limit" | "mem_recent.limit" => 1,
            // The floor a `mem_context` answer cannot shrink past, published so
            // a caller can see why a smaller `byte_limit` would not be met.
            "mem_context.byte_limit" => CONTEXT_ENVELOPE_FLOOR as i64,
            _ => 0,
        };
        assert_eq!(
            *minimum, expected,
            "{field} publishes a floor it does not apply"
        );
    }
}

#[test]
fn a_parameter_this_surface_does_not_have_is_refused() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
    }

    server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "anything", "type": "decision" })).unwrap(),
        ))
        .expect("the spelling this surface does have");

    for (tool, arguments) in [
        (
            "mem_search",
            json!({ "query": "anything", "typ": "decision" }),
        ),
        (
            "mem_search",
            json!({ "query": "anything", "proyect": "leteo" }),
        ),
        ("mem_search", json!({ "query": "anything", "limite": 2 })),
        (
            "mem_compare",
            json!({ "memory_id_a": 1, "memory_id_b": 2, "relation": "related", "reason": "x" }),
        ),
        (
            "mem_judge",
            json!({ "judgment_id": "rel-1", "verdict": "related" }),
        ),
        ("mem_context", json!({ "projects": "leteo" })),
    ] {
        let error = serde_json::from_value::<serde_json::Value>(arguments.clone())
            .ok()
            .and_then(|value| parameters_error(tool, value))
            .unwrap_or_else(|| panic!("{tool} accepted a field it does not have: {arguments}"));
        assert!(
            error.contains("unknown field") && error.contains("expected one of"),
            "{tool} refused without saying what it does have: {error}"
        );
    }
}

fn parameters_error(tool: &str, arguments: serde_json::Value) -> Option<String> {
    let result = match tool {
        "mem_search" => serde_json::from_value::<SearchParams>(arguments).err(),
        "mem_compare" => serde_json::from_value::<CompareParams>(arguments).err(),
        "mem_judge" => serde_json::from_value::<JudgeParams>(arguments).err(),
        "mem_context" => serde_json::from_value::<ContextParams>(arguments).err(),
        other => panic!("nobody has taught this test about {other}"),
    };
    result.map(|error| error.to_string())
}

#[test]
fn every_list_mem_context_returns_stops_at_the_ceiling_it_publishes() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    for session in 0..25 {
        let id = format!("s{session}");
        store.create_session(&id, "leteo", "C:/repo").unwrap();
        store
            .add_prompt(crate::memory::model::AddPrompt {
                session_id: id.clone(),
                content: format!("una pregunta distinta de la sesion {session}"),
                project: Some("leteo".to_owned()),
            })
            .unwrap();
        for index in 0..5 {
            store
                .add_observation(crate::memory::model::AddObservation {
                    session_id: id.clone(),
                    kind: "discovery".to_owned(),
                    title: format!("Memoria {session}-{index} del techo"),
                    content: format!("con un cuerpo propio {session}-{index}"),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        }
        // The section prints a line per session, and the line is the summary.
        store
            .end_session(&id, Some(&format!("What session {session} was for")))
            .unwrap();
    }
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());

    let wide = server
        .mem_context(Parameters(
            serde_json::from_value(json!({
                "limit": 9999, "session_limit": 9999, "prompt_limit": 9999,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let memorias = crate::settings::ContextSize::Deep.memories();
    let listas = server.lock_store().unwrap().max_context_results();
    assert_eq!(wide.count, memorias, "{wide:?}");
    assert_eq!(
        wide.observations.len() + wide.also_remembered.len(),
        memorias,
        "the two memory lists together are the budget"
    );
    assert_eq!(wide.sessions.len(), listas, "{}", wide.sessions.len());
    assert_eq!(wide.prompts.len(), listas, "{}", wide.prompts.len());

    assert!(25 > listas && 125 > memorias);

    let schema = LeteoMcpServer::router()
        .list_all()
        .into_iter()
        .find(|tool| tool.name == "mem_context")
        .expect("mem_context is exposed")
        .input_schema
        .clone();
    for (field, ceiling) in [
        ("limit", memorias),
        ("session_limit", listas),
        ("prompt_limit", listas),
    ] {
        assert_eq!(
            schema["properties"][field]["maximum"].as_u64(),
            Some(ceiling as u64),
            "{field} applies {ceiling} and publishes {:?}",
            schema["properties"][field]["maximum"]
        );
    }

    let ordinaria = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "limit": 12, "session_limit": 3, "prompt_limit": 4 }))
                .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(ordinaria.count, 12, "{ordinaria:?}");
    assert_eq!(ordinaria.sessions.len(), 3);
    assert_eq!(ordinaria.prompts.len(), 4);
}

#[test]
fn every_budget_publishes_the_ceiling_it_applies() {
    let mut examined = Vec::new();
    let mut naked = Vec::new();
    for tool in LeteoMcpServer::router().list_all() {
        let Some(properties) = tool
            .input_schema
            .get("properties")
            .and_then(|p| p.as_object())
        else {
            continue;
        };
        for (name, schema) in properties {
            let bounds_a_list =
                matches!(name.as_str(), "limit" | "before" | "after") || name.ends_with("_limit");
            let integer = schema.get("type").is_some_and(|kind| match kind {
                serde_json::Value::String(one) => one == "integer",
                serde_json::Value::Array(many) => many.iter().any(|k| k == "integer"),
                _ => false,
            });
            if !bounds_a_list || !integer {
                continue;
            }
            examined.push(format!("{}.{name}", tool.name));
            if schema.get("maximum").is_none() {
                naked.push(format!("{}.{name}", tool.name));
            }
        }
    }
    assert!(naked.is_empty(), "no ceiling published: {naked:?}");
    assert_eq!(
        examined.len(),
        9,
        "budgets changed; check they all still publish a ceiling: {examined:?}"
    );
}

#[test]
fn the_reread_queue_stops_at_the_ceiling_it_publishes() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for index in 0..40 {
        let saved = store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: format!("Una decision que toca releer {index}"),
                content: format!("con su cuerpo propio {index}"),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
        store
            .connection()
            .execute(
                "UPDATE observations SET review_after = datetime('now', '-30 days') WHERE id = ?1",
                [saved.observation.id],
            )
            .unwrap();
    }
    let ceiling = store.max_context_results();
    assert!(40 > ceiling, "the fixture has to overrun it");
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());

    let asked_for_everything = server
        .mem_review(Parameters(
            serde_json::from_value(json!({ "action": "list", "limit": 9999 })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(
        asked_for_everything.count, ceiling,
        "{asked_for_everything:?}"
    );
    assert_eq!(asked_for_everything.observations.len(), ceiling);

    let published = LeteoMcpServer::router()
        .list_all()
        .into_iter()
        .find(|tool| tool.name == "mem_review")
        .expect("mem_review is exposed")
        .input_schema["properties"]["limit"]["maximum"]
        .as_u64();
    assert_eq!(
        published,
        Some(ceiling as u64),
        "applied {ceiling}, published {published:?}"
    );

    let ordinary = server
        .mem_review(Parameters(
            serde_json::from_value(json!({ "action": "list", "limit": 7 })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(ordinary.count, 7, "{ordinary:?}");
}

#[test]
fn the_description_publishes_the_attribution_window_the_code_uses() {
    let published = format!("{} minutes", crate::store::PROMPT_ATTRIBUTION_MINUTES);
    let schema = LeteoMcpServer::router()
        .list_all()
        .into_iter()
        .find(|tool| tool.name == "mem_save")
        .expect("mem_save is exposed")
        .input_schema
        .clone();
    let said = schema["properties"]["capture_prompt"]["description"]
        .as_str()
        .expect("the field is described")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(said.contains(&published), "{said:?}");
    assert!(
        said.contains("no session_id") && said.contains("project"),
        "the fallback the number belongs to is named: {said:?}"
    );
}

#[test]
fn an_empty_search_says_its_count_is_a_floor_when_its_limit_is_what_stopped_it() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store.create_session("s1", "otro", "C:/otro").unwrap();
    for index in 0..8 {
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: format!("Una nota sobre zarandajas numero {index}"),
                content: format!("Habla de zarandajas y de nada mas, la {index}."),
                tool_name: None,
                project: Some("otro".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    store.create_session("s2", "leteo", "C:/repo").unwrap();
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("leteo".to_owned()),
            ..McpOptions::default()
        },
    );
    let buscar = |limite: usize| {
        server
            .mem_search(Parameters(
                serde_json::from_value(json!({ "query": "zarandajas", "limit": limite })).unwrap(),
            ))
            .unwrap()
            .0
    };

    let corto = buscar(2);
    assert_eq!(corto.count, 0, "{corto:?}");
    let dicho = corto.hint.clone().unwrap_or_default();
    assert!(dicho.contains("2 or more elsewhere"), "{dicho}");

    let largo = buscar(20);
    let dicho = largo.hint.clone().unwrap_or_default();
    assert!(
        dicho.contains("8 elsewhere") && !dicho.contains("or more"),
        "ocho son ocho cuando caben todos: {dicho}"
    );
}

#[test]
fn every_tool_refuses_a_field_it_does_not_take() {
    let mut examined = 0;
    let mut lenient = Vec::new();
    for tool in LeteoMcpServer::router().list_all() {
        examined += 1;
        let strict = tool
            .input_schema
            .get("additionalProperties")
            .and_then(serde_json::Value::as_bool)
            == Some(false);
        if !strict {
            lenient.push(tool.name.to_string());
        }
    }
    assert!(
        lenient.is_empty(),
        "these publish a schema that welcomes fields they ignore: {lenient:?}"
    );
    assert_eq!(examined, 27, "the whole surface was examined");
}

#[test]
fn a_tool_that_takes_nothing_still_answers_when_given_nothing() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());

    let empty: NoParams = serde_json::from_value(json!({})).expect("an empty object is the call");
    assert!(server.mem_stats(Parameters(empty)).is_ok());

    let refused = serde_json::from_value::<NoParams>(json!({ "project": "leteo" }));
    let said = refused
        .expect_err("a field it does not take is refused")
        .to_string();
    assert!(said.contains("unknown field `project`"), "{said}");
}

#[test]
fn an_ambiguous_directory_says_so_whichever_door_was_knocked_on() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());
    let ambiguo = crate::project::ProjectDetection {
        project: String::new(),
        source: crate::project::SOURCE_AMBIGUOUS.to_owned(),
        path: "C:/padre".to_owned(),
        available_projects: vec!["hijo-uno".to_owned(), "hijo-dos".to_owned()],
        warning: None,
        error_hint: Some("ambiguous project: multiple git repositories found in cwd".to_owned()),
    };
    let cuerpo = |result: CallToolResult| -> serde_json::Value {
        result.structured_content.expect("the error is structured")
    };

    let sin_self = cuerpo(project_detection_error(&ambiguo));
    assert_eq!(sin_self["error"]["code"], error_code::AMBIGUOUS_PROJECT);
    assert_eq!(sin_self["available_projects"][0], "hijo-uno");
    assert!(
        sin_self["recovery_token"].is_null(),
        "no acuña token: nombrar un proyecto es para lo que sirve"
    );
    let dice = sin_self["recovery_instructions"]
        .as_str()
        .unwrap_or_default();
    assert!(
        dice.contains("project=<choice>") && dice.contains("no recovery_token"),
        "{dice}"
    );

    let con_self = cuerpo(server.project_detection_error(&ambiguo));
    assert_eq!(con_self["error"]["code"], error_code::AMBIGUOUS_PROJECT);
    assert!(
        con_self["recovery_token"]
            .as_str()
            .is_some_and(|t| !t.is_empty()),
        "una escritura tiene que probar que se preguntó: {con_self}"
    );

    let rota = crate::project::ProjectDetection {
        available_projects: Vec::new(),
        ..ambiguo.clone()
    };
    assert_eq!(
        cuerpo(project_detection_error(&rota))["error"]["code"],
        "project_detection_failed"
    );
}

#[test]
fn every_output_schema_accepts_the_error_shape_as_well() {
    let refusal = json!({
        "error": { "code": "observation_not_found", "message": "observation not found: 1" },
        "available_projects": ["uno", "dos"],
        "recovery_token": "rec-abc",
    });
    let mut examined = 0;
    let mut naked = Vec::new();
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());
    for tool in server.router.list_all() {
        let Some(schema) = tool.output_schema.as_ref() else {
            continue;
        };
        let schema = serde_json::Value::Object((**schema).clone());
        let Some(branches) = schema.get("anyOf").and_then(serde_json::Value::as_array) else {
            continue;
        };
        examined += 1;
        let takes_an_error = branches.iter().any(|branch| {
            branch
                .get("required")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|fields| fields.iter().any(|field| field == "error"))
        });
        if !takes_an_error {
            naked.push(tool.name.to_string());
        }
        assert_eq!(schema["type"], "object", "{}", tool.name);
        assert!(schema.get("properties").is_some(), "{}", tool.name);
        let success = branches[0]["required"]
            .as_array()
            .map(Vec::len)
            .unwrap_or_default();
        assert!(success > 0, "{} demands nothing at all", tool.name);
        let _ = &refusal;
    }
    assert!(
        naked.is_empty(),
        "these describe only their answer: {naked:?}"
    );
    assert!(
        examined >= 15,
        "only {examined} schemas were examined, so this guard is watching almost nothing"
    );
}

#[test]
fn a_diagnosis_lists_examples_of_the_damage_and_counts_the_rest() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let orphans = VIOLATION_EXAMPLES * 2 + 5;
    for index in 0..orphans {
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: format!("Una memoria numero {index}"),
                content: "un cuerpo cualquiera".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    store
        .connection()
        .execute_batch("PRAGMA foreign_keys=OFF; DELETE FROM sessions WHERE id = 's1';")
        .unwrap();

    let report = store.doctor().unwrap();
    assert_eq!(
        report.foreign_key_violations.as_ref().map(Vec::len),
        Some(orphans),
        "the store's own report is the whole list"
    );

    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());
    let Json(answered) = server
        .mem_doctor(Parameters(serde_json::from_value(json!({})).unwrap()))
        .expect("the diagnosis answers");
    assert_eq!(
        answered.foreign_key_violations.as_ref().map(Vec::len),
        Some(VIOLATION_EXAMPLES),
        "the agent sees examples"
    );
    assert_eq!(
        answered.foreign_key_violations_omitted,
        orphans - VIOLATION_EXAMPLES,
        "and how many it does not see"
    );
    assert!(
        answered
            .issues
            .iter()
            .any(|issue| issue.contains(&orphans.to_string())),
        "{:?}",
        answered.issues
    );
}

/// The agent's diagnosis says what the search ran under, as the command line's
/// does.
///
/// `DoctorOutput` copies the report field by field, so a new field on the
/// report is a field the tool silently lacks until somebody adds it here. The
/// benchmark reads whichever surface it is given, and two answers to "what was
/// searched" is how a published table stops describing its own run.
#[test]
fn the_tool_reports_the_search_the_store_would_run() {
    let (_temp, server) = test_server(McpOptions::default());
    let expected = server.lock_store().unwrap().doctor().unwrap().search;
    let Json(answered) = server
        .mem_doctor(Parameters(serde_json::from_value(json!({})).unwrap()))
        .expect("the diagnosis answers");
    assert_eq!(answered.search.semantic_search, expected.semantic_search);
    assert_eq!(answered.search.language, expected.language);
    assert_eq!(
        answered.search.language_detected,
        expected.language_detected
    );
    assert_eq!(answered.search.model, expected.model);
    assert_eq!(
        answered
            .search
            .vectors
            .map(|coverage| (coverage.covered, coverage.total)),
        expected
            .vectors
            .map(|coverage| (coverage.covered, coverage.total)),
    );
}

#[test]
fn the_refusal_that_cannot_be_retried_says_so() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    let shared = Arc::new(Mutex::new(store));
    let envenenar = Arc::clone(&shared);
    let _ = std::thread::spawn(move || {
        let _guard = envenenar.lock().unwrap();
        panic!("algo se rompió con el candado en la mano");
    })
    .join();
    assert!(shared.is_poisoned(), "el candado quedó envenenado");

    let server = LeteoMcpServer::with_options(shared, McpOptions::default());
    let Err(refusal) = server.mem_stats(Parameters(NoParams {})) else {
        panic!("no se puede contestar sin store");
    };
    let cuerpo = refusal
        .structured_content
        .expect("el error es estructurado");
    assert_eq!(cuerpo["error"]["code"], error_code::STORE_UNAVAILABLE);
    let dicho = cuerpo["error"]["message"].as_str().unwrap_or_default();
    assert!(dicho.contains("restarted"), "dice qué hace falta: {dicho}");
    assert!(
        dicho.contains("Retrying will not help"),
        "y que insistir no sirve, que es lo que un agente hace por defecto: {dicho}"
    );
    assert!(
        !dicho.contains("poisoned"),
        "sin la palabra que solo significa algo dentro de Rust: {dicho}"
    );
}

#[test]
fn every_ceiling_a_tool_publishes_is_one_something_applies() {
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(
            Store::open(crate::store::StoreConfig::new(
                tempfile::tempdir().unwrap().path().join("mcp.db"),
            ))
            .unwrap(),
        )),
        McpOptions::default(),
    );
    let list = crate::store::StoreConfig::new("unused").max_context_results;
    let context = crate::settings::ContextSize::Deep.memories();
    // The byte ceiling a `byte_limit` publishes, which is the third number this
    // surface bounds an answer by: a list of rows, the depth of a context, and
    // now the bytes of one.
    let bytes = crate::settings::ContextSize::Deep.tool_bytes();

    let mut published = Vec::new();
    for tool in server.router.list_all() {
        let schema = serde_json::Value::Object((*tool.input_schema).clone());
        let Some(properties) = schema.get("properties").and_then(|p| p.as_object()) else {
            continue;
        };
        for (field, shape) in properties {
            if let Some(maximum) = shape.get("maximum").and_then(serde_json::Value::as_u64) {
                published.push((tool.name.to_string(), field.clone(), maximum as usize));
            }
        }
    }

    assert!(
        published.len() >= 7,
        "only {} published ceilings found, so this has stopped reading the schemas: {published:?}",
        published.len()
    );
    let strays: Vec<&(String, String, usize)> = published
        .iter()
        .filter(|(_, _, maximum)| *maximum != list && *maximum != context && *maximum != bytes)
        .collect();
    assert!(
        strays.is_empty(),
        "these publish a ceiling none of {list} (a list of rows), {context} (the depth of a \
         context) or {bytes} (the bytes of one): {strays:?}"
    );
    assert_eq!(
        crate::mcp::output::VIOLATION_EXAMPLES,
        list,
        "the diagnosis lists as many rows as every other list on this surface, which is what its \
         own comment says it does"
    );
}

#[test]
fn the_capture_tool_says_how_many_learnings_did_not_fit() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(crate::store::StoreConfig::new(
        temp.path().join("capture.db"),
    ))
    .unwrap();
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());
    let ceiling = crate::memory::normalize::MAX_LEARNINGS;

    let over = ceiling + 3;
    let mut text = String::from("## Key Learnings\n\n");
    for index in 0..over {
        text.push_str(&format!(
            "{}. The pool number {index} caps at sixteen and waits for it\n",
            index + 1
        ));
    }

    let Json(answer) = server
        .mem_capture_passive(Parameters(crate::mcp::params::CapturePassiveParams {
            content: text,
            session_id: None,
            source: "a-subagent".to_owned(),
        }))
        .expect("the capture answers");

    assert_eq!(answer.extracted, over);
    assert_eq!(answer.saved, ceiling);
    assert_eq!(
        answer.dropped, 3,
        "the numbers add up, or memories go missing between them"
    );
    let hint = answer.hint.unwrap_or_default();
    assert!(
        hint.contains("3 were not stored") && hint.contains("mem_save"),
        "and the caller, which still has the text, is told what to do: {hint}"
    );

    let mut text = String::from(
        "## Key Learnings

",
    );
    for index in 0..ceiling + 1 {
        text.push_str(&format!(
            "{}. The ladder number {index} retries past the deadline it was given
",
            index + 1
        ));
    }
    let Json(answer) = server
        .mem_capture_passive(Parameters(crate::mcp::params::CapturePassiveParams {
            content: text,
            session_id: None,
            source: "a-subagent".to_owned(),
        }))
        .expect("the capture answers");
    assert_eq!(answer.dropped, 1);
    let hint = answer.hint.unwrap_or_default();
    assert!(
        hint.contains("one was not stored") && !hint.contains("1 were"),
        "one of them is one, not 1 were: {hint}"
    );

    let Json(answer) = server
        .mem_capture_passive(Parameters(crate::mcp::params::CapturePassiveParams {
            content: "I read the file and it looked fine to me.".to_owned(),
            session_id: None,
            source: "a-subagent".to_owned(),
        }))
        .expect("the capture answers");
    assert_eq!(answer.dropped, 0);
    assert_eq!(answer.extracted, 0);
    assert_eq!(
        answer.hint.as_deref(),
        Some(crate::mcp::output::NOTHING_EXTRACTED_HINT)
    );
}

#[test]
fn every_number_a_capture_produces_reaches_both_doors() {
    let result = crate::memory::model::PassiveCaptureResult {
        extracted: 9,
        saved: 5,
        duplicates: 3,
        dropped: 1,
    };
    let produced = serde_json::to_value(&result)
        .expect("the result serialises")
        .as_object()
        .expect("as an object")
        .len();

    let tool = serde_json::to_value(CapturePassiveOutput::new(
        result.clone(),
        ProjectEnvelope::default(),
    ))
    .expect("the tool's answer serialises");
    let counted = tool
        .as_object()
        .expect("as an object")
        .values()
        .filter(|value| value.is_u64())
        .count();
    assert_eq!(
        counted, produced,
        "the tool renders {counted} of the {produced} numbers a capture produces: {tool}"
    );

    let mut outcome = crate::hooks::HookOutcome {
        observations_captured: result.saved,
        observations_extracted: Some(result.extracted),
        observations_duplicate: Some(result.duplicates),
        observations_dropped: Some(result.dropped),
        ..crate::hooks::HookOutcome::default()
    };
    outcome.event = "SubagentStop";
    let hook = serde_json::to_value(&outcome).expect("the outcome serialises");
    let counted = hook
        .as_object()
        .expect("as an object")
        .values()
        .filter(|value| value.is_u64())
        .count();
    assert_eq!(
        counted, produced,
        "the hook reports {counted} of the {produced} numbers a capture produces: {hook}"
    );
}

#[test]
fn the_context_tool_bounds_its_pinned_half_by_what_was_asked_for() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("pins.db"))).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let deepest = crate::settings::ContextSize::Deep.memories();
    for index in 0..deepest + 20 {
        let saved = store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: format!("Pinned {index}"),
                content: "a body worth keeping".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation;
        store.pin_observation(saved.id, None).unwrap();
    }
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());

    for asked in [5_usize, 20, deepest] {
        let Json(answer) = server
            .mem_context(Parameters(crate::mcp::params::ContextParams {
                project: Some("leteo".to_owned()),
                all_projects: false,
                scope: None,
                limit: Some(asked),
                session_limit: 5,
                prompt_limit: 5,
                byte_limit: None,
            }))
            .expect("the context answers");
        let pinned = answer
            .observations
            .iter()
            .filter(|observation| observation.pinned)
            .count();
        assert_eq!(
            pinned, asked,
            "asked for {asked} and the pinned half handed over {pinned}"
        );
        assert_eq!(
            answer.pinned_omitted,
            deepest + 20 - asked,
            "and what did not fit is counted"
        );
    }
}

/// The context tool never answers with more bytes than the size allows.
///
/// The count ceiling bounds how many memories, not how large the answer is, and
/// a store of long rows outgrows the byte budget with every list still inside
/// its count. The fixture is sized to exceed the default `Full` budget on
/// purpose: a store that fits would pass this without watching anything.
#[test]
fn a_context_answer_is_never_larger_than_the_size_byte_budget() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(crate::store::StoreConfig::new(
        temp.path().join("budget.db"),
    ))
    .unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for index in 0..80 {
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: format!("Memoria {index} {}", "漢".repeat(140)),
                content: "漢".repeat(400),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());

    let Json(answer) = server
        .mem_context(Parameters(crate::mcp::params::ContextParams {
            project: Some("leteo".to_owned()),
            all_projects: false,
            scope: None,
            limit: Some(80),
            session_limit: 5,
            prompt_limit: 10,
            byte_limit: None,
        }))
        .expect("the context answers");
    let budget = crate::settings::ContextSize::Full.tool_bytes();
    let serialized = serde_json::to_string(&answer).expect("the answer serializes");
    assert!(
        serialized.len() <= budget,
        "the answer is {} bytes against the {budget}-byte budget",
        serialized.len()
    );
    assert!(
        answer.memories_omitted > 0,
        "the oversized fixture has to make the budget drop something"
    );
    assert_eq!(
        answer.count,
        answer.observations.len() + answer.also_remembered.len() + answer.memories_omitted,
        "what is carried plus what was omitted has to be what was found"
    );
}

#[test]
fn a_scope_leteo_does_not_know_is_refiled_and_the_reply_says_so() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(crate::store::StoreConfig::new(temp.path().join("scope.db"))).unwrap();
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());

    let save = |server: &LeteoMcpServer, title: &str, kind: &str, scope: &str| {
        let Json(saved) = server
            .mem_save(Parameters(crate::mcp::params::SaveParams {
                title: title.to_owned(),
                content: Some(format!(
                    "A body long enough to be worth keeping, for {title}."
                )),
                kind: kind.to_owned(),
                scope: scope.to_owned(),
                capture_prompt: false,
                session_id: None,
                tool_name: None,
                project: None,
                project_choice_reason: None,
                recovery_token: None,
                topic_key: None,
            }))
            .expect("the save answers");
        saved
    };

    let stored_scope = |id: i64| {
        server
            .lock_store()
            .unwrap()
            .get_observation(id)
            .unwrap()
            .scope
    };

    let both_known = save(&server, "Both known", "decision", "personal");
    assert_eq!(stored_scope(both_known.observation.id), "personal");
    assert!(both_known.hint.is_none(), "{:?}", both_known.hint);

    // An unknown type folds onto a documented one and is filed quietly; the
    // scope is the value that is replaced, so it is the one that is said.
    let odd_kind = save(&server, "Odd kind", "implementation", "personal");
    assert_eq!(odd_kind.observation.kind, "discovery");
    assert_eq!(stored_scope(odd_kind.observation.id), "personal");
    assert!(odd_kind.hint.is_none(), "{:?}", odd_kind.hint);

    let odd_scope = save(&server, "Odd scope", "decision", "personnal");
    assert_eq!(
        stored_scope(odd_scope.observation.id),
        "project",
        "the value asked for is gone, which is why this has to be said"
    );
    let hint = odd_scope.hint.unwrap_or_default();
    assert!(
        hint.contains("personnal") && hint.contains("filed as project"),
        "the reply names what was asked for and what happened instead: {hint}"
    );
    assert!(
        crate::memory::normalize::SCOPES
            .iter()
            .all(|scope| hint.contains(scope)),
        "and the three it accepts, read from the one list: {hint}"
    );

    let both_odd = save(&server, "Both odd", "implementation", "personnal");
    assert_eq!(both_odd.observation.kind, "discovery");
    let hint = both_odd.hint.unwrap_or_default();
    assert!(
        hint.contains("personnal") && !hint.contains("type"),
        "the scope is still named, and the type is not a mistake any more: {hint}"
    );
}

#[test]
fn the_review_queue_says_how_much_of_itself_this_page_is_not() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(crate::store::StoreConfig::new(
        temp.path().join("review.db"),
    ))
    .unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    let ceiling = store.max_context_results();
    let due = ceiling + 7;
    for index in 0..due {
        let saved = store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "decision".to_owned(),
                title: format!("A decision worth rereading {index}"),
                content: "a body worth keeping".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation;
        store
            .connection()
            .execute(
                "UPDATE observations SET review_after = datetime('now', '-3 days') WHERE id = ?1",
                rusqlite::params![saved.id],
            )
            .unwrap();
    }
    store.create_session("s2", "otro", "C:/otro").unwrap();
    for index in 0..5 {
        let saved = store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s2".to_owned(),
                kind: "decision".to_owned(),
                title: format!("Another project's decision {index}"),
                content: "a body worth keeping".to_owned(),
                tool_name: None,
                project: Some("otro".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation;
        store
            .connection()
            .execute(
                "UPDATE observations SET review_after = datetime('now', '-3 days') WHERE id = ?1",
                rusqlite::params![saved.id],
            )
            .unwrap();
    }
    let counted = store.count_review_due(Some("leteo")).unwrap() as usize;
    assert_eq!(counted, due, "the fixture really is over the ceiling");

    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());
    for asked in [None, Some(1_usize), Some(ceiling)] {
        let Json(listed) = server
            .mem_review(Parameters(crate::mcp::params::ReviewParams {
                action: "list".to_owned(),
                project: Some("leteo".to_owned()),
                limit: asked.unwrap_or(10),
                expected_project: None,
                observation_id: None,
            }))
            .expect("the queue answers");
        assert_eq!(
            listed.count + listed.due_omitted,
            counted,
            "what this page carries plus what it left is the queue the block named: {listed:?}"
        );
        assert_eq!(listed.count, listed.observations.len(), "{listed:?}");
    }

    let Json(listed) = server
        .mem_review(Parameters(crate::mcp::params::ReviewParams {
            action: "list".to_owned(),
            project: Some("leteo".to_owned()),
            limit: 10,
            expected_project: None,
            observation_id: None,
        }))
        .expect("the queue answers");
    assert!(
        listed.due_omitted > 0,
        "the ceiling is below the queue here"
    );
}

/// One call replaces several memories and hides them from every listing.
#[test]
fn consolidating_through_the_tool_merges_and_hides_the_sources() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    let (first, second) = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let save = |store: &mut Store, title: &str, body: &str| {
            store
                .add_observation(crate::memory::model::AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "decision".to_owned(),
                    title: title.to_owned(),
                    content: body.to_owned(),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
        };
        (
            save(
                &mut store,
                "Old duplicate one",
                "the mergeword appears in the first",
            ),
            save(
                &mut store,
                "Old duplicate two",
                "the mergeword appears in the second",
            ),
        )
    };

    let Json(outcome) = server
        .mem_consolidate(Parameters(
            serde_json::from_value(json!({
                "expected_project": "leteo",
                "source_ids": [first.id, second.id],
                "type": "decision",
                "title": "The merged decision",
                "content": "the mergeword appears once now",
            }))
            .unwrap(),
        ))
        .expect("a merge the caller asked for");
    assert_eq!(outcome.observation.memory.title, "The merged decision");
    assert_eq!(outcome.observation.memory.kind, "decision");
    assert_eq!(outcome.observation.project.as_deref(), Some("leteo"));
    // The two `supersedes` relations are not in the reply, which must not echo
    // the sources back; the searches and the caveat below are what prove they
    // were recorded, one per source.

    let Json(found) = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "mergeword", "all_projects": true })).unwrap(),
        ))
        .unwrap();
    assert!(
        found.results.iter().all(|result| {
            result.observation.id != first.id && result.observation.id != second.id
        }),
        "a superseded source is not a search result: {:?}",
        found.results
    );
    assert!(
        found
            .results
            .iter()
            .any(|result| result.observation.id == outcome.observation.memory.id),
        "the replacement is: {:?}",
        found.results
    );

    let Json(context) = server
        .mem_context(Parameters(
            serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
        ))
        .unwrap();
    assert!(
        context
            .observations
            .iter()
            .all(|observation| observation.id != first.id && observation.id != second.id),
        "the context leaves the sources out: {:?}",
        context.observations
    );

    let Json(read) = server
        .mem_get_observation(Parameters(GetObservationParams {
            id: first.id,
            include_history: false,
        }))
        .unwrap();
    assert_eq!(read.observation.caveats.len(), 1);
    assert_eq!(read.observation.caveats[0].relation, "superseded_by");
    assert_eq!(
        read.observation.caveats[0].other_id,
        outcome.observation.memory.id
    );
}

#[test]
fn a_merge_with_no_sources_is_refused_by_name() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    let Err(error) = server.mem_consolidate(Parameters(
        serde_json::from_value(json!({
            "expected_project": "leteo",
            "source_ids": [],
            "title": "t",
            "content": "c",
        }))
        .unwrap(),
    )) else {
        panic!("a merge of nothing is refused");
    };
    assert_eq!(
        error_payload(&error)["error"]["code"],
        "consolidation_sources"
    );
}

/// A revision made through the tool surface is readable back, byte for byte,
/// and only when it was asked for.
#[test]
fn mem_get_observation_returns_the_versions_it_was_asked_for() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("history", "leteo", "C:/workspace")
            .unwrap();
    }

    let first_body = "el cuerpo original, con acentos: ñ";
    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "history",
                "title": "Versión original",
                "content": first_body,
                "topic_key": "architecture/history",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let id = saved.observation.id;

    let revised = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "history",
                "title": "Versión revisada",
                "content": "el cuerpo nuevo, con acentos: ñ",
                "topic_key": "architecture/history",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(
        revised.replaced_bytes,
        Some(first_body.len()),
        "the save reply reports the size it replaced"
    );
    assert!(
        revised.hint.is_none(),
        "a similar-size revision is no shrink"
    );

    let without = server
        .mem_get_observation(Parameters(
            serde_json::from_value(json!({ "id": id })).unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        without.versions.is_empty(),
        "the history is opt-in and absent by default"
    );

    let with = server
        .mem_get_observation(Parameters(
            serde_json::from_value(json!({ "id": id, "include_history": true })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(with.versions.len(), 1);
    assert_eq!(with.versions[0].revision, 1);
    assert_eq!(with.versions[0].title, "Versión original");
    assert_eq!(
        with.versions[0].content.as_bytes(),
        first_body.as_bytes(),
        "the previous body is byte-identical"
    );
    assert!(!with.versions[0].replaced_at.is_empty());
}

/// `mem_update` reports the body it replaced and names the read that returns it.
#[test]
fn mem_update_reports_the_body_it_replaced_and_calls_out_a_shrink() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("shrink", "leteo", "C:/workspace")
            .unwrap();
    }

    let long = "a".repeat(400);
    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "shrink",
                "title": "Grande",
                "content": long,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let updated = server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "id": saved.observation.id,
                "expected_project": "leteo",
                "content": "b".repeat(5),
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(updated.replaced_bytes, Some(400));
    let hint = updated.hint.expect("a shrink is called out");
    assert!(hint.contains("400"), "{hint}");
    assert!(hint.contains("include_history"), "{hint}");
}

/// A find/replace that outgrows the storage bound reports the cut from the text
/// it edited, which the caller never held.
///
/// Reading the cut from `params.content` — which is absent for a find/replace —
/// would report nothing and let the caller believe a body the store cut in half
/// was stored whole.
#[test]
fn a_replace_that_outgrows_the_bound_reports_the_cut() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    {
        let mut store = server.lock_store().unwrap();
        store
            .create_session("bound", "leteo", "C:/workspace")
            .unwrap();
    }
    let bound = server.lock_store().unwrap().max_observation_length();
    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "bound",
                "title": "Una memoria que crece",
                "content": "TOKEN",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;

    let updated = server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "id": saved.observation.id,
                "expected_project": "leteo",
                "find": "TOKEN",
                "replace": "x".repeat(bound + 1),
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_storage_cut(updated.storage_truncation, bound, "find/replace update");

    // And a replacement that fits reports nothing, the way a whole-body write
    // under the bound does. A second memory, because the first one's body is
    // now a wall of `x` and no span of it is unique.
    let small = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "bound",
                "title": "Una memoria que no crece",
                "content": "usa TOKEN aquí",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let short = server
        .mem_update(Parameters(
            serde_json::from_value(json!({
                "id": small.observation.id,
                "expected_project": "leteo",
                "find": "TOKEN",
                "replace": "otra cosa",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(
        short.storage_truncation.is_none(),
        "an edit under the bound is not a storage cut"
    );
}

/// A `byte_limit` below the size setting shrinks the answer and counts what it
/// dropped, so the caller can plan against a bound they asked for.
#[test]
fn mem_context_honours_a_byte_limit_below_the_size() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("limit.db"))).unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    for index in 0..80 {
        store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: format!("Memoria {index}"),
                content: "cuerpo ".repeat(80),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());

    let limit = 4_000_usize;
    let Json(answer) = server
        .mem_context(Parameters(ContextParams {
            project: Some("leteo".to_owned()),
            all_projects: false,
            scope: None,
            limit: Some(80),
            session_limit: 5,
            prompt_limit: 5,
            byte_limit: Some(limit),
        }))
        .unwrap();
    let serialized = serde_json::to_string(&answer).unwrap();
    assert!(
        serialized.len() <= limit,
        "the answer is {} bytes against the {limit} asked for",
        serialized.len()
    );
    assert!(
        answer.memories_omitted > 0,
        "the fixture has to make the bound drop something: {answer:?}"
    );
    assert!(
        !answer.byte_limit_unmet,
        "a bound above the envelope is met: {answer:?}"
    );
}

/// A `byte_limit` cannot raise the answer above the size setting: the setting is
/// the budget a person chose for this store, and one call is not the place to
/// overrule it.
#[test]
fn mem_context_does_not_grow_past_the_size_setting() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = Store::open(crate::store::StoreConfig::new(
        temp.path().join("setting.db"),
    ))
    .unwrap();
    store.create_session("s1", "leteo", "C:/repo").unwrap();
    // Sized to exceed the default `Full` budget, so a ceiling that ignored the
    // setting would answer with more.
    for index in 0..80 {
        store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: format!("Memoria {index} {}", "漢".repeat(140)),
                content: "漢".repeat(400),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }
    let server = LeteoMcpServer::with_options(Arc::new(Mutex::new(store)), McpOptions::default());
    let context = |byte_limit: Option<usize>| {
        let Json(answer) = server
            .mem_context(Parameters(ContextParams {
                project: Some("leteo".to_owned()),
                all_projects: false,
                scope: None,
                limit: Some(80),
                session_limit: 5,
                prompt_limit: 5,
                byte_limit,
            }))
            .unwrap();
        answer
    };

    let mut asked = context(Some(crate::settings::ContextSize::Deep.tool_bytes()));
    let natural = context(None);
    assert!(
        natural.memories_omitted > 0,
        "the fixture has to exceed the setting, or a ceiling above it would not show"
    );
    // The answer is the same one, and the only difference is the report that
    // the bound it asked for was reduced to the setting: the setting is a
    // number a person chose for this store, and a call above it is a clamp.
    let clamped = std::mem::take(&mut asked.clamped);
    assert_eq!(clamped.len(), 1, "{clamped:?}");
    assert_eq!(clamped[0].field, "byte_limit");
    assert_eq!(
        clamped[0].applied,
        crate::settings::ContextSize::Full.tool_bytes(),
        "the applied value is the setting's own budget"
    );
    // The same answer, less whatever the report itself displaced: the clamp is
    // carried inside the budget it reports, so at a boundary it can cost the
    // last listed title. What it can never do is add one, which is what a
    // ceiling that honoured the call's larger number would do.
    assert!(
        serde_json::to_string(&asked).unwrap().len()
            <= crate::settings::ContextSize::Full.tool_bytes(),
        "the clamped answer fits the setting's budget"
    );
    let ids = |lines: &[MemoryLineOutput]| lines.iter().map(|line| line.id).collect::<Vec<_>>();
    let detailed = |hits: &[SearchHit]| hits.iter().map(|hit| hit.id).collect::<Vec<_>>();
    assert_eq!(
        detailed(&asked.observations),
        detailed(&natural.observations)
    );
    let (asked_listed, natural_listed) =
        (ids(&asked.also_remembered), ids(&natural.also_remembered));
    assert!(
        natural_listed.starts_with(&asked_listed),
        "a byte_limit above the size setting adds nothing: {asked_listed:?} against {natural_listed:?}"
    );
    assert_eq!(
        asked.memories_omitted - natural.memories_omitted,
        natural_listed.len() - asked_listed.len(),
        "every title the report displaced is counted as omitted"
    );
}

/// A bound under the envelope every answer carries cannot be kept, and the
/// reply says so rather than reporting a bound it did not meet.
#[test]
fn mem_context_says_when_a_byte_limit_cannot_be_met() {
    let (_temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store
            .add_observation(AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: "Una memoria".to_owned(),
                content: "un cuerpo".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap();
    }

    let Json(answer) = server
        .mem_context(Parameters(ContextParams {
            project: Some("leteo".to_owned()),
            all_projects: false,
            scope: None,
            limit: None,
            session_limit: 5,
            prompt_limit: 5,
            byte_limit: Some(100),
        }))
        .unwrap();
    assert!(
        answer.byte_limit_unmet,
        "a bound under the envelope is reported, not quietly missed: {answer:?}"
    );
    assert!(
        answer.memories_omitted > 0,
        "everything droppable was dropped trying: {answer:?}"
    );
}

fn seeded_for_trimmed_replies() -> (tempfile::TempDir, LeteoMcpServer) {
    let (temp, server) = test_server(McpOptions::default());
    {
        let mut store = server.lock_store().unwrap();
        for project in ["leteo", "another-thing"] {
            store
                .create_session(project, project, &format!("C:/{project}"))
                .unwrap();
        }
        for (project, scope, title) in [
            ("leteo", "project", "The retry budget is three"),
            ("leteo", "personal", "My retry budget habit"),
            ("another-thing", "project", "The retry budget elsewhere"),
        ] {
            store
                .add_observation(AddObservation {
                    session_id: project.to_owned(),
                    kind: "decision".to_owned(),
                    title: title.to_owned(),
                    content: "attempts before giving up".to_owned(),
                    tool_name: None,
                    project: Some(project.to_owned()),
                    scope: scope.to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap();
        }
    }
    (temp, server)
}

fn search_payload(server: &LeteoMcpServer, value: serde_json::Value) -> serde_json::Value {
    let Json(found) = server
        .mem_search(Parameters(serde_json::from_value(value).unwrap()))
        .unwrap();
    serde_json::to_value(found).unwrap()
}

#[test]
fn a_search_result_carries_no_internal_id_and_no_score() {
    let (_temp, server) = seeded_for_trimmed_replies();
    let payload = search_payload(&server, json!({ "query": "retry budget" }));
    let results = payload["results"].as_array().unwrap();
    assert!(!results.is_empty(), "{payload}");
    for result in results {
        for gone in ["sync_id", "session_id", "rank"] {
            assert!(result.get(gone).is_none(), "{gone} is back: {result}");
        }
        assert!(
            result["id"].is_i64(),
            "the id is what every follow-up takes"
        );
    }
}

#[test]
fn a_search_result_names_its_project_only_when_the_reply_does_not() {
    let (_temp, server) = seeded_for_trimmed_replies();

    let own = search_payload(&server, json!({ "query": "retry budget" }));
    assert_eq!(own["project"], "leteo");
    for result in own["results"].as_array().unwrap() {
        assert!(
            result.get("project").is_none(),
            "the envelope already says leteo: {result}"
        );
    }

    let everywhere = search_payload(
        &server,
        json!({ "query": "retry budget", "all_projects": true }),
    );
    let other = everywhere["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|result| result["title"] == "The retry budget elsewhere")
        .expect("the other project's memory is found");
    assert_eq!(other["project"], "another-thing");
}

#[test]
fn a_search_result_names_its_scope_only_when_it_is_not_project() {
    let (_temp, server) = seeded_for_trimmed_replies();
    let payload = search_payload(&server, json!({ "query": "retry budget" }));
    for result in payload["results"].as_array().unwrap() {
        match result["title"].as_str().unwrap() {
            "My retry budget habit" => assert_eq!(result["scope"], "personal", "{result}"),
            _ => assert!(result.get("scope").is_none(), "{result}"),
        }
    }
    assert!(
        payload["results"]
            .as_array()
            .unwrap()
            .iter()
            .any(|result| result["title"] == "My retry budget habit"),
        "the personal memory was not found: {payload}"
    );
}

#[test]
fn getting_one_memory_still_carries_the_whole_record() {
    let (_temp, server) = seeded_for_trimmed_replies();
    let found = search_payload(&server, json!({ "query": "retry budget" }));
    let id = found["results"][0]["id"].as_i64().unwrap();
    let Json(whole) = server
        .mem_get_observation(Parameters(
            serde_json::from_value(json!({ "id": id })).unwrap(),
        ))
        .unwrap();
    let payload = serde_json::to_value(whole).unwrap();
    let observation = &payload["observation"];
    for kept in ["sync_id", "session_id", "scope", "project"] {
        assert!(observation.get(kept).is_some(), "{kept} is gone: {payload}");
    }
}

#[test]
fn a_save_reply_names_the_memory_without_repeating_it() {
    let (_temp, server) = test_server(McpOptions::default());
    seed_candidate_fillers(&server);
    let save = |value: serde_json::Value| {
        let Json(saved) = server
            .mem_save(Parameters(serde_json::from_value(value).unwrap()))
            .unwrap();
        serde_json::to_value(saved).unwrap()
    };

    let first = save(json!({
        "title": "The passive capture hash was taken before the redaction ran",
        "content": "The duplicate check therefore never matched what the store kept.",
        "topic_key": "capture/hash",
        "type": "discovery",
        "project": "leteo",
    }));
    let observation = first["observation"].as_object().unwrap();
    assert!(observation["id"].is_i64());
    assert_eq!(observation["type"], "discovery");
    assert_eq!(
        observation["title"],
        "The passive capture hash was taken before the redaction ran"
    );
    assert_eq!(observation["topic_key"], "capture/hash");
    let mut keys: Vec<&str> = observation.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["id", "title", "topic_key", "type"], "{first}");

    let second = save(json!({
        "title": "The passive capture hash was taken before redaction",
        "content": "The duplicate check therefore never matched what the store kept.",
        "project": "leteo",
    }));
    let candidates = second["candidates"].as_array().unwrap();
    assert!(!candidates.is_empty(), "{second}");
    for candidate in candidates {
        assert!(candidate.get("sync_id").is_none(), "{candidate}");
        assert!(candidate["judgment_id"].is_string());
    }
}

#[test]
fn a_candidate_from_a_trimmed_save_reply_can_still_be_judged() {
    let (_temp, server) = test_server(McpOptions::default());
    seed_candidate_fillers(&server);
    let save = |title: &str| {
        let Json(saved) = server
            .mem_save(Parameters(
                serde_json::from_value(json!({
                    "title": title,
                    "content": "The duplicate check therefore never matched what the store kept.",
                    "project": "leteo",
                }))
                .unwrap(),
            ))
            .unwrap();
        saved
    };
    save("The passive capture hash was taken before the redaction ran");
    let second = save("The passive capture hash was taken before redaction");
    let judgment_id = second
        .candidates
        .first()
        .map(|candidate| candidate.judgment_id.clone())
        .expect("a save with candidates names one to judge");

    let Json(judged) = server
        .mem_judge(Parameters(
            serde_json::from_value(json!({
                "judgment_id": judgment_id, "relation": "related",
            }))
            .unwrap(),
        ))
        .expect("the id from the reply is the one the store knows");
    assert_eq!(judged.status, "judged");
    assert_eq!(judged.relation, "related");
}

#[test]
fn a_save_reply_says_when_the_memory_it_names_is_not_active() {
    let (_temp, server) = test_server(McpOptions::default());
    let Json(saved) = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "title": "An ordinary memory",
                "content": "nothing unusual about it",
                "project": "leteo",
            }))
            .unwrap(),
        ))
        .unwrap();
    assert_eq!(saved.observation.state, "active");
    assert!(
        serde_json::to_value(&saved).unwrap()["observation"]
            .get("state")
            .is_none(),
        "absent when active"
    );
    let named = SavedMemory {
        state: "needs_review".to_owned(),
        ..saved.observation
    };
    assert_eq!(
        serde_json::to_value(named).unwrap()["state"],
        "needs_review"
    );
}

fn memory_in(session: &str, project: &str, title: &str, content: &str) -> AddObservation {
    AddObservation {
        session_id: session.to_owned(),
        kind: "decision".to_owned(),
        title: title.to_owned(),
        content: content.to_owned(),
        tool_name: None,
        project: Some(project.to_owned()),
        scope: "project".to_owned(),
        topic_key: None,
        prompt_sync_id: None,
    }
}

/// The state alone said a memory was due and not what to do about it.
#[test]
fn opening_a_due_memory_says_how_to_settle_it_and_then_stops_saying_so() {
    let (_temp, server) = test_server(McpOptions::default());
    let (due, replaced) = {
        let mut store = server.lock_store().unwrap();
        store.enroll_project("leteo").unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let mut save = |title: &str| {
            store
                .add_observation(AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "decision".to_owned(),
                    title: title.to_owned(),
                    content: format!("{title}, with its reasons"),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
        };
        let due = save("Cache the sessions in Redis");
        let replaced = save("Deploy from a laptop");
        let newer = save("Deploy from the pipeline");
        supersede(&mut store, &newer, &replaced);
        (due, replaced)
    };
    let hint = |id: i64| {
        server
            .mem_get_observation(Parameters(GetObservationParams {
                id,
                include_history: false,
            }))
            .unwrap()
            .0
            .hint
            .unwrap_or_default()
    };
    assert_eq!(hint(due.id), "", "not due yet");

    make_due(&server, due.id);
    make_due(&server, replaced.id);
    let said = hint(due.id);
    assert!(said.contains("mem_update"), "{said}");
    assert!(said.contains("mark_reviewed"), "{said}");
    assert!(
        !hint(replaced.id).contains("due for a reread"),
        "a replaced memory is not worth correcting"
    );

    server
        .mem_review(Parameters(
            serde_json::from_value(json!({
                "action": "mark_reviewed",
                "expected_project": "leteo",
                "observation_id": due.id,
            }))
            .unwrap(),
        ))
        .unwrap();
    assert_eq!(hint(due.id), "", "its next date is set");
}

fn make_due(server: &LeteoMcpServer, id: i64) {
    server
        .lock_store()
        .unwrap()
        .connection()
        .execute(
            "UPDATE observations SET review_after = datetime('now', '-1 day') WHERE id = ?1",
            [id],
        )
        .unwrap();
}

fn supersede(store: &mut Store, newer: &Observation, older: &Observation) {
    let relation = store
        .save_relation(crate::memory::model::SaveRelationParams {
            sync_id: crate::memory::normalize::sync_id("rel"),
            source_id: newer.sync_id.clone(),
            target_id: older.sync_id.clone(),
        })
        .unwrap();
    store
        .judge_relation(crate::memory::model::JudgeRelationParams {
            judgment_id: relation.sync_id,
            relation: crate::store::RELATION_SUPERSEDES.to_owned(),
            marked_by_actor: "agent".to_owned(),
            marked_by_kind: "agent".to_owned(),
            superseding_id: Some(newer.id),
            ..Default::default()
        })
        .unwrap();
}

#[test]
fn the_review_queue_is_the_detected_projects_and_not_the_stores() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("alpha".to_owned()),
        ..McpOptions::default()
    });
    let (mine, theirs) = {
        let mut store = server.lock_store().unwrap();
        store.create_session("sa", "alpha", "C:/alpha").unwrap();
        store.create_session("sb", "beta", "C:/beta").unwrap();
        let mut add = |session: &str, project: &str, title: &str| {
            store
                .add_observation(memory_in(session, project, title, "a body worth rereading"))
                .unwrap()
                .observation
                .id
        };
        let mine = vec![
            add("sa", "alpha", "First alpha decision"),
            add("sa", "alpha", "Second alpha decision"),
        ];
        let theirs = vec![
            add("sb", "beta", "First beta decision"),
            add("sb", "beta", "Second beta decision"),
            add("sb", "beta", "Third beta decision"),
        ];
        (mine, theirs)
    };
    for id in mine.iter().chain(&theirs) {
        make_due(&server, *id);
    }
    let review = |value: serde_json::Value| {
        server.mem_review(Parameters(serde_json::from_value(value).unwrap()))
    };

    let listed = review(json!({ "action": "list" })).unwrap().0;
    let mut ids: Vec<i64> = listed.observations.iter().map(|o| o.id).collect();
    ids.sort_unstable();
    assert_eq!(
        ids, mine,
        "only the detected project's memories: {listed:?}"
    );

    let paged = review(json!({ "action": "list", "limit": 1 })).unwrap().0;
    assert_eq!(
        paged.due_omitted, 1,
        "the count behind the page is this project's, as the opening block's is: {paged:?}"
    );

    let named = review(json!({ "action": "list", "project": "beta" }))
        .unwrap()
        .0;
    assert_eq!(named.count, theirs.len(), "a named project still wins");

    let Err(error) = review(json!({
        "action": "mark_reviewed",
        "observation_id": theirs[0],
        "expected_project": "alpha",
    })) else {
        panic!("a memory of another project cannot be marked reviewed");
    };
    assert_eq!(error_payload(&error)["error"]["code"], "project_mismatch");
    assert_eq!(
        server
            .lock_store()
            .unwrap()
            .count_review_due(Some("beta"))
            .unwrap(),
        3,
        "and the refusal left it due"
    );

    let Err(error) = review(json!({ "action": "mark_reviewed", "observation_id": mine[0] })) else {
        panic!("marking has to say which project the memory is expected in");
    };
    assert_eq!(error_payload(&error)["error"]["code"], "invalid_params");
}

#[test]
fn marking_a_memory_reviewed_names_it_and_carries_its_caveats_without_the_body() {
    let (_temp, server) = test_server(McpOptions::default());
    let older = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        let older = store
            .add_observation(memory_in(
                "s1",
                "leteo",
                "Tabs everywhere",
                &"the indentation decision ".repeat(220),
            ))
            .unwrap()
            .observation;
        let newer = store
            .add_observation(memory_in("s1", "leteo", "Spaces everywhere", "the new one"))
            .unwrap()
            .observation;
        supersede(&mut store, &newer, &older);
        older
    };
    assert!(older.content.len() >= 5_000, "the fixture has to overrun");
    make_due(&server, older.id);

    let marked = server
        .mem_review(Parameters(
            serde_json::from_value(json!({
                "action": "mark_reviewed",
                "observation_id": older.id,
                "expected_project": "leteo",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let observation = marked.observation.expect("the memory comes back");
    assert_eq!(observation.memory.id, older.id);
    assert_eq!(observation.memory.title, "Tabs everywhere");
    assert_eq!(observation.memory.kind, "decision");
    assert_eq!(
        observation.caveats.len(),
        1,
        "the list action says it was overturned, so this one does: {observation:?}"
    );
    let bytes = serde_json::to_vec(&observation).unwrap();
    assert!(
        bytes.len() < 300,
        "marking a reviewed memory echoed its body back in {} bytes: {}",
        bytes.len(),
        String::from_utf8_lossy(&bytes)
    );
}

#[test]
fn a_timeline_neighbour_that_was_overturned_says_so() {
    let (_temp, server) = test_server(McpOptions::default());
    let (older, focus) = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        let older = store
            .add_observation(memory_in("s1", "leteo", "Tabs everywhere", "the old rule"))
            .unwrap()
            .observation;
        let focus = store
            .add_observation(memory_in("s1", "leteo", "A later note", "the focus"))
            .unwrap()
            .observation;
        let newer = store
            .add_observation(memory_in(
                "s1",
                "leteo",
                "Spaces everywhere",
                "the new rule",
            ))
            .unwrap()
            .observation;
        supersede(&mut store, &newer, &older);
        (older, focus)
    };
    let timeline = server
        .mem_timeline(Parameters(
            serde_json::from_value(json!({ "observation_id": focus.id })).unwrap(),
        ))
        .unwrap()
        .0;
    let neighbour = timeline
        .before
        .iter()
        .find(|entry| entry.id == older.id)
        .expect("the older memory is the focus's neighbour");
    assert_eq!(neighbour.caveats.len(), 1, "{neighbour:?}");
    assert_eq!(neighbour.caveats[0].relation, "superseded_by");
    assert!(
        serde_json::to_value(&timeline).unwrap()["before"][0]
            .get("caveats")
            .is_some(),
        "carried on the neighbour itself"
    );
}

/// The neighbours after the focus are looked up with the ones before it, and a
/// lookup that stopped at the first list would leave these reading as current.
#[test]
fn a_timeline_neighbour_after_the_focus_that_was_overturned_says_so() {
    let (_temp, server) = test_server(McpOptions::default());
    let (focus, older) = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        let focus = store
            .add_observation(memory_in("s1", "leteo", "An earlier note", "the focus"))
            .unwrap()
            .observation;
        let older = store
            .add_observation(memory_in("s1", "leteo", "Tabs everywhere", "the old rule"))
            .unwrap()
            .observation;
        let newer = store
            .add_observation(memory_in(
                "s1",
                "leteo",
                "Spaces everywhere",
                "the new rule",
            ))
            .unwrap()
            .observation;
        supersede(&mut store, &newer, &older);
        (focus, older)
    };
    let timeline = server
        .mem_timeline(Parameters(
            serde_json::from_value(json!({ "observation_id": focus.id })).unwrap(),
        ))
        .unwrap()
        .0;
    let neighbour = timeline
        .after
        .iter()
        .find(|entry| entry.id == older.id)
        .expect("the older memory comes after the focus");
    assert_eq!(neighbour.caveats.len(), 1, "{neighbour:?}");
    assert_eq!(neighbour.caveats[0].relation, "superseded_by");
}

#[test]
fn a_timeline_neighbour_without_a_caveat_does_not_grow() {
    let (_temp, server) = test_server(McpOptions::default());
    let focus = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        store
            .add_observation(memory_in("s1", "leteo", "One", "a note"))
            .unwrap();
        store
            .add_observation(memory_in("s1", "leteo", "Two", "another note"))
            .unwrap()
            .observation
    };
    let timeline = serde_json::to_value(
        server
            .mem_timeline(Parameters(
                serde_json::from_value(json!({ "observation_id": focus.id })).unwrap(),
            ))
            .unwrap()
            .0,
    )
    .unwrap();
    assert!(
        timeline["before"][0].get("caveats").is_none(),
        "omitted when empty: {timeline}"
    );
}

#[test]
fn a_timeline_refuses_a_project_it_does_not_belong_to_and_says_so() {
    let (_temp, server) = test_server(McpOptions::default());
    let id = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/workspace").unwrap();
        store
            .add_observation(memory_in("s1", "leteo", "One", "a note"))
            .unwrap()
            .observation
            .id
    };
    let timeline = |project: &str| {
        server.mem_timeline(Parameters(
            serde_json::from_value(json!({ "observation_id": id, "project": project })).unwrap(),
        ))
    };
    assert!(timeline("leteo").is_ok());
    let Err(error) = timeline("other") else {
        panic!("a mismatched project is refused");
    };
    assert_eq!(error_payload(&error)["error"]["code"], "project_mismatch");

    let published = LeteoMcpServer::router()
        .list_all()
        .into_iter()
        .find(|tool| tool.name == "mem_timeline")
        .expect("mem_timeline is exposed")
        .input_schema["properties"]["project"]["description"]
        .as_str()
        .expect("the field is described")
        .to_owned();
    assert!(
        published.contains("project_mismatch") && !published.contains("ignored"),
        "the schema says what the handler does: {published}"
    );
}

#[test]
fn an_empty_search_whose_limit_is_past_the_cap_says_the_count_is_a_floor() {
    let temp = tempfile::tempdir().unwrap();
    let mut store =
        Store::open(crate::store::StoreConfig::new(temp.path().join("mcp.db"))).unwrap();
    store.create_session("s1", "other", "C:/other").unwrap();
    let cap = store.max_search_results();
    for index in 0..cap + 5 {
        store
            .add_observation(memory_in(
                "s1",
                "other",
                &format!("A note about zarandajas number {index}"),
                &format!("It speaks of zarandajas and nothing else, {index}."),
            ))
            .unwrap();
    }
    store.create_session("s2", "leteo", "C:/repo").unwrap();
    let server = LeteoMcpServer::with_options(
        Arc::new(Mutex::new(store)),
        McpOptions {
            default_project: Some("leteo".to_owned()),
            ..McpOptions::default()
        },
    );
    let reply = server
        .mem_search(Parameters(
            serde_json::from_value(json!({ "query": "zarandajas", "limit": cap * 3 })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(reply.count, 0, "{reply:?}");
    let said = reply.hint.unwrap_or_default();
    assert!(
        said.contains(&format!("{cap} or more elsewhere")),
        "the store stops at {cap}, so the count is a floor: {said}"
    );
}

fn open_hook_session(
    server: &LeteoMcpServer,
    session: &str,
    project: &str,
    directory: &std::path::Path,
) {
    let mut store = server.lock_store().unwrap();
    crate::hooks::run(
        &mut store,
        crate::hooks::HookEvent::SessionStart,
        &crate::hooks::HookInput {
            session_id: session.to_owned(),
            cwd: directory.to_string_lossy().into_owned(),
            project: Some(project.to_owned()),
            ..crate::hooks::HookInput::default()
        },
    )
    .unwrap();
}

/// Moves everything a session did, its start included, to `minutes` ago.
fn age_session(server: &LeteoMcpServer, session: &str, minutes: i64) {
    let store = server.lock_store().unwrap();
    for table in [
        "UPDATE sessions SET started_at = datetime('now', ?1) WHERE id = ?2",
        "UPDATE observations SET created_at = datetime('now', ?1) WHERE session_id = ?2",
        "UPDATE prompts SET created_at = datetime('now', ?1) WHERE session_id = ?2",
    ] {
        store
            .connection()
            .execute(
                table,
                rusqlite::params![format!("-{minutes} minutes"), session],
            )
            .unwrap();
    }
}

/// Each call writes a body of its own: an identical one would come back as the
/// memory already stored, in whatever session that one happened to be in, and
/// the assertion would be about the first save rather than this one.
fn save_without_session(server: &LeteoMcpServer) -> (String, Option<String>) {
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "title": format!("Where this lands {call}"),
                "content": format!("A save number {call} that names no session."),
                "project": "leteo",
                "capture_prompt": false,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let session = server
        .lock_store()
        .unwrap()
        .get_observation(saved.observation.id)
        .unwrap()
        .session_id;
    (session, saved.session_id)
}

#[test]
fn a_save_without_a_session_joins_the_one_the_hook_opened() {
    let directory = tempfile::tempdir().unwrap();
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    open_hook_session(&server, "agent-session", "leteo", directory.path());

    let (session, said) = save_without_session(&server);
    assert_eq!(session, "agent-session");
    assert_eq!(said.as_deref(), Some("agent-session"), "the reply names it");

    let summary = server
        .mem_session_summary(Parameters(
            serde_json::from_value(json!({
                "content": "Worked out where saves land",
                "project": "leteo",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(summary.session_id.as_deref(), Some("agent-session"));
    let store = server.lock_store().unwrap();
    assert_eq!(
        store
            .get_observation(summary.observation.id)
            .unwrap()
            .session_id,
        "agent-session"
    );
    assert!(
        store
            .get_session("agent-session")
            .unwrap()
            .ended_at
            .is_none(),
        "a summary attaches to the live session without ending it, so the \
         conversation's later prompts still land in an open one"
    );
}

/// The doors beside `mem_save` that also take no session: a subagent's passive
/// capture and a recorded prompt. They went to the manual session while the
/// save beside them joined the conversation, so the two halves of one turn were
/// filed under different sessions.
#[test]
fn a_passive_capture_and_a_prompt_without_a_session_join_the_one_the_hook_opened() {
    let directory = tempfile::tempdir().unwrap();
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    open_hook_session(&server, "agent-session", "leteo", directory.path());

    let captured = server
        .mem_capture_passive(Parameters(
            serde_json::from_value(json!({
                "content": "## Key Learnings\n- a capture that names no session joins the live one",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(captured.saved, 1);
    assert_eq!(captured.session_id.as_deref(), Some("agent-session"));

    let prompt = server
        .mem_save_prompt(Parameters(
            serde_json::from_value(json!({
                "content": "What did the subagent learn?",
                "project": "leteo",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(prompt.prompt.session_id, "agent-session");

    let store = server.lock_store().unwrap();
    let filed_under: String = store
        .connection()
        .query_row(
            "SELECT session_id FROM observations WHERE title <> '' ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(filed_under, "agent-session");
}

#[test]
fn a_save_without_a_session_falls_back_to_the_manual_one_when_nothing_is_live() {
    let directory = tempfile::tempdir().unwrap();
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });

    let (session, said) = save_without_session(&server);
    assert_eq!(session, "manual-save-leteo", "no session at all");
    assert_eq!(said.as_deref(), Some("manual-save-leteo"));

    open_hook_session(&server, "stale", "leteo", directory.path());
    age_session(
        &server,
        "stale",
        crate::store::PROMPT_ATTRIBUTION_MINUTES + 1,
    );
    assert_eq!(
        save_without_session(&server).0,
        "manual-save-leteo",
        "stale"
    );

    open_hook_session(&server, "finished", "leteo", directory.path());
    server
        .lock_store()
        .unwrap()
        .end_session("finished", None)
        .unwrap();
    assert_eq!(
        save_without_session(&server).0,
        "manual-save-leteo",
        "ended"
    );

    open_hook_session(&server, "elsewhere", "other-project", directory.path());
    assert_eq!(
        save_without_session(&server).0,
        "manual-save-leteo",
        "another project's live session is not this project's"
    );
}

/// The uses recorded after the first `seen`, as `(kind, session)`.
fn uses_after(server: &LeteoMcpServer, seen: usize) -> Vec<(String, String)> {
    let rows = server.lock_store().unwrap().memory_use_rows();
    rows.into_iter()
        .skip(seen)
        .map(|(session, _, kind)| (kind, session))
        .collect()
}

/// Searches one memory and fetches it, and answers what was recorded for both.
fn read_and_record(server: &LeteoMcpServer, id: i64, search: serde_json::Value) -> [String; 2] {
    let seen = server.lock_store().unwrap().memory_use_rows().len();
    let found = server
        .mem_search(Parameters(serde_json::from_value(search).unwrap()))
        .unwrap()
        .0;
    assert_eq!(found.count, 1, "{found:?}");
    server
        .mem_get_observation(Parameters(
            serde_json::from_value(json!({ "id": id })).unwrap(),
        ))
        .unwrap();
    let recorded = uses_after(server, seen);
    let [(searched, by_search), (fetched, by_fetch)] = recorded.as_slice() else {
        panic!("one search and one fetch: {recorded:?}");
    };
    assert_eq!((searched.as_str(), fetched.as_str()), ("search", "fetch"));
    [by_search.clone(), by_fetch.clone()]
}

/// A search and the fetch that follows it are recorded under one session.
///
/// Searches were recorded with an empty one, so nothing could tell which of
/// them led to the memory an agent then read.
#[test]
fn a_search_and_a_fetch_are_recorded_under_the_session_the_hook_opened() {
    let directory = tempfile::tempdir().unwrap();
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    let save = |project: &str, title: &str| {
        let session = manual_session_id(project);
        let mut store = server.lock_store().unwrap();
        store.create_session(&session, project, "C:/repo").unwrap();
        store
            .add_observation(AddObservation {
                session_id: session,
                kind: "discovery".to_owned(),
                title: title.to_owned(),
                content: "El cuerpo de la memoria.".to_owned(),
                project: Some(project.to_owned()),
                scope: "project".to_owned(),
                tool_name: None,
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation
            .id
    };
    let id = save("leteo", "Zarandajas del colector");
    save("otro", "Cachivaches del almacén");
    let ask = || json!({ "query": "zarandajas" });
    let none = [String::new(), String::new()];

    assert_eq!(read_and_record(&server, id, ask()), none, "only synthetic");

    open_hook_session(&server, "stale", "leteo", directory.path());
    age_session(
        &server,
        "stale",
        crate::store::PROMPT_ATTRIBUTION_MINUTES + 1,
    );
    assert_eq!(read_and_record(&server, id, ask()), none, "stale");

    open_hook_session(&server, "finished", "leteo", directory.path());
    server
        .lock_store()
        .unwrap()
        .end_session("finished", None)
        .unwrap();
    assert_eq!(read_and_record(&server, id, ask()), none, "ended");

    open_hook_session(&server, "agent-session", "leteo", directory.path());
    // Opened last, so it is the more recent one: a lookup by the project that was
    // searched would answer this session.
    open_hook_session(&server, "elsewhere", "otro", directory.path());
    let live = ["agent-session".to_owned(), "agent-session".to_owned()];
    for search in [
        ask(),
        json!({ "query": "zarandajas", "all_projects": true }),
        json!({ "query": "cachivaches", "project": "otro" }),
    ] {
        assert_eq!(
            read_and_record(&server, id, search.clone()),
            live,
            "{search}"
        );
    }
}

#[test]
fn the_session_a_save_joins_is_the_latest_active_one_and_never_a_manual_one() {
    let directory = tempfile::tempdir().unwrap();
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    assert_eq!(save_without_session(&server).0, "manual-save-leteo");
    assert_eq!(
        save_without_session(&server).0,
        "manual-save-leteo",
        "the manual session is active now and is still not a conversation"
    );

    open_hook_session(&server, "older", "leteo", directory.path());
    open_hook_session(&server, "newer", "leteo", directory.path());
    age_session(&server, "older", 20);
    age_session(&server, "newer", 5);
    assert_eq!(save_without_session(&server).0, "newer");

    // Activity is the latest of the start, a memory and a prompt: a session
    // opened long ago that was just prompted is the live one.
    age_session(&server, "older", 600);
    server
        .lock_store()
        .unwrap()
        .add_prompt(AddPrompt {
            session_id: "older".to_owned(),
            content: "still here".to_owned(),
            project: Some("leteo".to_owned()),
        })
        .unwrap();
    age_session(&server, "newer", 25);
    assert_eq!(save_without_session(&server).0, "older");
}

#[test]
fn a_save_that_names_its_session_is_not_told_the_name_back() {
    let directory = tempfile::tempdir().unwrap();
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    open_hook_session(&server, "mine", "leteo", directory.path());
    open_hook_session(&server, "live", "leteo", directory.path());
    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "mine",
                "title": "Named",
                "content": "Names its session.",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(saved.session_id, None);
    let store = server.lock_store().unwrap();
    assert_eq!(
        store
            .get_observation(saved.observation.id)
            .unwrap()
            .session_id,
        "mine"
    );
}

fn stored_directory(server: &LeteoMcpServer, id: i64) -> Option<String> {
    server
        .lock_store()
        .unwrap()
        .get_observation(id)
        .unwrap()
        .directory
}

#[test]
fn a_save_records_the_directory_its_own_reply_reports() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "title": "Where from",
                "content": "A save that names no session.",
                "capture_prompt": false,
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;

    let told = saved.project_context.project_path.clone();
    assert!(told.is_some(), "the fixture has to be told a directory");
    assert_eq!(
        stored_directory(&server, saved.observation.id),
        told,
        "the row keeps the directory the reply told the agent"
    );
    let session = server
        .lock_store()
        .unwrap()
        .get_observation(saved.observation.id)
        .unwrap()
        .session_id;
    let opened = server
        .lock_store()
        .unwrap()
        .get_session(&session)
        .unwrap()
        .directory;

    let again = server
        .mem_session_summary(Parameters(
            serde_json::from_value(json!({
                "content": "Where the summary came from",
                "project": "leteo",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(
        stored_directory(&server, again.observation.id),
        again.project_context.project_path
    );
    assert_eq!(
        server
            .lock_store()
            .unwrap()
            .get_session(&session)
            .unwrap()
            .directory,
        opened,
        "a later save does not rewrite where the session opened"
    );
}

#[test]
fn a_save_into_a_named_session_records_that_sessions_directory() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    open_hook_session(&server, "in-first", "leteo", first.path());
    open_hook_session(&server, "in-second", "leteo", second.path());

    let mut stored = Vec::new();
    for session in ["in-first", "in-second"] {
        let saved = server
            .mem_save(Parameters(
                serde_json::from_value(json!({
                    "session_id": session,
                    "title": format!("From {session}"),
                    "content": format!("Saved into {session}."),
                }))
                .unwrap(),
            ))
            .unwrap()
            .0;
        let opened = server
            .lock_store()
            .unwrap()
            .get_session(session)
            .unwrap()
            .directory;
        assert!(!opened.is_empty());
        assert_eq!(
            stored_directory(&server, saved.observation.id),
            Some(opened.clone())
        );
        stored.push(opened);
    }
    assert_ne!(stored[0], stored[1], "two directories, told apart");
}

#[test]
fn only_reading_one_memory_whole_names_where_it_was_written() {
    let directory = tempfile::tempdir().unwrap();
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    open_hook_session(&server, "mine", "leteo", directory.path());
    let saved = server
        .mem_save(Parameters(
            serde_json::from_value(json!({
                "session_id": "mine",
                "title": "Placed memory",
                "content": "Findable by the word placed.",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    let opened = server
        .lock_store()
        .unwrap()
        .get_session("mine")
        .unwrap()
        .directory;

    let read = server
        .mem_get_observation(Parameters(
            serde_json::from_value(json!({ "id": saved.observation.id })).unwrap(),
        ))
        .unwrap()
        .0;
    assert_eq!(read.directory.as_deref(), Some(opened.as_str()));

    let listed = serde_json::to_string(
        &server
            .mem_search(Parameters(
                serde_json::from_value(json!({ "query": "placed", "project": "leteo" })).unwrap(),
            ))
            .unwrap()
            .0,
    )
    .unwrap();
    assert!(listed.contains("Placed memory"), "{listed}");
    assert!(
        !listed.contains("\"directory\""),
        "a path on every hit is the reply size a listing is bounded against: {listed}"
    );
}

#[test]
fn every_tool_that_picks_a_session_for_the_caller_says_how() {
    let published = format!("{} minutes", crate::store::PROMPT_ATTRIBUTION_MINUTES);
    for name in [
        "mem_save",
        "mem_save_prompt",
        "mem_session_summary",
        "mem_capture_passive",
    ] {
        let tool = LeteoMcpServer::router()
            .list_all()
            .into_iter()
            .find(|tool| tool.name == name)
            .unwrap();
        let said = tool.input_schema["properties"]["session_id"]["description"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        assert!(said.contains(&published), "{name}: {said:?}");
        assert!(said.contains("share"), "{name}: {said:?}");
    }
}

/// `unwrap_or_default` on the lookup answered every one of these as if nothing
/// had been said against any memory, so an overturned neighbour read as current.
///
/// The lookup is made to fail by giving the memory that was overturned a title
/// the lookup cannot read as text, and moving it out of the session the
/// timeline shows. Every listing hides an overturned memory, so none of the
/// tools' own queries reads it; only the lookup of caveats meets it. Denying
/// the whole relations table instead would also fail the queries that hide
/// superseded memories, which would test a different failure.
#[test]
fn a_tool_whose_caveat_lookup_failed_says_so_and_still_answers() {
    let (_temp, server) = test_server(McpOptions {
        default_project: Some("leteo".to_owned()),
        ..McpOptions::default()
    });
    let (old, new) = an_overturned_memory(
        &server,
        "decision",
        "The method we used before",
        "We used the old method.",
    );
    let unread = crate::recall::CAVEATS_UNREAD_HINT;
    let call = |server: &LeteoMcpServer| {
        let searched = server
            .mem_search(Parameters(
                serde_json::from_value(json!({ "query": "newer decision" })).unwrap(),
            ))
            .unwrap()
            .0;
        let context = server
            .mem_context(Parameters(
                serde_json::from_value(json!({ "project": "leteo" })).unwrap(),
            ))
            .unwrap()
            .0;
        let reviewed = server
            .mem_review(Parameters(
                serde_json::from_value(json!({ "action": "list", "limit": 20 })).unwrap(),
            ))
            .unwrap()
            .0;
        let timeline = server
            .mem_timeline(Parameters(
                serde_json::from_value(json!({ "observation_id": new.id })).unwrap(),
            ))
            .unwrap()
            .0;
        let read = server
            .mem_get_observation(Parameters(
                serde_json::from_value(json!({ "id": new.id })).unwrap(),
            ))
            .unwrap()
            .0;
        let saved = server
            .mem_save(Parameters(
                serde_json::from_value(json!({
                    "title": "The newer decision",
                    "content": "Changed course.",
                    "type": "decision",
                }))
                .unwrap(),
            ))
            .unwrap()
            .0;
        (searched, context, reviewed, timeline, read, saved)
    };
    {
        let store = server.lock_store().unwrap();
        store
            .connection()
            .execute(
                "UPDATE observations SET review_after = datetime('now', '-1 day') WHERE id = ?1",
                rusqlite::params![new.id],
            )
            .unwrap();
    }

    let (searched, context, reviewed, timeline, read, saved) = call(&server);
    assert_eq!(searched.hint, None);
    assert_eq!(context.hint, None);
    assert_eq!(reviewed.hint, None);
    assert_eq!(timeline.hint, None);
    assert_eq!(read.hint.as_deref(), Some(crate::mcp::output::DUE_HINT));
    assert_eq!(saved.hint, None);

    {
        let mut store = server.lock_store().unwrap();
        store.create_session("s2", "leteo", "C:/repo").unwrap();
        // The indexing triggers hand the title to functions that refuse a blob,
        // which would fail the write itself rather than leave a title only the
        // lookup trips over.
        store
            .connection()
            .execute_batch(
                "DROP TRIGGER obs_exact_update;
                 DROP TRIGGER obs_fts_update;
                 DROP TRIGGER obs_stems_update;
                 DROP TRIGGER obs_stems_identifiers;",
            )
            .unwrap();
        store
            .connection()
            .execute(
                "UPDATE observations SET session_id = 's2', title = CAST(title AS BLOB)
                 WHERE id = ?1",
                rusqlite::params![old.id],
            )
            .unwrap();
        assert!(
            store
                .caveats_for(std::slice::from_ref(&new.sync_id))
                .is_err(),
            "the lookup this test is about has to fail for the rest to mean anything"
        );
    }

    let (searched, context, reviewed, timeline, read, saved) = call(&server);
    for (tool, hint) in [
        ("mem_search", &searched.hint),
        ("mem_context", &context.hint),
        ("mem_review", &reviewed.hint),
        ("mem_timeline", &timeline.hint),
        ("mem_get_observation", &read.hint),
        ("mem_save", &saved.hint),
    ] {
        assert!(
            hint.as_deref().is_some_and(|said| said.contains(unread)),
            "{tool} must say its caveats could not be read: {hint:?}"
        );
    }
    assert_eq!(searched.results.len(), 1, "{searched:?}");
    assert_eq!(timeline.focus.id, new.id);
    assert_eq!(read.observation.id, new.id);
    assert_eq!(saved.status, "deduplicated");
    let rendered = serde_json::to_value(&timeline).unwrap();
    assert!(
        rendered["hint"].as_str().is_some(),
        "the note is on the wire: {rendered}"
    );
}

fn standing_in(project: &str, path: &str) -> ProjectDetection {
    ProjectDetection {
        project: project.to_owned(),
        source: crate::project::SOURCE_GIT_REMOTE.to_owned(),
        path: path.to_owned(),
        available_projects: Vec::new(),
        warning: None,
        error_hint: None,
    }
}

/// A project the store knows and that has no live session, so a save naming it
/// opens its manual session rather than joining a conversation.
fn known_and_idle(store: &mut Store, project: &str, directory: &str) {
    let id = format!("ended-{project}");
    store
        .create_declared_session(&id, project, directory)
        .unwrap();
    store.end_session(&id, None).unwrap();
}

/// A save filed under another project from inside a repository does not make
/// the repository look renamed.
///
/// The manual session the save opened used to record the directory the server
/// was standing in, under the project the save named. The drift gate reads that
/// as "this directory used to be called that", so on a real store one such save
/// had every later write that named no project refused, seven months on, with
/// 331 sessions in the directory under the name it resolves to.
#[test]
fn a_save_filed_under_another_project_does_not_rename_the_directory() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    known_and_idle(&mut store, "elsewhere", "C:/elsewhere");

    let crossed = server
        .write_session_in(
            &mut store,
            Some("elsewhere".to_owned()),
            ProjectChoice::default(),
            standing_in("here", "C:/here"),
        )
        .expect("a known project can be named from anywhere");
    assert_eq!(crossed.project, "elsewhere");
    assert_eq!(
        store.get_session(&crossed.id).unwrap().directory,
        "",
        "the bucket of another project is not something that happened here"
    );

    let silent = server
        .write_session_in(
            &mut store,
            None,
            ProjectChoice::default(),
            standing_in("here", "C:/here"),
        )
        .expect("the directory still resolves to one project and nothing says otherwise");
    assert_eq!(silent.project, "here");
    assert_eq!(
        store.get_session(&silent.id).unwrap().directory,
        "C:/here",
        "a save under the project the directory resolves to still records it"
    );
}

/// Answering a drift refusal with the detected name, the reason and the token
/// settles it: the next write that names nothing is not asked again.
///
/// Before this the refusal had no exit for two projects that really are two.
/// Naming the detected side passed and changed nothing, so the row behind the
/// question stayed, and the one remedy the message offered was to merge them.
#[test]
fn choosing_the_detected_project_with_the_token_stops_the_question() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    store
        .create_session("planted", "elsewhere", "C:/here")
        .unwrap();
    store.end_session("planted", None).unwrap();

    let refused = server
        .write_session_in(
            &mut store,
            None,
            ProjectChoice::default(),
            standing_in("here", "C:/here"),
        )
        .err()
        .expect("the planted row makes the directory look renamed");
    let payload = error_payload(&refused);
    assert_eq!(payload["error"]["code"], "ambiguous_project");
    let token = payload["recovery_token"].as_str().unwrap().to_owned();

    let stale = server
        .write_session_in(
            &mut store,
            Some("here".to_owned()),
            ProjectChoice {
                reason: Some(SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT.to_owned()),
                recovery_token: Some("rec-0000000000000000".to_owned()),
            },
            standing_in("here", "C:/here"),
        )
        .err()
        .expect("a token this refusal did not issue settles nothing");
    assert_eq!(
        error_payload(&stale)["error"]["code"],
        "invalid_recovery_token"
    );
    assert_eq!(
        store.get_session("planted").unwrap().directory,
        "C:/here",
        "and a refused answer leaves the evidence where it was"
    );

    let chosen = server
        .write_session_in(
            &mut store,
            Some("here".to_owned()),
            ProjectChoice {
                reason: Some(SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT.to_owned()),
                recovery_token: Some(token),
            },
            standing_in("here", "C:/here"),
        )
        .expect("the person's answer is accepted");
    assert_eq!(chosen.project, "here");

    let planted = store.get_session("planted").unwrap();
    assert_eq!(
        (planted.project.as_str(), planted.directory.as_str()),
        ("elsewhere", ""),
        "the session keeps its project and loses only the claim that it was opened here"
    );
    let silent = server
        .write_session_in(
            &mut store,
            None,
            ProjectChoice::default(),
            standing_in("here", "C:/here"),
        )
        .expect("the question was answered once and is not asked again");
    assert_eq!(silent.project, "here");
}

/// Naming the detected project with no token still passes and still settles
/// nothing, because `mem_update` can send no token and must not be left with an
/// error it cannot clear.
#[test]
fn naming_the_detected_project_without_a_token_settles_nothing() {
    let (_temp, server) = test_server(McpOptions::default());
    let mut store = server.lock_store().unwrap();
    store
        .create_session("planted", "elsewhere", "C:/here")
        .unwrap();
    store.end_session("planted", None).unwrap();

    let named = server
        .write_session_in(
            &mut store,
            Some("here".to_owned()),
            ProjectChoice::default(),
            standing_in("here", "C:/here"),
        )
        .expect("a named side resolves the drift for this one write");
    assert_eq!(named.project, "here");
    assert_eq!(store.get_session("planted").unwrap().directory, "C:/here");
}

/// `mem_compare` takes two ids, and the same id twice is one memory.
///
/// The refusal is the store's, so this drives the tool door onto it: a judged
/// `supersedes` filed here would hide the memory from search and from the
/// context, and the reply has to name `not_conflict` so the next call is the
/// corrected one rather than a second guess.
#[test]
fn mem_compare_refuses_a_memory_compared_against_itself() {
    let (_temp, server) = test_server(McpOptions::default());
    let memory = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: "Cache layer".to_owned(),
                content: "the cache is Redis".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation
    };

    let refusal = match server.mem_compare(Parameters(
        serde_json::from_value(json!({
            "memory_id_a": memory.id,
            "memory_id_b": memory.id,
            "relation": "supersedes",
        }))
        .unwrap(),
    )) {
        Ok(_) => panic!("a memory is not a pair"),
        Err(refusal) => refusal,
    };
    let reply = serde_json::to_value(&refusal).unwrap();
    let text = reply["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("the refusal lost its text: {reply}"));
    assert!(
        text.contains("invalid_params") && text.contains("not_conflict"),
        "a refusal has to keep its code and name the answer: {text}"
    );

    let store = server.lock_store().unwrap();
    assert_eq!(
        store
            .recent_observations(Some("leteo"), None, false)
            .unwrap()
            .len(),
        1,
        "the memory is still reachable"
    );
}

/// A no-op is still an answer about a pair, so the same two rules hold on it.
///
/// `mem_compare` returned before the store's checks, so `not_conflict` between
/// one memory and itself was accepted while every verb that writes a row
/// refused it. The pair is the caller's mistake on either answer.
#[test]
fn mem_compare_refuses_a_self_pair_on_a_no_op_verdict_too() {
    let (_temp, server) = test_server(McpOptions::default());
    let memory = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        store
            .add_observation(crate::memory::model::AddObservation {
                session_id: "s1".to_owned(),
                kind: "discovery".to_owned(),
                title: "Cache layer".to_owned(),
                content: "the cache is Redis".to_owned(),
                tool_name: None,
                project: Some("leteo".to_owned()),
                scope: "project".to_owned(),
                topic_key: None,
                prompt_sync_id: None,
            })
            .unwrap()
            .observation
    };

    let refusal = match server.mem_compare(Parameters(
        serde_json::from_value(json!({
            "memory_id_a": memory.id,
            "memory_id_b": memory.id,
            "relation": "not_conflict",
        }))
        .unwrap(),
    )) {
        Ok(_) => panic!("one memory is not a pair, whatever the verdict"),
        Err(refusal) => refusal,
    };
    let reply = serde_json::to_value(&refusal).unwrap();
    let text = reply["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("the refusal lost its text: {reply}"));
    assert!(text.contains("invalid_params"), "{text}");
}

/// A verdict filed against a deleted memory would outlive the text.
///
/// `mem_compare` read both ids without asking whether either was live, so it
/// filed a relation about a memory `mem_update`, `mem_pin` and `mem_review`
/// answer `observation_deleted` for. The caveat then showed beside a memory
/// that no longer exists.
#[test]
fn mem_compare_refuses_a_deleted_memory() {
    let (_temp, server) = test_server(McpOptions::default());
    let (kept, gone) = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let save = |store: &mut crate::store::Store, title: &str| {
            store
                .add_observation(crate::memory::model::AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "decision".to_owned(),
                    title: title.to_owned(),
                    content: "un cuerpo".to_owned(),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
        };
        let kept = save(&mut store, "La que se queda");
        let gone = save(&mut store, "La que se borra");
        store.delete_observation(gone.id, None, false).unwrap();
        (kept, gone)
    };

    for relation in ["related", "not_conflict", "supersedes"] {
        let refusal = match server.mem_compare(Parameters(
            serde_json::from_value(json!({
                "memory_id_a": kept.id,
                "memory_id_b": gone.id,
                "relation": relation,
            }))
            .unwrap(),
        )) {
            Ok(_) => panic!("{relation}: a deleted memory is not an end"),
            Err(refusal) => refusal,
        };
        let reply = serde_json::to_value(&refusal).unwrap();
        let text = reply["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("the refusal lost its text: {reply}"));
        assert!(
            text.contains("observation_deleted") && text.contains(&gone.id.to_string()),
            "{relation}: the refusal has to say which memory is deleted: {text}"
        );
    }

    let store = server.lock_store().unwrap();
    assert_eq!(
        store
            .count_relations(crate::memory::model::ListRelationsOptions {
                project: Some("leteo".to_owned()),
                ..crate::memory::model::ListRelationsOptions::default()
            })
            .unwrap(),
        0,
        "no relation was filed about it"
    );
}

/// A replacement reply names both integer ids, in the direction the door takes.
#[test]
fn mem_compare_names_which_memory_a_replacement_hides() {
    let (_temp, server) = test_server(McpOptions::default());
    let (older, newer) = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let save = |store: &mut crate::store::Store, title: &str, body: &str| {
            store
                .add_observation(crate::memory::model::AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "decision".to_owned(),
                    title: title.to_owned(),
                    content: body.to_owned(),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
        };
        let older = save(&mut store, "Tres reintentos", "tres intentos");
        let newer = save(&mut store, "Cinco reintentos", "cinco intentos");
        (older, newer)
    };

    let compared = server
        .mem_compare(Parameters(
            serde_json::from_value(json!({
                "memory_id_a": newer.id,
                "memory_id_b": older.id,
                "relation": "supersedes",
            }))
            .unwrap(),
        ))
        .unwrap()
        .0;
    assert!(compared.sync_id.is_some(), "a verdict files a relation");
    assert_eq!(compared.superseding_id, Some(newer.id));
    assert_eq!(
        compared.superseded_id,
        Some(older.id),
        "memory_id_b is the one the reply says was replaced"
    );

    let store = server.lock_store().unwrap();
    let live: Vec<i64> = store
        .recent_observations(Some("leteo"), None, false)
        .unwrap()
        .into_iter()
        .map(|memory| memory.id)
        .collect();
    assert_eq!(
        live,
        vec![newer.id],
        "and that is the memory the hiding rule actually hides"
    );
}

/// A `session_id` on a verdict is provenance, and provenance has to exist.
#[test]
fn mem_judge_refuses_a_session_that_does_not_exist() {
    let (_temp, server) = test_server(McpOptions::default());
    let relation = {
        let mut store = server.lock_store().unwrap();
        store.create_session("s1", "leteo", "C:/repo").unwrap();
        let save = |store: &mut crate::store::Store, title: &str| {
            store
                .add_observation(crate::memory::model::AddObservation {
                    session_id: "s1".to_owned(),
                    kind: "decision".to_owned(),
                    title: title.to_owned(),
                    content: "un cuerpo".to_owned(),
                    tool_name: None,
                    project: Some("leteo".to_owned()),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                })
                .unwrap()
                .observation
        };
        let first = save(&mut store, "Uno");
        let second = save(&mut store, "Dos");
        // A pending row, as the save-time scan files one.
        store
            .save_relation(crate::memory::model::SaveRelationParams {
                sync_id: "rel-pending".to_owned(),
                source_id: first.sync_id,
                target_id: second.sync_id,
            })
            .unwrap();
        "rel-pending".to_owned()
    };

    let refusal = match server.mem_judge(Parameters(
        serde_json::from_value(json!({
            "judgment_id": relation,
            "relation": "related",
            "session_id": "nope",
        }))
        .unwrap(),
    )) {
        Ok(_) => panic!("a verdict cannot cite a session nothing holds"),
        Err(refusal) => refusal,
    };
    let reply = serde_json::to_value(&refusal).unwrap();
    let text = reply["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("the refusal lost its text: {reply}"));
    assert!(
        text.contains("session_not_found") && text.contains("nope"),
        "{text}"
    );
}

/// A silent save in a repository whose name another one holds is filed under a
/// name of its own, and the reply says why rather than moving the memories in
/// silence (#500).
#[test]
fn a_save_in_a_repository_whose_name_is_taken_is_filed_under_its_owner() {
    let (temp, server) = test_server(McpOptions::default());
    let acme = temp.path().join("x-api");
    let otra = temp.path().join("y-api");
    for (root, remote) in [
        (&acme, "https://github.com/acme/api.git"),
        (&otra, "https://github.com/otra/api.git"),
    ] {
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(
            root.join(".git").join("config"),
            format!("[remote \"origin\"]\n\turl = {remote}\n"),
        )
        .unwrap();
    }
    let detection = ProjectDetection {
        project: "api".to_owned(),
        source: crate::project::SOURCE_GIT_REMOTE.to_owned(),
        path: otra.to_string_lossy().into_owned(),
        available_projects: Vec::new(),
        warning: None,
        error_hint: None,
    };
    let mut store = server.lock_store().unwrap();
    store
        .create_session_with_remote(
            "earlier",
            "api",
            &acme.to_string_lossy(),
            "github.com/acme/api",
        )
        .unwrap();

    let context = server
        .write_session_in(&mut store, None, ProjectChoice::default(), detection)
        .expect("a collision is settled, not refused");

    assert_eq!(context.project, "otra-api");
    assert_eq!(
        context.envelope.project_source,
        crate::project::SOURCE_REMOTE_QUALIFIED
    );
    assert!(
        context
            .envelope
            .project_note
            .as_deref()
            .is_some_and(|note| note.contains("github.com/acme/api")),
        "the reply names the repository that holds the plain name: {:?}",
        context.envelope.project_note
    );
    assert_eq!(
        store.get_session(&context.id).unwrap().remote,
        "github.com/otra/api"
    );
}

#[test]
fn a_search_and_a_fetch_each_leave_their_ids_as_uses() {
    let (_temp, server) = seeded_for_trimmed_replies();
    let found = search_payload(&server, json!({ "query": "retry budget" }));
    let page: Vec<i64> = found["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| result["id"].as_i64().unwrap())
        .collect();
    assert!(!page.is_empty(), "{found}");

    let fetched = page[0];
    server
        .mem_get_observation(Parameters(
            serde_json::from_value(json!({ "id": fetched })).unwrap(),
        ))
        .unwrap();

    let rows = server.lock_store().unwrap().memory_use_rows();
    let of_kind = |kind: &str| -> Vec<i64> {
        rows.iter()
            .filter(|(_, _, found)| found == kind)
            .map(|(_, id, _)| *id)
            .collect()
    };
    let mut searched = of_kind("search");
    searched.sort_unstable();
    let mut expected = page.clone();
    expected.sort_unstable();
    assert_eq!(searched, expected, "{rows:?}");
    assert_eq!(of_kind("fetch"), vec![fetched], "{rows:?}");
    assert!(
        rows.iter().all(|(session, _, _)| session == "leteo"),
        "the search and the fetch belong to the live session: {rows:?}"
    );
}
