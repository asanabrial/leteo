use std::{
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Map, Value, json};

mod agents;
mod jsonc;
mod pi_package;
mod removal;
mod render;
pub mod wizard;

use render::*;

pub const SERVER_NAME: &str = "leteo";
/// The package npm publishes, named wherever a sentence tells somebody to use
/// or remove it.
pub const NPM_PACKAGE: &str = "@asanabrial/leteo";
pub const MEMORY_PROTOCOL_BEGIN: &str =
    "<!-- BEGIN LETEO MEMORY PROTOCOL - managed by leteo setup -->";
pub const MEMORY_PROTOCOL_END: &str = "<!-- END LETEO MEMORY PROTOCOL -->";

pub const MEMORY_DIRECTIVE: &str = r#"## Leteo memory — active

You have persistent memory through Leteo's MCP tools. Three rules:

1. **Save as you go.** Call `mem_save` immediately after a decision, a bug fix,
   a non-obvious discovery, a convention, or a preference of the user's that
   outlasts this task. Do not wait to be asked, and do not batch it to the end.
2. **Saving is not replying.** A memory is written for your future self; the
   user never sees it. Never end a turn with a `mem_save` where the answer
   should have been, and never let a failed save swallow the reply.
3. **Recall before assuming.** When past work might be relevant, call
   `mem_search`, then `mem_get_observation` for the whole text of anything that
   looks right. `mem_context` is for a whole project, and repeats the block a
   session opens with.

The `leteo-memory` skill has the rest: how to word a memory, which project it
belongs to, how to judge a conflict, and how to close a session."#;

pub const MEMORY_PROTOCOL: &str = r#"## Leteo Persistent Memory - Protocol

Leteo is persistent memory for coding agents. Its MCP tools survive sessions and context compaction.

### Save important work

Call `mem_save` immediately after completing a bug fix, making an architecture or design decision,
discovering a non-obvious constraint, changing configuration, or establishing a reusable convention.
Use a short searchable title and structure the content as What, Why, Where, and Learned.

Write dense rather than short. Spend nothing on filler, hedging or repeating the title, and nothing
on what the repository already records. Spend freely on names, paths, numbers, and error strings
quoted verbatim: those are what a later search matches on and what makes the memory worth keeping.
Full sentences with their articles — a person reads these in the TUI as well as an agent.

### Recall before acting

When prior work may be relevant, call `mem_search` with the words of the thing you are asking
about, then `mem_get_observation` when the complete observation is needed.

`mem_context` answers a different question — everything a project holds — and it is what a session
opens with where Leteo installs hooks. Measured on a real store, that opening block named thirty
memories as titles in 3.4 KB and `mem_context` came back with the same thirty, previews included,
in 8.4 KB. So call it when the session did not open with one, when you have lost it, or for another
project; not as the first step of looking something up.

### Close sessions

Before ending substantial work, call `mem_session_summary` with the goal, discoveries,
accomplishments, next steps, and relevant files. Open with what the session was for: the first line
that is not a heading becomes the memory's title, and a summary that starts with a date is one
nobody can find again. After context compaction, persist the compacted summary first. The
post-compaction block brings back what earlier sessions knew; if it did not arrive, restore context
with `mem_context`.

### Report memory work as Sardi

Leteo is the store; Sardi is the cat who tends it. When you tell the user what became of their
memories, say who did it: "Sardi kept that one", "Sardi remembers three notes about this from
March", "Sardi merged it with the earlier decision". Use your own wording - this is a register,
not a script.

Keep it to once per reply, and only when there is something worth reporting; a mascot that
narrates every tool call is noise. Never put it in an error: a failure has to stay precise and
actionable, and there is nothing charming about a cat standing between someone and the thing they
need to fix."#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    Unix,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Unix
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpFormat {
    McpServers,
    Servers,
    Mcp,
    Pi,
    /// ZCode reads `mcp.servers` inside `~/.zcode/cli/config.json` — a path two
    /// keys deep, unlike every other format here. Verified in the client's own
    /// source, where the user scope resolves to `.zcode/cli` + `config.json`
    /// with `mcp.servers` as its key (`userConfigDirSegments: [".zcode",
    /// "cli"]`), and where a scope holding no servers falls back to
    /// `.agents/mcp.json`. Writing the fallback file instead would demote
    /// Leteo silently the moment a native server appeared, so the native key
    /// gets the entry.
    Zcode,
    /// Command Code reads `mcpServers` in `~/.commandcode/mcp.json`, like the
    /// plain format — but every stdio entry on a real machine carries
    /// `transport: "stdio"` and `enabled: true` beside `command` and `args`,
    /// and the working Leteo entry is shaped exactly that way. Writing the
    /// plain entry would replace that shape with one missing both keys, so
    /// this format writes what the client was observed to accept.
    CommandCode,
}

impl McpFormat {
    fn key_path(self) -> &'static [&'static str] {
        match self {
            Self::McpServers | Self::Pi | Self::CommandCode => &["mcpServers"],
            Self::Servers => &["servers"],
            Self::Mcp => &["mcp"],
            Self::Zcode => &["mcp", "servers"],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigFormat {
    Json(McpFormat),
    CodexToml,
    DshPatch,
}

pub use agents::AgentAdapter;
pub use removal::{
    AgentRemoval, DATA_DIR_FILES, DATA_DIR_PREFIXES, DATA_DIR_SUBDIRECTORIES, Removal,
    UNINSTALL_STARTED, uninstall_everything,
};

pub fn supported_agents() -> &'static [AgentAdapter] {
    agents::REGISTRY
}

#[derive(Debug, Clone, Default)]
pub struct SetupOptions {
    pub dry_run: bool,
    /// `uninstall --keep-data`: leave the store, its settings and any migration
    /// copy where they are. Named here beside `dry_run` because both are answers
    /// to "how much should this run touch", and the removal reads the two
    /// together.
    pub keep_data: bool,
    pub install_instructions: bool,
    pub install_hooks: bool,
    pub tools: Option<String>,
    pub platform: Option<Platform>,
    pub home_dir: Option<PathBuf>,
    pub config_home: Option<PathBuf>,
    pub app_data: Option<PathBuf>,
    pub executable: Option<PathBuf>,
    pub dsh_home: Option<PathBuf>,
    pub claude_config: Option<PathBuf>,
    pub pi_agent_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPaths {
    pub mcp_config: PathBuf,
    pub instructions: Option<PathBuf>,
    pub hooks: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    McpConfiguration,
    Instructions,
    Hooks,
    /// A file of the package Pi loads Leteo from.
    Package,
    /// The entry in Pi's `settings.json` that lists that package.
    PackageRegistration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    Create,
    Update,
    Unchanged,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetupAction {
    pub kind: ActionKind,
    pub path: PathBuf,
    pub change: Change,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept_for: Option<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetupResult {
    pub agent: &'static str,
    pub dry_run: bool,
    pub actions: Vec<SetupAction>,
}

impl SetupResult {
    pub fn changed_files(&self) -> usize {
        self.actions
            .iter()
            .filter(|action| action.change != Change::Unchanged)
            .count()
    }
}

#[derive(Debug)]
struct SetupEnvironment {
    platform: Platform,
    home: PathBuf,
    config_home: Option<PathBuf>,
    app_data: Option<PathBuf>,
    executable: PathBuf,
    claude_config: Option<PathBuf>,
    dsh_home: Option<PathBuf>,
    pi_agent_dir: Option<PathBuf>,
}

impl SetupEnvironment {
    fn claude_config_dir(&self) -> PathBuf {
        self.claude_config
            .clone()
            .unwrap_or_else(|| self.home.join(".claude"))
    }
}

pub fn resolve_agent_paths(agent: &str, options: &SetupOptions) -> Result<AgentPaths> {
    let adapter = find_adapter(agent)?;
    let environment = SetupEnvironment::resolve(options)?;
    Ok(resolve_paths(adapter, &environment))
}

pub fn is_configured(agent: &str, options: &SetupOptions) -> bool {
    let Ok(adapter) = find_adapter(agent) else {
        return false;
    };
    let Ok(environment) = SetupEnvironment::resolve(options) else {
        return false;
    };
    if pi_package::is_pi(adapter) {
        return pi_package::is_registered(&environment);
    }
    let path = resolve_paths(adapter, &environment).mcp_config;
    let Ok(text) = fs::read_to_string(&path) else {
        return false;
    };
    match adapter.config_format {
        ConfigFormat::CodexToml => text
            .lines()
            .any(|line| line.trim() == "[mcp_servers.leteo]"),
        ConfigFormat::DshPatch => dsh_names_leteo(&text),
        ConfigFormat::Json(format) => jsonc::parse(text.as_bytes())
            .ok()
            .and_then(|config| {
                servers_at(&config, format).map(|servers| servers.contains_key(SERVER_NAME))
            })
            .unwrap_or(false),
    }
}

fn servers_at(config: &Value, format: McpFormat) -> Option<&Map<String, Value>> {
    let mut node = config;
    for key in format.key_path() {
        node = node.get(key)?;
    }
    node.as_object()
}

pub fn uninstall(agent: &str, options: &SetupOptions) -> Result<SetupResult> {
    let adapter = find_adapter(agent)?;
    let environment = SetupEnvironment::resolve(options)?;
    let paths = resolve_paths(adapter, &environment);
    if pi_package::is_pi(adapter) {
        pi_package::check_settings(&environment)?;
    }
    let mut actions = Vec::new();

    if let Some(existing) = read_optional(&paths.mcp_config)? {
        let desired = match adapter.config_format {
            ConfigFormat::Json(format) => remove_json_server(&existing, format)?,
            ConfigFormat::CodexToml => remove_codex_server(&existing)?,
            ConfigFormat::DshPatch => remove_dsh_server(&existing)?,
        };
        actions.push(apply_content(
            &paths.mcp_config,
            Some(&existing),
            desired.as_bytes(),
            ActionKind::McpConfiguration,
            options.dry_run,
        )?);
    }

    if let Some(instructions) = paths.instructions.as_ref()
        && let Some(existing) = read_optional(instructions)?
    {
        let text = std::str::from_utf8(&existing)
            .with_context(|| format!("{} is not valid UTF-8", instructions.display()))?;
        let desired = remove_memory_protocol(text);
        // A file Leteo invented and nobody else wrote in goes, rather than
        // staying behind empty with Leteo's name on it — `uninstall` says it
        // removes Leteo from this machine entirely, and three agents get a file
        // of their own: `leteo-memory-protocol.md`, `leteo.md`,
        // `leteo.instructions.md`. Copilot's kept its `applyTo` front matter
        // too, which is an instruction file that applies to every source file
        // and says nothing.
        //
        // What is left over decides it, not the name. Somebody who added their
        // own paragraph to that file still has it: the leftover is only ever
        // removed when it is empty, or when it is exactly the preamble Leteo
        // wrote to create the file in the first place.
        //
        // Unless somebody else is still reading it. One instruction file can be
        // loaded by two products — the Gemini CLI takes `~/.gemini/GEMINI.md` as
        // its context file and Antigravity takes the same path as its global
        // memories, which is verified in each one's own bundle rather than
        // inferred from the directory. Splicing the block out for one of them
        // takes it from the other, which still has the MCP server and would go
        // on running with no instructions and nothing said about it.
        let leftover = desired.trim();
        let ours = adapter.owns_instruction_file
            && (leftover.is_empty() || leftover == adapter.new_instruction_file.trim());
        actions.push(
            match still_configured_sharer(adapter, instructions, &environment)? {
                Some(other) => SetupAction {
                    kind: ActionKind::Instructions,
                    path: instructions.clone(),
                    change: Change::Unchanged,
                    kept_for: Some(other),
                },
                None if ours => {
                    remove_file(instructions, ActionKind::Instructions, options.dry_run)?
                }
                None => apply_content(
                    instructions,
                    Some(&existing),
                    desired.as_bytes(),
                    ActionKind::Instructions,
                    options.dry_run,
                )?,
            },
        );
    }

    // Skipped where the hooks share the server's file, because taking the
    // server out already took them: `remove_codex_server` strips both. Running
    // again here would read the TOML that is left and fail trying to parse it
    // as the JSON settings file every other agent keeps hooks in.
    if let Some(hooks) = paths.hooks.as_ref()
        && hooks != &paths.mcp_config
        && let Some(existing) = read_optional(hooks)?
    {
        let desired = remove_hooks(&existing)?;
        actions.push(apply_content(
            hooks,
            Some(&existing),
            desired.as_bytes(),
            ActionKind::Hooks,
            options.dry_run,
        )?);
    }

    if pi_package::is_pi(adapter) {
        actions.extend(pi_package::uninstall(options, &environment)?);
    }

    Ok(SetupResult {
        agent: adapter.slug,
        dry_run: options.dry_run,
        actions,
    })
}

pub(super) fn to_json_like(existing: &str, value: &serde_json::Value) -> Result<String> {
    let indent = detected_indent(existing);
    let mut output = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(
        &mut output,
        serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes()),
    );
    serde::Serialize::serialize(value, &mut serializer).context("serialize JSON configuration")?;
    Ok(with_line_endings_of(
        existing,
        format!("{}\n", String::from_utf8(output)?),
    ))
}

fn detected_indent(existing: &str) -> String {
    existing
        .lines()
        .find_map(|line| {
            let indent: String = line
                .chars()
                .take_while(|character| *character == ' ' || *character == '\t')
                .collect();
            (!indent.is_empty() && indent.len() < line.len()).then_some(indent)
        })
        .unwrap_or_else(|| "  ".to_owned())
}

fn remove_json_server(existing: &[u8], format: McpFormat) -> Result<String> {
    let text = std::str::from_utf8(existing).context("MCP configuration is not valid UTF-8")?;
    let config = jsonc::parse(existing).context("MCP configuration is not valid JSON")?;
    // ZCode's hooks share this file — see `zcode.rs` — so taking the server
    // out takes them, exactly as `remove_codex_server` does for the TOML its
    // hooks live in. The generic hook-removal step in `uninstall` is skipped
    // for a file that holds both.
    //
    // Removed by splicing the text, not by rendering the parsed value back:
    // a comment in this file is the user's, and dropping it to delete Leteo's
    // entry would be a bigger edit than the one that was asked for.
    let mut edited = if format == McpFormat::Zcode {
        let stripped = strip_leteo_hook_events(text, &config, &["hooks", "events"], &[])?;
        if events_object_is_empty(&config, &["hooks", "events"]) {
            jsonc::remove_member(&stripped, &["hooks"], "events")?.unwrap_or(stripped)
        } else {
            stripped
        }
    } else {
        text.to_owned()
    };
    if let Some(taken) = jsonc::remove_member(&edited, format.key_path(), SERVER_NAME)? {
        edited = taken;
    }
    Ok(edited)
}

fn open_servers_mut<'a>(
    object: &'a mut serde_json::Map<String, Value>,
    format: McpFormat,
    path: &Path,
) -> Result<&'a mut serde_json::Map<String, Value>> {
    let keys = format.key_path();
    let mut node = object;
    for (index, key) in keys.iter().enumerate() {
        let entry = node
            .entry((*key).to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if entry.is_null() {
            *entry = Value::Object(Map::new());
        }
        let last = index + 1 == keys.len();
        match entry.as_object_mut() {
            Some(inner) => {
                if last {
                    return Ok(inner);
                }
                node = inner;
            }
            None => anyhow::bail!(
                "{} in {} must contain a JSON object",
                keys[..=index].join("."),
                path.display()
            ),
        }
    }
    unreachable!("a non-empty key path always returns inside the loop")
}

fn remove_codex_server(existing: &[u8]) -> Result<String> {
    let text = std::str::from_utf8(existing).context("Codex config is not valid UTF-8")?;
    let normalized = text.replace("\r\n", "\n");
    let lines = normalized.lines().collect::<Vec<_>>();
    let mut kept = Vec::with_capacity(lines.len());
    let mut index = 0;
    while index < lines.len() {
        if is_leteo_codex_section(lines[index]) {
            index += 1;
            while index < lines.len() && !is_toml_section(lines[index]) {
                index += 1;
            }
            continue;
        }
        kept.push(lines[index]);
        index += 1;
    }
    let kept = render::without_leteo_codex_hooks(&kept);
    let body = kept.join("\n");
    Ok(with_line_endings_of(text, format!("{}\n", body.trim_end())))
}

pub fn remove_memory_protocol(existing: &str) -> String {
    let text = existing.replace("\r\n", "\n");
    let stripped = strip_memory_protocol_blocks(&text);
    if stripped == text {
        return existing.to_owned();
    }
    let trimmed = stripped.trim();
    let desired = if trimmed.is_empty() {
        String::new()
    } else {
        format!("{trimmed}\n")
    };
    with_line_endings_of(existing, desired)
}

fn with_line_endings_of(source: &str, text: String) -> String {
    if source.contains("\r\n") {
        text.replace('\n', "\r\n")
    } else {
        text
    }
}

fn remove_hooks(existing: &[u8]) -> Result<String> {
    let text = std::str::from_utf8(existing).context("hook settings are not valid UTF-8")?;
    let settings = jsonc::parse(existing).context("hook settings are not valid JSON")?;
    let edited = strip_leteo_hook_events(text, &settings, &["hooks"], &[])?;
    if events_object_is_empty(&settings, &["hooks"]) {
        return Ok(jsonc::remove_member(&edited, &[], "hooks")?.unwrap_or(edited));
    }
    Ok(edited)
}

/// Removes Leteo's hook registrations from the events object at `events_path`,
/// editing the text instead of re-serialising it, and dropping an event that
/// is left with nothing in it.
///
/// Every event is looked at, not only the ones about to be written: a hook that
/// moved between events — `session-stop` went from `Stop` to `SessionEnd` —
/// would otherwise leave its old registration behind on every machine that had
/// already run setup, firing beside the new one forever.
///
/// `keep` names the events that are about to be written again, so removing an
/// entry and putting it back does not move the event to the end of the file.
fn strip_leteo_hook_events(
    text: &str,
    config: &Value,
    events_path: &[&str],
    keep: &[&str],
) -> Result<String> {
    let Some(events) = value_at_path(config, events_path).and_then(Value::as_object) else {
        return Ok(text.to_owned());
    };
    let mut edited = text.to_owned();
    for (event, list) in events {
        let Some(list) = list.as_array() else {
            continue;
        };
        let indices: Vec<usize> = list
            .iter()
            .enumerate()
            .filter(|(_, entry)| is_leteo_hook_entry(entry))
            .map(|(index, _)| index)
            .collect();
        if !indices.is_empty() {
            let mut path: Vec<&str> = events_path.to_vec();
            path.push(event);
            edited = jsonc::remove_elements(&edited, &path, &indices)?;
        }
        // An array with nothing else in it goes with Leteo's entry, empty or
        // not — the event exists because somebody registered something, and
        // what is left says the same thing as no event at all.
        if list.iter().all(is_leteo_hook_entry) && !keep.contains(&event.as_str()) {
            edited = jsonc::remove_member(&edited, events_path, event)?.unwrap_or(edited);
        }
    }
    Ok(edited)
}

/// Whether the events object at `events_path` holds nothing but Leteo's own
/// entries, which is what is left once they are removed.
fn events_object_is_empty(config: &Value, events_path: &[&str]) -> bool {
    value_at_path(config, events_path)
        .and_then(Value::as_object)
        .is_some_and(|events| {
            events.values().all(|list| {
                list.as_array()
                    .is_some_and(|list| list.iter().all(is_leteo_hook_entry))
            })
        })
}

fn value_at_path<'v>(value: &'v Value, path: &[&str]) -> Option<&'v Value> {
    let mut node = value;
    for key in path {
        node = node.get(*key)?;
    }
    Some(node)
}

fn zcode_hook_runner_disabled(config: &Value) -> bool {
    config.get("hooks").and_then(|hooks| hooks.get("enabled")) == Some(&Value::Bool(false))
}

pub fn setup(agent: &str, options: &SetupOptions) -> Result<SetupResult> {
    let adapter = find_adapter(agent)?;
    let environment = SetupEnvironment::resolve(options)?;
    refuse_a_path_that_will_not_be_there(&environment.executable)?;
    let paths = resolve_paths(adapter, &environment);
    if pi_package::is_pi(adapter) {
        return pi_package::setup(adapter, options, &environment, &paths.mcp_config);
    }

    let existing_config = read_optional(&paths.mcp_config)?;

    // ZCode's hook runner starts switched off, and Leteo refuses rather than
    // write registrations the client will not read. The question is asked
    // here, before anything is written: its hooks share the MCP config file,
    // so a refusal that arrived after the server step would leave a
    // half-install — a new server entry reporting failure beside it.
    if options.install_hooks
        && adapter.config_format == ConfigFormat::Json(McpFormat::Zcode)
        && existing_config
            .as_deref()
            .and_then(|bytes| jsonc::parse(bytes).ok())
            .is_some_and(|config| zcode_hook_runner_disabled(&config))
    {
        anyhow::bail!(
            "{} sets hooks.enabled to false, which tells this client to run no \
             configuration hooks at all — Leteo's registrations would be written \
             and then ignored. Turn it back on there and run this again.",
            paths.mcp_config.display()
        );
    }
    let desired_config = match adapter.config_format {
        ConfigFormat::Json(format) => render_json_config(
            &paths.mcp_config,
            existing_config.as_deref(),
            format,
            &environment.executable,
            options.tools.as_deref().unwrap_or(DEFAULT_TOOLS),
        )?,
        ConfigFormat::CodexToml => render_codex_config(
            existing_config.as_deref(),
            executable_string(&environment.executable)?,
            options.tools.as_deref().unwrap_or(DEFAULT_TOOLS),
        )?,
        ConfigFormat::DshPatch => render_dsh_patch_config(
            existing_config.as_deref(),
            executable_string(&environment.executable)?,
            options.tools.as_deref().unwrap_or(DEFAULT_TOOLS),
        )?,
    };

    let mut actions = vec![apply_content(
        &paths.mcp_config,
        existing_config.as_deref(),
        desired_config.as_bytes(),
        ActionKind::McpConfiguration,
        options.dry_run,
    )?];

    if options.install_instructions {
        let instructions_path = paths.instructions.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "{} has no instruction file; it receives the memory protocol at runtime",
                adapter.display_name
            )
        })?;
        let existing_instructions = read_optional(instructions_path)?;
        let existing_text = existing_instructions
            .as_deref()
            .map(|content| {
                std::str::from_utf8(content)
                    .with_context(|| format!("{} is not valid UTF-8", instructions_path.display()))
            })
            .transpose()?
            .unwrap_or_default();
        let desired_instructions =
            render_instructions(adapter, existing_text, existing_instructions.is_none());
        actions.push(apply_content(
            instructions_path,
            existing_instructions.as_deref(),
            desired_instructions.as_bytes(),
            ActionKind::Instructions,
            options.dry_run,
        )?);
    }

    if options.install_hooks {
        let hooks_path = paths.hooks.as_ref().ok_or_else(|| {
            anyhow::anyhow!(
                "{} does not support Leteo lifecycle hooks yet",
                adapter.display_name
            )
        })?;
        if let Some(bundle) = installed_plugin_hooks(&environment, adapter) {
            anyhow::bail!(
                "the Leteo plugin already registers these hooks at {}, and installing them \
                 again would run every event twice — storing each prompt twice. Run without \
                 --hooks, or remove the plugin first.",
                bundle.display()
            );
        }
        // For Codex the hooks and the server share one file. Building on what
        // the server write just decided, rather than on what was read before
        // it, keeps the two from racing — and matters most under `--dry-run`,
        // where nothing is on disk to read back and the hooks would otherwise
        // be reported as dropping the server they were meant to sit beside.
        let existing_hooks = if hooks_path == &paths.mcp_config {
            Some(desired_config.into_bytes())
        } else {
            read_optional(hooks_path)?
        };
        let desired_hooks = if adapter.config_format == ConfigFormat::Json(McpFormat::Zcode) {
            render::render_zcode_hooks(
                hooks_path,
                existing_hooks.as_deref(),
                adapter.hook_registrations,
                &environment.executable,
            )?
        } else {
            match adapter.config_format {
                ConfigFormat::CodexToml => render::render_codex_hooks(
                    existing_hooks.as_deref(),
                    adapter.hook_registrations,
                    &environment.executable,
                )?,
                ConfigFormat::Json(_) => render::render_hooks_config(
                    hooks_path,
                    existing_hooks.as_deref(),
                    adapter.hook_registrations,
                    &environment.executable,
                )?,
                ConfigFormat::DshPatch => unreachable!("DeepSeek Harness takes no hooks"),
            }
        };
        actions.push(apply_content(
            hooks_path,
            existing_hooks.as_deref(),
            desired_hooks.as_bytes(),
            ActionKind::Hooks,
            options.dry_run,
        )?);
    }

    Ok(SetupResult {
        agent: adapter.slug,
        dry_run: options.dry_run,
        actions,
    })
}

/// The stable link a package manager keeps, when the executable is a versioned one.
///
/// `setup` writes the running binary's path into every agent config. For a
/// Homebrew install, `current_exe()` resolves through `bin/leteo` into
/// `<prefix>/Cellar/leteo/<version>/bin/leteo`, and `brew upgrade` removes the
/// versioned directory — after which every hook and the MCP server fail, and a
/// hook that fails says nothing by design, so the memory simply stops being
/// recorded. The stable `<prefix>/bin/leteo` link survives the upgrade, so it is
/// what gets written.
///
/// mise and asdf have the same shape: `…/installs/<tool>/<version>/…` with a
/// `…/shims/<tool>` link beside it. Both are recognised by the versioned
/// directory and the link that sits next to it, and the link is preferred only
/// when it is actually there, so an ordinary install keeps its canonical path.
fn stable_package_path(executable: &Path) -> Option<PathBuf> {
    let name = executable.file_name()?;
    let components: Vec<_> = executable.components().collect();
    let (root, link_dir) = versioned_package_root(&components)?;
    let prefix: PathBuf = components[..root].iter().collect();
    let candidate = prefix.join(link_dir).join(name);
    candidate.exists().then_some(candidate)
}

/// Where a versioned package directory starts, and the link directory beside it.
///
/// The component after the marker is the tool and the one after that its
/// version, so a path with nothing past the tool — a real directory somebody
/// happened to name `Cellar` — is not one of these layouts.
fn versioned_package_root(
    components: &[std::path::Component<'_>],
) -> Option<(usize, &'static str)> {
    components
        .iter()
        .enumerate()
        .find_map(|(index, component)| {
            let versioned = components.len() > index + 2;
            match (component.as_os_str().to_str(), versioned) {
                (Some("Cellar"), true) => Some((index, "bin")),
                (Some("installs"), true) => Some((index, "shims")),
                _ => None,
            }
        })
}

/// The package a `node_modules` path holds, when its name can be read.
///
/// A scoped name is two components, an unscoped one a single component. A dot
/// entry is layout rather than a package — `.bin` holds the links a package
/// declares, and naming it in `npm uninstall -g` would print a command that
/// removes nothing — so it answers `None` like an unreadable name does.
fn node_modules_package(components: &[std::path::Component<'_>], index: usize) -> Option<String> {
    let first = components.get(index + 1)?.as_os_str().to_str()?;
    if first.starts_with('.') {
        return None;
    }
    if first.starts_with('@') {
        let second = components.get(index + 2)?.as_os_str().to_str()?;
        Some(format!("{first}/{second}"))
    } else {
        Some(first.to_owned())
    }
}

/// Where npm's own directory starts, in the components of a path.
///
/// The marker alone is the question: a name that cannot be read, or that is a
/// dot entry rather than a package, is still a path npm owns and will delete.
fn node_modules_marker(components: &[std::path::Component<'_>]) -> Option<usize> {
    components
        .iter()
        .position(|component| component.as_os_str() == "node_modules")
}

/// A binary a package manager installed, and the command that removes it.
///
/// The third thing this module has to say about the layouts
/// [`stable_package_path`] recognises: `setup` prefers the link a versioned
/// install keeps, [`refuse_a_path_that_will_not_be_there`] declines to write an
/// npm path that will disappear, and an uninstall must not take the file at all.
/// Deleting it leaves the manager's record disagreeing with the disk, and the
/// next upgrade or reinstall acts on a file that is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PackageOwner {
    /// What installed it: `Homebrew`, `mise`, `asdf` or `npm`.
    pub manager: &'static str,
    /// The command that removes it, as somebody would type it.
    pub command: String,
}

/// The package manager that owns this executable, if one does.
///
/// `None` is the ordinary case — a binary somebody downloaded or built — and is
/// the only case where deleting the file is the right thing to do.
pub(crate) fn package_owner(executable: &Path) -> Option<PackageOwner> {
    let components: Vec<_> = executable.components().collect();
    if let Some(index) = node_modules_marker(&components) {
        // The components just above `node_modules` are the only thing that says
        // which npm install this is: `_npx` — at or two above, because the cache
        // keeps a hash directory between — is the npx cache, `lib` (or nominally
        // `npm` on Windows) is a global prefix, and anything else is a project.
        let cache = components[..index]
            .iter()
            .rev()
            .take(2)
            .any(|component| component.as_os_str() == "_npx");
        let parent = index
            .checked_sub(1)
            .and_then(|above| components[above].as_os_str().to_str());
        // A name that cannot be read falls back to the package Leteo publishes,
        // because the alternative is a command carrying a path component.
        let package =
            node_modules_package(&components, index).unwrap_or_else(|| NPM_PACKAGE.to_owned());
        return Some(PackageOwner {
            manager: "npm",
            command: if cache {
                "npm cache clean --force".to_owned()
            } else if matches!(parent, Some("lib") | Some("npm")) {
                format!("npm uninstall -g {package}")
            } else {
                format!("npm uninstall {package}")
            },
        });
    }

    let (root, _) = versioned_package_root(&components)?;
    // The tool's directory, not the file's name: mise on Windows calls the file
    // `leteo.exe`, and a package may ship a differently named binary inside the
    // tool it installed. The component after the marker is the formula or tool
    // the package manager knows.
    let name = components.get(root + 1)?.as_os_str().to_str()?;
    let manager = match components[root].as_os_str().to_str()? {
        "Cellar" => "Homebrew",
        "installs" => {
            // mise and asdf keep the same `installs/<tool>/<version>` shape;
            // which one this is, only the directory immediately above it says.
            // An `asdf` anywhere higher up is somebody's home directory or mount
            // point, not the manager — a mise install underneath one must not
            // be told to run `asdf uninstall`.
            let parent = root
                .checked_sub(1)
                .and_then(|index| components[index].as_os_str().to_str());
            if parent == Some("asdf") || parent == Some(".asdf") {
                "asdf"
            } else {
                "mise"
            }
        }
        _ => return None,
    };
    let command = match manager {
        "Homebrew" => format!("brew uninstall {name}"),
        "asdf" => format!("asdf uninstall {name}"),
        _ => format!("mise uninstall {name}"),
    };
    Some(PackageOwner { manager, command })
}

/// Refuse to write a path that the package manager owns.
///
/// `setup` writes the absolute path of the running binary into an agent's
/// configuration, which is right for a binary somebody installed and wrong for
/// one npm is holding on their behalf. Run through the npm wrapper, that path
/// is inside the package's own cache:
///
/// ```text
/// "command": "/home/u/.npm/_npx/1a19a25e/node_modules/@asanabrial/leteo/vendor/…"
/// ```
///
/// and it goes away on `npm cache clean`, when npx evicts the entry, or when
/// the version changes. When it does, the MCP server stops starting and all
/// five hooks fail — silently, because a hook that fails says nothing by
/// design so that a broken Leteo never blocks a prompt. The memory simply
/// stops being recorded and nothing anywhere says why.
///
/// So it is refused where somebody is standing there to read the sentence,
/// rather than left to break later with nobody watching. `node_modules` is the
/// marker because it covers both routes npm has — the `_npx` cache and a global
/// install — and appears in neither of the places a person installs a binary.
fn refuse_a_path_that_will_not_be_there(executable: &Path) -> Result<()> {
    let components: Vec<_> = executable.components().collect();
    if node_modules_marker(&components).is_some() {
        anyhow::bail!(
            "this Leteo is the one npm is holding, at {}, and that path is deleted by \
             `npm cache clean` or by the next version — the hooks written against it would \
             then fail silently. Point your client at the wrapper instead, which stays \
             put:\n\n  \"command\": \"npx\", \"args\": [\"-y\", \"{}\", \"mcp\"]\n\n\
             Or install Leteo itself and run this again: https://github.com/asanabrial/leteo#install",
            executable.display(),
            NPM_PACKAGE
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HookRegistration {
    pub event: &'static str,
    pub slug: &'static str,
    pub matcher: Option<&'static str>,
    pub timeout_seconds: u64,
    /// The MCP tool this hook calls on the agent's behalf, if any.
    ///
    /// An agent whose bundle carries the hook has no use for the tool, and its
    /// schema is paid on every session by a client that loads schemas up front.
    /// Read by `hooked_tool_profile`, so the hook and the tool it replaces are
    /// paired here and nowhere else.
    pub covers: Option<&'static str>,
}

/// The lifecycle events Leteo registers, with the matcher and timeout each one
/// needs. `session-stop` sits on `SessionEnd`, not on `Stop`.
///
/// `Stop` fires when the agent finishes a reply — at the end of every turn, not
/// at the end of the conversation. Registered there, the hook ended the session
/// on every turn and deleted the reminder debounce with it, which is what made
/// the save reminder appear on every single prompt instead of every fifteen
/// minutes. Anything named for a session belongs on the event that means the
/// session is over.
pub const SESSION_START: HookRegistration = HookRegistration {
    event: "SessionStart",
    slug: "session-start",
    matcher: Some("startup|clear"),
    timeout_seconds: 10,
    covers: None,
};
pub const POST_COMPACTION: HookRegistration = HookRegistration {
    event: "SessionStart",
    slug: "post-compaction",
    matcher: Some("compact"),
    timeout_seconds: 10,
    covers: None,
};
pub const USER_PROMPT_SUBMIT: HookRegistration = HookRegistration {
    event: "UserPromptSubmit",
    slug: "user-prompt-submit",
    matcher: None,
    timeout_seconds: 5,
    covers: Some("mem_save_prompt"),
};
pub const SUBAGENT_STOP: HookRegistration = HookRegistration {
    event: "SubagentStop",
    slug: "subagent-stop",
    matcher: None,
    timeout_seconds: 10,
    covers: Some("mem_capture_passive"),
};
// Three, not five, because Codex caps this one: asking for more earns
// "clamping SessionEnd hook timeout to 3s" on every single session. It is
// the event that runs while the agent is shutting down, so the cap is fair.
// One number rather than one per agent, because there is room — against a
// 3530-memory store `session-stop` takes 34ms, and 742ms on a cold start.
pub const SESSION_END: HookRegistration = HookRegistration {
    event: "SessionEnd",
    slug: "session-stop",
    matcher: None,
    timeout_seconds: 3,
    covers: Some("mem_session_end"),
};

const HOOK_EVENTS: &[HookRegistration] = &[
    SESSION_START,
    POST_COMPACTION,
    USER_PROMPT_SUBMIT,
    SUBAGENT_STOP,
    SESSION_END,
];

/// The registration a `leteo hook <slug>` command runs, by its slug.
pub fn hook_registration(slug: &str) -> Option<HookRegistration> {
    HOOK_EVENTS
        .iter()
        .find(|registration| registration.slug == slug)
        .copied()
}

/// The tool profile for an install that carries these hooks: the agent
/// profile, less every tool one of them already calls.
///
/// For the plugin bundles, which ship their hooks and their server together and
/// so cannot have one without the other. `setup --hooks` keeps the full agent
/// profile: it registers the same events in clients whose firing of each one is
/// not established, and a client that never fires `SessionEnd` would be left
/// with no way at all to close a session.
pub fn hooked_tool_profile(registrations: &[HookRegistration]) -> String {
    let covered: std::collections::BTreeSet<&str> = registrations
        .iter()
        .filter_map(|registration| registration.covers)
        .collect();
    std::iter::once(DEFAULT_TOOLS.to_owned())
        .chain(covered.into_iter().map(|tool| format!("-{tool}")))
        .collect::<Vec<_>>()
        .join(",")
}

/// What ZCode can actually fire: three of the five.
///
/// Its client supports exactly seven events (`SessionStart`, `UserPromptSubmit`,
/// `PreToolUse`, `PermissionRequest`, `PostToolUse`, `PostToolUseFailure`,
/// `Stop`) — there is no `SubagentStop` and no `SessionEnd`, so those two
/// hooks have nowhere to land. `session-stop` is *not* moved onto `Stop` for
/// the reason written on `SESSION_END`: `Stop` fires at the end of every
/// reply, where ending a session deletes the reminder debounce and broke the
/// save reminder for real once. On ZCode the closing summary therefore comes
/// from the agent calling `mem_session_summary` itself, or not at all.
pub const ZCODE_HOOK_REGISTRATIONS: &[HookRegistration] =
    &[SESSION_START, POST_COMPACTION, USER_PROMPT_SUBMIT];

/// Whether a command line runs one of Leteo's own hooks.
///
/// # Why the subcommand is not enough
///
/// This asked only whether the text held `hook session-start`, and that is not
/// a name Leteo owns. `session-start`, `session-end` and `user-prompt-submit`
/// are the events *the agent* defines, so any tool hooking the same agent
/// spells its commands the same way — the machine this was found on had
/// `warden.exe hook session-start` sitting in the same `settings.json`.
///
/// Every caller either deletes what this matches or reports it as Leteo's, so
/// a false positive was a tool quietly eating another tool's configuration on
/// install, on uninstall, and a `doctor` that told the person to remove hooks
/// Leteo had never written.
///
/// So the executable is checked too. It is the last path segment before the
/// subcommand, with the surrounding quotes and any `.exe` taken off, and it has
/// to be `leteo`. Being wrong in this direction costs a hook of ours left
/// behind for somebody who renamed the binary; being wrong in the other costs
/// somebody else's work.
pub(super) fn runs_a_leteo_hook(command: &str) -> bool {
    HOOK_EVENTS
        .iter()
        .any(|registration| runs_this_leteo_hook(command, registration))
}

fn runs_this_leteo_hook(command: &str, registration: &HookRegistration) -> bool {
    command
        .match_indices(&format!("hook {}", registration.slug))
        .any(|(at, _)| names_the_leteo_binary(&command[..at]))
}

/// Whether what precedes a `hook <slug>` is Leteo's own binary.
///
/// Works on raw file text as well as on a parsed JSON string, which is why the
/// escaping is stripped rather than parsed: in `settings.json` on disk the same
/// command reads `\"C:\\...\\leteo.exe\" hook session-start`, and both forms
/// have to answer the same.
fn names_the_leteo_binary(before: &str) -> bool {
    let executable = before.trim_end().trim_end_matches(['"', '\'', '\\']);
    let name = executable
        .rsplit(['/', '\\', ' ', '\t', '"', '\''])
        .next()
        .unwrap_or(executable);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    name.eq_ignore_ascii_case("leteo")
}

fn is_leteo_hook_entry(entry: &Value) -> bool {
    entry
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|hooks| {
            hooks.iter().any(|hook| {
                hook.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(runs_a_leteo_hook)
            })
        })
}

/// The root directories setup may take from the process environment.
///
/// Gathered into one value rather than read at each place a path is built, so a
/// test can substitute the whole set instead of writing to the process
/// environment. `std::env::set_var` is `unsafe` in the 2024 edition precisely
/// because it races every other thread, and a test that called it would decide
/// for the whole suite which directory setup reads. `SetupOptions` overrides
/// every field here, so a test that names them all never resolves this
/// machine's.
#[derive(Debug, Clone)]
struct EnvironmentRoots {
    config_home: Option<PathBuf>,
    app_data: Option<PathBuf>,
    claude_config: Option<PathBuf>,
    dsh_home: Option<PathBuf>,
    pi_agent_dir: Option<PathBuf>,
}

impl EnvironmentRoots {
    fn from_process() -> Self {
        Self {
            config_home: env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
            app_data: env::var_os("APPDATA").map(PathBuf::from),
            claude_config: env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from),
            dsh_home: env::var_os("DSH_HOME").map(PathBuf::from),
            pi_agent_dir: env::var_os("PI_CODING_AGENT_DIR").map(PathBuf::from),
        }
    }
}

impl SetupEnvironment {
    fn resolve(options: &SetupOptions) -> Result<Self> {
        Self::resolve_with(options, &EnvironmentRoots::from_process())
    }

    /// `resolve` with the environment handed in, so a test can prove that
    /// `SetupOptions` overrides every root the environment could supply.
    fn resolve_with(options: &SetupOptions, environment: &EnvironmentRoots) -> Result<Self> {
        let platform = options.platform.unwrap_or_else(Platform::current);
        let home = match &options.home_dir {
            Some(path) => path.clone(),
            None => system_home_dir()?,
        };
        require_absolute(&home, "home directory")?;

        let config_home =
            resolve_optional_root(options.config_home.clone(), environment.config_home.clone());
        let app_data =
            resolve_optional_root(options.app_data.clone(), environment.app_data.clone());
        let executable = match &options.executable {
            Some(path) => path.clone(),
            None => env::current_exe().context("resolve the Leteo executable")?,
        };
        require_absolute(&executable, "Leteo executable")?;
        // Canonicalization resolves symlinks, but on Windows it also returns a
        // `\\?\` verbatim path that agent launchers refuse to execute.
        let executable = crate::project::remove_windows_verbatim_prefix(
            executable.canonicalize().unwrap_or(executable),
        );
        // Canonicalization is what turns `bin/leteo` into the versioned Cellar
        // path; this puts it back when the package manager left a stable link
        // for exactly this reason.
        let executable = stable_package_path(&executable).unwrap_or(executable);

        Ok(Self {
            platform,
            home,
            config_home,
            app_data,
            executable,
            // Read once here rather than at each place a Claude path is built,
            // so one run cannot resolve half its paths against one directory
            // and half against another.
            claude_config: resolve_optional_root(
                options.claude_config.clone(),
                environment.claude_config.clone(),
            ),
            dsh_home: resolve_optional_root(options.dsh_home.clone(), environment.dsh_home.clone()),
            pi_agent_dir: resolve_optional_root(
                options.pi_agent_dir.clone(),
                environment.pi_agent_dir.clone(),
            ),
        })
    }

    fn xdg_config_root(&self) -> PathBuf {
        self.config_home
            .clone()
            .unwrap_or_else(|| self.home.join(".config"))
    }

    fn roaming_root(&self) -> PathBuf {
        self.app_data
            .clone()
            .unwrap_or_else(|| self.home.join("AppData").join("Roaming"))
    }

    fn pi_agent_dir(&self) -> PathBuf {
        self.pi_agent_dir
            .clone()
            .unwrap_or_else(|| self.home.join(".pi").join("agent"))
    }

    fn dsh_home_dir(&self) -> PathBuf {
        self.dsh_home
            .clone()
            .unwrap_or_else(|| self.home.join(".dsh"))
    }
}

fn find_adapter(agent: &str) -> Result<&'static AgentAdapter> {
    agents::REGISTRY
        .iter()
        .find(|adapter| adapter.slug == agent)
        .ok_or_else(|| {
            let supported = agents::REGISTRY
                .iter()
                .map(|adapter| adapter.slug)
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::anyhow!("unknown agent {agent:?}; supported agents: {supported}")
        })
}

fn resolve_optional_root(
    explicit: Option<PathBuf>,
    environment: Option<PathBuf>,
) -> Option<PathBuf> {
    explicit.or(environment).filter(|path| path.is_absolute())
}

fn system_home_dir() -> Result<PathBuf> {
    crate::paths::home_dir()
}

fn require_absolute(path: &Path, name: &str) -> Result<()> {
    if !path.is_absolute() {
        bail!("{name} must be absolute, got {}", path.display());
    }
    Ok(())
}

fn executable_string(executable: &Path) -> Result<&str> {
    executable.to_str().with_context(|| {
        format!(
            "Leteo executable path is not valid UTF-8: {}",
            executable.display()
        )
    })
}

fn mcp_entry(format: McpFormat, executable: &Path, tools: &str) -> Result<Value> {
    let command = executable_string(executable)?;
    let profile = format!("--tools={tools}");
    Ok(match format {
        McpFormat::McpServers => json!({
            "command": command,
            "args": ["mcp", profile]
        }),
        McpFormat::Servers => json!({
            "type": "stdio",
            "command": command,
            "args": ["mcp", profile]
        }),
        McpFormat::Mcp => json!({
            "type": "local",
            "command": [command, "mcp", profile],
            "enabled": true
        }),
        // Pi takes Leteo as a package, and an MCP entry beside it would
        // register every tool twice. `pi_package` handles Pi before any
        // entry is rendered.
        McpFormat::Pi => bail!("Pi registers Leteo through its package, not an MCP entry"),
        McpFormat::Zcode => json!({
            "type": "stdio",
            "command": command,
            "args": ["mcp", profile]
        }),
        McpFormat::CommandCode => json!({
            "transport": "stdio",
            "enabled": true,
            "command": command,
            "args": ["mcp", profile]
        }),
    })
}

pub const DEFAULT_TOOLS: &str = "agent";

fn render_codex_config(existing: Option<&[u8]>, executable: &str, tools: &str) -> Result<String> {
    let existing = match existing {
        Some(content) => std::str::from_utf8(content).context("Codex config is not valid UTF-8")?,
        None => "",
    };
    let normalized = existing.replace("\r\n", "\n");
    let lines = normalized.lines().collect::<Vec<_>>();
    let mut kept = Vec::with_capacity(lines.len());
    let mut index = 0;

    while index < lines.len() {
        if is_leteo_codex_section(lines[index]) {
            index += 1;
            while index < lines.len() && !is_toml_section(lines[index]) {
                index += 1;
            }
            continue;
        }
        kept.push(lines[index]);
        index += 1;
    }

    let command = serde_json::to_string(executable).context("quote Leteo executable for TOML")?;
    let block = format!(
        "[mcp_servers.{SERVER_NAME}]\ncommand = {command}\nargs = [\"mcp\", \"--tools={tools}\"]"
    );
    let base = kept.join("\n");
    let base = base.trim_end();
    let desired = if base.is_empty() {
        format!("{block}\n")
    } else {
        format!("{base}\n\n{block}\n")
    };
    Ok(with_line_endings_of(existing, desired))
}

fn is_leteo_codex_section(line: &str) -> bool {
    let line = line.trim();
    line == "[mcp_servers.leteo]"
        || line == "[mcp_servers.\"leteo\"]"
        || line.starts_with("[mcp_servers.leteo.")
        || line.starts_with("[mcp_servers.\"leteo\".")
}

fn is_toml_section(line: &str) -> bool {
    let line = line.trim();
    line.starts_with('[') && line.ends_with(']')
}

pub fn upsert_memory_protocol(existing: &str) -> String {
    let text = existing.replace("\r\n", "\n");
    let block = format!(
        "{MEMORY_PROTOCOL_BEGIN}\n\n{}\n\n{MEMORY_PROTOCOL_END}",
        MEMORY_PROTOCOL.trim()
    );

    let Some(start) = text.find(MEMORY_PROTOCOL_BEGIN) else {
        let trimmed = text.trim_end();
        let desired = if trimmed.is_empty() {
            format!("{block}\n")
        } else {
            format!("{trimmed}\n\n{block}\n")
        };
        return with_line_endings_of(existing, desired);
    };

    // A block that opens and never closes: a hand-edit that took the end marker
    // with it, or a write that did not finish. Where it was meant to stop cannot
    // be known, and guessing costs whatever the person wrote after it — so the
    // block is closed where it opened and the orphaned body stays in the file as
    // ordinary text, visible and theirs to delete.
    //
    // Appending a second block instead, which is what this did, left the file
    // with two begin markers. The next run spliced from the first marker to the
    // second block's end marker and took everything in between with it.
    let end = match text[start..].find(MEMORY_PROTOCOL_END) {
        Some(relative_end) => start + relative_end + MEMORY_PROTOCOL_END.len(),
        None => start + MEMORY_PROTOCOL_BEGIN.len(),
    };
    let desired = format!(
        "{}{block}{}",
        &text[..start],
        strip_memory_protocol_blocks(&text[end..])
    );
    with_line_endings_of(existing, desired)
}

fn strip_memory_protocol_blocks(text: &str) -> String {
    let mut rest = text;
    let mut kept = String::new();
    while let Some(start) = rest.find(MEMORY_PROTOCOL_BEGIN)
        && let Some(relative_end) = rest[start..].find(MEMORY_PROTOCOL_END)
    {
        kept.push_str(rest[..start].trim_end());
        rest = &rest[start + relative_end + MEMORY_PROTOCOL_END.len()..];
    }
    kept.push_str(rest);
    kept
}

fn render_instructions(adapter: &AgentAdapter, existing: &str, is_new: bool) -> String {
    let existing = if is_new {
        adapter.new_instruction_file
    } else {
        existing
    };
    upsert_memory_protocol(existing)
}

/// The configuration's bytes as text, refusing rather than treating a file it
/// cannot decode as an empty one — the empty path writes Leteo's entry over
/// whatever the bytes held.
fn configuration_text(path: &Path, existing: Option<&[u8]>) -> Result<String> {
    match existing {
        None => Ok(String::new()),
        Some(bytes) => std::str::from_utf8(bytes)
            .map(str::to_owned)
            .with_context(|| format!("{} is not valid UTF-8", path.display())),
    }
}

/// Folds the file's path into an editing error's own sentence.
///
/// A caller that only prints `to_string()` sees the outermost context and not
/// the chain under it, and "edit <path>" on its own names the file without
/// saying what was wrong with it.
fn in_file(path: &Path, error: anyhow::Error) -> anyhow::Error {
    anyhow::anyhow!("{}: {error}", path.display())
}

fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

fn still_configured_sharer(
    adapter: &AgentAdapter,
    instructions: &Path,
    environment: &SetupEnvironment,
) -> Result<Option<&'static str>> {
    for other in agents::REGISTRY {
        if other.slug == adapter.slug {
            continue;
        }
        let paths = resolve_paths(other, environment);
        if paths.instructions.as_deref() != Some(instructions) {
            continue;
        }
        let Some(config) = read_optional(&paths.mcp_config)? else {
            continue;
        };
        if names_leteo(&config, other.config_format) {
            return Ok(Some(other.slug));
        }
    }
    Ok(None)
}

fn names_leteo(config: &[u8], format: ConfigFormat) -> bool {
    let Ok(text) = std::str::from_utf8(config) else {
        return true;
    };
    match format {
        ConfigFormat::Json(format) => match jsonc::parse(text.as_bytes()) {
            Ok(value) => {
                servers_at(&value, format).is_some_and(|servers| servers.contains_key(SERVER_NAME))
            }
            Err(_) => true,
        },
        ConfigFormat::CodexToml => text.contains(&format!("mcp_servers.{SERVER_NAME}")),
        ConfigFormat::DshPatch => dsh_names_leteo(text),
    }
}

fn remove_file(path: &Path, kind: ActionKind, dry_run: bool) -> Result<SetupAction> {
    if !dry_run {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error).with_context(|| format!("remove {}", path.display())),
        }
    }
    Ok(SetupAction {
        kind,
        path: path.to_owned(),
        change: Change::Removed,
        kept_for: None,
    })
}

fn apply_content(
    path: &Path,
    existing: Option<&[u8]>,
    desired: &[u8],
    kind: ActionKind,
    dry_run: bool,
) -> Result<SetupAction> {
    let change = match existing {
        None => Change::Create,
        Some(content) if content == desired => Change::Unchanged,
        Some(_) => Change::Update,
    };

    if !dry_run && change != Change::Unchanged {
        // Every file this touches belongs to somebody else, and most of them
        // hold text that was written by hand. A truncating write that does not
        // finish leaves one that is neither the old file nor the new one.
        crate::files::replace(path, desired)
            .with_context(|| format!("write {}", path.display()))?;
    }

    Ok(SetupAction {
        kind,
        path: path.to_owned(),
        change,
        kept_for: None,
    })
}

#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Serialize)]
pub struct HookHealth {
    pub agent: &'static str,
    pub display_name: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundled: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue: Option<String>,
}

pub fn hook_health(options: &SetupOptions) -> Vec<HookHealth> {
    let Ok(environment) = SetupEnvironment::resolve(options) else {
        return Vec::new();
    };
    supported_agents()
        .iter()
        .filter(|adapter| adapter.supports_hooks())
        .map(|adapter| {
            let configured = resolve_paths(adapter, &environment)
                .hooks
                .filter(|path| file_registers_leteo_hooks(path));
            let bundled = installed_plugin_hooks(&environment, adapter);
            let not_running = if configured.is_some() && bundled.is_some() {
                Some(format!(
                    "{} runs every Leteo hook twice: they are registered both by \
                     the plugin bundle and by `leteo setup {} --hooks`. Remove \
                     the plugin, or run `leteo setup {} --uninstall`.",
                    adapter.display_name, adapter.slug, adapter.slug
                ))
            } else if (configured.is_some() || bundled.is_some())
                && matches!(adapter.config_format, ConfigFormat::CodexToml)
                && !codex_trusts_any_hook(&environment)
            {
                Some(format!(
                    "{} has hooks installed but has not been told to trust any \
                     of them, so none of them run. Start a session and choose \
                     \"Trust all and continue\" on the hooks review screen.",
                    adapter.display_name
                ))
            } else {
                hook_runner_switch_is_off(&environment, adapter)
                    .filter(|_| configured.is_some() || bundled.is_some())
                    .map(|switch| {
                        format!(
                            "{} has hooks installed but {} sets hooks.enabled to \
                             false, so none of them run. Set it back to true there.",
                            adapter.display_name,
                            switch.display()
                        )
                    })
            };
            // A bundle registers every hook by itself, so beside one there is
            // nothing for the configuration to be missing.
            let missing = configured
                .as_deref()
                .filter(|_| bundled.is_none())
                .and_then(|path| missing_hooks_issue(adapter, path));
            let issues: Vec<String> = not_running.into_iter().chain(missing).collect();
            let issue = (!issues.is_empty()).then(|| issues.join(" "));
            HookHealth {
                agent: adapter.slug,
                display_name: adapter.display_name,
                configured,
                bundled,
                issue,
            }
        })
        .collect()
}

/// A configured command whose executable is no longer on disk.
///
/// The companion to [`stable_package_path`]: that keeps a package upgrade from
/// breaking the path, and this is how `doctor` notices when one already has. A
/// hook that fails says nothing by design, so without this the memory simply
/// stops being recorded and nothing anywhere says why.
#[derive(Debug, Clone, Serialize)]
pub struct MissingBinary {
    pub agent: &'static str,
    pub display_name: &'static str,
    /// The configuration file that names the command.
    pub config: PathBuf,
    /// The executable it names, which is not there.
    pub command: PathBuf,
}

/// Whether Pi lists Leteo's package both from npm and as the copy setup wrote.
pub fn pi_package_issue(options: &SetupOptions) -> Option<String> {
    let environment = SetupEnvironment::resolve(options).ok()?;
    pi_package::duplicate_issue(&environment)
}

/// Every configured Leteo command, across every supported agent, whose
/// executable is missing.
///
/// Both surfaces are checked — the MCP server's `command` and the hooks' — for
/// every agent, not only the ones that take hooks, because either one being
/// gone breaks the install. Only absolute paths are checked: a wrapper like
/// `npx` is resolved through `PATH` and is not this to judge.
pub fn missing_binaries(options: &SetupOptions) -> Vec<MissingBinary> {
    let Ok(environment) = SetupEnvironment::resolve(options) else {
        return Vec::new();
    };
    supported_agents()
        .iter()
        .flat_map(|adapter| {
            missing_binaries_for(adapter, &environment)
                .into_iter()
                .map(|(config, command)| MissingBinary {
                    agent: adapter.slug,
                    display_name: adapter.display_name,
                    config,
                    command,
                })
        })
        .collect()
}

fn missing_binaries_for(
    adapter: &AgentAdapter,
    environment: &SetupEnvironment,
) -> Vec<(PathBuf, PathBuf)> {
    let paths = resolve_paths(adapter, environment);
    let mut configs = vec![paths.mcp_config.clone()];
    if let Some(hooks) = paths.hooks
        && hooks != paths.mcp_config
    {
        configs.push(hooks);
    }
    configs
        .into_iter()
        .flat_map(|config| {
            configured_commands(&config, adapter.config_format)
                .into_iter()
                .filter(|command| command.is_absolute() && !command.exists())
                .map(move |command| (config.clone(), command))
        })
        .collect()
}

/// Every Leteo executable path a config names, in either the MCP or hooks shape.
fn configured_commands(path: &Path, format: ConfigFormat) -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    match format {
        ConfigFormat::Json(mcp_format) => json_configured_commands(&text, mcp_format),
        ConfigFormat::CodexToml => toml_configured_commands(&text),
        ConfigFormat::DshPatch => dsh_configured_commands(&text),
    }
}

fn json_configured_commands(text: &str, mcp_format: McpFormat) -> Vec<PathBuf> {
    // OpenCode's config may be a `.jsonc` with comments, which `serde_json`
    // rejects outright; the same reader the writer uses keeps this able to see
    // the command `setup` itself just wrote into that file.
    let Ok(config) = jsonc::parse(text.as_bytes()) else {
        return Vec::new();
    };
    let mut commands = Vec::new();
    if let Some(command) = servers_at(&config, mcp_format)
        .and_then(|servers| servers.get(SERVER_NAME))
        .and_then(|server| server.get("command"))
        .and_then(command_string)
    {
        commands.push(PathBuf::from(command));
    }
    if let Some(hooks) = config.get("hooks").and_then(Value::as_object) {
        // ZCode nests its events one key deeper; Claude and the rest do not.
        let events = hooks
            .get("events")
            .and_then(Value::as_object)
            .unwrap_or(hooks);
        for entries in events.values() {
            let Some(entries) = entries.as_array() else {
                continue;
            };
            for entry in entries {
                let Some(handlers) = entry.get("hooks").and_then(Value::as_array) else {
                    continue;
                };
                for handler in handlers {
                    if let Some(command) = handler.get("command").and_then(Value::as_str)
                        && runs_a_leteo_hook(command)
                        && let Some(path) = hook_command_executable(command)
                    {
                        commands.push(path);
                    }
                }
            }
        }
    }
    commands
}

/// The executable a server entry's `command` names.
///
/// Most formats write it as a string, but `McpFormat::Mcp` — OpenCode and Kilo
/// Code — writes it as an argv array whose first element is the executable,
/// the same shape `setup` itself writes for those agents. A reader that only
/// accepted a string therefore never saw their command at all, and `doctor`
/// reported a healthy installation while their binary was gone.
fn command_string(value: &Value) -> Option<&str> {
    match value {
        Value::String(command) => Some(command),
        Value::Array(parts) => parts.first().and_then(Value::as_str),
        _ => None,
    }
}

/// The executable a `… hook <slug>` command runs.
///
/// The path is quoted when it may hold a space and bare when it may not, which
/// is how `setup` writes it; both come off here.
fn hook_command_executable(command: &str) -> Option<PathBuf> {
    let at = command.find(" hook ")?;
    let before = command[..at].trim();
    let before = before
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(before);
    Some(PathBuf::from(before))
}

fn toml_configured_commands(text: &str) -> Vec<PathBuf> {
    let mut commands = Vec::new();
    let mut in_leteo_server = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_leteo_server = line == "[mcp_servers.leteo]";
            continue;
        }
        let Some(value) = line
            .strip_prefix("command")
            .and_then(|value| value.trim_start().strip_prefix('='))
            .and_then(|value| toml_string_value(value.trim()))
        else {
            continue;
        };
        if runs_a_leteo_hook(&value) {
            commands.extend(hook_command_executable(&value));
        } else if in_leteo_server {
            commands.push(PathBuf::from(value));
        }
    }
    commands
}

/// A TOML basic string's content, for the bytes these commands carry.
///
/// `setup` writes the value with the same escaping a JSON string uses, so the
/// two sequences that can appear — an escaped quote around a path with a space
/// and an escaped backslash on Windows — are the two it undoes.
fn toml_string_value(value: &str) -> Option<String> {
    let inner = value.strip_prefix('"')?.strip_suffix('"')?;
    Some(inner.replace("\\\"", "\"").replace("\\\\", "\\"))
}

fn dsh_configured_commands(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|line| {
            line.trim()
                .strip_prefix("command:")
                .map(str::trim)
                .and_then(|value| value.strip_prefix('\''))
                .and_then(|value| value.strip_suffix('\''))
                .map(|value| PathBuf::from(value.replace("''", "'")))
        })
        .collect()
}

/// What a configuration that holds some of Leteo's hooks lacks of the ones setup
/// writes for that agent.
///
/// One hook used to be enough for `doctor` to call the agent configured. On one
/// machine `session-start` had gone from both Claude Code profiles and the other
/// four had not: none of 203 sessions in a month opened with its memories, and
/// `doctor` answered healthy all along.
fn missing_hooks_issue(adapter: &AgentAdapter, path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let missing: Vec<&str> = adapter
        .hook_registrations
        .iter()
        .filter(|registration| !runs_this_leteo_hook(&text, registration))
        .map(|registration| registration.slug)
        .collect();
    if missing.is_empty() {
        return None;
    }
    let (noun, verb) = if missing.len() == 1 {
        ("hook", "is")
    } else {
        ("hooks", "are")
    };
    Some(format!(
        "{}: the {} {noun} {verb} missing from {}, so Leteo does nothing at that \
         point. Run `leteo setup {} --hooks` to write what is missing.",
        adapter.display_name,
        missing.join(", "),
        path.display(),
        adapter.slug
    ))
}

fn file_registers_leteo_hooks(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|text| runs_a_leteo_hook(&text))
}

fn codex_trusts_any_hook(environment: &SetupEnvironment) -> bool {
    fs::read_to_string(environment.home.join(".codex").join("config.toml"))
        .is_ok_and(|text| text.contains("trusted_hash"))
}

pub fn plugin_registers_hooks(agent: &str, options: &SetupOptions) -> bool {
    let Ok(adapter) = find_adapter(agent) else {
        return false;
    };
    SetupEnvironment::resolve(options)
        .ok()
        .and_then(|environment| installed_plugin_hooks(&environment, adapter))
        .is_some()
}

fn hook_runner_switch_is_off(
    environment: &SetupEnvironment,
    adapter: &AgentAdapter,
) -> Option<PathBuf> {
    if adapter.config_format != ConfigFormat::Json(McpFormat::Zcode) {
        return None;
    }
    let path = resolve_paths(adapter, environment).hooks?;
    let existing = read_optional(&path).ok().flatten()?;
    let config = jsonc::parse(&existing).ok()?;
    zcode_hook_runner_disabled(&config).then_some(path)
}

pub fn hook_runner_switched_off(agent: &str, options: &SetupOptions) -> bool {
    let Ok(adapter) = find_adapter(agent) else {
        return false;
    };
    SetupEnvironment::resolve(options)
        .ok()
        .and_then(|environment| hook_runner_switch_is_off(&environment, adapter))
        .is_some()
}

fn installed_plugin_hooks(
    environment: &SetupEnvironment,
    adapter: &AgentAdapter,
) -> Option<PathBuf> {
    let cache = adapter.plugin_cache_root?(environment)
        .join("plugins")
        .join("cache");
    let mut directories = vec![cache];
    for _ in 0..3 {
        let mut next = Vec::new();
        for directory in directories {
            let Ok(entries) = fs::read_dir(&directory) else {
                continue;
            };
            next.extend(
                entries
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir()),
            );
        }
        directories = next;
    }
    directories.into_iter().find_map(|directory| {
        let manifest = directory.join("hooks").join("hooks.json");
        let text = fs::read_to_string(&manifest).ok()?;
        text.contains("leteo hook").then_some(manifest)
    })
}
