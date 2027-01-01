//! Checks the shipped plugin bundles against the binary they drive.
//!
//! These files are data, so nothing else would catch a hook event that was
//! renamed, a manifest that stopped being valid JSON, or a marketplace entry
//! pointing at a directory that no longer exists.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The bundles that ship lifecycle hooks and a memory skill.
///
/// Named once here rather than at each loop, because the four places that
/// iterate them were four places to forget a new one — which is how a third
/// bundle can ship with nothing checking it at all.
const BUNDLES: &[&str] = &["claude-code", "codex", "zcode"];

/// Every event `leteo hook` accepts, as declared by the CLI.
const HOOK_EVENTS: &[&str] = &[
    "session-start",
    "post-compaction",
    "user-prompt-submit",
    "subagent-stop",
    "session-stop",
];

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_json(path: &Path) -> Value {
    let content = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&content)
        .unwrap_or_else(|error| panic!("{} is not valid JSON: {error}", path.display()))
}

/// Walks every `command` string inside a hooks manifest.
fn hook_commands(manifest: &Value) -> Vec<String> {
    let mut commands = Vec::new();
    let events = manifest["hooks"]
        .as_object()
        .expect("a hooks manifest has a hooks object");
    for (event, entries) in events {
        let entries = entries
            .as_array()
            .unwrap_or_else(|| panic!("hooks.{event} must be an array"));
        for entry in entries {
            let inner = entry["hooks"]
                .as_array()
                .unwrap_or_else(|| panic!("hooks.{event}[].hooks must be an array"));
            for hook in inner {
                assert_eq!(
                    hook["type"].as_str(),
                    Some("command"),
                    "hooks.{event} must run a command"
                );
                commands.push(
                    hook["command"]
                        .as_str()
                        .unwrap_or_else(|| panic!("hooks.{event} needs a command string"))
                        .to_owned(),
                );
            }
        }
    }
    commands
}

#[test]
fn every_plugin_hook_invokes_an_event_the_binary_accepts() {
    for bundle in BUNDLES {
        let path = repository_root()
            .join("plugin")
            .join(bundle)
            .join("hooks/hooks.json");
        let commands = hook_commands(&read_json(&path));
        // That a bundle carries exactly its agent's registrations — which
        // events, on which matcher, for how long — is held in the crate by
        // `the_plugin_bundles_register_the_hooks_the_binary_writes`, which can
        // read `hook_registrations` and this test cannot. ZCode's three against
        // the other two bundles' five is the difference that made a count here
        // wrong. What is left for this one is that every command names an event
        // the binary will actually accept.
        assert!(!commands.is_empty(), "{bundle} registers no hooks at all");
        for command in &commands {
            let event = command
                .strip_prefix("leteo hook ")
                .unwrap_or_else(|| panic!("{bundle}: {command:?} must call `leteo hook <event>`"));
            assert!(
                HOOK_EVENTS.contains(&event),
                "{bundle}: {event:?} is not an event the CLI accepts"
            );
        }
        // The whole point of the in-binary hooks is that a bundle needs no
        // shell scripts, so a stray script directory means the port regressed.
        let scripts = repository_root()
            .join("plugin")
            .join(bundle)
            .join("scripts");
        assert!(
            !scripts.exists(),
            "{bundle} should drive the binary directly instead of shipping scripts"
        );
    }
}

#[test]
fn every_plugin_registers_the_same_mcp_server_the_setup_command_does() {
    for bundle in BUNDLES {
        let path = repository_root()
            .join("plugin")
            .join(bundle)
            .join(".mcp.json");
        let manifest = read_json(&path);
        let server = &manifest["mcpServers"]["leteo"];
        assert_eq!(
            server["command"].as_str(),
            Some("leteo"),
            "{bundle} must launch the leteo binary"
        );
        // The agent profile, less exactly the tools this bundle's own hooks
        // call: a tool removed for a hook another bundle carries would leave
        // this agent with no way to do the thing at all.
        let hooks = read_json(
            &repository_root()
                .join("plugin")
                .join(bundle)
                .join("hooks")
                .join("hooks.json"),
        );
        let registrations: Vec<_> = hook_commands(&hooks)
            .iter()
            .map(|command| {
                let slug = command
                    .strip_prefix("leteo hook ")
                    .unwrap_or_else(|| panic!("{bundle} runs {command:?}, not a leteo hook"));
                leteo::setup::hook_registration(slug)
                    .unwrap_or_else(|| panic!("{bundle} runs an unknown hook {slug:?}"))
            })
            .collect();
        let profile = leteo::setup::hooked_tool_profile(&registrations);
        assert_eq!(
            server["args"],
            serde_json::json!(["mcp", format!("--tools={profile}")]),
            "{bundle} must request the agent profile less what its hooks cover"
        );
    }
}

#[test]
fn plugin_manifests_declare_the_crate_version_and_license() {
    let expected = env!("CARGO_PKG_VERSION");
    // Each client looks for its manifest under its own directory. ZCode reads
    // `.zcode-plugin/` first and falls back to `.claude-plugin/` for Claude Code
    // compatibility; the fallback is deliberately not used, because the bundle
    // next door under that name is a different set of events.
    for (bundle, manifest, name) in [
        ("claude-code", ".claude-plugin/plugin.json", "leteo"),
        ("codex", ".codex-plugin/plugin.json", "leteo"),
        ("zcode", ".zcode-plugin/plugin.json", "leteo-zcode"),
    ] {
        let path = repository_root().join("plugin").join(bundle).join(manifest);
        let manifest = read_json(&path);
        // A marketplace addresses a plugin by name, and the two bundles sharing
        // one marketplace file cannot share one name — so ZCode's is
        // `leteo-zcode` in both places. Named differently in the two, the entry
        // resolves to a manifest calling itself something else.
        assert_eq!(manifest["name"].as_str(), Some(name));
        assert_eq!(
            manifest["version"].as_str(),
            Some(expected),
            "{bundle} version drifted from Cargo.toml"
        );
        assert_eq!(manifest["license"].as_str(), Some("MIT"));
    }
}

/// The marketplace and the manifest it points at agree on the plugin's name.
///
/// Two files, one fact. The marketplace entry is what somebody types to install
/// and the manifest is what the client reads once it has; named differently,
/// the entry resolves to a bundle calling itself something else, and nothing in
/// either file would say so.
#[test]
fn every_marketplace_entry_names_the_plugin_its_manifest_does() {
    let root = repository_root();
    let marketplace = read_json(&root.join(".claude-plugin/marketplace.json"));
    for entry in marketplace["plugins"]
        .as_array()
        .expect("the marketplace lists plugins")
    {
        let source = entry["source"].as_str().expect("an entry names a source");
        let bundle = root.join(source.trim_start_matches("./"));
        let manifest = ["/.zcode-plugin/plugin.json", "/.claude-plugin/plugin.json"]
            .iter()
            .map(|suffix| bundle.join(suffix.trim_start_matches('/')))
            .find(|path| path.exists())
            .unwrap_or_else(|| panic!("{source} ships no plugin manifest"));
        assert_eq!(
            read_json(&manifest)["name"].as_str(),
            entry["name"].as_str(),
            "{source}: the marketplace and the manifest disagree about the name"
        );
    }
}

#[test]
fn marketplace_entries_point_at_bundles_that_exist() {
    let root = repository_root();
    // Every entry, not the first one. ZCode reads this same file — it is the
    // marketplace manifest both clients look for at the repository root — so it
    // carries more than one plugin now, and a guard that checked `[0]` would
    // have watched the Claude bundle forever and never the one added beside it.
    let claude = read_json(&root.join(".claude-plugin/marketplace.json"));
    let entries = claude["plugins"]
        .as_array()
        .expect("the Claude marketplace lists plugins");
    assert!(!entries.is_empty(), "the marketplace lists no plugins");
    let mut names = BTreeSet::new();
    for entry in entries {
        let source = entry["source"]
            .as_str()
            .expect("a marketplace entry names a source");
        assert!(
            root.join(source.trim_start_matches("./")).is_dir(),
            "the Claude marketplace points at {source}, which does not exist"
        );
        assert_eq!(
            entry["version"].as_str(),
            Some(env!("CARGO_PKG_VERSION")),
            "{source} version drifted from Cargo.toml"
        );
        let name = entry["name"]
            .as_str()
            .expect("a marketplace entry is named");
        // A marketplace addresses a plugin by name, so two entries answering to
        // one name is an install nobody can ask for unambiguously.
        assert!(
            names.insert(name.to_owned()),
            "two marketplace entries answer to {name:?}"
        );
    }

    let codex = read_json(&root.join(".agents/plugins/marketplace.json"));
    let source = codex["plugins"][0]["source"]["path"]
        .as_str()
        .expect("the Codex marketplace entry names a path");
    assert!(
        root.join(source.trim_start_matches("./")).is_dir(),
        "the Codex marketplace points at {source}, which does not exist"
    );
}

#[test]
fn every_bundle_ships_a_memory_skill_with_frontmatter() {
    for bundle in BUNDLES {
        let path = repository_root()
            .join("plugin")
            .join(bundle)
            .join("skills/memory/SKILL.md");
        let skill = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        assert!(
            skill.starts_with("---\n"),
            "{bundle} skill needs YAML frontmatter"
        );
        assert!(
            skill.contains("name: leteo-memory"),
            "{bundle} skill must be named leteo-memory"
        );
        // The protocol is worthless if it does not name the tool to call.
        assert!(
            skill.contains("mem_save"),
            "{bundle} skill must teach saving"
        );
        assert!(
            !skill.contains("engram"),
            "{bundle} skill still refers to the upstream project"
        );
        // Sardi is how Leteo speaks to a person. Agents only learn that from
        // here, so a bundle that drops it silently loses the voice.
        assert!(
            skill.contains("Sardi"),
            "{bundle} skill must teach how to report memory work"
        );
        assert!(
            skill.contains("Never in an error"),
            "{bundle} skill must keep failures free of the mascot"
        );
    }
}

fn skill_path(bundle: &str) -> PathBuf {
    repository_root()
        .join("plugin")
        .join(bundle)
        .join("skills/memory/SKILL.md")
}

fn read_skill(bundle: &str) -> String {
    let path = skill_path(bundle);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

/// The body under one `## ` heading, up to the next one.
///
/// A real heading is preceded by a blank line. `## Key Learnings:` sits inside
/// the subagent example's fenced block with no blank line above it, and taking
/// it for a heading would cut that section a block short.
fn skill_section<'a>(skill: &'a str, heading: &str) -> &'a str {
    let start = skill
        .find(heading)
        .unwrap_or_else(|| panic!("no {heading:?} section"));
    let rest = &skill[start + heading.len()..];
    let end = rest.find("\n\n## ").map_or(rest.len(), |end| end + 1);
    &rest[..end]
}

/// The hook slugs the bundle's own manifest registers.
///
/// `the_plugin_bundles_register_the_hooks_the_binary_writes` in the crate holds
/// this file equal to the adapter's `hook_registrations`, so a skill checked
/// against the manifest is checked against what the binary actually writes.
fn registered_hook_slugs(bundle: &str) -> BTreeSet<String> {
    let path = repository_root()
        .join("plugin")
        .join(bundle)
        .join("hooks/hooks.json");
    let manifest = read_json(&path);
    let mut slugs = BTreeSet::new();
    for groups in manifest["hooks"]
        .as_object()
        .expect("a hooks manifest has a hooks object")
        .values()
    {
        for group in groups.as_array().expect("a list of matcher groups") {
            for hook in group["hooks"].as_array().expect("a list of handlers") {
                let command = hook["command"].as_str().expect("a command");
                let slug = command
                    .rsplit_once("leteo hook ")
                    .map(|(_, slug)| slug)
                    .unwrap_or_else(|| panic!("{bundle} runs something else: {command}"));
                slugs.insert(slug.to_owned());
            }
        }
    }
    slugs
}

/// The tool profile the bundle's own MCP manifest asks the binary for.
fn installed_tool_profile(bundle: &str) -> String {
    let path = repository_root()
        .join("plugin")
        .join(bundle)
        .join(".mcp.json");
    let manifest = read_json(&path);
    manifest["mcpServers"]["leteo"]["args"]
        .as_array()
        .expect("the server entry carries arguments")
        .iter()
        .filter_map(Value::as_str)
        .find_map(|argument| argument.strip_prefix("--tools="))
        .unwrap_or_else(|| panic!("{bundle} asks for no tool profile"))
        .to_owned()
}

#[test]
fn the_memory_skills_keep_one_protocol_beside_the_bundle_sections() {
    // They are the same protocol, kept as one file per bundle because each
    // bundle ships its own. Editing one and forgetting the others is the
    // obvious failure, and nothing else would notice.
    //
    // The registrations are what make two bundles legitimately differ, so the
    // bundles are grouped by them: two bundles that fire the same hooks have no
    // reason to word the closing step or the subagent section differently, and
    // one that fires a different set is allowed to.
    let mut by_hooks: BTreeMap<BTreeSet<String>, Vec<String>> = BTreeMap::new();
    for bundle in BUNDLES {
        let skill =
            read_skill(bundle).replace(&format!("leteo setup {bundle}"), "leteo setup <agent>");
        by_hooks
            .entry(registered_hook_slugs(bundle))
            .or_default()
            .push(skill);
    }
    for (hooks, skills) in by_hooks {
        let distinct: BTreeSet<&String> = skills.iter().collect();
        assert_eq!(
            distinct.len(),
            1,
            "the memory skills of bundles firing {hooks:?} have drifted apart: {} distinct texts",
            distinct.len()
        );
    }
}

#[test]
fn the_memory_skills_describe_the_hooks_their_bundle_registers() {
    // The skill is the only place an agent learns whether a hook will do a step
    // for it. Two of the five registrations carry work the agent would
    // otherwise repeat or skip: `session-stop` writes the session row, and
    // `subagent-stop` harvests a closing `## Key Learnings:` block. ZCode fires
    // neither, and a sentence promising one leaves its agent waiting for a step
    // that never comes.
    for bundle in BUNDLES {
        let registered = registered_hook_slugs(bundle);
        let skill = read_skill(bundle);

        let closing = skill_section(&skill, "## AT THE END OF A SESSION");
        assert!(
            closing.contains("mem_session_summary"),
            "{bundle} skill's closing section must still tell the agent to summarise the session"
        );
        if registered.contains("session-stop") {
            assert!(
                closing.contains("stop hook"),
                "{bundle} fires session-stop, so its closing section has to say the stop hook records the session"
            );
        } else {
            assert!(
                !closing.contains("hook"),
                "{bundle} fires no session-end hook and its closing section names one: {closing:?}"
            );
        }

        let subagents = skill_section(&skill, "## SUBAGENTS");
        if registered.contains("subagent-stop") {
            assert!(
                subagents.contains("A hook reads"),
                "{bundle} fires subagent-stop, so it has to say a hook reads the subagent's closing message"
            );
        } else {
            assert!(
                !subagents.contains("hook"),
                "{bundle} fires no subagent-stop hook and its subagent section names one: {subagents:?}"
            );
            assert!(
                subagents.contains("mem_save"),
                "{bundle} fires no subagent-stop hook, so it has to tell the agent to save what the subagent returned"
            );
        }
    }
}

/// Every `mem_…` name a document mentions.
fn tools_named_in(text: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let bytes = text.as_bytes();
    for (start, _) in text
        .match_indices("mem_")
        .chain(text.match_indices("settings_"))
    {
        // A name preceded by a word character is part of something else.
        if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
            continue;
        }
        let name: String = text[start..]
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || *c == '_')
            .collect();
        let name = name.trim_end_matches('_').to_owned();
        if name.len() > 4 {
            found.insert(name);
        }
    }
    found
}

#[test]
fn the_skill_names_no_tool_the_binary_lacks() {
    // The skill is the one document agents read and obey, and the shipped file
    // is data: a tool renamed leaves it teaching a call that fails, and no
    // compiler sees it.
    let declared = tools_named_in(
        &std::fs::read_to_string(repository_root().join("src/mcp/tools.rs"))
            .expect("read tools.rs"),
    );
    assert!(
        declared.len() > 15,
        "the scanner found only {declared:?}, so it has stopped matching tools.rs"
    );

    for bundle in BUNDLES {
        let named = tools_named_in(&read_skill(bundle));
        let phantom: Vec<&String> = named.difference(&declared).collect();
        assert!(
            phantom.is_empty(),
            "{bundle} skill tells agents to call tools that do not exist: {phantom:?}"
        );
    }
}

/// The slice of a document that declares the memory kinds.
///
/// Checking the whole file for each word is not the same question, and it
/// answers yes for the wrong reason: the skill says "The user states a
/// preference" in prose, so `preference` could vanish from the type list
/// entirely and a whole-document search would still find it. That is what this
/// guard did until it was broken on purpose and failed to notice.
fn kind_declaration(text: &str, opening: &str) -> String {
    let start = text
        .find(opening)
        .unwrap_or_else(|| panic!("no kind declaration starting {opening:?}"));
    let rest = &text[start + opening.len()..];
    // Up to the next bullet or blank line, so the wrapped second line comes
    // along and nothing after it does.
    let end = rest
        .find(
            "
- ",
        )
        .or_else(|| {
            rest.find(
                "

",
            )
        })
        .unwrap_or(rest.len());
    rest[..end].to_owned()
}

#[test]
fn the_skill_teaches_the_kinds_the_tool_schema_asks_for() {
    // The seven kinds lived only as prose, in the skill and in the `type`
    // field's own documentation, with nothing tying either to the code. An
    // agent taught a kind the schema does not name files memories where the
    // `type` filter never looks.
    let schema = std::fs::read_to_string(repository_root().join("src/mcp/params.rs"))
        .expect("read params.rs");
    let offered = kind_declaration(&schema, "/// One of:");

    for bundle in BUNDLES {
        let path = repository_root()
            .join("plugin")
            .join(bundle)
            .join("skills/memory/SKILL.md");
        let skill = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        let taught = kind_declaration(&skill, "- **type**:");

        for kind in leteo::memory::rules::KINDS {
            assert!(
                taught.contains(&format!("`{kind}`")),
                "{bundle} skill's type list does not offer {kind}: {taught:?}"
            );
            assert!(
                offered.contains(kind),
                "the mem_save schema's type list does not offer {kind}: {offered:?}"
            );
        }

        // The verdicts are the same shape again, and split rather than listed:
        // the skill sorts them into the ones an agent settles itself and the
        // ones it puts to the user. A seventh would land in neither bucket and
        // an agent would have no instruction for it at all — which reads
        // exactly like a verdict that needs no decision.
        for verb in leteo::memory::rules::RELATION_VERBS {
            assert!(
                skill.contains(&format!("`{verb}`")),
                "{bundle} skill sorts the verdicts into two buckets and {verb} is in neither"
            );
        }

        // Scope is the same shape one line below, and it was the one that had
        // drifted: the skill offered `project` and `personal` while the door
        // took a third and three were named. An agent is
        // taught what to write from this line and from nowhere else.
        let taught_scope = kind_declaration(&skill, "- **scope**:");
        for scope in leteo::memory::normalize::SCOPES {
            assert!(
                taught_scope.contains(&format!("`{scope}`")),
                "{bundle} skill's scope list does not offer {scope}: {taught_scope:?}"
            );
        }
    }
}

/// The tools one tool profile serves, with `all` (or no profile) meaning every
/// tool the binary publishes.
fn tools_one_profile_serves(profile: &str, context: &str) -> BTreeSet<String> {
    match leteo::mcp::resolve_tools(profile) {
        Ok(Some(tools)) => tools,
        Ok(None) => leteo::mcp::PROFILE_AGENT
            .iter()
            .chain(leteo::mcp::PROFILE_ADMIN)
            .map(|tool| (*tool).to_owned())
            .collect(),
        Err(error) => panic!("{context} names an unreadable profile {profile:?}: {error}"),
    }
}

/// The value of a `--tools=` flag written in a document, up to the space or
/// backtick that ends it.
fn profile_after_flag(text: &str, flag: &str) -> Option<String> {
    let rest = text.split(flag).nth(1)?;
    let profile: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '`')
        .collect();
    (!profile.is_empty()).then_some(profile)
}

#[test]
fn the_skill_offers_the_tools_its_profile_installs() {
    // The bundle's `.mcp.json` is what the client launches, so it decides which
    // tools exist. A tool a profile removes is absent, not deferred: `ToolSearch`
    // reaches tools a loaded server declined to expose eagerly, and a tool the
    // server never registered is not one of them. The skill described the three
    // admin tools as deferred and sent every agent looking for tools that were
    // not there to find.
    for bundle in BUNDLES {
        let profile = installed_tool_profile(bundle);
        let served = tools_one_profile_serves(&profile, bundle);
        let skill = read_skill(bundle);
        let section = skill_section(&skill, "## AVAILABLE TOOLS");
        let named = tools_named_in(section);

        assert!(
            !section.contains("ToolSearch") && !section.contains("deferred"),
            "{bundle} sends an agent after a tool its profile does not install: {section:?}"
        );
        for tool in &served {
            assert!(
                named.contains(tool),
                "{bundle} profile {profile:?} installs {tool} and the skill never mentions it"
            );
        }

        // The tools the skill names outside the profile must be exactly the
        // admin ones this profile leaves out. A narrower set means the skill
        // forgot a tool that changes or counts the whole store; a wider one
        // means it advertises a tool `tools.rs` does not publish, which
        // `the_skill_names_no_tool_the_binary_lacks` catches as well but not in
        // this section.
        let expected_unserved: BTreeSet<String> = leteo::mcp::PROFILE_ADMIN
            .iter()
            .filter(|tool| !served.contains(**tool))
            .map(|tool| (*tool).to_owned())
            .collect();
        let unserved: BTreeSet<String> = named.difference(&served).cloned().collect();
        assert_eq!(
            unserved, expected_unserved,
            "{bundle} skill's tools section names {unserved:?}, but the only tools its profile {profile:?} leaves out are {expected_unserved:?}"
        );
        if !unserved.is_empty() {
            assert!(
                section.contains("not installed"),
                "{bundle} names {unserved:?}, which its profile {profile:?} does not serve, and never says so"
            );
            // And the remedy it prints has to be one an agent can run: the
            // bundle's own setup command, carrying a profile the binary
            // resolves and one that actually serves the tools it is offered
            // for. An instruction is worth as much as the command behind it.
            assert!(
                section.contains(&format!("leteo setup {bundle}")),
                "{bundle} offers {unserved:?} to install and names no `leteo setup {bundle}` command"
            );
            let remedy = profile_after_flag(section, "--tools=").unwrap_or_else(|| {
                panic!(
                    "{bundle} offers {unserved:?} to install and names no --tools= profile that would"
                )
            });
            let added = tools_one_profile_serves(&remedy, bundle);
            let missing: Vec<&String> = unserved.difference(&added).collect();
            assert!(
                missing.is_empty(),
                "{bundle} tells agents to install {unserved:?} with --tools={remedy}, which does not serve {missing:?}"
            );
        }
    }
}

/// A `supersedes` verdict is refused without `superseding_id`, so a skill that
/// teaches judging without saying so sends every agent through one failed call
/// to learn it.
#[test]
fn every_skill_teaches_the_parameter_a_supersedes_verdict_needs() {
    for bundle in BUNDLES {
        let path = repository_root()
            .join("plugin")
            .join(bundle)
            .join("skills/memory/SKILL.md");
        let skill = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        assert!(
            skill.contains("superseding_id"),
            "{bundle} skill does not say a supersedes verdict names which memory supersedes"
        );
    }
}

/// The OpenCode plugin serves both majors, and its hook path is Bun-free.
///
/// The plugin is a `.ts` file the Rust build would not otherwise read, and the
/// failure it guards against — a plugin that loads on OpenCode 1.x but not 2.x —
/// is invisible until somebody on 2.x notices memory stopped working, because
/// nothing says a plugin did not load.
#[test]
fn the_opencode_plugin_serves_both_majors_without_bun() {
    let source = std::fs::read_to_string(repository_root().join("plugin/opencode/leteo.ts"))
        .expect("the OpenCode plugin exists");
    assert!(
        source.contains("server: Leteo"),
        "the default export must carry the 1.x server factory"
    );
    assert!(
        source.contains("setup: setupLeteoV2"),
        "the default export must carry the 2.x setup entry"
    );
    assert!(
        source.contains("node:child_process"),
        "the hook path must spawn through a runtime-neutral API"
    );
    // A child that stops reading closes stdin and the write then emits EPIPE,
    // which Node rethrows and the host dies on unless the stream handles it.
    assert!(
        source.contains("child.stdin?.on(\"error\""),
        "the stdin stream must handle its own error, or a large payload to a child that stops reading crashes the host"
    );
    // The doc comment names `Bun.spawn` to explain why it is gone; only a call
    // counts, so the check is for the call and not the word.
    assert!(
        !source.contains("Bun.spawn("),
        "the plugin must not call a Bun-only API on the hook path"
    );
}

/// The text of the `MEMORY_PROTOCOL` template literal in a plugin source.
fn memory_protocol_in(path: &str) -> String {
    let source = std::fs::read_to_string(repository_root().join(path))
        .unwrap_or_else(|error| panic!("read {path}: {error}"));
    let start = source
        .find("const MEMORY_PROTOCOL = `")
        .unwrap_or_else(|| panic!("{path} declares MEMORY_PROTOCOL"))
        + "const MEMORY_PROTOCOL = `".len();
    // The protocol quotes tool names in backticks it escapes, so the literal
    // ends at the first backtick that is not preceded by a backslash.
    let mut escaped = false;
    for (offset, character) in source[start..].char_indices() {
        match character {
            '\\' if !escaped => escaped = true,
            '`' if !escaped => return source[start..start + offset].to_owned(),
            _ => escaped = false,
        }
    }
    panic!("{path} closes MEMORY_PROTOCOL")
}

/// Two plugins say the same thing to the model.
///
/// OpenCode and Pi are TypeScript files that cannot import each other, so each
/// carries the protocol it appends to the system prompt. They were one text, and
/// the way they stop being is somebody improving one.
///
/// The one difference is the sentence about persisting the compaction summary:
/// Pi stores it before the agent sees anything, and the sentence invited a second
/// save of the same text.
#[test]
fn the_pi_package_appends_the_protocol_the_opencode_plugin_does() {
    let opencode = memory_protocol_in("plugin/opencode/leteo.ts");
    let (shared, compaction) = opencode
        .split_once(" After context compaction,")
        .expect("the OpenCode protocol still says what follows a compaction");
    assert!(compaction.contains("persist the compacted summary"));
    assert_eq!(memory_protocol_in("plugin/pi/leteo.ts"), shared);
}

/// The Pi package is the one caller the binary's Pi guard lets through, and it
/// says so in words the binary reads. A rename on either side silences every
/// hook the package runs, with nothing failing anywhere.
#[test]
fn the_pi_package_names_itself_as_the_binary_expects() {
    let source = std::fs::read_to_string(repository_root().join("plugin/pi/leteo.ts"))
        .expect("the Pi package exists");
    assert!(
        source.contains(&format!(
            "{}: HOOK_CLIENT",
            leteo::hooks::HOOK_CLIENT_VARIABLE
        )),
        "the hooks must be run with {} set",
        leteo::hooks::HOOK_CLIENT_VARIABLE
    );
    assert!(
        source.contains(&format!(
            "const HOOK_CLIENT = \"{}\"",
            leteo::hooks::PI_HOOK_CLIENT
        )),
        "the package must name itself {:?}",
        leteo::hooks::PI_HOOK_CLIENT
    );
}

/// The Pi package is a Pi package: its manifest declares the extension, the
/// extension exists. Its version is held with the other manifests by
/// `every_manifest_publishes_the_version_this_crate_is`.
#[test]
fn the_pi_package_manifest_declares_an_extension_that_exists() {
    let root = repository_root().join("plugin/pi");
    let manifest = read_json(&root.join("package.json"));
    assert_eq!(manifest["name"].as_str(), Some("@asanabrial/leteo-pi"));
    // The host provides Pi's packages, and a copy in `dependencies` can bypass
    // its module mapping; a peer dependency is the form its documentation asks for.
    assert!(manifest.get("dependencies").is_none());
    assert_eq!(
        manifest["peerDependencies"]["@earendil-works/pi-coding-agent"].as_str(),
        Some("*")
    );
    assert_eq!(manifest["license"].as_str(), Some("MIT"));
    assert!(
        manifest["keywords"]
            .as_array()
            .is_some_and(|keywords| keywords.iter().any(|keyword| keyword == "pi-package")),
        "Pi's gallery finds packages by the pi-package keyword"
    );
    let extensions = manifest["pi"]["extensions"]
        .as_array()
        .expect("the manifest lists its extensions");
    assert!(!extensions.is_empty());
    for extension in extensions {
        let relative = extension.as_str().expect("an extension is a path");
        assert!(
            root.join(relative).is_file(),
            "{relative} is declared and missing"
        );
    }
}

/// The Pi package registers the profile `leteo setup` writes for every other
/// agent. Setup fills the line in from `--tools`; the source holds the default,
/// and this keeps it the same one.
#[test]
fn the_pi_package_registers_the_default_tool_profile() {
    let source = std::fs::read_to_string(repository_root().join("plugin/pi/leteo.ts"))
        .expect("the Pi package exists");
    assert!(
        source.contains(&format!(
            "const MCP_TOOLS = \"{}\"",
            leteo::setup::DEFAULT_TOOLS
        )),
        "the package must default to the {:?} profile",
        leteo::setup::DEFAULT_TOOLS
    );
}

/// The protocol text a TypeScript plugin embeds, with its escaped backticks
/// restored.
fn embedded_protocol(plugin: &str) -> String {
    let source = std::fs::read_to_string(repository_root().join(plugin))
        .unwrap_or_else(|error| panic!("read {plugin}: {error}"));
    let start = source
        .find("const MEMORY_PROTOCOL = `")
        .unwrap_or_else(|| panic!("{plugin} embeds no MEMORY_PROTOCOL"))
        + "const MEMORY_PROTOCOL = `".len();
    let length = source[start..]
        .find("`\n")
        .unwrap_or_else(|| panic!("{plugin}: MEMORY_PROTOCOL is never closed"));
    source[start..start + length].replace("\\`", "`")
}

/// One `###` section of a protocol, whitespace collapsed so that a plugin may
/// wrap its lines where the Rust constant wraps them elsewhere.
fn protocol_section(protocol: &str, heading: &str) -> String {
    let marker = format!("### {heading}");
    let start = protocol
        .find(&marker)
        .unwrap_or_else(|| panic!("the protocol has no {heading:?} section"));
    let rest = &protocol[start + marker.len()..];
    let body = rest.find("\n### ").map_or(rest, |end| &rest[..end]);
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The OpenCode and Pi plugins cannot import a Rust constant, so each carries a
/// copy of the protocol, and the copies said the opposite of the original: both
/// told the agent to call `mem_context` first, while the measurement in the
/// Rust text is that it returns the memories the session already opened with, at
/// twice the size. An agent that obeyed the plugin paid that on every lookup.
/// What is held here is the recall rule and the post-compaction sentence, the
/// two places the copies named `mem_context`.
///
/// Pi is the exception to the second: it stores the compaction summary itself
/// before the agent sees anything, so its protocol must not tell the agent to
/// persist it again.
#[test]
fn the_plugin_protocols_give_the_recall_rule_the_rust_protocol_gives() {
    let rust = leteo::setup::MEMORY_PROTOCOL;
    // Conditional, because a hooked agent has just been handed the block the
    // unconditional sentence sent it to fetch again, and a hookless one has not.
    let compaction = "After context compaction, persist the compacted summary first. The \
                      post-compaction block brings back what earlier sessions knew; if it did \
                      not arrive, restore context with `mem_context`.";
    for plugin in ["plugin/opencode/leteo.ts", "plugin/pi/leteo.ts"] {
        let embedded = embedded_protocol(plugin);
        assert_eq!(
            protocol_section(&embedded, "Recall before acting"),
            protocol_section(rust, "Recall before acting"),
            "{plugin} gives a different recall rule than src/setup/mod.rs"
        );
        let persists = protocol_section(&embedded, "Close sessions").contains(compaction);
        assert!(
            protocol_section(rust, "Close sessions").contains(compaction),
            "src/setup/mod.rs no longer says what follows a compaction"
        );
        assert_eq!(
            persists,
            plugin != "plugin/pi/leteo.ts",
            "{plugin} disagrees about who stores the summary after a compaction"
        );
        assert!(
            !embedded.contains("mem_context` first"),
            "{plugin} sends the agent to mem_context as its first step"
        );
    }

    // The three skill bundles are the other hand-written copy of this rule,
    // and the three that install on the clients where the hook has already
    // delivered the block. They carried the same two sentences, so the same
    // two are held: the recall order, and what follows a compaction.
    for skill in [
        "plugin/claude-code/skills/memory/SKILL.md",
        "plugin/codex/skills/memory/SKILL.md",
        "plugin/zcode/skills/memory/SKILL.md",
    ] {
        let source = std::fs::read_to_string(repository_root().join(skill))
            .unwrap_or_else(|error| panic!("read {skill}: {error}"));
        let recall = document_section(&source, "WHEN TO SEARCH");
        let search = recall.find("`mem_search` with the words the memory would carry");
        let fetch = recall.find("`mem_get_observation` for the whole text");
        assert!(
            matches!((search, fetch), (Some(search), Some(fetch)) if search < fetch),
            "{skill} no longer searches before it fetches: {recall}"
        );
        assert!(
            recall.contains("not as the first step of looking something up"),
            "{skill} does not say when mem_context is the right door: {recall}"
        );
        assert_eq!(
            recall
                .matches("Assume the answer is not in what you were handed")
                .count(),
            1,
            "{skill} repeats the fetch paragraph, which is how it grew while it was meant to shrink"
        );
        assert!(
            !recall.contains("mem_context` first"),
            "{skill} sends the agent to mem_context first, and the hook already delivered the block"
        );
        let after = document_section(&source, "AFTER COMPACTION");
        assert!(
            after.contains("If it did not arrive, call `mem_context` to restore it."),
            "{skill} tells the agent to recover context the compaction hook delivers: {after}"
        );
        assert!(
            !source.contains("ALWAYS ACTIVE"),
            "{skill} still opens by shouting a rule it does not hold to"
        );
    }
}

/// The directive and the skills say which instructions are not preferences.
///
/// A `personal` preference opens every session of every project. Of 67 overdue
/// ones read one by one, 24 no longer applied, and about 15 of those had been
/// instructions for one conversation or one batch of work.
#[test]
fn every_place_that_asks_for_a_preference_says_it_has_to_outlast_the_task() {
    let directive = leteo::setup::MEMORY_DIRECTIVE
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        directive.contains("a preference of the user's that outlasts this task"),
        "{directive}"
    );
    for client in BUNDLES {
        let skill = repository_root()
            .join("plugin")
            .join(client)
            .join("skills/memory/SKILL.md");
        let source = std::fs::read_to_string(&skill)
            .unwrap_or_else(|error| panic!("read {}: {error}", skill.display()));
        let about = document_section(&source, "ABOUT YOU");
        assert!(
            about.contains("what will still hold in another task"),
            "{client}: {about}"
        );
        assert!(about.contains("session summary"), "{client}: {about}");
        assert!(about.contains("in its title"), "{client}: {about}");
        let triggers = document_section(&source, "PROACTIVE SAVE TRIGGERS");
        assert!(
            triggers.contains("a preference or constraint that will hold in other tasks"),
            "{client}: {triggers}"
        );
    }
}

/// The skills told the agent to wait for a line that only the person is shown.
#[test]
fn every_skill_says_where_an_agent_learns_that_a_memory_is_due() {
    for client in BUNDLES {
        let skill = repository_root()
            .join("plugin")
            .join(client)
            .join("skills/memory/SKILL.md");
        let source = std::fs::read_to_string(&skill)
            .unwrap_or_else(|error| panic!("read {}: {error}", skill.display()));
        let due = document_section(&source, "WHEN A MEMORY COMES ROUND FOR A REREAD");
        assert!(
            due.contains("When `mem_get_observation` says the memory it opened is due"),
            "{client}: {due}"
        );
        assert!(due.contains("mark_reviewed"), "{client}: {due}");
        assert!(!due.contains("opening block"), "{client}: {due}");
    }
}

/// One `##` section of a markdown document, whitespace collapsed.
fn document_section(document: &str, heading: &str) -> String {
    // With the newline, so a `###` heading that begins with the same words is
    // not the one this reads.
    let marker = format!("\n## {heading}");
    let start = document
        .find(&marker)
        .unwrap_or_else(|| panic!("the document has no {heading:?} section"));
    let rest = &document[start + marker.len()..];
    let body = rest.find("\n## ").map_or(rest, |end| &rest[..end]);
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}
