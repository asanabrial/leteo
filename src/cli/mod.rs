use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};

use crate::{
    AddObservation, AddPrompt, SearchMode, SearchOptions, Store, StoreConfig,
    memory::model::{
        ConsolidateObservations, ListDeferredOptions, ListRelationsOptions, ProjectStats,
        ScanOptions,
    },
};

mod args;
mod bootstrap;
mod projects;

pub use args::Cli;
// Exposed for the guard in `setup::tests` that holds the hooks the installer
// writes to the subcommands this binary parses.
#[cfg(test)]
pub(crate) use args::HookEventArgument;
use args::*;
use bootstrap::*;
use projects::*;

impl From<GraphConfigArgument> for crate::obsidian::GraphConfig {
    fn from(value: GraphConfigArgument) -> Self {
        match value {
            GraphConfigArgument::Preserve => Self::Preserve,
            GraphConfigArgument::Force => Self::Force,
            GraphConfigArgument::Skip => Self::Skip,
        }
    }
}

impl From<HookEventArgument> for crate::hooks::HookEvent {
    fn from(value: HookEventArgument) -> Self {
        match value {
            HookEventArgument::SessionStart => Self::SessionStart,
            HookEventArgument::PostCompaction => Self::PostCompaction,
            HookEventArgument::UserPromptSubmit => Self::UserPromptSubmit,
            HookEventArgument::SubagentStop => Self::SubagentStop,
            HookEventArgument::SessionStop => Self::SessionStop,
        }
    }
}

impl std::fmt::Display for MatchMode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::All => formatter.write_str("all"),
            Self::Any => formatter.write_str("any"),
        }
    }
}

pub async fn run(cli: Cli) -> Result<()> {
    match &cli.command {
        Command::CurrentProject => {
            let mut detection = crate::project::detect_current_project();
            // The project this directory belongs to is the one its saves use,
            // and that answer can depend on what the store already holds: a
            // name another repository recorded is settled before the answer is
            // printed. A store that cannot be opened is not an error here —
            // this command is what somebody runs when something is wrong, and
            // the detection is still an answer.
            if detection.error_hint.is_none()
                && !detection.project.is_empty()
                && let Ok(config) = store_config(&cli)
                && let Ok(store) = Store::open(config)
                && let Ok(settled) = store.settle_detected_project(&detection)
            {
                detection.project.clone_from(&settled.project);
                detection.source.clone_from(&settled.source);
                detection.warning = settled.warning.or(detection.warning);
            }
            return print_json(&detection);
        }
        // Adoption replaces the database file, so it has to run before anything
        // opens it.
        Command::Import {
            from_engram: true,
            source,
            dry_run,
            ..
        } => {
            let source = match source {
                Some(path) => absolutize(path)?,
                None => crate::engram::default_database().context(
                    "no Engram database found at ~/.engram/engram.db; pass --source to name one",
                )?,
            };
            let target = store_config(&cli)?.database_path;
            let adoption = crate::engram::adopt(&source, &target, *dry_run)?;
            let mut output = serde_json::to_value(&adoption)?;
            // A dry run wrote nothing, so there is nothing to give a vector to.
            // Opened only now: adoption replaces the file, and a store opened
            // before it would hold the one that was replaced.
            if !*dry_run {
                let store = Store::open(store_config(&cli)?)
                    .context("open the adopted store to give its memories their vectors")?;
                if let Some(object) = output.as_object_mut() {
                    object.insert(
                        "vectors".to_owned(),
                        serde_json::to_value(store.embed_pending())?,
                    );
                }
            }
            return print_json(&output);
        }
        Command::Setup {
            agent,
            interactive,
            dry_run,
            instructions,
            hooks,
            tools,
            language,
            context,
            uninstall,
        } => {
            // Written before anything else, and whatever else this run does.
            // `--language` alone is a complete command: somebody changing which
            // language their memories are written in should not have to
            // reconfigure an agent to say so.
            if let Some(language) = language {
                let data_dir = data_directory(&cli)?;
                let settings = crate::settings::Settings {
                    language: Some(language.trim().to_owned()).filter(|l| !l.is_empty()),
                    ..crate::settings::load_strict(&data_dir)?
                };
                crate::settings::save(&data_dir, &settings)?;
            }
            // The same, for how much a session opens with. Refused rather than
            // ignored when it is not one of the three: a typo that silently
            // kept the old size would be found weeks later, by wondering why
            // the block never got shorter.
            if let Some(context) = context {
                let size = crate::settings::ContextSize::parse(context).with_context(|| {
                    format!("unknown context size {context:?}: expected slim, full or deep")
                })?;
                let data_dir = data_directory(&cli)?;
                let settings = crate::settings::Settings {
                    context_size: Some(size),
                    ..crate::settings::load_strict(&data_dir)?
                };
                crate::settings::save(&data_dir, &settings)?;
            }
            if let Some(agent) = agent.as_deref() {
                let options = crate::setup::SetupOptions {
                    dry_run: *dry_run,
                    install_instructions: *instructions,
                    install_hooks: *hooks,
                    tools: tools.clone(),
                    ..crate::setup::SetupOptions::default()
                };
                if *uninstall {
                    print_json(&crate::setup::uninstall(agent, &options)?)?;
                } else {
                    print_json(&crate::setup::setup(agent, &options)?)?;
                }
            // Both ends have to be a terminal. Reading keys needs a real
            // stdin, so going interactive on output alone leaves the flow
            // waiting for keys that can never arrive.
            } else if *interactive
                || (std::io::IsTerminal::is_terminal(&std::io::stdout())
                    && std::io::IsTerminal::is_terminal(&std::io::stdin()))
            {
                // Someone is watching, so walk them through it. A script gets
                // the JSON below instead, because turning that into a prompt
                // would hang it.
                let database = store_config(&cli)?.database_path;
                let held = stored_observations(&cli);
                // Adoption is only a question when there is nothing to lose.
                // When there is, say so before the wizard starts rather than
                // leaving Engram unmentioned: somebody part-way through a
                // migration would otherwise conclude Leteo cannot see it.
                if let Some(held) = held.filter(|held| *held > 0)
                    && let Some(found) = crate::engram::default_database()
                        .and_then(|path| crate::engram::inspect(&path).ok())
                        .filter(|installation| !installation.is_empty())
                {
                    println!("{}\n", crate::setup::wizard::adoption_note(&found, held));
                }
                // `Some(0)`, not "zero or unknown". A store nobody could read
                // is not an empty one, and reading it as empty got the Engram
                // decision behind this flag wrong: it offered to migrate Engram
                // over the top of it. The language warning asks its own
                // question below, and keeps warning when the store cannot be
                // read.
                let offer = crate::setup::wizard::offer(
                    &database,
                    store_is_known_empty(&cli),
                    stored_language_counts(&cli),
                    &crate::setup::SetupOptions::default(),
                );
                crate::setup::wizard::run_interactive(offer)?;
            } else {
                let agents = crate::setup::supported_agents()
                    .iter()
                    .map(|agent| {
                        serde_json::json!({
                            "slug": agent.slug,
                            "display_name": agent.display_name,
                        })
                    })
                    .collect::<Vec<_>>();
                // Someone arriving from Engram has memories worth keeping and
                // no reason to know that Leteo can take them. Say so here,
                // where they are already looking, rather than in a document.
                print_json(&serde_json::json!({
                    "agents": agents,
                    "engram": engram_offer(&cli),
                }))?;
            }
            // Last, after the agent is configured and the answer is printed:
            // the model is optional and a download is the one slow thing here, so
            // a bad network delays nothing a person asked for.
            if !*uninstall {
                ensure_model(&cli, *dry_run).await;
            }
            return Ok(());
        }
        Command::Model {
            action: ModelCommand::Install { from, url },
        } => {
            let data_dir = data_directory(&cli)?;
            let installed = match from {
                Some(source) => {
                    crate::semantic::install::from_directory(&absolutize(source)?, &data_dir)?
                }
                None => {
                    let base = crate::semantic::install::release_base(url.as_deref());
                    crate::semantic::install::from_release(&base, &data_dir).await?
                }
            };
            return print_json(&installed);
        }
        Command::Uninstall { yes, keep_data } => {
            // Without `--yes` this is a dry run rather than a prompt. The
            // callers that matter — `uninstall.ps1`, `uninstall.sh`, and
            // Windows running the `UninstallString` from Settings — may have no
            // console at all, and a question nobody can answer is worse than no
            // question. Those ask first, in a place a person is looking.
            let options = crate::setup::SetupOptions {
                dry_run: !*yes,
                keep_data: *keep_data,
                ..crate::setup::SetupOptions::default()
            };
            let data_dir = data_directory(&cli)?;
            if *yes {
                eprintln!("{}", crate::setup::UNINSTALL_STARTED);
            }
            let removed = crate::setup::uninstall_everything(&options, &data_dir);
            print_json(&removed)?;
            // A partial uninstall must not read as a clean one. Somebody who
            // ran this to get Leteo off a machine needs to know an agent still
            // has it, and a script needs a non-zero status to notice.
            if *yes && !removed.complete() {
                anyhow::bail!("Leteo was not removed completely; see the report above");
            }
            return Ok(());
        }
        #[cfg(feature = "cloud-server")]
        Command::Cloud {
            command: CloudCommand::Serve,
        } => {
            crate::cloud::CloudServer::from_config(crate::cloud::CloudConfig::from_env())
                .await?
                .serve()
                .await?;
            return Ok(());
        }
        Command::Cloud {
            command: CloudCommand::Health { server, token },
        } => {
            let persisted = crate::cloud::ClientConfig::load(crate::cloud::ClientConfig::path_in(
                data_directory(&cli)?,
            ))?;
            let server = server
                .clone()
                .filter(|server| !server.trim().is_empty())
                .unwrap_or_else(|| persisted.server.clone());
            if server.trim().is_empty() {
                anyhow::bail!(
                    "no cloud server configured; pass --server URL or run: leteo cloud config set --server URL"
                );
            }
            let token = token
                .clone()
                .filter(|token| !token.trim().is_empty())
                .unwrap_or_else(|| persisted.token.clone());
            let remote = crate::cloud::RemoteClient::new(&server, &token)?;
            print_json(&remote.health().await?)?;
            return Ok(());
        }
        #[cfg(feature = "cloud-server")]
        Command::Cloud {
            command: CloudCommand::Admin { command },
        } => {
            run_cloud_admin(command).await?;
            return Ok(());
        }
        Command::Cloud {
            command: CloudCommand::Config { command },
        } => {
            let path = crate::cloud::ClientConfig::path_in(data_directory(&cli)?);
            match command {
                CloudConfigCommand::Show => {
                    let config = crate::cloud::ClientConfig::load(&path)?;
                    print_json(&serde_json::json!({
                        "path": path.to_string_lossy(),
                        "exists": path.exists(),
                        "config": config.redacted(),
                    }))?;
                }
                CloudConfigCommand::Set {
                    server,
                    token,
                    project,
                    poll_interval,
                    enable,
                    disable,
                } => {
                    let mut config = crate::cloud::ClientConfig::load(&path)?;
                    if let Some(server) = server {
                        config.server = server.trim().to_owned();
                    }
                    if let Some(token) = token {
                        config.set_token(token);
                    }
                    if !project.is_empty() {
                        config.projects = project.clone();
                        // And the enrolment table with it.
                        //
                        // Two lists decide whether a memory reaches the cloud,
                        // and they are read at opposite ends: this one says
                        // what the loop may push, and the table in the store
                        // says what is written down to be pushed at all.
                        // Setting one alone left `cloud status` reporting an
                        // enabled, runnable replication of a project whose
                        // every memory was journalled nowhere.
                        //
                        // `cloud enroll` has kept the two aligned from the
                        // other direction since it was written; this is the
                        // same rule from this side. Enrolling queues what the
                        // project already holds, so naming it here replicates
                        // its history rather than only what comes next — and
                        // dropping one from the list stops its journal, which
                        // is what dropping it means.
                        //
                        // The store is opened here rather than for the whole
                        // command: naming a project is the only part of this
                        // that has anything to record, and a `--server` or a
                        // `--token` on their own have no business creating a
                        // database.
                        let mut store = Store::open(store_config(&cli)?)
                            .context("open Leteo store to enrol the configured projects")?;
                        reconcile_enrolment(&mut store, &config.projects)?;
                    }
                    if let Some(poll_interval) = poll_interval {
                        config.poll_interval_seconds = Some(*poll_interval);
                    }
                    if *enable {
                        config.enabled = true;
                    }
                    if *disable {
                        config.enabled = false;
                    }
                    config.save(&path)?;
                    let config = crate::cloud::ClientConfig::load(&path)?;
                    print_json(&serde_json::json!({
                        "path": path.to_string_lossy(),
                        "config": config.redacted(),
                    }))?;
                }
                CloudConfigCommand::Clear => {
                    let removed = match std::fs::remove_file(&path) {
                        Ok(()) => true,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                        Err(error) => {
                            return Err(error)
                                .with_context(|| format!("remove {}", path.display()));
                        }
                    };
                    print_json(&serde_json::json!({
                        "path": path.to_string_lossy(),
                        "removed": removed,
                    }))?;
                }
            }
            return Ok(());
        }
        // The store is what `doctor` reports on, so it opens its own: the
        // shared open below creates a missing one and fails on a malformed one,
        // and both of those are reports to write rather than reasons to exit
        // (#513).
        Command::Doctor {
            check,
            project,
            repair,
            citations,
        } => {
            return run_doctor(&cli, check.clone(), project.clone(), *repair, *citations);
        }
        _ => {}
    }
    // Inside Pi the hook has nothing to do, and must not open the store to find
    // that out. The payload is drained so the agent writing it is not left with
    // a closed pipe.
    if let Command::Hook { .. } = &cli.command
        && crate::hooks::defers_to_pi(
            std::env::var(crate::hooks::PI_HOST_VARIABLE)
                .ok()
                .as_deref(),
            std::env::var(crate::hooks::HOOK_CLIENT_VARIABLE)
                .ok()
                .as_deref(),
        )
    {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        println!("{{}}");
        return Ok(());
    }
    let mut config = store_config(&cli)?;
    // A hook gives up before the agent that launched it does, and it writes
    // without making vectors: what differs about its store is `hooks`'s to say.
    if let Command::Hook { event, .. } = &cli.command {
        crate::hooks::HookEvent::store_config(&mut config, crate::hooks::HookEvent::from(*event));
    }
    let data_directory = config
        .database_path
        .parent()
        .map(Path::to_path_buf)
        .context("the Leteo database path has no parent directory")?;
    let cloud_config_path = crate::cloud::ClientConfig::path_in(&data_directory);
    // The payload is read before the store is opened.
    //
    // A hook that cannot open the store still has to be able to keep a
    // `subagent-stop` capture: the text is the subagent's only copy, and the
    // old order opened the store first, returned on the open error, and never
    // read the event at all. Reading first is also what lets a malformed
    // payload warn without touching the store. Only a hook reads standard
    // input; every other command must not block on a terminal that is not
    // feeding it.
    let hook_input = match &cli.command {
        Command::Hook { .. } => Some(match crate::hooks::read_input(std::io::stdin()) {
            Ok(input) => (input, None),
            Err(error) => (
                crate::hooks::HookInput::default(),
                Some(format!("hook payload could not be read: {error:#}")),
            ),
        }),
        _ => None,
    };
    // A hook answers even when the store cannot be opened at all.
    //
    // The hook module says it plainly — "hooks sit on the agent's critical
    // path: a malformed payload or a store problem must never block the user's
    // prompt" — and then the store was opened out here, before the hook was
    // reached, so the promise was made in one file and broken in another. A
    // database corrupted, on a disk that filled, on a drive that went away:
    // `leteo hook user-prompt-submit` printed a Rust error to stderr and exited
    // 1, on every prompt, for as long as the file stayed broken.
    //
    // So the answer is the empty response and a zero exit, which is what a hook
    // with nothing to add already returns, and the reason goes to stderr where
    // the agent's verbose mode shows it. `leteo doctor` is the place to look
    // next, and it is the one command that has to keep failing loudly.
    // Taken before the open, not after it: `open` is the phase this measures,
    // and a timer started below would always read zero.
    let opening = std::time::Instant::now();
    let store = if reads_only(&cli.command) {
        Store::open_existing(config.clone())
    } else {
        Store::open(config.clone())
    };
    if let (Command::Hook { event, verbose }, Err(error)) = (&cli.command, &store) {
        eprintln!("leteo hook: the store could not be opened: {error:#}");
        // A busy store is the one open failure that is not a reason to give up
        // on the event. A `subagent-stop` capture is the subagent's only copy
        // and a prompt is a thing a person typed, so both are written beside
        // the database for the next open to replay; every other event is
        // bookkeeping a later one repeats anyway.
        if error.is_busy()
            && let Some((input, _)) = &hook_input
        {
            match crate::hooks::HookEvent::from(*event) {
                crate::hooks::HookEvent::SubagentStop => {
                    if let Some((capture, directory, unsettled)) =
                        crate::hooks::pending_capture(input)
                    {
                        let _ = crate::hooks::spool::spool_unsettled(
                            &data_directory,
                            crate::hooks::HookEvent::SubagentStop.hook_event_name(),
                            &capture,
                            &directory,
                            unsettled,
                        );
                    }
                }
                crate::hooks::HookEvent::UserPromptSubmit => {
                    if let Some((session, project, content, directory, unsettled)) =
                        crate::hooks::pending_prompt(input)
                    {
                        let _ = crate::hooks::spool::spool_prompt(
                            &data_directory,
                            crate::hooks::HookEvent::UserPromptSubmit.hook_event_name(),
                            &session,
                            &project,
                            &content,
                            &directory,
                            unsettled,
                        );
                    }
                }
                _ => {}
            }
        }
        if *verbose {
            print_json(&serde_json::json!({
                "warnings": [format!("open Leteo store: {error:#}")],
            }))?;
        } else {
            println!("{{}}");
        }
        return Ok(());
    }
    let mut store = store.context("open Leteo store")?;
    // Where the hook's own time went, from the first thing it does. Only
    // `--verbose` reads it.
    let open = crate::hooks::PhaseTime::since("open", opening);
    match cli.command {
        Command::SessionStart {
            id,
            project,
            directory,
        } => {
            // The project is a required argument here, so naming it is the same
            // deliberate act as `mem_session_start` with a project.
            print_json(&store.create_declared_session(
                &id,
                &project,
                &directory.to_string_lossy(),
            )?)?;
        }
        Command::SessionEnd { id, summary } => {
            print_json(&store.end_session(&id, summary.as_deref())?)?;
        }
        Command::Save {
            title,
            content,
            r#type,
            session,
            project,
            scope,
            topic_key,
            tool_name,
        } => {
            let session = resolve_write_session(&mut store, session, project, Filing::Detection)?;
            // The same attribution the tool makes, on the other door into the
            // same table. This wrote `None` unconditionally, with no comment
            // saying why, beside sixty lines in `mem_save` arguing which
            // question a save may be hung on — and a memory typed at a terminal
            // in the middle of a conversation answers that conversation.
            let prompt_sync_id =
                store.prompt_behind_a_save(&session.id, &session.project, session.named);
            let project = Some(session.project);
            let asked_scope = scope.clone();
            let saved = store.add_observation_from(
                AddObservation {
                    session_id: session.id,
                    kind: r#type,
                    title,
                    content,
                    tool_name,
                    project,
                    scope,
                    topic_key,
                    prompt_sync_id,
                },
                session.directory.as_deref(),
            )?;
            // The same sentence the tool answers with, on the channel a person
            // reads: the JSON reply already carries `replaced`, and a shrink is
            // easier to catch before it scrolls past than inside it.
            if let Some(replaced) = saved.replaced.filter(|replaced| replaced.shrunk) {
                eprintln!(
                    "leteo save: {}",
                    crate::memory::model::shrink_hint(replaced.bytes)
                );
            }
            // The same sentence `mem_save` answers with. `normalize::scope`
            // folds an unknown scope onto `project`, so the value the caller
            // wrote is gone and the memory will not come back from a read
            // narrowed to it — worth saying on the channel a person reads.
            if !crate::memory::normalize::SCOPES.contains(&asked_scope.as_str()) {
                eprintln!(
                    "leteo save: {}",
                    crate::mcp::refiled_scope_hint(&asked_scope)
                );
            }
            print_json(&saved)?;
        }
        Command::Consolidate {
            source_ids,
            r#type,
            title,
            content,
            scope,
            topic_key,
        } => {
            // The session carries no project assertion, the way `delete` makes
            // none: a person named the ids, so no `expected_project` is passed.
            // The replacement is filed where the sources are rather than where
            // this command happens to be run from — see
            // `Store::consolidate_observations` — and its session has to be one
            // of that project's for the same reason: resolved from the working
            // directory it filed a Y memory in X's conversation. The first
            // source is the project the store gives the replacement, and reading
            // it here also lets the command run where no project can be
            // detected, which it otherwise refused with advice it has no flag to
            // follow.
            let source_project = match source_ids.first() {
                Some(id) => store.get_observation(*id)?.project,
                None => None,
            };
            let session =
                resolve_write_session(&mut store, None, source_project, Filing::Elsewhere)?;
            let outcome = store.consolidate_observations_from(
                ConsolidateObservations {
                    session_id: session.id,
                    kind: r#type,
                    title,
                    content,
                    tool_name: None,
                    project: None,
                    scope,
                    topic_key,
                    source_ids,
                    expected_project: None,
                },
                session.directory.as_deref(),
            )?;
            print_json(&outcome)?;
        }
        Command::Search {
            query,
            project,
            all_projects,
            r#type,
            scope,
            limit,
            full,
            match_mode,
        } => {
            let scoped = read_scope(&store, project, all_projects);
            let options = SearchOptions {
                kind: r#type,
                project: scoped.project.clone(),
                scope,
                limit: Some(limit),
                mode: match match_mode {
                    MatchMode::All => SearchMode::All,
                    MatchMode::Any => SearchMode::Any,
                },
                semantic: crate::settings::load_beside(store.database_path()).semantic_search(),
            };
            let cap = store.max_search_results();
            let cap_asked = store.effective_search_limit(options.limit);
            let (found, more, corrections) =
                store.search_with_more_and_corrections(&query, options.clone())?;
            let mut said_cap = false;
            // The same sentence the MCP tool answers with, on the channel a
            // person reads rather than the one a script parses.
            //
            // An empty result reads like "this was never saved" and is usually
            // "your words did not match": memories are written by an agent and
            // are usually in English while the question often is not, and on a
            // real store an English term finds up to twenty memories where its
            // Spanish equivalent finds none. An agent has been told that since
            // the hint was written; somebody at a terminal got `[]`.
            //
            // On stderr because stdout is a JSON array that something may be
            // parsing, and because a search answered by relaxing the question
            // is worth saying out loud either way.
            //
            // And when the directory chose the project, the empty answer has a
            // second possible reason, which the hint above would name wrongly:
            // the words matched, in a project this is not. Saying "try fewer,
            // more distinctive words" to somebody standing in the wrong
            // directory sends them to rewrite a question that was already
            // right. So the store is asked once more, unnarrowed, and only
            // where that finds something does the reason change — a search
            // that would come back empty either way keeps the original hint.
            //
            // The extra query is paid only on an empty answer, and only when
            // nobody named a project.
            if found.is_empty() {
                // The strict pass again, unnarrowed, and nothing else: the whole
                // search used to run twice here, and its relaxed stages counted
                // as matches. One function now answers for both doors.
                let elsewhere = scoped
                    .inferred
                    .then(|| store.strict_matches_unnarrowed(&query, options, cap_asked))
                    .transpose()?;
                match (scoped.project.as_deref(), elsewhere) {
                    (Some(project), Some(elsewhere)) if elsewhere > 0 => eprintln!(
                        "leteo search: {}",
                        crate::mcp::no_match_here_hint(
                            project,
                            elsewhere,
                            cap_asked,
                            "--all-projects",
                        )
                    ),
                    _ => eprintln!("leteo search: {}", crate::mcp::NO_MATCH_HINT),
                }
            } else if !corrections.is_empty() {
                // The same sentence `mem_search` answers with. A corrected page
                // is not a strict one — the words that matched are other words
                // than the ones typed — so it is said before the relaxed-answer
                // line, which would describe it wrongly.
                eprintln!(
                    "leteo search: {}",
                    crate::mcp::corrected_terms_hint(&corrections)
                );
            } else if found.iter().any(|result| result.semantic) {
                eprintln!("leteo search: {}", crate::mcp::SEMANTIC_MATCH_HINT);
            } else if found.iter().any(|result| result.partial) {
                eprintln!("leteo search: {}", crate::mcp::PARTIAL_MATCH_HINT);
            } else if more && found.len() >= cap {
                // `--limit 50` returns twenty and used to say nothing, so the
                // answer read as twenty matches. The branch below cannot cover
                // it: its advice — ask again with a higher limit — is the one
                // thing that cannot help once the store's own maximum is what
                // ended the list. Asked of what came back rather than of what
                // was requested, for the reason `mem_search` gives.
                eprintln!("leteo search: {}", crate::mcp::clamped_hint(cap));
                // The same fact in the caller's own terms, already said.
                said_cap = true;
            } else if more {
                eprintln!("leteo search: {}", crate::mcp::MORE_MATCHED_HINT);
            }
            // A limit the caller asked past, said even when the page came back
            // shorter than it. The branch above speaks only when the cap is
            // what ended a full page; a request of a hundred thousand rows
            // answered with three still applied a number the caller did not
            // choose, and that is the fact this line reports. Zero is the other
            // end of the same range and gets its own sentence, because a
            // minimum reported as "this store's maximum" is untrue.
            if !said_cap && limit > cap_asked {
                eprintln!(
                    "leteo search: --limit {limit} was reduced to {cap_asked}, this store's maximum for one search."
                );
            } else if !said_cap && limit < cap_asked {
                eprintln!(
                    "leteo search: --limit {limit} was raised to {cap_asked}, this store's minimum for one search."
                );
            }
            if full {
                print_json(&found)?;
            } else {
                // The same page `mem_search` answers with: a 400-byte preview on
                // the leading rows and titles only after them. `--full` is the
                // one way to ask for every body whole, because a single memory
                // can be 50,000 bytes and a terminal is a context window too.
                print_json(&crate::mcp::search_page(found, &query))?;
            }
        }
        Command::Prompt {
            content,
            session,
            project,
        } => {
            // A prompt is filed under a project, not the thing that creates
            // one: `--project zzz-new` used to invent the name and file the
            // prompt under it, so a typo became a project in `projects list`
            // (#516). A named session already owns its project, and
            // `resolve_write_session` checks that pairing.
            if let Some(named) = project.as_deref().filter(|name| !name.trim().is_empty())
                && session.as_deref().is_none_or(|id| id.trim().is_empty())
                && !store.project_exists(named)?
            {
                return Err(crate::store::StoreError::ProjectNotFound(
                    crate::memory::normalize::project(named),
                )
                .into());
            }
            let session = resolve_write_session(&mut store, session, project, Filing::Detection)?;
            print_json(&store.add_prompt(AddPrompt {
                session_id: session.id,
                content,
                project: Some(session.project),
            })?)?;
        }
        Command::Recent {
            project,
            all_projects,
            limit,
            summaries,
        } => {
            let scope = read_scope(&store, project, all_projects);
            let found =
                store.recent_observations(scope.project.as_deref(), Some(limit), summaries)?;
            if found.is_empty() {
                say_where_it_is_empty(&store, &scope);
            } else if !summaries {
                // Said only when some were actually held back, and only then:
                // a project with no summaries has nothing to explain.
                // How many fall inside the same window, not how much longer the
                // list got: both are cut to `limit`, so subtracting one from
                // the other is always zero and says nothing.
                let with = store
                    .recent_observations(scope.project.as_deref(), Some(limit), true)
                    .map(|all| {
                        all.iter()
                            .filter(|held| held.kind == crate::memory::model::SESSION_SUMMARY)
                            .count()
                    })
                    .unwrap_or_default();
                if with > 0 {
                    eprintln!(
                        "leteo recent: {with} session summaries left out — pass --summaries to see them."
                    );
                }
            }
            print_json(&found)?;
        }
        Command::Delete { command } => match command {
            DeleteCommand::Observation { id, hard } => {
                store.delete_observation(id, None, hard)?;
                print_json(&serde_json::json!({
                    "id": id,
                    "deleted": true,
                    "hard_delete": hard,
                }))?;
            }
            DeleteCommand::Session { id } => {
                // The count is the answer to "what else went": an empty session
                // still takes its prompts with it, and a prompt has no tombstone
                // to come back from (#516).
                let prompts_deleted = store.delete_session(&id)?;
                print_json(&serde_json::json!({
                    "id": id,
                    "deleted": true,
                    "prompts_deleted": prompts_deleted,
                }))?;
            }
            DeleteCommand::Prompt { id } => {
                store.delete_prompt(id)?;
                print_json(&serde_json::json!({ "id": id, "deleted": true }))?;
            }
            DeleteCommand::Project { name, hard } => {
                print_json(&store.delete_project(&name, hard)?)?;
            }
        },
        Command::Projects { command } => run_projects(&mut store, command)?,
        Command::Timeline { id, before, after } => {
            print_json(&store.timeline(id, before, after)?)?;
        }
        Command::Context {
            project,
            project_flag,
            all_projects,
            scope,
            limit,
        } => {
            let read = read_scope(&store, project_flag.or(project), all_projects);
            let context = crate::recall::assemble(
                &store,
                read.project.as_deref(),
                scope.as_deref(),
                limit.unwrap_or_else(|| crate::recall::default_memories(&store)),
                crate::recall::default_bytes(&store),
            )?;
            if context.trim().is_empty() {
                say_where_it_is_empty(&store, &read);
            }
            print_json(&serde_json::json!({ "context": context }))?;
        }
        // Answered before the store is opened: this is the one command whose
        // subject is a store that will not open, and opened the way every other
        // command opens, a malformed file failed before the report was built
        // and the command answered with an empty stdout (#513).
        Command::Doctor { .. } => {
            unreachable!(
                "doctor opens the store itself, so a store that will not open still has a report"
            )
        }
        Command::Conflicts { command } => run_conflicts(&mut store, command).await?,
        Command::Export { project, output } => {
            // An export of a name the store has never held wrote an empty file
            // and exited 0, which reads as "this project has nothing" (#516).
            if let Some(named) = project.as_deref()
                && !named.trim().is_empty()
                && !store.project_exists(named)?
            {
                return Err(crate::store::StoreError::ProjectNotFound(
                    crate::memory::normalize::project(named),
                )
                .into());
            }
            let data = store.export_scoped(project.as_deref())?;
            let json = serde_json::to_string_pretty(&data)?;
            match output {
                Some(path) => {
                    let path = absolutize(&path)?;
                    std::fs::write(&path, json.as_bytes())
                        .with_context(|| format!("write export to {}", path.display()))?;
                    print_json(&serde_json::json!({
                        "output": path.to_string_lossy(),
                        "sessions": data.sessions.len(),
                        "observations": data.observations.len(),
                        "prompts": data.prompts.len(),
                        "relations": data.relations.len(),
                    }))?;
                }
                None => println!("{json}"),
            }
        }
        Command::Import {
            file,
            input,
            dry_run,
            ..
        } => {
            let file = input
                .or(file)
                .context("import needs a file, or --from-engram")?;
            let path = absolutize(&file)?;
            let json = std::fs::read_to_string(&path)
                .with_context(|| format!("read import file {}", path.display()))?;
            let imported = store.import_json_with(&json, dry_run).with_context(|| {
                // An import commits a batch at a time, so a failure part way
                // leaves the batches before it in the store. Saying so is the
                // difference between "nothing happened, try again" and trying
                // again, which is the whole remedy: the same file resumes,
                // because every insert is keyed on a sync id. The sentence is
                // conditional because a file that never parsed failed before
                // the first batch, and nothing of it was kept.
                if dry_run {
                    "count what this import would write (nothing was kept)".to_owned()
                } else {
                    "import the file; a failure part way leaves the batches already committed \
                     in the store, and running the same file again resumes from there"
                        .to_owned()
                }
            })?;
            let mut output = serde_json::to_value(&imported)?;
            // A dry run wrote no row, so there is no vector to give one, and
            // the same rule already holds on the adoption path beside this one.
            if !dry_run && let Some(object) = output.as_object_mut() {
                object.insert(
                    "vectors".to_owned(),
                    serde_json::to_value(store.embed_pending())?,
                );
            }
            print_json(&output)?;
        }
        Command::ObsidianExport {
            vault,
            project,
            limit,
            graph_config,
        } => {
            print_json(&crate::obsidian::export(
                &store,
                &crate::obsidian::ExportOptions {
                    vault: absolutize(&vault)?,
                    project,
                    limit,
                    graph_config: graph_config.into(),
                },
            )?)?;
        }
        Command::Stats => print_json(&store.stats()?)?,
        Command::Serve { bind } => {
            let autosync = start_background_autosync(&config, &cloud_config_path)?;
            // The API answers whether or not replication is configured; the
            // loop beside it runs only when it is. The note is what the old
            // hard error carried — somebody running `serve` for replication
            // should not get an API and no replication in silence.
            if !autosync.is_running() {
                eprintln!(
                    "leteo serve: cloud replication is not configured, so only the HTTP API is \
                     running; run `leteo cloud config set` to replicate as well"
                );
            }
            let backfill = start_background_backfill(&config)?;
            // The API, replication and the backfill all run on their own; this
            // thread waits on either the server ending or Ctrl-C.
            let served = crate::mcp::run_http_with_options(
                Arc::new(Mutex::new(store)),
                crate::mcp::McpOptions::default(),
                &bind,
            );
            let outcome = tokio::select! {
                result = served => result,
                _ = tokio::signal::ctrl_c() => Ok(()),
            };
            autosync.shutdown().await;
            let _ = tokio::task::spawn_blocking(move || backfill.shutdown()).await;
            outcome?;
        }
        Command::Mcp { tools, project } => {
            let autosync = start_background_autosync(&config, &cloud_config_path)?;
            // The MCP server is a long-lived process that will be writing for
            // the rest of the session, so this is the best moment to replay what
            // a busy hook could not store. Bounded by the store's own budget.
            let deadline = store.wait_deadline();
            crate::hooks::spool::drain(&mut store, deadline);
            // The search no longer builds vectors, so the store's own backlog is
            // filled by a thread that waits for the model to come up rather than
            // by the search that needed it.
            let backfill = start_background_backfill(&config)?;
            let served = crate::mcp::run_stdio_with_options(
                Arc::new(Mutex::new(store)),
                crate::mcp::McpOptions {
                    default_project: project,
                    tools,
                },
            )
            .await;
            autosync.shutdown().await;
            let _ = tokio::task::spawn_blocking(move || backfill.shutdown()).await;
            served?;
        }
        Command::Tui => {
            // The dashboard cannot carry out an uninstall itself: this process
            // holds `leteo.db` open, and Windows will not delete an open file.
            // So it collects the agreement, closes, and the removal happens
            // here — after the store is dropped and the terminal is back.
            if crate::tui::run(&mut store)? == crate::tui::Exit::Uninstall {
                drop(store);
                let removed = crate::setup::uninstall_everything(
                    &crate::setup::SetupOptions::default(),
                    &data_directory,
                );
                print_json(&removed)?;
                if !removed.complete() {
                    anyhow::bail!("Leteo was not removed completely; see the report above");
                }
                return Ok(());
            }
        }
        Command::Hook { event, verbose } => {
            // Hooks sit on the agent's critical path: a malformed payload or a
            // store problem must never block the user's prompt.
            //
            // But carrying on is not the same as saying nothing. Falling back
            // to an empty payload silently is what hid a real bug for two
            // rounds of this review: a `serde` alias turned Codex's ordinary
            // payload into a duplicate field, every hook parsed as an empty
            // `HookInput`, and each one reported success having done nothing.
            // The store filled with sessions nobody could find and prompts that
            // were never saved, and nothing anywhere said why.
            //
            // So the fallback stays and the reason travels with it. The payload
            // is read before the store is opened — see above, where a busy open
            // can still spool a capture — and the outcome carries a warning
            // naming what could not be read, which `--verbose` prints and
            // `leteo doctor` is the place to look next.
            let (input, unreadable) =
                hook_input.unwrap_or_else(|| (crate::hooks::HookInput::default(), None));
            match crate::hooks::run(&mut store, event.into(), &input) {
                Ok(mut outcome) => {
                    if let Some(warning) = unreadable {
                        outcome.warnings.push(warning);
                    }
                    // Nine places in the hooks collect a warning when something
                    // recoverable goes wrong — a prompt that could not be
                    // saved, a session that could not be created, a sync import
                    // that failed. Every one of them went into `warnings`, and
                    // `HookOutcome::response` does not carry that field. So in
                    // the mode hooks actually run in they went nowhere: the
                    // agent got `{}` and the person got nothing.
                    //
                    // Standard error is the right channel rather than the
                    // response. It stays out of the agent's context, which is
                    // what `response` is for and what a warning has no business
                    // spending, and it is where an agent's own hook logs look.

                    for warning in &outcome.warnings {
                        eprintln!("leteo hook {}: {warning}", outcome.event);
                    }
                    if verbose {
                        // Standard error, because standard output is what the
                        // agent reads and a timing is not something to put in
                        // its context.
                        outcome.timings.insert(0, open);
                        for timing in &outcome.timings {
                            eprintln!(
                                "leteo hook {}: {} took {} ms",
                                outcome.event, timing.phase, timing.millis
                            );
                        }
                        print_json(&outcome)?;
                    } else {
                        print_json(&outcome.response())?;
                    }
                }
                Err(error) => {
                    eprintln!("leteo hook: {error}");
                    print_json(&serde_json::json!({}))?;
                }
            }
        }
        Command::Cloud {
            command:
                CloudCommand::Sync {
                    server,
                    token,
                    project,
                },
        } => {
            let persisted = crate::cloud::ClientConfig::load(&cloud_config_path)?;
            let server = server
                .filter(|server| !server.trim().is_empty())
                .unwrap_or_else(|| persisted.server.clone());
            let token = token
                .filter(|token| !token.trim().is_empty())
                .unwrap_or_else(|| persisted.token.clone());
            let projects = match project {
                Some(project) => vec![crate::memory::normalize::project(&project)],
                None => persisted.projects.clone(),
            };
            if server.trim().is_empty() || token.trim().is_empty() || projects.is_empty() {
                persisted.require_runnable()?;
            }
            let remote = crate::cloud::RemoteClient::new(&server, &token)?;
            let config = crate::cloud::AutosyncConfig {
                allowed_projects: projects,
                ..crate::cloud::AutosyncConfig::default()
            };
            let mut autosync = crate::cloud::Autosync::new(&mut store, remote, config)?;
            autosync.run_cycle().await?;
            print_json(autosync.status())?;
        }
        Command::Cloud {
            command: CloudCommand::Status,
        } => {
            let config = crate::cloud::ClientConfig::load(&cloud_config_path)?;
            let state = store.get_sync_state(crate::cloud::CLOUD_SYNC_TARGET)?;
            let (deferred, dead) = store.deferred_sync_counts()?;
            let enrolled_projects = store.enrolled_projects()?;
            let projects =
                store.project_sync_statuses(crate::cloud::CLOUD_SYNC_TARGET, &enrolled_projects)?;
            print_json(&serde_json::json!({
                "config": config.redacted(),
                "enrolled_projects": enrolled_projects,
                // The target says whether this peer is talking to the cloud;
                // these say which project is not moving and why.
                "projects": projects,
                "pending_mutations": store
                    .pending_sync_mutation_count(crate::cloud::CLOUD_SYNC_TARGET)?,
                // The question the count does not answer: a hundred waiting
                // since this morning is a busy peer, a hundred waiting since
                // March is replication that stopped. Null when nothing waits.
                "pending_since": store
                    .oldest_pending_mutation(crate::cloud::CLOUD_SYNC_TARGET)?,
                "target": state,
                "deferred_count": deferred,
                "dead_count": dead,
            }))?;
        }
        Command::Cloud {
            command: CloudCommand::Enroll { project, remove },
        } => {
            let project = resolve_project(&store, project)?;
            let changed = if remove {
                store.unenroll_project(&project)?
            } else {
                store.enroll_project(&project)?
            };
            // Keep the replicated project list and the enrollment table aligned
            // so the background loop pushes exactly what was enrolled.
            let mut config = crate::cloud::ClientConfig::load(&cloud_config_path)?;
            config.projects = store.enrolled_projects()?;
            config.save(&cloud_config_path)?;
            print_json(&serde_json::json!({
                "project": project,
                "enrolled": !remove,
                "changed": changed,
                "projects": config.projects,
            }))?;
        }
        // `Uninstall` belongs here for a reason beyond tidiness: the match
        // below runs *after* `Store::open`, which creates the database when it
        // is missing. Handled there, an uninstall would delete the store and
        // then put an empty one back in the same run.
        Command::Setup { .. }
        | Command::Cloud { .. }
        | Command::CurrentProject
        | Command::Model { .. }
        | Command::Uninstall { .. } => {
            unreachable!("stateless command handled before opening the store")
        }
    }
    Ok(())
}

/// Whether a command only reads the store, and must not bring one into being.
///
/// `Store::open` creates the directory and the database, which is right for a
/// save and for a hook and wrong for a search: `leteo search x --data-dir
/// <mistyped>` answered `[]` against a store it had just made, and the mistyped
/// directory was on disk afterwards (#513). A read opens what is there and
/// refuses when nothing is.
///
/// Listed by what a command does to the store, not by its name. `projects
/// consolidate`, `conflicts scan` and `doctor --repair` write and are not here;
/// `obsidian-export` writes files but never a row, so it is. A read may still
/// write to a store that exists — settling a detected project name is a write,
/// and `resolve_project` does it — because what is refused is creation, not
/// maintenance.
fn reads_only(command: &Command) -> bool {
    matches!(
        command,
        Command::Search { .. }
            | Command::Recent { .. }
            | Command::Timeline { .. }
            | Command::Context { .. }
            | Command::Export { .. }
            | Command::ObsidianExport { .. }
            | Command::Stats
            | Command::Projects {
                command: ProjectsCommand::List,
            }
            | Command::Conflicts {
                command: ConflictsCommand::List { .. }
                    | ConflictsCommand::Show { .. }
                    | ConflictsCommand::Stats { .. },
            }
    )
}

/// `doctor`: opens its own store and prints a report whatever it finds.
///
/// The one command whose subject is a store that will not open, and therefore
/// the one that cannot use the open every other command shares. Before this it
/// did: a malformed page made the schema pass fail, so the command exited with
/// an empty stdout and a line of SQLite's text, and a missing or emptied file
/// was created and reported healthy (#513).
///
/// `--repair` is a write and opens a store that has to be there, migrating it
/// as any other write would. Without it the connection writes nothing — no
/// pragmas, no migration, no schema — which is what lets a report exist for a
/// file whose schema cannot be prepared.
fn run_doctor(
    cli: &Cli,
    check: Option<String>,
    project: Option<String>,
    repair: bool,
    citations: bool,
) -> Result<()> {
    let config = store_config(cli)?;
    // `--repair` keeps the open every write uses, including its power to make
    // the store: a hook that gave up busy leaves an empty file beside a spool
    // of captures, and replaying them needs a store to replay into.
    //
    // Without it, the ordinary existing open comes first: a store this build
    // can read and bring forward is diagnosed in the shape every other command
    // sees, not in the shape the previous release's schema left behind. Only a
    // store that open refuses — malformed, read-only, emptied of its schema —
    // is diagnosed over the connection that writes nothing, and that is what
    // lets a report exist for it at all (#513).
    //
    // A store this build refuses for what it is rather than for what is wrong
    // with it does not go down that road. The write-free connection skips the
    // schema pass, so it opens a file stamped by a newer Leteo, every check
    // passes on the tables that are there, and the report answered
    // `healthy: true` with exit 0 for a store every other command refuses —
    // the false report this panel exists to prevent, introduced by the
    // fallback itself. It is answered with the refusal instead.
    let opened = if repair {
        Store::open(config.clone())
    } else {
        Store::open_existing(config.clone()).or_else(|error| {
            if refused_by_version(&error) {
                return Err(error);
            }
            Store::open_diagnostic(config.clone())
        })
    };
    // A repair that could not open the store is still a store to report on.
    // `--repair` fails where `doctor` must not: its open runs the schema pass,
    // which is exactly what a malformed file breaks. So the failure is named,
    // and the diagnosis is made over the connection that writes nothing —
    // which is the report the panel exists for (#513).
    let mut repair_failed: Vec<String> = Vec::new();
    let mut output = match opened {
        Ok(store) => doctor_report(
            store,
            check.as_deref(),
            project.as_deref(),
            repair,
            citations,
        )?,
        // A file that is whole but not this build's: the version refusal,
        // named as it is, through the report that already answers "could not
        // be opened". Without `--repair`; a repair that cannot open still
        // says so below, where the failed repair is reported.
        Err(error) if !repair && refused_by_version(&error) => serde_json::to_value(
            crate::store::report_without_store(&config, check.as_deref(), &error),
        )?,
        Err(error) => match Store::open_diagnostic(config.clone()) {
            Ok(store) => {
                repair_failed.push(format!("the repair could not run: {error}"));
                doctor_report(
                    store,
                    check.as_deref(),
                    project.as_deref(),
                    false,
                    citations,
                )?
            }
            // No store is an answer rather than a failed command: the report
            // names the path and says that nothing was created.
            Err(error) => serde_json::to_value(crate::store::report_without_store(
                &config,
                check.as_deref(),
                &error,
            ))?,
        },
    };
    if !repair_failed.is_empty()
        && let Some(object) = output.as_object_mut()
    {
        object.insert("healthy".to_owned(), serde_json::Value::Bool(false));
        object.insert(
            "repair_failed".to_owned(),
            serde_json::to_value(&repair_failed)?,
        );
    }
    if let Some(object) = output.as_object_mut() {
        // Whether the hooks are installed, and whether they will fire.
        //
        // The README has always sent people here when a hook goes
        // quiet, and until now doctor could only answer for SQLite —
        // it would report a perfectly healthy store to somebody whose
        // hooks had never run once. `healthy` follows, because a store
        // nothing is writing to is not a healthy installation however
        // clean its indexes are.
        //
        // Only at the CLI. `mem_doctor` asks the same store the same
        // questions, but an agent inspecting the hooks that invoke it
        // cannot act on the answer, and the person who can is the one
        // standing at a terminal.
        let hooks = crate::setup::hook_health(&crate::setup::SetupOptions::default());
        let issues: Vec<&str> = hooks
            .iter()
            .filter_map(|agent| agent.issue.as_deref())
            .collect();
        if !issues.is_empty() {
            object.insert("healthy".to_owned(), serde_json::Value::Bool(false));
            if let Some(serde_json::Value::Array(existing)) = object.get_mut("issues") {
                existing.extend(
                    issues
                        .iter()
                        .map(|issue| serde_json::Value::String((*issue).to_owned())),
                );
            }
        }
        object.insert("agent_hooks".to_owned(), serde_json::to_value(&hooks)?);
        if let Some(issue) = crate::setup::pi_package_issue(&crate::setup::SetupOptions::default())
        {
            object.insert("healthy".to_owned(), serde_json::Value::Bool(false));
            if let Some(serde_json::Value::Array(existing)) = object.get_mut("issues") {
                existing.push(serde_json::Value::String(issue));
            }
        }
        // And whether the command each config names is still there. A
        // package upgrade removes the versioned directory the path was
        // written into, after which every hook and the MCP server fail
        // silently — the same reason the hooks are checked above, one
        // step further along.
        let missing = crate::setup::missing_binaries(&crate::setup::SetupOptions::default());
        if !missing.is_empty() {
            object.insert("healthy".to_owned(), serde_json::Value::Bool(false));
            if let Some(serde_json::Value::Array(existing)) = object.get_mut("issues") {
                existing.extend(missing.iter().map(|item| {
                    serde_json::Value::String(format!(
                        "{} is configured to run {}, which is not there; {} names \
                             it. Run `leteo setup {}` from a current install to write \
                             the right path.",
                        item.display_name,
                        item.command.display(),
                        item.config.display(),
                        item.agent
                    ))
                }));
            }
        }
        object.insert(
            "missing_binaries".to_owned(),
            serde_json::to_value(&missing)?,
        );
    }
    print_json(&output)?;
    // The exit code is the half of this a script reads. A warning is
    // not a failure — the store works — so only an error, or a hook or
    // binary the report could not leave out, exits non-zero.
    if output.get("healthy").and_then(serde_json::Value::as_bool) == Some(false) {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        std::process::exit(1);
    }
    Ok(())
}

/// Whether the open refused a store for what it is rather than for what is
/// wrong with it.
///
/// A file stamped by a newer Leteo, one carrying the pre-release numbering and
/// one belonging to Engram are all whole. The diagnostic connection can read
/// every one of them and every check holds, so a report made over it would call
/// them healthy and say nothing about the refusal — while `search`, `save` and
/// the rest refuse the same file. They are answered with the refusal instead,
/// which names the version and the command that takes the file over.
fn refused_by_version(error: &crate::store::StoreError) -> bool {
    matches!(
        error,
        crate::store::StoreError::SchemaTooNew { .. }
            | crate::store::StoreError::SchemaFromPreRelease { .. }
            | crate::store::StoreError::EngramDatabase
    )
}

/// The store half of `doctor`: the repairs, the checks and the scoping.
///
/// Split from [`run_doctor`] so the report that needs no store and the report
/// that needs one meet in the same place: what follows is the only code that
/// answers questions about a store that opened.
fn doctor_report(
    mut store: Store,
    check: Option<&str>,
    project: Option<&str>,
    repair: bool,
    citations: bool,
) -> Result<serde_json::Value> {
    // Before the report, so what comes back describes the store as it
    // is now rather than as it was when somebody asked for help.
    //
    // The triggers go back first and the rebuild follows, in that
    // order: the rebuild is what recovers the edits that happened
    // while a trigger was missing, and doing it first would leave the
    // index correct for a moment and stale again by the next write.
    //
    // A `--check` beside `--repair` selects the check's own repairs and
    // none other, so asking about the spool does not rebuild three
    // indexes to answer.
    let repairs = if repair {
        match check.map(str::trim) {
            Some(code) => Repairs::for_check(code).unwrap_or_default(),
            None => Repairs::ALL,
        }
    } else {
        Repairs::default()
    };
    // A repair that cannot run is not a reason to take the report with
    // it. One odd row — a title that is not text, which the language
    // functions cannot read — made `?` exit before anything else ran,
    // and the report that says which check could not run never
    // printed. The failure is named in `repair_failed` instead, and the
    // command still exits non-zero: a repair that did not run is not a
    // success.
    let mut repair_failed: Vec<String> = Vec::new();
    let restored = repairs
        .triggers
        .then(|| store.restore_full_text_triggers())
        .transpose()
        .unwrap_or_else(|error| {
            repair_failed.push(format!("restoring the full-text triggers: {error}"));
            None
        });
    // Before the rebuild, so the index it builds is of the stems the
    // rows should have and not of the ones they were recorded with.
    let restemmed = repairs
        .language
        .then(|| store.restem_to_detected_language())
        .transpose()
        .unwrap_or_else(|error| {
            repair_failed.push(format!("re-stemming in the memory language: {error}"));
            None
        });
    let rebuilt = repairs
        .indexes
        .then(|| store.rebuild_full_text_indexes())
        .transpose()
        .unwrap_or_else(|error| {
            repair_failed.push(format!("rebuilding the full-text indexes: {error}"));
            None
        });
    let rehashed = repairs
        .hashes
        .then(|| store.recompute_stale_hashes())
        .transpose()
        .unwrap_or_else(|error| {
            repair_failed.push(format!("recomputing stale hashes: {error}"));
            None
        });
    let folded = repairs
        .types
        .then(|| store.fold_observation_types())
        .transpose()
        .unwrap_or_else(|error| {
            repair_failed.push(format!("folding observation types: {error}"));
            None
        });
    let swept_versions = repairs
        .orphans
        .then(|| store.remove_orphan_versions())
        .transpose()
        .unwrap_or_else(|error| {
            repair_failed.push(format!("removing orphan versions: {error}"));
            None
        });
    // The prompts older builds stored from messages the harness wrote.
    // Through the same delete path as a prompt somebody removes, so the
    // tombstones and journal entries a peer applies are written; the
    // report below then describes the store without them.
    let removed_harness = repairs
        .harness_prompts
        .then(|| store.remove_harness_prompts())
        .transpose()
        .unwrap_or_else(|error| {
            repair_failed.push(format!("removing stored harness prompts: {error}"));
            None
        });
    // Before the vectors, which are then taken of the text that stays.
    let redacted_credentials = repairs
        .credentials
        .then(|| store.redact_stored_credentials())
        .transpose()
        .unwrap_or_else(|error| {
            repair_failed.push(format!("redacting stored credentials: {error}"));
            None
        });
    if let Some(reason) = redacted_credentials
        .as_ref()
        .and_then(|redacted| redacted.left_in_file.as_ref())
    {
        repair_failed.push(format!(
            "the credentials are redacted, and their old bytes may still be in the database \
             file, which could not be rewritten: {reason}; close what is using the store and \
             run `VACUUM` on it"
        ));
    }
    // The vectors the stage is missing. `doctor --repair` is the one
    // command that says "do it now": the background backfill drains a
    // store on its own schedule, and a one-shot import or a store nobody
    // has searched since the vectors stopped being built during a search
    // has nobody else to ask. It loads the model, and steps through the
    // store a bounded chunk at a time rather than all at once.
    //
    // The whole pass is kept and reported, not just its count: without
    // the model every memory is left without a vector, and a report
    // that says `0` and nothing else reads like a store that needed
    // none.
    let vectors = repairs.vectors.then(|| store.embed_pending());
    // And the captures a busy hook left beside the database. Before the
    // report, so the `hook_spool` check describes the spool as it is
    // after the repair rather than as it was when somebody asked.
    let spool_deadline = store.wait_deadline();
    let spool = repairs
        .spool
        .then(|| crate::hooks::spool::drain(&mut store, spool_deadline));
    // Naming the check is asking for it, so the flag and `--check` are
    // the same opt-in. It is the only check that needs to know where
    // the command was run, and the store has no working directory.
    let asked_for_citations = citations
        || check.map(str::trim) == Some(crate::memory::model::DoctorCheck::STALE_CITATIONS);
    let scope = if asked_for_citations {
        Some(crate::citations::Scope {
            directory: std::env::current_dir()
                .context("read the working directory the citations are checked from")?,
            project: project.map(str::to_owned),
        })
    } else {
        None
    };
    let (report, stats) = store.doctor_scoped_citing(check, project, scope.as_ref())?;
    // The report stays at the top level so existing readers keep
    // working; the scoping fields are additions beside it.
    let mut output = serde_json::to_value(&report)?;
    if let Some(object) = output.as_object_mut() {
        if let Some(restored) = restored {
            object.insert(
                "restored_triggers".to_owned(),
                serde_json::to_value(&restored)?,
            );
        }
        if let Some(rebuilt) = rebuilt {
            object.insert("rebuilt".to_owned(), serde_json::to_value(&rebuilt)?);
        }
        if let Some(restemmed) = restemmed {
            object.insert("restemmed".to_owned(), serde_json::to_value(restemmed)?);
        }
        if !repair_failed.is_empty() {
            object.insert("healthy".to_owned(), serde_json::Value::Bool(false));
            object.insert(
                "repair_failed".to_owned(),
                serde_json::to_value(&repair_failed)?,
            );
        }
        if let Some(rehashed) = rehashed {
            object.insert("rehashed".to_owned(), serde_json::to_value(rehashed)?);
        }
        if let Some(vectors) = vectors {
            object.insert("vectors".to_owned(), serde_json::to_value(&vectors)?);
        }
        if let Some(spool) = spool {
            object.insert("spool".to_owned(), serde_json::to_value(&spool)?);
        }
        if let Some(folded) = folded {
            object.insert("folded_types".to_owned(), serde_json::to_value(folded)?);
        }
        if let Some(swept) = swept_versions {
            object.insert(
                "removed_orphan_versions".to_owned(),
                serde_json::to_value(swept)?,
            );
        }
        if let Some(removed) = removed_harness {
            object.insert(
                "removed_harness_prompts".to_owned(),
                serde_json::to_value(removed)?,
            );
        }
        if let Some(redacted) = redacted_credentials {
            object.insert(
                "redacted_credentials".to_owned(),
                serde_json::to_value(redacted)?,
            );
        }
        if let Some(check) = check {
            object.insert(
                "check".to_owned(),
                serde_json::Value::String(check.to_owned()),
            );
        }
        if let Some(stats) = stats {
            object.insert(
                "project".to_owned(),
                serde_json::Value::String(stats.name.clone()),
            );
            object.insert("project_stats".to_owned(), serde_json::to_value(&stats)?);
        }
    }
    Ok(output)
}

/// Which of `doctor --repair`'s repairs a check stands for.
///
/// `--check` is the question "is this one thing all right?", and `--repair`
/// beside it is that question with "and put it right". Running every repair
/// against `--check hook_spool` rebuilt three full-text indexes to answer a
/// question about a directory of capture files, on a store somebody already
/// suspects.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Repairs {
    triggers: bool,
    language: bool,
    indexes: bool,
    hashes: bool,
    types: bool,
    orphans: bool,
    harness_prompts: bool,
    credentials: bool,
    vectors: bool,
    spool: bool,
}

impl Repairs {
    /// Everything `--repair` does with no `--check` beside it.
    const ALL: Self = Self {
        triggers: true,
        language: true,
        indexes: true,
        hashes: true,
        types: true,
        orphans: true,
        harness_prompts: true,
        credentials: true,
        vectors: true,
        spool: true,
    };

    /// The repairs a check names, and none beside them.
    ///
    /// One row per code, and a test holds the rows to `DoctorCheck::CODES` in
    /// both directions, so a check added without a row fails rather than
    /// silently repairing nothing.
    fn for_check(code: &str) -> Option<Self> {
        match code {
            "full_text_triggers" => Some(Self {
                triggers: true,
                ..Self::default()
            }),
            // Re-stemming rewrites the rows the Snowball index is built from,
            // so the index is rebuilt after it or it is rebuilt from the old
            // stems.
            "memory_language" => Some(Self {
                language: true,
                indexes: true,
                ..Self::default()
            }),
            "observation_fts_integrity"
            | "observation_exact_fts_integrity"
            | "prompt_fts_integrity"
            | "observation_fts_sync"
            | "observation_exact_fts_sync"
            | "observation_stems_fts_integrity"
            | "observation_stems_sync"
            | "prompt_fts_sync" => Some(Self {
                indexes: true,
                ..Self::default()
            }),
            "observation_hash_sync" => Some(Self {
                hashes: true,
                ..Self::default()
            }),
            "observation_type_searchable" => Some(Self {
                types: true,
                ..Self::default()
            }),
            "orphan_versions" => Some(Self {
                orphans: true,
                ..Self::default()
            }),
            "stored_harness_prompts" => Some(Self {
                harness_prompts: true,
                ..Self::default()
            }),
            "stored_credentials" => Some(Self {
                credentials: true,
                ..Self::default()
            }),
            "semantic_model" | "semantic_vectors" => Some(Self {
                vectors: true,
                ..Self::default()
            }),
            "hook_spool" => Some(Self {
                spool: true,
                ..Self::default()
            }),
            // Read and reported, never mended here: an integrity failure, a
            // journal mode and a busy timeout are settings and findings a
            // repair would have to guess at, a superseded pair is a judgement
            // somebody makes, a file that is unreadable or read-only is an
            // operating-system matter that no amount of rewriting the indexes
            // changes, and a cloud file that cannot be parsed holds a token a
            // repair must not overwrite.
            "sqlite_integrity"
            | "foreign_keys"
            | "journal_mode"
            | "busy_timeout"
            | "settings_readable"
            | "cloud_config"
            | "topic_key_uniqueness"
            | "supersession_cycles"
            | "store_readable"
            | "store_writable"
            | crate::memory::model::DoctorCheck::STALE_CITATIONS => Some(Self::default()),
            _ => None,
        }
    }
}

/// Says which of its two reasons an empty answer has, on stderr.
///
/// A read the directory narrowed can come back empty because the store has
/// never heard of this, or because it is filed under another project, and the
/// two call for opposite actions. `leteo search` has said which since the CLI
/// reads were scoped; `recent` and `context` printed `[]` and `""` and left
/// somebody to work it out — the same silence `mem_search`, `mem_context` and
/// the session-start block each had, found one surface at a time.
///
/// Written once here rather than three times, and paid only on an empty answer
/// with a project nobody named: an explicit `--project` is somebody who knows
/// where they are looking, and `--all-projects` has already looked everywhere.
fn say_where_it_is_empty(store: &Store, scope: &ReadScope) {
    if !scope.inferred {
        return;
    }
    let Some(project) = scope.project.as_deref() else {
        return;
    };
    let Ok(elsewhere) = store.memories_outside(project, crate::mcp::ELSEWHERE_CAP) else {
        return;
    };
    if elsewhere > 0 {
        eprintln!(
            "leteo: {}",
            crate::mcp::no_match_here_hint(
                project,
                elsewhere as usize,
                crate::mcp::ELSEWHERE_CAP,
                "--all-projects",
            )
        );
    }
}

async fn run_conflicts(store: &mut Store, command: ConflictsCommand) -> Result<()> {
    match command {
        ConflictsCommand::List {
            project,
            status,
            since,
            limit,
            offset,
        } => {
            let project = resolve_project(store, project)?;
            let options = ListRelationsOptions {
                project: Some(project.clone()),
                status,
                since: since
                    .as_deref()
                    .map(crate::timestamp::parse_argument)
                    .transpose()?,
                limit: Some(limit),
                offset,
            };
            let total = store.count_relations(options.clone())?;
            let relations = store.list_relations(options)?;
            print_json(&serde_json::json!({
                "project": project,
                "total": total,
                "showing": relations.len(),
                "relations": relations,
            }))
        }
        ConflictsCommand::Show { id } => {
            // The list item carries the observation titles; the relation row
            // carries the verdict itself. A judgment is useless without its
            // reason, confidence, and author, so show both.
            let item = store.get_relation_by_id(id)?;
            let relation = store.get_relation(&item.sync_id)?;
            print_json(&serde_json::json!({
                "id": item.id,
                "sync_id": item.sync_id,
                "relation": relation.relation,
                "judgment_status": relation.judgment_status,
                "source_id": item.source_id,
                "source_title": item.source_title,
                "target_id": item.target_id,
                "target_title": item.target_title,
                "reason": relation.reason,
                "evidence": relation.evidence,
                "confidence": relation.confidence,
                "marked_by_actor": relation.marked_by_actor,
                "marked_by_kind": relation.marked_by_kind,
                "marked_by_model": relation.marked_by_model,
                "session_id": relation.session_id,
                "created_at": relation.created_at,
                "updated_at": relation.updated_at,
            }))
        }
        ConflictsCommand::Stats { project } => {
            print_json(&store.relation_stats(Some(&resolve_project(store, project)?))?)
        }
        ConflictsCommand::Scan {
            project,
            since,
            dry_run: _,
            apply,
            max_insert,
            semantic,
            max_semantic,
            concurrency,
            timeout_per_call,
            yes,
        } => {
            let project = resolve_project(store, project)?;
            let since = since
                .as_deref()
                .map(crate::timestamp::parse_argument)
                .transpose()?;
            let Some(semantic) = semantic.filter(|value| !value.trim().is_empty()) else {
                return print_json(&store.scan_project(ScanOptions {
                    project,
                    since,
                    apply,
                    max_insert: Some(max_insert),
                })?);
            };
            // `--apply` is the word-mode scan's switch; the semantic scan
            // writes the verdicts it judges once `--yes` says to pay for them.
            // Ignoring the flag meant `conflicts scan --apply` with
            // `LETEO_AGENT_CLI` set returned a preview and applied nothing.
            if apply {
                anyhow::bail!(
                    "--apply belongs to the word-mode scan; the semantic scan writes the \
                     verdicts it judges, so drop --apply and pass --yes to run it"
                );
            }
            let runner = crate::llm::Runner::parse(&semantic)?;
            let options = crate::llm::SemanticOptions {
                project,
                since,
                max_pairs: max_semantic,
                concurrency,
                timeout: std::time::Duration::from_secs(timeout_per_call),
            };
            if !yes {
                // Every pair is a paid model call, so the count is reported
                // first and nothing runs until the user opts in.
                let (pairs, inspected, already_judged) =
                    crate::llm::collect_pairs(store, &options)?;
                return print_json(&serde_json::json!({
                    "project": options.project,
                    "runner": runner.program(),
                    "inspected": inspected,
                    "pairs": pairs.len(),
                    // Said here for the reason `scan_project` says
                    // `already_related`: a preview whose numbers do not
                    // describe what the run will do is not a preview.
                    "already_judged": already_judged,
                    "dry_run": true,
                    "note": format!(
                        "judging these pairs makes up to {} {} call{}; re-run with --yes",
                        pairs.len(),
                        runner.program(),
                        if pairs.len() == 1 { "" } else { "s" }
                    ),
                }));
            }
            let timeout = options.timeout;
            let summary = crate::llm::semantic_scan(store, &options, |prompt| {
                crate::llm::cli_compare(runner, timeout, prompt)
            })
            .await?;
            print_json(&summary)
        }
        ConflictsCommand::Deferred {
            status,
            limit,
            inspect,
            replay,
        } => {
            if let Some(sync_id) = inspect {
                return print_json(&store.get_deferred(&sync_id)?);
            }
            if replay {
                let result = store.replay_deferred_sync_mutations()?;
                let (deferred, dead) = store.deferred_sync_counts()?;
                return print_json(&serde_json::json!({
                    "retried": result.retried,
                    "succeeded": result.succeeded,
                    "failed": result.failed,
                    "dead": result.dead,
                    "deferred_remaining": deferred,
                    "dead_total": dead,
                }));
            }
            let rows = store.list_deferred(ListDeferredOptions {
                status,
                limit: Some(limit),
                offset: 0,
            })?;
            print_json(&rows)
        }
    }
}

/// Runs a server-side administration command against the cloud database.
///
/// These commands operate on PostgreSQL directly, like `cloud serve`, so they
/// read the same environment configuration and never touch the local store.
#[cfg(feature = "cloud-server")]
async fn run_cloud_admin(command: &CloudAdminCommand) -> Result<()> {
    let config = crate::cloud::CloudConfig::from_env();
    if config.database_url.trim().is_empty() {
        anyhow::bail!("LETEO_DATABASE_URL is required for cloud administration");
    }
    let store = crate::cloud::CloudStore::connect(&config.database_url, config.max_pool).await?;
    store.migrate().await?;

    match command {
        CloudAdminCommand::Bootstrap {
            name,
            email,
            environment,
            project,
        } => {
            let hasher = crate::cloud::ManagedTokenHasher::new(&config.token_pepper)?;
            let token = crate::cloud::ManagedToken::generate(environment);
            let verifier = hasher.hash(&token.raw)?;
            let created = store
                .bootstrap_admin(name, email.as_deref(), &token, &verifier, project)
                .await?;
            print_json(&serde_json::json!({
                "principal_id": created.principal_id,
                "token_id": created.token_id,
                "token": token.raw,
                "token_prefix": token.prefix,
                "projects": project,
                "warning": "store this token now; it is never recoverable",
            }))
        }
        CloudAdminCommand::Token {
            principal,
            environment,
            label,
        } => {
            let hasher = crate::cloud::ManagedTokenHasher::new(&config.token_pepper)?;
            let principal_id = resolve_principal(&store, principal).await?;
            let token = crate::cloud::ManagedToken::generate(environment);
            let verifier = hasher.hash(&token.raw)?;
            let token_id = store
                .store_managed_token(principal_id, &token, &verifier, label)
                .await?;
            print_json(&serde_json::json!({
                "principal_id": principal_id,
                "token_id": token_id,
                "token": token.raw,
                "token_prefix": token.prefix,
                "warning": "store this token now; it is never recoverable",
            }))
        }
        CloudAdminCommand::Revoke { token, reason } => {
            let token_id = resolve_token_id(&store, &config.token_pepper, token).await?;
            match store
                .revoke_managed_token(token_id, reason.as_deref())
                .await?
            {
                crate::cloud::TokenRevocation::Revoked => print_json(&serde_json::json!({
                    "token_id": token_id,
                    "revoked": true,
                    "already_revoked": false,
                    "reason": reason,
                })),
                crate::cloud::TokenRevocation::AlreadyRevoked => print_json(&serde_json::json!({
                    "token_id": token_id,
                    "revoked": false,
                    "already_revoked": true,
                })),
                crate::cloud::TokenRevocation::NotFound => {
                    anyhow::bail!("no managed token with id {token_id}")
                }
            }
        }
        CloudAdminCommand::Disable { principal } => {
            set_principal_enabled(&store, principal, false).await
        }
        CloudAdminCommand::Enable { principal } => {
            set_principal_enabled(&store, principal, true).await
        }
        CloudAdminCommand::Grant {
            principal,
            project,
            revoke,
        } => {
            let principal_id = resolve_principal(&store, principal).await?;
            let changed = if *revoke {
                store.revoke_project_grant(principal_id, project).await?
            } else {
                store.grant_project(principal_id, project).await?;
                true
            };
            print_json(&serde_json::json!({
                "principal_id": principal_id,
                "project": project,
                "granted": !revoke,
                "changed": changed,
                "grants": store.list_principal_project_grants(principal_id).await?,
            }))
        }
        CloudAdminCommand::ProjectSync {
            project,
            enable,
            disable,
        } => {
            if !enable && !disable {
                anyhow::bail!("pass --enable or --disable");
            }
            let enabled = *enable;
            store
                .set_project_sync_enabled(
                    project,
                    enabled,
                    &crate::sync::created_by(),
                    Some("leteo cloud admin project-sync"),
                )
                .await?;
            print_json(&serde_json::json!({
                "project": project,
                "sync_enabled": enabled,
            }))
        }
        CloudAdminCommand::Status => {
            store.health().await?;
            print_json(&serde_json::json!({
                "healthy": true,
                "stats": store.stats().await?,
            }))
        }
    }
}

/// Accepts a numeric principal identifier or a display name.
#[cfg(feature = "cloud-server")]
async fn resolve_principal(store: &crate::cloud::CloudStore, principal: &str) -> Result<i64> {
    if let Ok(id) = principal.trim().parse::<i64>() {
        return Ok(id);
    }
    store
        .find_principal_by_name(principal)
        .await?
        .with_context(|| format!("no principal named {principal:?}"))
}

/// Accepts a numeric token id, the prefix printed when it was minted, or the
/// token itself.
///
/// A prefix is four random bytes and the table does not make it unique, so two
/// tokens carrying one are refused by count: revoking the wrong one of two is
/// how a live credential survives the incident it was meant to end. The token
/// itself is the way out of that, and the way somebody holding a leaked token
/// in a log uses this command without reading the database.
#[cfg(feature = "cloud-server")]
async fn resolve_token_id(
    store: &crate::cloud::CloudStore,
    pepper: &str,
    token: &str,
) -> Result<i64> {
    let token = token.trim();
    if let Ok(id) = token.parse::<i64>() {
        return Ok(id);
    }
    let prefixes = store.find_managed_token_ids_by_prefix(token).await?;
    match prefixes.len() {
        1 => return Ok(prefixes[0]),
        count if count > 1 => {
            return Err(anyhow::anyhow!(
                "{count} managed tokens carry the prefix {token:?}; pass the token or its id"
            ));
        }
        _ => {}
    }
    // Built here and not by the caller: revoking by id or by an unambiguous
    // prefix needs no pepper, and an operator whose pepper is elsewhere should
    // not be told they cannot revoke.
    let hasher = crate::cloud::ManagedTokenHasher::new(pepper)?;
    let verifier = hasher.hash(token)?;
    match store.find_managed_token(&verifier).await? {
        Some(identity) => Ok(identity.token_id),
        // Never the value: it may be the leaked credential itself.
        None => anyhow::bail!("no managed token matches that id, prefix or token"),
    }
}

/// Applies one of `disable` and `enable` and prints what changed.
#[cfg(feature = "cloud-server")]
async fn set_principal_enabled(
    store: &crate::cloud::CloudStore,
    principal: &str,
    enabled: bool,
) -> Result<()> {
    let principal_id = resolve_principal(store, principal).await?;
    match store.set_principal_enabled(principal_id, enabled).await? {
        Some(changed) => print_json(&serde_json::json!({
            "principal_id": principal_id,
            "enabled": enabled,
            "changed": changed,
        })),
        None => anyhow::bail!("no principal with id {principal_id}"),
    }
}

/// Makes the store's enrolment say exactly what the config's project list says.
///
/// The two are read at opposite ends of replication: the list in `cloud.json`
/// decides what the background loop is allowed to push, and
/// `sync_enrolled_projects` decides what is journalled to be pushed at all. A
/// project in one and not the other is a replication that reports itself
/// healthy and moves nothing — or, the other way round, a journal that fills up
/// for a project the loop will never send.
fn reconcile_enrolment(store: &mut crate::Store, projects: &[String]) -> anyhow::Result<()> {
    let wanted: std::collections::BTreeSet<String> = projects
        .iter()
        .map(|project| crate::memory::normalize::project(project))
        .filter(|project| !project.is_empty())
        .collect();
    for project in store.enrolled_projects()? {
        if !wanted.contains(&project) {
            store.unenroll_project(&project)?;
        }
    }
    for project in wanted {
        store.enroll_project(&project)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
