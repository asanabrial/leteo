//! The MCP server: every tool an agent can call, and the envelope around it.
//!
//! Tool errors are `rmcp::model::CallToolResult`, which is the protocol's own
//! type and not one Leteo gets to shrink. It crossed clippy's 128-byte
//! threshold when `serde_json` gained `preserve_order` — an `IndexMap` is
//! wider than the sorted map it replaced — and the lint fires on all
//! twenty-eight tool signatures at once.
#![allow(clippy::result_large_err)]

use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, MutexGuard},
};

use rmcp::{
    Json, ServerHandler, ServiceExt, handler::server::wrapper::Parameters, model::CallToolResult,
    schemars, tool, tool_router,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    memory::model::{
        AddObservation, AddOutcome, AddOutcomeKind, AddPrompt, Candidate, CandidateOptions,
        ConsolidateObservations, DoctorReport, ForeignKeyViolation, JudgeBySemanticParams,
        JudgeRelationParams, MergeResult, Observation, ObservationVersion, PassiveCapture,
        PassiveCaptureResult, Prompt, SearchMode, SearchOptions, SearchResult, Session,
        SessionSummary, Stats, TimelineEntry, TimelineResult, UpdateObservation, UpdateOutcome,
    },
    memory::normalize,
    project::{ProjectDetection, detect_current_project, detect_project},
    store::{Store, StoreError, suggest_topic_key},
};

pub const PROFILE_AGENT: &[&str] = &[
    "mem_capture_passive",
    "mem_compare",
    "mem_consolidate",
    "mem_context",
    "mem_current_project",
    "mem_doctor",
    "mem_get_observation",
    "mem_judge",
    "mem_pin",
    "mem_review",
    "mem_save",
    "mem_save_prompt",
    "mem_search",
    "mem_session_end",
    "mem_session_start",
    "mem_session_summary",
    "mem_suggest_topic_key",
    "mem_timeline",
    "mem_unpin",
    "mem_update",
];

pub const PROFILE_ADMIN: &[&str] = &[
    "mem_delete",
    "mem_merge_projects",
    "mem_projects",
    "mem_recent",
    "mem_stats",
    "settings_get",
    "settings_set",
];

#[derive(Debug, Clone, Default)]
pub struct McpOptions {
    pub default_project: Option<String>,
    pub tools: Option<String>,
}

pub fn resolve_tools(specification: &str) -> Result<Option<BTreeSet<String>>, String> {
    let specification = specification.trim();
    if specification.is_empty() || specification == "all" {
        return Ok(None);
    }
    let mut tools = BTreeSet::new();
    // A removal applies after every addition, wherever it was written, so
    // `-mem_save_prompt,agent` means what `agent,-mem_save_prompt` means rather
    // than adding the tool straight back.
    let mut removed = Vec::new();
    let mut all = false;
    for token in specification.split(',').map(str::trim) {
        if let Some(tool) = token.strip_prefix('-') {
            if !(PROFILE_AGENT.contains(&tool) || PROFILE_ADMIN.contains(&tool)) {
                return Err(format!("cannot remove {tool:?}: it is not a tool"));
            }
            removed.push(tool);
            continue;
        }
        match token {
            "" => continue,
            "all" => all = true,
            "agent" => tools.extend(PROFILE_AGENT.iter().map(|tool| (*tool).to_owned())),
            "admin" => tools.extend(PROFILE_ADMIN.iter().map(|tool| (*tool).to_owned())),
            tool if PROFILE_AGENT.contains(&tool) || PROFILE_ADMIN.contains(&tool) => {
                tools.insert(tool.to_owned());
            }
            other => {
                let mut known: Vec<&str> = PROFILE_AGENT
                    .iter()
                    .chain(PROFILE_ADMIN.iter())
                    .copied()
                    .collect();
                known.sort_unstable();
                return Err(format!(
                    "unknown tool or profile {other:?}; the profiles are agent, admin and all, and the tools are {}",
                    known.join(", ")
                ));
            }
        }
    }
    if removed.is_empty() {
        return Ok(if all || tools.is_empty() {
            None
        } else {
            Some(tools)
        });
    }
    if !all && tools.is_empty() {
        return Err(format!(
            "{specification:?} only removes tools; name what they are removed from, as in agent,-{}",
            removed[0]
        ));
    }
    // `None` means every tool, so a removal has to answer with a set: one that
    // took the last tool away is an empty set, not the whole surface again.
    if all {
        tools.extend(
            PROFILE_AGENT
                .iter()
                .chain(PROFILE_ADMIN.iter())
                .map(|tool| (*tool).to_owned()),
        );
    }
    for tool in removed {
        tools.remove(tool);
    }
    Ok(Some(tools))
}

#[derive(Clone)]
struct LeteoMcpServer {
    store: Arc<Mutex<Store>>,
    default_project: Option<String>,
    recovery: Arc<Mutex<RecoveryTokens>>,
    prompt_context: Arc<Mutex<Option<PromptContext>>>,
    router: rmcp::handler::server::router::tool::ToolRouter<Self>,
}

#[derive(Debug, Clone)]
struct PromptContext {
    sync_id: String,
    project: String,
    session_id: String,
}

impl PromptContext {
    fn matches(&self, project: &str, session_id: &str) -> bool {
        self.project == project && self.session_id == session_id
    }
}

impl LeteoMcpServer {
    fn with_options(store: Arc<Mutex<Store>>, options: McpOptions) -> Self {
        let mut router = Self::router();
        if let Some(allowed) = options
            .tools
            .as_deref()
            .and_then(|specification| resolve_tools(specification).ok())
            .flatten()
        {
            for tool in router
                .list_all()
                .into_iter()
                .map(|tool| tool.name.to_string())
            {
                if !allowed.contains(&tool) {
                    router.remove_route(&tool);
                }
            }
        }
        Self::drop_nonstandard_formats(&mut router);
        Self {
            store,
            default_project: options
                .default_project
                .as_deref()
                .map(normalize::project)
                .filter(|project| !project.is_empty()),
            recovery: Arc::new(Mutex::new(RecoveryTokens::default())),
            prompt_context: Arc::new(Mutex::new(None)),
            router,
        }
    }

    fn drop_nonstandard_formats(
        router: &mut rmcp::handler::server::router::tool::ToolRouter<Self>,
    ) {
        for route in router.map.values_mut() {
            let mut schema = serde_json::Value::Object((*route.attr.input_schema).clone());
            strip_numeric_formats(&mut schema);
            summarise_descriptions(&mut schema);
            if let serde_json::Value::Object(mut schema) = schema {
                // The dialect URI schemars stamps on every input schema is sent
                // to the model with each tool, twenty times on the agent
                // profile, and no client reads it: MCP fixes the dialect of a
                // tool's input schema. Measured with `session_cost.py`, it is
                // most of the difference this removal makes to `tools/list`.
                schema.remove("$schema");
                route.attr.input_schema = Arc::new(schema);
            }
            if let Some(existing) = route.attr.output_schema.as_ref() {
                let mut schema = serde_json::Value::Object((**existing).clone());
                strip_numeric_formats(&mut schema);
                summarise_descriptions(&mut schema);
                allow_the_error_shape(&mut schema);
                if let serde_json::Value::Object(schema) = schema {
                    route.attr.output_schema = Some(Arc::new(schema));
                }
            }
        }
    }

    fn lock_store(&self) -> Result<MutexGuard<'_, Store>, CallToolResult> {
        self.store.lock().map_err(|_| {
            structured_error(
                error_code::STORE_UNAVAILABLE,
                "this Leteo server cannot reach its store any more, because something failed \
                 while holding it; every call will fail the same way until it is restarted. \
                 Retrying will not help - say so rather than reporting that memory is empty.",
            )
        })
    }

    fn write_session(
        &self,
        store: &mut Store,
        session_id: Option<String>,
        project: Option<String>,
        choice: ProjectChoice,
    ) -> Result<WriteSession, CallToolResult> {
        if let Some(id) = session_id.filter(|id| !id.trim().is_empty()) {
            let session = store.get_session(&id).map_err(store_error)?;
            // A write that names an ended session is a misattribution: the agent
            // that ended it has gone, and the memory would be filed under a
            // conversation that has closed. Engram answers `session_already_ended`
            // for the same case; the caller starts a new session or omits the id.
            if session.ended_at.is_some() {
                return Err(structured_error(
                    error_code::SESSION_ALREADY_ENDED,
                    format!("session {id:?} has ended; omit session_id or start a new session"),
                ));
            }
            let session_project = normalize::project(&session.project);
            if let Some(project) = project {
                let project = normalize::project(&project);
                if project.is_empty() {
                    return Err(structured_error(
                        error_code::INVALID_PROJECT,
                        crate::project::EMPTY_NAME,
                    ));
                }
                if project != session_project {
                    return Err(structured_error(
                        error_code::SESSION_PROJECT_MISMATCH,
                        format!(
                            "session {id:?} belongs to project {session_project:?}, not {project:?}"
                        ),
                    ));
                }
            }
            let envelope = ProjectEnvelope {
                project: session_project.clone(),
                project_source: SOURCE_SESSION_PROJECT.to_owned(),
                project_path: Some(session.directory).filter(|path| !path.is_empty()),
                project_note: None,
            };
            return Ok(WriteSession {
                id,
                project: session_project,
                directory: envelope.project_path.clone(),
                envelope,
                named: true,
            });
        }

        self.write_session_in(store, project, choice, detect_current_project())
    }

    /// [`Self::write_session`] for a write that names no session, with the
    /// detection handed in so a test can say where the server is standing.
    fn write_session_in(
        &self,
        store: &mut Store,
        project: Option<String>,
        choice: ProjectChoice,
        detection: ProjectDetection,
    ) -> Result<WriteSession, CallToolResult> {
        let settled = self.resolve_write_project(store, project, &detection, choice)?;
        let project = settled.project.clone();
        let project_source = settled.source.clone();
        // The person answered a drift refusal with the name the directory
        // resolves to, which says the other names recorded here are not this
        // directory's history. Nothing else could ever clear that refusal: the
        // write it let through joined a session that already existed, so the
        // row behind the question stayed and the next silent write asked again.
        // The source alone does not say drift — choosing among several
        // repositories carries it too — but there detection names no project.
        if project_source == SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT
            && normalize::project(&detection.project) == project
        {
            store
                .release_directory_to(&detection.path, &project)
                .map_err(store_error)?;
        }
        let directory = if detection.path.is_empty() {
            std::env::current_dir()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            detection.path.clone()
        };
        // Looked up inside the resolved project only, so the session a save
        // joins and the project it is filed under cannot disagree. The window
        // is the one a prompt is attributed within: one definition of "just
        // now" for both. Two agents working one project at once share the most
        // recent session, which is accepted and stated in the tool description.
        // Only a name detection gave belongs to the directory's repository: a
        // caller that named another project is writing about somewhere else,
        // and stamping this checkout's remote on that session would claim a
        // repository for a project it has nothing to do with.
        let remote = if settled.is_about(&detection) {
            crate::project::detected_remote(&detection).map(|remote| remote.key)
        } else {
            None
        };
        let live = store
            .latest_active_session(
                &project,
                crate::store::PROMPT_ATTRIBUTION_MINUTES,
                is_manual_session_id,
            )
            .map_err(store_error)?;
        let id = match live {
            Some(session) => {
                // A session a hook opened before this build has no remote, and
                // this is the open where it can learn one. It keeps its
                // project: the write joined it because that is the project.
                if let Some(remote) = remote.as_deref()
                    && session.remote.is_empty()
                {
                    store
                        .create_session_with_remote(
                            &session.id,
                            &project,
                            &session.directory,
                            remote,
                        )
                        .map_err(store_error)?;
                }
                session.id
            }
            None => {
                let id = manual_session_id(&project);
                let recorded =
                    crate::project::session_directory(&project, &settled.detection, &directory);
                match remote.as_deref() {
                    Some(remote) => {
                        store.create_session_with_remote(&id, &project, recorded, remote)
                    }
                    None => store.create_session(&id, &project, recorded),
                }
                .map_err(store_error)?;
                id
            }
        };
        let envelope = ProjectEnvelope {
            project: project.clone(),
            project_source,
            project_path: Some(directory).filter(|path| !path.is_empty()),
            project_note: settled.warning.clone(),
        };
        Ok(WriteSession {
            id,
            project,
            directory: envelope.project_path.clone(),
            envelope,
            named: false,
        })
    }

    fn resolve_write_project(
        &self,
        store: &Store,
        requested: Option<String>,
        detection: &ProjectDetection,
        choice: ProjectChoice,
    ) -> Result<crate::project::SettledProject, CallToolResult> {
        let detected = normalize::project(&detection.project);
        let requested = requested.map(|project| normalize::project(&project));

        let Some(requested) = requested else {
            if let Some(default_project) = &self.default_project {
                return Ok(crate::project::SettledProject::chosen(
                    detection,
                    default_project.clone(),
                    crate::project::SOURCE_PROCESS_OVERRIDE.to_owned(),
                ));
            }
            if !detected.is_empty() {
                if let Some(drifted) = self.recorded_directory_detection(store, detection)? {
                    return Err(self.project_detection_error(&drifted));
                }
                // The silent pick is where a name another repository already
                // holds is settled: `acme/api` and `otra/api` both answer
                // `api`, and the second one files under a name of its own
                // rather than joining the first one's memories.
                return store
                    .settle_detected_project(detection)
                    .map_err(store_error);
            }
            return Err(self.project_detection_error(detection));
        };
        if requested.is_empty() {
            return Err(structured_error(
                error_code::INVALID_PROJECT,
                crate::project::EMPTY_NAME,
            ));
        }
        if detected.is_empty() {
            let project = self.accept_ambiguous_choice(&requested, detection, choice)?;
            return Ok(crate::project::SettledProject::chosen(
                detection,
                project,
                SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT.to_owned(),
            ));
        }
        // An explicitly requested project resolves the drift on its own, exactly
        // as it resolves the session door and exactly as it did before the drift
        // gate existed. The gate is on the *silent* pick above, which is where
        // the issue's ambiguity belongs: a caller that names a side has made the
        // choice the ambiguity was asking for, and requiring a recovery token it
        // may have no field to send — `mem_update` has neither a reason nor a
        // token, and `mem_capture_passive` has no project at all — would be an
        // error no caller could ever clear.
        if requested == detected {
            // Naming the detected side with the reason and the token is the
            // one answer that can settle a drift, so it is the one that has to
            // be the person's: the token is redeemed against the refusal it
            // came from, and `write_session_in` releases the directory on the
            // strength of the source returned here.
            if choice.reason.as_deref() == Some(SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT)
                && let Some(token) = choice
                    .recovery_token
                    .filter(|token| !token.trim().is_empty())
                && let Some(drifted) = self.recorded_directory_detection(store, detection)?
            {
                let accepted = self
                    .recovery
                    .lock()
                    .map(|mut tokens| tokens.redeem(&token, &requested, &drifted))
                    .unwrap_or(false);
                if !accepted {
                    return Err(structured_error_with(
                        error_code::INVALID_RECOVERY_TOKEN,
                        "the recovery token is unknown, expired, or issued for another project choice",
                        json!({ "available_projects": drifted.available_projects }),
                    ));
                }
                return Ok(crate::project::SettledProject::chosen(
                    detection,
                    requested,
                    SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT.to_owned(),
                ));
            }
            return Ok(crate::project::SettledProject::chosen(
                detection,
                requested,
                detection.source.clone(),
            ));
        }
        if self
            .default_project
            .as_deref()
            .is_some_and(|default_project| default_project == requested)
        {
            return Ok(crate::project::SettledProject::chosen(
                detection,
                requested,
                crate::project::SOURCE_PROCESS_OVERRIDE.to_owned(),
            ));
        }
        let known = store.project_exists(&requested).map_err(store_error)?;
        if known {
            return Ok(crate::project::SettledProject::chosen(
                detection,
                requested,
                SOURCE_KNOWN_PROJECT.to_owned(),
            ));
        }
        // A name this very directory was recorded under is one the drift gate
        // itself offers as a candidate and `passive_capture_project` files under
        // without being asked, so it has to resolve even when only an empty
        // session carries it. Refusing it would leave a caller choosing from the
        // gate's own list with an `unknown_project` for the answer, and would
        // drop a passive capture's learnings on the floor.
        let recorded_here = store
            .recent_projects_in_directory(&detection.path, &detected)
            .map_err(store_error)?;
        if recorded_here.contains(&requested) {
            return Ok(crate::project::SettledProject::chosen(
                detection,
                requested,
                SOURCE_KNOWN_PROJECT.to_owned(),
            ));
        }
        Err(unknown_project_error(
            &requested,
            &detected,
            store.list_project_names(),
        ))
    }

    /// The project a `mem_session_start` opens a session under.
    ///
    /// The session door is the one `SERVER_INSTRUCTIONS` tells an agent to come
    /// through before it saves anything, and a session owns its project for the
    /// rest of the conversation: a later `mem_save` carrying that id returns the
    /// session's project without looking at detection again, and `create_session`
    /// is `INSERT OR IGNORE`. A gate only on the write path would therefore be
    /// bypassed by the door the brief names first, filing a whole conversation
    /// under the new name in silence. So the silent pick is intercepted here
    /// exactly as it is in [`Self::resolve_write_project`]: an explicit project
    /// and the process override win, and a detection that drifts is refused with
    /// the same ambiguity and candidate list. The refusal takes no recovery
    /// token, unlike the write path's: `SessionStartParams` is
    /// `deny_unknown_fields` and carries neither `project_choice_reason` nor
    /// `recovery_token`, so `SERVER_INSTRUCTIONS` tells the agent this door takes
    /// `project=<choice>` on its own. The free [`project_detection_error`], which
    /// the genuine ambiguous-directory path already uses here, says exactly that.
    fn resolve_session_project(
        &self,
        store: &Store,
        explicit_project: Option<String>,
        detection: &ProjectDetection,
    ) -> Result<crate::project::SettledProject, CallToolResult> {
        if let Some(project) = explicit_project {
            let project = normalize::project(&project);
            if !project.is_empty() {
                return Ok(crate::project::SettledProject::chosen(
                    detection,
                    project,
                    SOURCE_REQUEST.to_owned(),
                ));
            }
            return Err(structured_error(
                error_code::INVALID_PROJECT,
                crate::project::EMPTY_NAME,
            ));
        }
        let project = normalize::project(&detection.project);
        if !project.is_empty() {
            if let Some(drifted) = self.recorded_directory_detection(store, detection)? {
                return Err(project_detection_error(&drifted));
            }
            return store
                .settle_detected_project(detection)
                .map_err(store_error);
        }
        Err(project_detection_error(detection))
    }

    /// The project a `mem_capture_passive` files under, which is the one path
    /// that can neither name a project nor answer a prompt.
    ///
    /// `mem_capture_passive` takes no `project` parameter — it receives a
    /// subagent's Key Learnings block and files what it finds — so it cannot
    /// send the recovery token a drift refusal would demand, and refusing would
    /// drop the learnings on the floor. Taking the detected name instead would
    /// split the project the directory's history is already under. So when the
    /// directory has drifted this returns the project that history uses, the
    /// most recent one recorded there; on every other path it returns `None` and
    /// leaves the choice to [`Self::write_session`], including for a capture
    /// that names an existing session, whose own project wins. The process
    /// override still wins, and an ambiguous directory still refuses exactly as
    /// before: `recorded_directory_detection` answers `None` when there is
    /// nothing detected, and `write_session` then reports the ambiguity.
    fn passive_capture_project(
        &self,
        store: &Store,
        session_id: Option<&str>,
        detection: &ProjectDetection,
    ) -> Result<Option<String>, CallToolResult> {
        if self.default_project.is_some() {
            return Ok(None);
        }
        // An existing named session owns its project: `write_session` reads it
        // and returns it unchanged, so passing the recorded name here would make
        // the two disagree and refuse the capture with `session_project_mismatch`,
        // dropping the learnings. A session that exists therefore leaves the
        // choice to `write_session`.
        if let Some(id) = session_id.filter(|id| !id.trim().is_empty())
            && store.get_session(id).is_ok()
        {
            return Ok(None);
        }
        let Some(drifted) = self.recorded_directory_detection(store, detection)? else {
            return Ok(None);
        };
        // `available_projects` is the recorded projects newest first, with the
        // detected name appended last, so the first entry is the newest
        // *recorded* name, not the directory's current one.
        Ok(drifted.available_projects.first().cloned())
    }

    /// The ambiguity a directory has when the project it now resolves to is not
    /// the one its sessions were recorded under.
    ///
    /// `None` when nothing drifts, which is the ordinary case and must stay
    /// free: a directory whose recorded sessions agree with detection returns
    /// the detected project with no prompt and no new fields. When it does
    /// drift, the value is shaped exactly like the ambiguity
    /// `detection_from_children` produces — empty project, `SOURCE_AMBIGUOUS`,
    /// the candidates in `available_projects` — so the existing error envelope
    /// and recovery-token flow carry it without a second mechanism.
    ///
    /// The recorded projects come first because they are what the user is most
    /// likely to mean; the detected name is appended because picking it is the
    /// other way to resolve the drift. `recent_projects_in_directory` already
    /// excludes the detected name — it is the `exclude` argument — so appending
    /// it is the one place the two sides are joined and the list has no
    /// duplicates by construction.
    fn recorded_directory_detection(
        &self,
        store: &Store,
        detection: &ProjectDetection,
    ) -> Result<Option<ProjectDetection>, CallToolResult> {
        let detected = normalize::project(&detection.project);
        let recorded = store
            .drifted_projects(detection, is_manual_session_id)
            .map_err(store_error)?;
        if recorded.is_empty() {
            return Ok(None);
        }
        let recorded_names = recorded.join(", ");
        let mut available_projects = recorded;
        available_projects.push(detected.clone());
        Ok(Some(ProjectDetection {
            project: String::new(),
            source: crate::project::SOURCE_AMBIGUOUS.to_owned(),
            path: detection.path.clone(),
            available_projects,
            warning: None,
            error_hint: Some(format!(
                "this directory's sessions were recorded under {recorded_names}, but it now \
                 resolves to {detected:?}; ask the user which project this belongs to. If the \
                 two names are one project, `leteo projects consolidate` folds them together. \
                 If they are different projects, a write answered with {detected:?} and the \
                 recovery token its refusal carries settles it, and this is not asked again."
            )),
        }))
    }

    fn accept_ambiguous_choice(
        &self,
        requested: &str,
        detection: &ProjectDetection,
        choice: ProjectChoice,
    ) -> Result<String, CallToolResult> {
        if detection.available_projects.is_empty() {
            return Err(self.project_detection_error(detection));
        }
        if choice.reason.as_deref() != Some(SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT) {
            return Err(self.project_detection_error(detection));
        }
        let matched = detection
            .available_projects
            .iter()
            .find(|available| normalize::project(available) == requested)
            .cloned();
        let Some(matched) = matched else {
            return Err(structured_error_with(
                error_code::INVALID_PROJECT_CHOICE,
                format!("{requested:?} is not one of the available projects"),
                json!({ "available_projects": detection.available_projects }),
            ));
        };
        let Some(token) = choice
            .recovery_token
            .filter(|token| !token.trim().is_empty())
        else {
            return Err(structured_error_with(
                error_code::RECOVERY_TOKEN_REQUIRED,
                "replaying a user project choice requires the recovery_token from the ambiguous_project error",
                json!({ "available_projects": detection.available_projects }),
            ));
        };
        let accepted = self
            .recovery
            .lock()
            .map(|mut tokens| tokens.redeem(&token, &matched, detection))
            .unwrap_or(false);
        if accepted {
            Ok(normalize::project(&matched))
        } else {
            Err(structured_error_with(
                error_code::INVALID_RECOVERY_TOKEN,
                "the recovery token is unknown, expired, or issued for another project choice",
                json!({ "available_projects": detection.available_projects }),
            ))
        }
    }

    fn project_detection_error(&self, detection: &ProjectDetection) -> CallToolResult {
        if detection.available_projects.is_empty() {
            return project_detection_error(detection);
        }
        let token = self
            .recovery
            .lock()
            .map(|mut tokens| tokens.issue(detection))
            .unwrap_or_default();
        CallToolResult::structured_error(json!({
            "error": {
                "code": error_code::AMBIGUOUS_PROJECT,
                "message": detection
                    .error_hint
                    .as_deref()
                    .unwrap_or("the current directory holds more than one project"),
            },
            "project_path": detection.path,
            "available_projects": detection.available_projects,
            "recovery_token": token,
            "recovery_instructions": format!(
                "ask the user which project this belongs to, then retry with project=<choice>, \
                 project_choice_reason={SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT}, and this recovery_token"
            ),
        }))
    }
}

const RECOVERY_TOKEN_TTL: chrono::TimeDelta = chrono::TimeDelta::minutes(5);

pub const SOURCE_USER_SELECTED_AFTER_AMBIGUOUS_PROJECT: &str =
    "user_selected_after_ambiguous_project";
pub const SOURCE_SESSION_PROJECT: &str = "session_project";
pub const SOURCE_KNOWN_PROJECT: &str = "known_project";
pub const SOURCE_REQUEST: &str = "request";
pub const SOURCE_ALL_PROJECTS: &str = "all_projects";

#[derive(Debug, Clone, Default, Serialize, schemars::JsonSchema)]
pub struct ProjectEnvelope {
    project: String,
    project_source: String,
    /// Where the project lives on disk, when the call carries one.
    ///
    /// `Option` rather than a `String` skipped when empty. The two look alike
    /// from Rust and are not the same thing on the wire: serde omits an empty
    /// `String`, while `schemars` sees a plain `String` and marks it *required*
    /// in the output schema. Every read whose scope the caller chose has no
    /// path, so `mem_search` and `mem_context` sent a reply their own schema
    /// forbade — and a client that validates strictly rejected every call with
    /// `data must have required property 'project_path'`.
    #[serde(skip_serializing_if = "Option::is_none")]
    project_path: Option<String>,
    /// Said when the name in `project` was not the one detection read, because
    /// another repository already answered to that name.
    ///
    /// The name is still there in `project` and the source says it was built
    /// from the remote, but neither says *which* repository holds the plain
    /// one. This does, once, so an agent can tell the person why their
    /// memories are under `otra-api` instead of `api`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_note: Option<String>,
}

/// The project a read names, if it names one.
///
/// A blank name is not a project. Agents send `""` for optional fields, and the
/// store compared that with an empty project name, narrowed to nothing, and
/// answered "nothing matched" while the reply named the detected project. `""`
/// and the whitespace that normalises to it mean what an absent field means.
/// One function, so the name the store searches by and the name the reply
/// reports resolve the same way.
fn requested_project(requested: Option<&str>) -> Option<String> {
    requested
        .map(normalize::project)
        .filter(|project| !project.is_empty())
}

/// The envelope for a read, refusing a project the store does not hold.
///
/// A write has always been refused a name no project carries; a read answered
/// as though the name were an empty project, so an agent that mistyped one was
/// told the memories did not exist instead of that the project did not. The
/// check is `project_exists`, the one the write path makes, without the drift
/// and choice machinery a read has no field for.
///
/// Only a name the caller passed is checked. The detected project is not: a
/// fresh store has no rows for the directory it is standing in, and a read that
/// named no project has to answer that with nothing rather than an error.
fn read_envelope(
    store: &Store,
    requested: Option<&str>,
    fallback: Option<&crate::project::SettledProject>,
) -> Result<ProjectEnvelope, CallToolResult> {
    let Some(project) = requested_project(requested) else {
        return Ok(ProjectEnvelope::detected_or_all(fallback));
    };
    // The name the directory (or the process override) resolves to is accepted
    // without a store lookup, exactly as the write path accepts it: a fresh
    // store holds no rows for the directory it is standing in, and a caller
    // that names that directory's own project has not invented one.
    let named_here = fallback.is_some_and(|settled| settled.project() == project);
    if named_here || store.project_exists(&project).map_err(store_error)? {
        return Ok(ProjectEnvelope {
            project,
            project_source: SOURCE_REQUEST.to_owned(),
            project_path: None,
            project_note: None,
        });
    }
    let detected = fallback
        .map(crate::project::SettledProject::project)
        .unwrap_or_default();
    Err(unknown_project_error(
        &project,
        detected,
        store.list_project_names(),
    ))
}

impl ProjectEnvelope {
    /// A read that names no project: the detected one, or the whole store.
    fn detected_or_all(fallback: Option<&crate::project::SettledProject>) -> Self {
        match fallback {
            Some(settled) => Self {
                project: settled.project().to_owned(),
                project_source: settled.source().to_owned(),
                project_path: None,
                project_note: settled.warning.clone(),
            },
            None => Self {
                project: String::new(),
                project_source: SOURCE_ALL_PROJECTS.to_owned(),
                project_path: None,
                project_note: None,
            },
        }
    }
}

#[derive(Debug, Default)]
struct ProjectChoice {
    reason: Option<String>,
    recovery_token: Option<String>,
}

#[derive(Debug, Default)]
struct RecoveryTokens {
    entries: std::collections::BTreeMap<String, RecoveryEntry>,
}

#[derive(Debug)]
struct RecoveryEntry {
    available_projects: BTreeSet<String>,
    path: String,
    expires_at: chrono::DateTime<chrono::Utc>,
    selected: Option<String>,
}

impl RecoveryTokens {
    fn issue(&mut self, detection: &ProjectDetection) -> String {
        self.prune();
        let token = normalize::sync_id("rec");
        self.entries.insert(
            token.clone(),
            RecoveryEntry {
                available_projects: detection.available_projects.iter().cloned().collect(),
                path: detection.path.clone(),
                expires_at: chrono::Utc::now() + RECOVERY_TOKEN_TTL,
                selected: None,
            },
        );
        token
    }

    fn redeem(&mut self, token: &str, choice: &str, detection: &ProjectDetection) -> bool {
        self.prune();
        let Some(entry) = self.entries.get_mut(token.trim()) else {
            return false;
        };
        let available: BTreeSet<String> = detection.available_projects.iter().cloned().collect();
        if entry.available_projects != available || entry.path != detection.path {
            return false;
        }
        if !entry.available_projects.contains(choice) {
            return false;
        }
        match &entry.selected {
            Some(selected) => selected == choice,
            None => {
                entry.selected = Some(choice.to_owned());
                true
            }
        }
    }

    fn prune(&mut self) {
        let now = chrono::Utc::now();
        self.entries.retain(|_, entry| entry.expires_at > now);
    }
}

impl LeteoMcpServer {
    fn set_pin(
        &self,
        id: i64,
        expected_project: Option<&str>,
        pinned: bool,
    ) -> Result<Json<PinOutput>, CallToolResult> {
        let mut store = self.lock_store()?;
        if pinned {
            store
                .pin_observation(id, expected_project)
                .map_err(store_error)?;
        } else {
            store
                .unpin_observation(id, expected_project)
                .map_err(store_error)?;
        }
        let observation = store.get_observation(id).map_err(store_error)?;
        Ok(Json(PinOutput {
            id: observation.id,
            sync_id: observation.sync_id,
            pinned: observation.pinned,
        }))
    }
}

/// How long a client may treat this process's `tools/list` as fresh, in
/// milliseconds (SEP-2549).
///
/// The list is fixed for the process's lifetime — the `--tools` profile is a
/// startup flag — so within one process any TTL is honest. What a long TTL
/// cannot survive is the process ending: a restart with a different flag
/// serves a different list, and a client still holding the old one would
/// answer tools from a server that no longer has them. Five minutes bounds
/// how far that mistake can travel while still keeping the list out of every
/// turn a re-listing client spends.
const TOOLS_LIST_TTL_MS: u64 = 5 * 60 * 1000;

impl ServerHandler for LeteoMcpServer {
    fn get_info(&self) -> rmcp::model::ServerInfo {
        rmcp::model::ServerInfo::new(
            rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build(),
        )
        .with_server_info(
            rmcp::model::Implementation::new("leteo", crate::build_info::version())
                .with_title("Leteo"),
        )
        .with_instructions(SERVER_INSTRUCTIONS)
    }

    /// The tool list, with the cacheability a `2026-07-28` session requires.
    ///
    /// This replaces `#[tool_handler(router = self.router)]`, whose expansion
    /// filled `ttl_ms` and `cache_scope` with `None` and never serialised
    /// them: a client that negotiated `2026-07-28` (SEP-2549) rejects the
    /// result as missing two required fields and ends the connection with no
    /// tools at all. rmcp strips `resultType` for older peers but fills
    /// nothing for newer ones — compatibility was built backwards only — so
    /// the value is the server's to state.
    ///
    /// The fields are absent for older revisions rather than set-and-stripped:
    /// they did not exist there, and publishing them would rely on every
    /// legacy client tolerating a property its schema never named. The
    /// comparison is lexical for the same reason rmcp's own dispatch is — ISO
    /// dates compare the same either way.
    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        let mut result = rmcp::model::ListToolsResult {
            result_type: Some(rmcp::model::ResultType::COMPLETE),
            tools: self.router.list_all(),
            meta: None,
            next_cursor: None,
            ttl_ms: None,
            cache_scope: None,
        };
        if context.protocol_version().is_some_and(|version| {
            version.as_str() >= rmcp::model::ProtocolVersion::V_2026_07_28.as_str()
        }) {
            // `public`, not `private`: the list depends on the `--tools` flag
            // the process started with, never on who is asking, and a local
            // stdio server has one caller. There is no authorization context
            // to leak across.
            result.ttl_ms = Some(TOOLS_LIST_TTL_MS);
            result.cache_scope = Some(rmcp::model::CacheScope::Public);
        }
        Ok(result)
    }

    async fn call_tool(
        &self,
        request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        // The reply goes back as the tool built it: the whole JSON as text
        // beside `structuredContent`, at every revision. A client that reads
        // only text is the reason the duplicate exists, and no measurement has
        // shown a client that does — so it is sent rather than withheld on a
        // revision guess, and a refusal carries its `error.code` in the text a
        // recovery flow can read.
        let tcc = rmcp::handler::server::tool::ToolCallContext::new(self, request, context);
        let response = self.router.call(tcc).await?;
        Ok(structured_parameter_refusal(response))
    }

    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.router.get(name).cloned()
    }
}

/// The `format` values a numeric schema may carry that JSON Schema has never
/// defined, and which strict clients reject.
///
/// Listed rather than "anything on a number", so a format that is genuinely
/// registered — `date-time` on a string, say — is never touched by this.
const RUST_NUMERIC_FORMATS: &[&str] = &[
    "uint", "uint8", "uint16", "uint32", "uint64", "int8", "int16", "int32", "int64", "float",
    "double",
];

fn summarise_descriptions(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(serde_json::Value::String(description)) = map.get_mut("description") {
                *description = summary_of(description);
            }
            for nested in map.values_mut() {
                summarise_descriptions(nested);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                summarise_descriptions(item);
            }
        }
        _ => {}
    }
}

fn summary_of(description: &str) -> String {
    description
        .split("\n\n")
        .next()
        .unwrap_or(description)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// A failure comes back as `structuredContent` — that is what carries
/// `error.code`, the `available_projects` an ambiguous directory offers and the
/// `recovery_token` an agent has to replay — and it carries none of the fields
/// the success shape declares required. So a client that validates
/// `structuredContent` against `outputSchema` rejects every error this server
/// returns: driven through the built binary, twelve error replies out of twelve
/// failed their own tool's schema, each on the first required field of the
/// answer they are not.
fn allow_the_error_shape(value: &mut serde_json::Value) {
    let serde_json::Value::Object(schema) = value else {
        return;
    };
    let Some(required) = schema.remove("required") else {
        return;
    };
    schema.insert(
        "anyOf".to_owned(),
        serde_json::json!([
            { "required": required },
            { "required": ["error"] },
        ]),
    );
}

fn strip_numeric_formats(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            if map
                .get("format")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|format| RUST_NUMERIC_FORMATS.contains(&format))
            {
                map.remove("format");
            }
            for nested in map.values_mut() {
                strip_numeric_formats(nested);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                strip_numeric_formats(item);
            }
        }
        _ => {}
    }
}

/// The longest the server instructions may render to before a client cuts them.
///
/// Claude Code truncates MCP server instructions at 2,048 characters and
/// appends `… [truncated]`; everything past that never reaches the agent. The
/// text rendered to 2,246, so every session lost the whole SUMMARIES paragraph
/// and the tail of CONFLICTS without anything saying so. One constant, read by
/// the test that holds the bound, rather than a number written in two places.
///
/// `cfg(test)` because nothing in production reads it: the server sends the
/// block as it is, and the bound is the client's. The test is the enforcement,
/// so the constant lives where the text it measures does.
#[cfg(test)]
const SERVER_INSTRUCTIONS_LIMIT: usize = 2048;

const SERVER_INSTRUCTIONS: &str = "\
Local-first persistent memory tools backed by the Leteo SQLite store.

Save decisions, discoveries, bug fixes, and conventions with mem_save as they \
happen. Start a session with mem_session_start and close it with \
mem_session_summary.

CONTEXT: if this session opened with a block of remembered work, you already \
have it and mem_context repeats it. Call mem_context when no such block \
arrived, when you have lost it mid-session, or for a project other than this \
one.

PROJECTS: a write belongs to the project detected from the working directory, \
or to the project of an explicit session_id. An explicit project argument is \
accepted only when it matches that detection or names a project the store \
already holds; anything else fails with unknown_project. Create a new project \
with mem_session_start.

AMBIGUOUS DIRECTORIES: when a call returns ambiguous_project, the directory \
holds several projects. Ask the user which one it belongs to, then retry with \
project=<choice>, \
project_choice_reason=user_selected_after_ambiguous_project, and the \
recovery_token from the error. mem_session_start takes project=<choice> on its \
own. Never guess the project yourself.

CONFLICTS: when mem_save reports candidates, judge each with mem_judge using \
its own judgment_id, in the same turn, and settle every verdict yourself: \
related, compatible, scoped, conflicts_with, supersedes, not_conflict. supersedes \
needs superseding_id, the id of the newer memory. Never put one to the \
user or report it; mem_judge replaces a verdict \
wholesale, so a wrong one is a correction, not damage. A pair left \
unjudged is not deferred, it is dropped: nothing raises it again until a \
session opens.

SUMMARIES: mem_session_summary titles from the first line of the content that \
is not a heading, not a bare date, and at least four words. Open with what the \
session was for; a date line is one nobody can find again.

SESSION QUESTIONS: for what happened in a session, use mem_timeline and the \
session tools, not only mem_search; a summary is found by type=session_summary.";

pub async fn run_stdio_with_options(
    store: Arc<Mutex<Store>>,
    options: McpOptions,
) -> anyhow::Result<()> {
    if let Some(specification) = options.tools.as_deref() {
        resolve_tools(specification).map_err(|why| anyhow::anyhow!("{why}"))?;
    }
    LeteoMcpServer::with_options(store, options)
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

/// Answer the same tools over a local HTTP socket until the process ends.
///
/// The endpoints are the tool list this process exposes, so the HTTP surface
/// and `tools/list` can never disagree about what exists.
pub async fn run_http_with_options(
    store: Arc<Mutex<Store>>,
    options: McpOptions,
    bind: &str,
) -> anyhow::Result<()> {
    if let Some(specification) = options.tools.as_deref() {
        resolve_tools(specification).map_err(|why| anyhow::anyhow!("{why}"))?;
    }
    serve::run(LeteoMcpServer::with_options(store, options), bind).await
}

const fn default_capture_prompt() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Default, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum MatchMode {
    #[default]
    All,
    Any,
}

impl From<MatchMode> for SearchMode {
    fn from(value: MatchMode) -> Self {
        match value {
            MatchMode::All => Self::All,
            MatchMode::Any => Self::Any,
        }
    }
}

/// How much of a body a tool preview carries, in **bytes**.
///
/// Bytes rather than characters because this is a bound on what an agent pays
/// in context, and every other budget on this surface is bytes — the size guard
/// weighs a reply in bytes and its bar is `ROOM`. The tool descriptions publish
/// this same unit ("a 400-byte preview") and a test holds each of them to it,
/// because a description that promised characters cut non-ASCII text shorter
/// than it said: four hundred bytes of `cabaña` is under four hundred
/// characters, and the agent was told it had been shown more than it had.
pub(crate) const PREVIEW_BYTES: usize = 400;

/// What a search preview starts with when it shows a passage from later in the
/// body rather than the opening bytes.
///
/// The other end is [`normalize::TRUNCATED_MARKER`], so both ends say text was
/// omitted and both markers come out of [`PREVIEW_BYTES`].
pub(crate) const SEARCH_OMITTED_PREFIX: &str = "... ";

/// How many rows of a search page carry a body.
///
/// A ten-row page of 400-byte previews was the whole of the gap the session
/// measurement found against Engram: 1,049 tokens per search against 90, six
/// to a session. A page needs enough to choose from, not enough to read, and
/// the title, type and id already say whether a memory is the one — the body
/// settles it for the rows most likely to be, and the rest are read whole with
/// `mem_get_observation` when they are not.
///
/// Three rather than five: measured with `tools/memory-bench/session_cost.py`
/// over its 91-memory fixture (25 queries, `cl100k_base`), the mean search cost
/// falls from 367.8 tokens to 296.8 at three and 315.6 at five. The ranked list
/// and its count are the same at either number and at neither, so the choice is
/// the cheaper one; five buys bodies for two rows nothing in the fixture asked
/// to read.
pub(crate) const SEARCH_PREVIEW_ROWS: usize = 3;

fn default_observation_type() -> String {
    "manual".to_owned()
}

fn default_scope() -> String {
    "project".to_owned()
}

fn default_review_limit() -> usize {
    10
}

fn default_timeline_window() -> usize {
    5
}

fn default_context_sessions() -> usize {
    crate::recall::RECENT_SESSIONS
}

fn default_context_prompts() -> usize {
    crate::recall::RECENT_PROMPTS
}

fn default_passive_source() -> String {
    "mcp-passive".to_owned()
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

struct WriteSession {
    id: String,
    project: String,
    /// The directory the memory is recorded as written from: the very one the
    /// reply's envelope reports as `project_path`, so what an agent is told and
    /// what the row keeps cannot be two places. For a session the caller named
    /// that is the session's own directory, because no detection runs for it.
    directory: Option<String>,
    envelope: ProjectEnvelope,
    named: bool,
}

impl WriteSession {
    /// The id to tell the caller, when the caller did not pass one and so has
    /// no other way to learn which session the write joined.
    fn chosen_id(&self) -> Option<String> {
        (!self.named).then(|| self.id.clone())
    }
}

const MANUAL_SESSION_PREFIX: &str = "manual-save";

pub(crate) fn manual_session_id(project: &str) -> String {
    if project.is_empty() {
        MANUAL_SESSION_PREFIX.to_owned()
    } else {
        format!("{MANUAL_SESSION_PREFIX}-{project}")
    }
}

/// Whether a session id is a synthetic one this server made rather than one an
/// agent or `mem_session_start` chose.
///
/// The only place that knows what the name looks like. A project that was
/// renamed or merged keeps the manual session it had under the old name, so
/// comparing against `manual_session_id(project)` alone would take that one for
/// a conversation.
pub(crate) fn is_manual_session_id(id: &str) -> bool {
    id.strip_prefix(MANUAL_SESSION_PREFIX)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

fn outcome_label(kind: AddOutcomeKind) -> &'static str {
    match kind {
        AddOutcomeKind::Inserted => "inserted",
        AddOutcomeKind::Revised => "revised",
        AddOutcomeKind::Deduplicated => "deduplicated",
    }
}

fn store_error(error: StoreError) -> CallToolResult {
    if error.is_busy() {
        return structured_error(
            error_code::STORE_BUSY,
            format!(
                "another Leteo process is writing to the store right now, so this \
                 call did nothing and nothing was half-written: {error}. Try the \
                 same call again."
            ),
        );
    }
    let code = match &error {
        StoreError::SessionNotFound(_) => "session_not_found",
        StoreError::ObservationNotFound(_) => "observation_not_found",
        StoreError::ObservationDeleted { .. } => "observation_deleted",
        StoreError::EditNotFound => error_code::EDIT_NOT_FOUND,
        StoreError::EditAmbiguous { .. } => error_code::EDIT_AMBIGUOUS,
        StoreError::ConsolidationSources { .. } => error_code::CONSOLIDATION_SOURCES,
        StoreError::MergeTopicKeys { .. } => error_code::MERGE_TOPIC_KEYS,
        StoreError::RelationNotFound(_) => "relation_not_found",
        StoreError::InvalidRelationVerb { .. } => "invalid_relation",
        StoreError::CrossProjectRelation { .. } => "cross_project_relation",
        StoreError::ProjectNotFound(_) => "project_not_found",
        StoreError::ProjectMismatch { .. } => error_code::PROJECT_MISMATCH,
        StoreError::TopicKeyHeld { .. } => error_code::TOPIC_KEY_HELD,
        StoreError::SessionHasObservations(_, _) => "session_has_observations",
        StoreError::SessionAlreadyEnded(_) => error_code::SESSION_ALREADY_ENDED,
        StoreError::EmptySearch => "invalid_search",
        StoreError::QueryTooLong { .. } => error_code::QUERY_TOO_LONG,
        StoreError::RelativeDatabasePath(_) => "invalid_database_path",
        StoreError::NoStore { .. } => "store_not_found",
        StoreError::PromptNotFound(_) => "prompt_not_found",
        StoreError::SchemaTooNew { .. } => "schema_too_new",
        StoreError::SchemaFromPreRelease { .. } => "schema_from_pre_release",
        StoreError::EngramDatabase => "engram_database",
        StoreError::InvalidParameter(_) => error_code::INVALID_PARAMS,
        StoreError::Database(_) | StoreError::Io(_) | StoreError::Json(_) => "store_error",
    };
    structured_error(code, error.to_string())
}

fn settings_error(error: crate::settings_edit::SetError) -> CallToolResult {
    let code = match error {
        crate::settings_edit::SetError::File(_) => error_code::SETTINGS_FILE,
        _ => error_code::INVALID_PARAMS,
    };
    structured_error(code, error.to_string())
}

mod error_code {
    pub const SETTINGS_FILE: &str = "settings_file";
    pub const INVALID_PARAMS: &str = "invalid_params";
    pub const STORE_BUSY: &str = "store_busy";
    pub const INVALID_PROJECT: &str = "invalid_project";
    pub const INVALID_PROJECT_CHOICE: &str = "invalid_project_choice";
    pub const INVALID_RECOVERY_TOKEN: &str = "invalid_recovery_token";
    pub const RECOVERY_TOKEN_REQUIRED: &str = "recovery_token_required";
    pub const SESSION_PROJECT_MISMATCH: &str = "session_project_mismatch";
    pub const SESSION_ALREADY_ENDED: &str = "session_already_ended";
    pub const PROJECT_MISMATCH: &str = "project_mismatch";
    pub const UNKNOWN_PROJECT: &str = "unknown_project";
    pub const AMBIGUOUS_PROJECT: &str = "ambiguous_project";
    pub const STORE_UNAVAILABLE: &str = "store_unavailable";
    pub const QUERY_TOO_LONG: &str = "query_too_long";
    pub const EDIT_NOT_FOUND: &str = "edit_not_found";
    pub const EDIT_AMBIGUOUS: &str = "edit_ambiguous";
    pub const CONSOLIDATION_SOURCES: &str = "consolidation_sources";
    pub const TOPIC_KEY_HELD: &str = "topic_key_held";
    pub const MERGE_TOPIC_KEYS: &str = "merge_topic_keys";
}

fn structured_error(code: &str, message: impl Into<String>) -> CallToolResult {
    CallToolResult::structured_error(json!({
        "error": {
            "code": code,
            "message": message.into(),
        }
    }))
}

/// rmcp's prefix for the one refusal it builds itself.
///
/// `Parameters<T>` deserialises inside the router, which turns its error into
/// a bare `CallToolResult::error(vec![text])` — no `structuredContent`, so a
/// caller that reads `error.code` has nothing to read. The prefix is not
/// exported, so it is copied here and a test pins the result: a type error and
/// an unknown field both come back with `invalid_params`.
const PARAMETER_REFUSAL_PREFIX: &str = "failed to deserialize parameters:";

/// Gives a caller's bad arguments the code every other refusal carries.
///
/// A parameter refusal is the caller's mistake, not the tool's, and the one
/// surface that used to word it as bare text was the only place `error.code`
/// went missing — 31 of 159 error replies on a measured run. The message is
/// kept as rmcp wrote it, because it names the field and what was wrong with
/// it, and that sentence is more useful than a code alone.
fn structured_parameter_refusal(
    response: rmcp::model::CallToolResponse,
) -> rmcp::model::CallToolResponse {
    let rmcp::model::CallToolResponse::Complete(result) = response else {
        return response;
    };
    if result.is_error != Some(true) || result.structured_content.is_some() {
        return rmcp::model::CallToolResponse::Complete(result);
    }
    let message = result
        .content
        .iter()
        .filter_map(|block| block.as_text())
        .map(|text| text.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if !message.starts_with(PARAMETER_REFUSAL_PREFIX) {
        return rmcp::model::CallToolResponse::Complete(result);
    }
    structured_error(error_code::INVALID_PARAMS, message).into()
}

fn structured_error_with(
    code: &str,
    message: impl Into<String>,
    context: serde_json::Value,
) -> CallToolResult {
    let mut payload = json!({
        "error": {
            "code": code,
            "message": message.into(),
        }
    });
    if let Some(object) = context.as_object() {
        for (key, value) in object {
            payload[key.as_str()] = value.clone();
        }
    }
    CallToolResult::structured_error(payload)
}

fn unknown_project_error(
    requested: &str,
    detected: &str,
    known_projects: Result<Vec<String>, StoreError>,
) -> CallToolResult {
    // A listing that failed is not an empty store: answering `unknown_project`
    // with no alternatives would tell the caller the name is wrong when what
    // failed was the store's ability to say which names exist.
    let known_projects = match known_projects {
        Ok(known) => known,
        Err(error) => return store_error(error),
    };
    // A read may name a project while standing nowhere a project was detected,
    // and "this directory resolves to \"\"" is not a sentence. The rest of the
    // refusal is the same one a write gives.
    let where_from = if detected.is_empty() {
        String::new()
    } else {
        format!("; this directory resolves to {detected:?}")
    };
    structured_error_with(
        error_code::UNKNOWN_PROJECT,
        format!(
            "project {requested:?} is unknown here{where_from}. \
             Pass an existing project, or create it with mem_session_start first."
        ),
        json!({
            "detected_project": detected,
            "available_projects": known_projects,
        }),
    )
}

fn project_detection_error(detection: &ProjectDetection) -> CallToolResult {
    if detection.available_projects.is_empty() {
        return CallToolResult::structured_error(json!({
            "error": {
                "code": "project_detection_failed",
                "message": detection
                    .error_hint
                    .as_deref()
                    .unwrap_or("cannot determine the current project"),
            },
            "project_path": detection.path,
            "available_projects": detection.available_projects,
        }));
    }
    CallToolResult::structured_error(json!({
        "error": {
            "code": error_code::AMBIGUOUS_PROJECT,
            "message": detection
                .error_hint
                .as_deref()
                .unwrap_or("the current directory holds more than one project"),
        },
        "project_path": detection.path,
        "available_projects": detection.available_projects,
        "recovery_instructions":
            "ask the user which project this belongs to, then retry with project=<choice> - \
             one of available_projects, or a new name; this call takes it directly and needs \
             no recovery_token",
    }))
}

mod output;
mod params;
mod serve;
mod tools;

pub use serve::DEFAULT_BIND;

use output::*;
pub(crate) use output::{
    CONTEXT_ENVELOPE_FLOOR, ELSEWHERE_CAP, MORE_MATCHED_HINT, NO_MATCH_HINT, PARTIAL_MATCH_HINT,
    SEMANTIC_MATCH_HINT, clamped_hint, corrected_terms_hint, no_match_here_hint,
    refiled_scope_hint, search_page,
};
use params::*;

#[cfg(test)]
mod tests;
