use super::*;
use rmcp::handler::server::router::tool::ToolRouter;

impl LeteoMcpServer {
    pub(super) fn router() -> ToolRouter<Self> {
        Self::tool_router()
    }
    fn read_project(&self, store: &Store) -> Option<crate::project::SettledProject> {
        let detection = detect_current_project();
        if let Some(default_project) = &self.default_project {
            return Some(crate::project::SettledProject::chosen(
                &detection,
                default_project.clone(),
                crate::project::SOURCE_PROCESS_OVERRIDE.to_owned(),
            ));
        }
        if detection.error_hint.is_some() || detection.project.is_empty() {
            return None;
        }
        // A read answers about the name a write would file under, or the two
        // disagree about which repository this is — the second one's opening
        // block listing the first one's memories is the defect this closes.
        match store.settle_detected_project(&detection) {
            Ok(settled) => Some(settled),
            // The read this feeds is about to touch the same connection and
            // report its own failure; answering for the whole store instead
            // would be a different answer to the same question.
            Err(_) => Some(crate::project::SettledProject::chosen(
                &detection,
                normalize::project(&detection.project),
                detection.source.clone(),
            )),
        }
    }
}

/// What to say of the files a memory cites and this repository no longer has.
///
/// Said here and not in a listing: this is the memory about to be relied on,
/// and a listing would spend the sentence on rows nobody opens. Silent for a
/// memory that is not about this repository, by the rule `doctor` uses.
fn removed_files_note(memory: &Observation) -> Option<String> {
    if memory.scope != "project" || memory.deleted_at.is_some() {
        return None;
    }
    let directory = std::env::current_dir().ok()?;
    let project = normalize::project(memory.project.as_deref()?);
    let root = crate::store::checkout_of(&detect_current_project(), &directory, &project).ok()?;
    crate::citations::removed_files_note(&root, &format!("{}\n{}", memory.title, memory.content))
}

/// The session a read is recorded under, or empty when none can be told.
///
/// Both reading tools ask here. Searches used to be recorded with no session at
/// all while fetches had one: on a real store written by 0.7.0, when neither
/// did, none of 1,370 searches could be related to what its session read next.
///
/// The server never learns the client's own session id, so two agents working
/// one project at once share the most recent session, as their saves do. A
/// lookup that fails answers empty, because the record is a measurement and
/// must not take the read down with it.
fn reading_session(store: &Store, here: Option<&crate::project::SettledProject>) -> String {
    here.and_then(|settled| {
        store
            .latest_active_session(
                settled.project(),
                crate::store::PROMPT_ATTRIBUTION_MINUTES,
                super::is_manual_session_id,
            )
            .ok()
            .flatten()
    })
    .map(|session| session.id)
    .unwrap_or_default()
}

#[tool_router]
impl LeteoMcpServer {
    #[tool(
        name = "mem_save",
        // The judgment sentence is here and not only in the server's
        // `instructions`, which is where it used to live alone. A client that
        // does not surface that block hands the agent a reply with `candidates`
        // in it and nothing that says they have to be settled — and an
        // unjudged pair is dropped, not deferred, so the cost of not knowing is
        // silent. Continued with `\` rather than `\n`, for the reason written
        description = "Save an observation to persistent memory as it happens: a decision, \
                       a fix, a discovery, a convention. Without session_id it joins the \
                       project's session from the last 30 minutes, else a stable \
                       manual-save one, and says which. A reply carrying `candidates` means \
                       this may contradict memories already held, and a pair left unjudged \
                       is dropped: settle each with mem_judge in the same turn, naming the \
                       newer memory in superseding_id.",
        annotations(
            title = "Save Memory",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_save(
        &self,
        Parameters(params): Parameters<SaveParams>,
    ) -> Result<Json<SaveOutput>, CallToolResult> {
        let content = params
            .content
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                structured_error(
                    error_code::INVALID_PARAMS,
                    "content is required (use content, or observation for compatible clients)",
                )
            })?;
        let mut store = self.lock_store()?;
        let context = self.write_session(
            &mut store,
            params.session_id,
            params.project,
            ProjectChoice {
                reason: params.project_choice_reason,
                recovery_token: params.recovery_token,
            },
        )?;
        let chosen_session = context.chosen_id();
        let asked_scope = Some(params.scope.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_lowercase);
        let prompt_sync_id = params.capture_prompt.then(|| {
            self.prompt_context
                .lock()
                .ok()
                .and_then(|current| {
                    current
                        .as_ref()
                        .filter(|prompt| prompt.matches(&context.project, &context.id))
                        .map(|prompt| prompt.sync_id.clone())
                })
                // Then the store, because the prompt usually was not recorded
                // here. `mem_save_prompt` sets the context above, but prompts
                // are captured by the `user-prompt-submit` hook — a separate
                // process — so the server's copy stays `None` and this link
                // was never made. A real store of 3,550 memories carried
                // `prompt_sync_id` on none of them.
                .or_else(|| {
                    store.prompt_behind_a_save(&context.id, &context.project, context.named)
                })
        });
        let prompt_sync_id = prompt_sync_id.flatten();
        let content_cut =
            crate::memory::normalize::cut_length(&content, store.max_observation_length());
        let title_cut = crate::memory::normalize::title_cut(&params.title);
        let removed = crate::memory::normalize::removed([params.title.as_str(), content.as_str()]);
        let outcome = store
            .add_observation_from(
                AddObservation {
                    session_id: context.id,
                    kind: params.kind,
                    title: params.title,
                    content,
                    tool_name: params.tool_name,
                    project: Some(context.project),
                    scope: params.scope,
                    topic_key: params.topic_key,
                    prompt_sync_id,
                },
                context.directory.as_deref(),
            )
            .map_err(store_error)?;
        let candidates = if outcome.kind == AddOutcomeKind::Deduplicated {
            Vec::new()
        } else {
            store
                .find_candidates(
                    outcome.observation.id,
                    CandidateOptions {
                        project: outcome.observation.project.clone(),
                        scope: Some(outcome.observation.scope.clone()),
                        ..CandidateOptions::default()
                    },
                )
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "post-save conflict detection failed");
                    Vec::new()
                })
        };

        let refiled = asked_scope
            .filter(|asked| !crate::memory::normalize::SCOPES.contains(&asked.as_str()))
            .map(|asked| crate::mcp::output::refiled_scope_hint(&asked));
        // Computed before the outcome is consumed by `SaveOutput::new`, and
        // reported beside the other hints rather than instead of them: a save
        // can shrink a body and be filed under an unknown scope in one call.
        let shrink = outcome
            .replaced
            .filter(|replaced| replaced.shrunk)
            .map(|replaced| crate::memory::model::shrink_hint(replaced.bytes));
        let stored_bytes = outcome.observation.content.len();
        let (caveats, caveats_note) = crate::mcp::output::save_caveats(&store, &outcome);
        let mut saved = SaveOutput::new(outcome, candidates, context.envelope);
        saved.caveats = caveats;
        saved.session_id = chosen_session;
        saved.storage_truncation =
            crate::mcp::output::storage_truncation(content_cut, stored_bytes);
        saved.title_storage_truncation =
            crate::mcp::output::storage_truncation(title_cut, saved.observation.title.len());
        let mut hints = Vec::new();
        if let Some(scope) = refiled {
            hints.push(scope);
        }
        if let Some(shrink) = shrink {
            hints.push(shrink);
        }
        hints.extend(crate::mcp::output::removed_hint(&removed));
        hints.extend(caveats_note);
        saved.hint = (!hints.is_empty()).then(|| hints.join(" "));
        Ok(Json(saved))
    }

    #[tool(
        name = "mem_update",
        description = "Revise a stored memory; fields left out keep their value. Answers with the memory's id, type, title, state, caveats, any storage cut, and the bytes it replaced; read the body with mem_get_observation.",
        annotations(
            title = "Update Memory",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_update(
        &self,
        Parameters(params): Parameters<UpdateParams>,
    ) -> Result<Json<UpdateOutput>, CallToolResult> {
        if params.is_empty() {
            return Err(structured_error(
                error_code::INVALID_PARAMS,
                "provide at least one field to update",
            ));
        }
        // An update names a memory that already exists, so an unknown type can
        // be refused where a save has to fold it: nothing is lost by keeping
        // the type the memory already has, and folding it onto `discovery`
        // removed the review date a decision relies on — silently, because the
        // reply showed only the new type. A synonym the vocabulary documents
        // still folds, exactly as a save's does.
        if let Some(asked) = params.kind.as_deref()
            && crate::memory::normalize::kind_or_unknown(asked).is_none()
        {
            return Err(structured_error(
                error_code::INVALID_PARAMS,
                format!(
                    "type {asked:?} is not one of {} (a documented synonym such as `bug` also folds), so nothing was changed. Pass one of those, or leave type out to keep the memory's own.",
                    crate::memory::rules::KINDS.join(", ")
                ),
            ));
        }
        // The same answer a save gives for the same input: an unknown scope is
        // folded onto `project`, and whoever asked is told, because a read
        // narrowed to the scope they asked for will never return the memory.
        let asked_scope = params
            .scope
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_lowercase);
        let mut store = self.lock_store()?;
        let project = match params.project {
            Some(requested) => Some(
                self.resolve_write_project(
                    &store,
                    Some(requested),
                    &detect_current_project(),
                    ProjectChoice::default(),
                )?
                .project,
            ),
            None => None,
        };
        // The cut a full-body write makes is measured from the text the caller
        // sent; a find/replace never holds the edited text, so its cut comes
        // back on the outcome instead. Reading it from `params.content` here is
        // what would silently report no cut for every find/replace, because
        // `content` is absent for one.
        let content_cut = params.content.as_deref().and_then(|content| {
            crate::memory::normalize::cut_length(content, store.max_observation_length())
        });
        let title_cut = params
            .title
            .as_deref()
            .and_then(crate::memory::normalize::title_cut);
        // `replace` is not here for the reason the cut is not: what it became is
        // only known to the store, and comes back on the outcome.
        let mut removed = crate::memory::normalize::removed(
            [params.title.as_deref(), params.content.as_deref()]
                .into_iter()
                .flatten(),
        );
        let outcome = store
            .update_observation_with_replaced(
                params.id,
                Some(params.expected_project.as_str()),
                UpdateObservation {
                    kind: params.kind,
                    title: params.title,
                    content: params.content,
                    find: params.find,
                    replace: params.replace,
                    project,
                    scope: params.scope,
                    topic_key: params.topic_key,
                },
            )
            .map_err(store_error)?;
        let (caveats, caveats_note) =
            crate::mcp::output::read_caveats_of(&store, &outcome.observation.sync_id);
        drop(store);

        let UpdateOutcome {
            observation: updated,
            replaced,
            edited_cut,
            edited_removed,
            unchanged,
        } = outcome;
        removed.extend(edited_removed.unwrap_or_default());
        let content_cut = content_cut.or(edited_cut);
        let stored_bytes = updated.content.len();
        let stored_title = updated.title.len();
        let shrink = replaced
            .filter(|replaced| replaced.shrunk)
            .map(|replaced| crate::memory::model::shrink_hint(replaced.bytes));
        let refiled = asked_scope
            .filter(|asked| !crate::memory::normalize::SCOPES.contains(&asked.as_str()))
            .map(|asked| crate::mcp::output::refiled_scope_hint(&asked));
        let mut hints = Vec::new();
        if unchanged {
            hints.push(crate::mcp::output::UNCHANGED_UPDATE_HINT.to_owned());
        }
        if let Some(refiled) = refiled {
            hints.push(refiled);
        }
        if let Some(shrink) = shrink {
            hints.push(shrink);
        }
        hints.extend(crate::mcp::output::removed_hint(&removed));
        hints.extend(caveats_note);
        Ok(Json(UpdateOutput {
            observation: WrittenMemory::new(updated, caveats),
            storage_truncation: crate::mcp::output::storage_truncation(content_cut, stored_bytes),
            title_storage_truncation: crate::mcp::output::storage_truncation(
                title_cut,
                stored_title,
            ),
            replaced_bytes: replaced.map(|replaced| replaced.bytes),
            hint: (!hints.is_empty()).then(|| hints.join(" ")),
        }))
    }

    #[tool(
        name = "mem_review",
        description = "List observations due for review or mark one reviewed. Actions: \
                       list, mark_reviewed. The list carries each body as a 400-byte \
                       preview marked `content_truncated`, read one in full with \
                       mem_get_observation; marking one answers with its id, type, title, \
                       state and caveats.",
        annotations(
            title = "Review Memories",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_review(
        &self,
        Parameters(params): Parameters<ReviewParams>,
    ) -> Result<Json<ReviewOutput>, CallToolResult> {
        match params.action.trim() {
            "list" => {
                // The opening block counts this project's due memories and
                // names this tool as the way to read them, so a listing that
                // answered about the whole store disagreed with the sentence
                // that sent the agent here.
                let store = self.lock_store()?;
                let fallback = self.read_project(&store);
                let envelope = read_envelope(&store, params.project.as_deref(), fallback.as_ref())?;
                let project = (!envelope.project.is_empty()).then_some(envelope.project);
                let applied = params.limit.min(store.max_context_results());
                let observations = store
                    .observations_needing_review(project.as_deref(), Some(applied))
                    .map_err(store_error)?;
                let named: Vec<String> = observations
                    .iter()
                    .map(|observation| observation.sync_id.clone())
                    .collect();
                let (caveats, caveats_note) = crate::mcp::output::read_caveats(&store, &named);
                let due = store
                    .count_review_due(project.as_deref())
                    .unwrap_or_default()
                    .max(0) as usize;
                let mut listed = ReviewOutput::listing(observations, &caveats, due);
                listed.hint = caveats_note;
                listed.clamped =
                    crate::mcp::output::clamped_limits(&[("limit", params.limit, applied)]);
                Ok(Json(listed))
            }
            "mark_reviewed" => {
                let id = params.observation_id.ok_or_else(|| {
                    structured_error(
                        error_code::INVALID_PARAMS,
                        "observation_id is required for mark_reviewed",
                    )
                })?;
                let expected_project = params.expected_project.ok_or_else(|| {
                    structured_error(
                        error_code::INVALID_PARAMS,
                        "expected_project is required for mark_reviewed",
                    )
                })?;
                let mut store = self.lock_store()?;
                store
                    .mark_reviewed(id, Some(expected_project.as_str()))
                    .map_err(store_error)?;
                let observation = store.get_observation(id).map_err(store_error)?;
                let (caveats, caveats_note) =
                    crate::mcp::output::read_caveats_of(&store, &observation.sync_id);
                let mut marked = ReviewOutput::marked(observation, caveats);
                marked.hint = caveats_note;
                Ok(Json(marked))
            }
            _ => Err(structured_error(
                error_code::INVALID_PARAMS,
                "action must be one of: list, mark_reviewed",
            )),
        }
    }

    #[tool(
        name = "mem_suggest_topic_key",
        description = "Suggest a stable topic_key for observation upserts.",
        annotations(
            title = "Suggest Topic Key",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_suggest_topic_key(
        &self,
        Parameters(params): Parameters<SuggestTopicKeyParams>,
    ) -> Result<Json<SuggestTopicKeyOutput>, CallToolResult> {
        if params.title.trim().is_empty() && params.content.trim().is_empty() {
            return Err(structured_error(
                error_code::INVALID_PARAMS,
                "a topic_key can only be suggested from a title or some content",
            ));
        }
        Ok(Json(SuggestTopicKeyOutput {
            topic_key: suggest_topic_key(&params.kind, &params.title, &params.content),
        }))
    }

    #[tool(
        name = "mem_delete",
        description = "Delete an observation by ID. Soft-delete by default; hard_delete permanently removes it.",
        annotations(
            title = "Delete Memory",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_delete(
        &self,
        Parameters(params): Parameters<DeleteParams>,
    ) -> Result<Json<DeleteOutput>, CallToolResult> {
        self.lock_store()?
            .delete_observation(
                params.id,
                Some(params.expected_project.as_str()),
                params.hard_delete,
            )
            .map_err(store_error)?;
        Ok(Json(DeleteOutput {
            id: params.id,
            hard_delete: params.hard_delete,
            status: if params.hard_delete {
                "deleted"
            } else {
                "soft_deleted"
            }
            .to_owned(),
        }))
    }

    #[tool(
        name = "mem_consolidate",
        description = "Replace several memories with one, recording a judged \
                       `supersedes` relation from the new memory to each source, so the \
                       merge is traceable and reversible. Superseded sources stop \
                       appearing in search and context but stay readable by id with \
                       mem_get_observation. Answers with the replacement's id, type, \
                       title and state.",
        annotations(
            title = "Consolidate Memories",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_consolidate(
        &self,
        Parameters(params): Parameters<ConsolidateParams>,
    ) -> Result<Json<ConsolidateOutput>, CallToolResult> {
        let mut store = self.lock_store()?;
        // The project the sources are asserted to be in is also where the
        // replacement lands: a merge that filed the new memory somewhere else
        // would split the family it just joined. `write_session` resolves it
        // through the same door every other write takes.
        let expected_project = params.expected_project.clone();
        // Measured from the text the caller sent, before it is handed to the
        // store and normalized there: a cut read after the write cannot tell
        // what was dropped.
        let content_cut =
            crate::memory::normalize::cut_length(&params.content, store.max_observation_length());
        let title_cut = crate::memory::normalize::title_cut(&params.title);
        let removed =
            crate::memory::normalize::removed([params.title.as_str(), params.content.as_str()]);
        let context = self.write_session(
            &mut store,
            None,
            Some(expected_project.clone()),
            ProjectChoice::default(),
        )?;
        let outcome = store
            .consolidate_observations_from(
                ConsolidateObservations {
                    session_id: context.id,
                    kind: params.kind,
                    title: params.title,
                    content: params.content,
                    tool_name: None,
                    project: Some(context.project),
                    scope: params.scope,
                    topic_key: params.topic_key,
                    source_ids: params.source_ids,
                    expected_project: Some(expected_project),
                },
                context.directory.as_deref(),
            )
            .map_err(store_error)?;
        let stored_bytes = outcome.observation.content.len();
        let stored_title = outcome.observation.title.len();
        Ok(Json(ConsolidateOutput {
            observation: WrittenMemory::new(outcome.observation, Vec::new()),
            storage_truncation: crate::mcp::output::storage_truncation(content_cut, stored_bytes),
            title_storage_truncation: crate::mcp::output::storage_truncation(
                title_cut,
                stored_title,
            ),
            hint: crate::mcp::output::removed_hint(&removed),
        }))
    }

    #[tool(
        name = "mem_search",
        description = "Search persistent observations by full-text query and filters. \
                       When the words find little it also matches by meaning, in 13 \
                       languages, and marks those `semantic`. Answers about the current \
                       project unless you pass project or all_projects. The first 3 rows \
                       carry a body as a 400-byte preview marked `content_truncated`; the \
                       rest carry title, type and id only. Read any row in full with \
                       mem_get_observation.",
        annotations(
            title = "Search Memory",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_search(
        &self,
        Parameters(params): Parameters<SearchParams>,
    ) -> Result<Json<SearchOutput>, CallToolResult> {
        let mut store = self.lock_store()?;
        let fallback = (!params.all_projects)
            .then(|| self.read_project(&store))
            .flatten();
        let envelope = if params.all_projects {
            ProjectEnvelope {
                project_source: SOURCE_ALL_PROJECTS.to_owned(),
                ..ProjectEnvelope::default()
            }
        } else {
            read_envelope(&store, params.project.as_deref(), fallback.as_ref())?
        };
        // The name the store narrows by is the name the reply reports, read
        // from the envelope rather than resolved a second time. The two used to
        // disagree on a blank project: the envelope named the detected one and
        // the store searched the empty one.
        let project = (!envelope.project.is_empty()).then(|| envelope.project.clone());
        let cap = store.max_search_results();
        let limit = params.limit;
        let mode = params.match_mode.into();
        let semantic = crate::settings::load_beside(store.database_path()).semantic_search();
        let search_options = SearchOptions {
            kind: params.kind.clone(),
            project,
            scope: params.scope.clone(),
            limit,
            mode,
            semantic,
        };
        let (results, more, corrections) = store
            .search_with_more_and_corrections(&params.query, search_options.clone())
            .map_err(store_error)?;
        let clamped = more && results.len() >= cap;
        let page: Vec<i64> = results.iter().map(|result| result.observation.id).collect();
        // The session is where the work happens, so a search of every project
        // is still recorded under this directory's.
        let here = match fallback.as_ref() {
            Some(settled) => Some(settled.clone()),
            None => self.read_project(&store),
        };
        let session_id = reading_session(&store, here.as_ref());
        store.record_memory_uses(&session_id, &page, crate::store::MemoryUseKind::Search);
        let named: Vec<String> = results
            .iter()
            .map(|result| result.observation.sync_id.clone())
            .collect();
        let (caveats, caveats_note) = crate::mcp::output::read_caveats(&store, &named);
        let inferred =
            requested_project(params.project.as_deref()).is_none() && !params.all_projects;
        let elsewhere = match (results.is_empty() && inferred, fallback.as_ref()) {
            (true, Some(settled)) => store
                .strict_matches_unnarrowed(
                    &params.query,
                    search_options,
                    store.effective_search_limit(limit),
                )
                .ok()
                .map(|found| {
                    (
                        settled.project().to_owned(),
                        found,
                        store.effective_search_limit(limit),
                    )
                }),
            _ => None,
        };

        let end = if clamped {
            SearchEnd::Clamped
        } else if more {
            SearchEnd::More
        } else {
            SearchEnd::Complete
        };
        let mut found = SearchOutput::new(
            results,
            envelope,
            &params.query,
            end,
            &caveats,
            elsewhere,
            corrections,
        );
        let applied = store.effective_search_limit(limit);
        // A limit that is absent was never chosen by the caller, so there is
        // nothing to report; one that was chosen and changed is, whether the
        // store's maximum lowered it or the minimum of one raised it.
        found.clamped =
            crate::mcp::output::clamped_limits(&[("limit", limit.unwrap_or(applied), applied)]);
        crate::mcp::output::append_hint(&mut found.hint, caveats_note);
        Ok(Json(found))
    }

    #[tool(
        name = "mem_get_observation",
        description = "Get one complete observation by its numeric id, full body \
                       included, unlike the previews in mem_search and mem_context. A \
                       deleted memory is still returned here and says so in `state`. Set \
                       include_history for the titles and bodies earlier writes replaced, \
                       newest first.",
        annotations(
            title = "Get Observation",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_get_observation(
        &self,
        Parameters(params): Parameters<GetObservationParams>,
    ) -> Result<Json<ObservationResultOutput>, CallToolResult> {
        let mut store = self.lock_store()?;
        let observation = store.get_observation(params.id).map_err(store_error)?;
        let here = self.read_project(&store);
        let session_id = reading_session(&store, here.as_ref());
        store.record_memory_uses(
            &session_id,
            &[observation.id],
            crate::store::MemoryUseKind::Fetch,
        );
        let versions = if params.include_history {
            store
                .observation_versions(&observation.sync_id)
                .map_err(store_error)?
        } else {
            Vec::new()
        };
        let (caveats, caveats_note) =
            crate::mcp::output::read_caveats_of(&store, &observation.sync_id);
        drop(store);

        let mut hint = caveats_note;
        // Not for one that was replaced: its caveat already says what to read.
        if observation.state() == "needs_review"
            && !caveats
                .iter()
                .any(|caveat| caveat.verb == crate::memory::model::CaveatVerb::SupersededBy)
        {
            crate::mcp::output::append_hint(
                &mut hint,
                Some(crate::mcp::output::DUE_HINT.to_owned()),
            );
        }
        crate::mcp::output::append_hint(&mut hint, removed_files_note(&observation));
        let directory = observation.directory.clone();
        let mut observation = ObservationOutput::from(observation);
        observation.caveats = caveats.into_iter().map(Into::into).collect();
        Ok(Json(ObservationResultOutput {
            observation,
            directory,
            storage_truncation: None,
            title_storage_truncation: None,
            replaced_bytes: None,
            hint,
            versions: versions.into_iter().map(Into::into).collect(),
        }))
    }

    #[tool(
        name = "mem_context",
        description = "Get pinned and recent observations plus recent sessions and user \
                       prompts of a project. Answers about the current project unless you \
                       pass project or all_projects. Long bodies come back as a 400-byte \
                       preview marked `content_truncated`; read one in full with \
                       mem_get_observation.",
        annotations(
            title = "Get Memory Context",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_context(
        &self,
        Parameters(params): Parameters<ContextParams>,
    ) -> Result<Json<ContextOutput>, CallToolResult> {
        let store = self.lock_store()?;
        let fallback = (!params.all_projects)
            .then(|| self.read_project(&store))
            .flatten();
        let envelope = if params.all_projects {
            ProjectEnvelope {
                project_source: SOURCE_ALL_PROJECTS.to_owned(),
                ..ProjectEnvelope::default()
            }
        } else {
            read_envelope(&store, params.project.as_deref(), fallback.as_ref())?
        };
        let inferred =
            requested_project(params.project.as_deref()).is_none() && !params.all_projects;
        // The same name the envelope reports, for the reason search reads it
        // there: a blank project must not narrow the store to an empty one.
        let project = (!envelope.project.is_empty()).then(|| envelope.project.clone());
        // One read of the settings file for the two answers that come out of
        // it, rather than one each. Read on each call rather than captured at
        // start-up — somebody who changes the size or the language is answered
        // by the next call, not by restarting their client — but it was read
        // twice per call, once here and once for the language forty lines down,
        // with the same sentence justifying both. At 7.5 microseconds a read
        // that is nothing against the 830 this call costs; the reason to do it
        // once is that two reads of one file can disagree.
        let settings = crate::settings::load_beside(store.database_path());
        let limit = params
            .limit
            .unwrap_or_else(|| settings.context_size().memories())
            .min(crate::settings::ContextSize::Deep.memories());
        let list_ceiling = store.max_context_results();
        let session_limit = params.session_limit.min(list_ceiling);
        let prompt_limit = params.prompt_limit.min(list_ceiling);
        let (mut observations, pinned_omitted) = store
            .pinned_observations(project.as_deref(), params.scope.as_deref(), limit)
            .map_err(store_error)?;
        let pinned = observations.len();
        let mut sessions = store
            .recent_sessions(project.as_deref(), Some(session_limit))
            .map_err(store_error)?;
        let mut recent: Vec<_> = store
            .recent_memories(project.as_deref(), params.scope.as_deref(), limit)
            .map_err(store_error)?
            .into_iter()
            .filter(|observation| !observations.iter().any(|item| item.id == observation.id))
            .collect();
        let summaries = store
            .session_summaries(
                &sessions
                    .iter()
                    .map(|session| session.id.clone())
                    .collect::<Vec<_>>(),
            )
            .map_err(store_error)?;
        crate::recall::fold_session_summaries(&mut sessions, summaries);
        observations.append(&mut recent);
        observations.truncate(pinned.saturating_add(limit));
        let prompts = store
            .recent_distinct_prompts(project.as_deref(), Some(prompt_limit), None)
            .map_err(store_error)?;

        let language = settings.language_directive();
        // A caller's own ceiling only ever shrinks the answer below the size
        // setting, never raises it: the setting is the budget a person chose for
        // this store, and one call is not the place to overrule it.
        let byte_budget = match params.byte_limit {
            Some(asked) => asked.min(settings.context_size().tool_bytes()),
            None => settings.context_size().tool_bytes(),
        };
        let named: Vec<String> = observations
            .iter()
            .map(|observation| observation.sync_id.clone())
            .collect();
        let (caveats, caveats_note) = crate::mcp::output::read_caveats(&store, &named);
        // A zero limit is a request for none of a section, not a finding that
        // the project holds none. With all three at zero the store was never
        // asked, and "Nothing in proj-alpha … but 1 elsewhere" sent a caller
        // who had just switched the listing off to widen the project instead,
        // which answers a question it never asked.
        let asked_for_something = limit > 0 && session_limit > 0 && prompt_limit > 0;
        let elsewhere = match (
            asked_for_something
                && observations.is_empty()
                && sessions.is_empty()
                && prompts.is_empty()
                && inferred,
            project.as_deref(),
        ) {
            (true, Some(project)) => store
                .memories_outside(project, crate::mcp::ELSEWHERE_CAP)
                .ok()
                .filter(|held| *held > 0)
                .map(|held| (project.to_owned(), held as usize)),
            _ => None,
        };
        let mut context = ContextOutput::new(
            observations,
            pinned,
            pinned_omitted,
            sessions,
            prompts,
            crate::mcp::output::ContextEnvelope {
                project: envelope,
                memory_language: language,
                elsewhere,
            },
            &caveats,
        );
        context.clamped = crate::mcp::output::clamped_limits(&[
            ("limit", params.limit.unwrap_or(limit), limit),
            ("session_limit", params.session_limit, session_limit),
            ("prompt_limit", params.prompt_limit, prompt_limit),
            (
                "byte_limit",
                params.byte_limit.unwrap_or(byte_budget),
                byte_budget,
            ),
        ]);
        // Before `within`, so the bound is measured against the note too.
        crate::mcp::output::append_hint(&mut context.hint, caveats_note);
        // The ceiling above is the setting's own bytes or a caller's smaller
        // one. The schema publishes the deep ceiling, the largest any answer
        // reaches once the setting is deep, as the field's maximum; the setting
        // is what a call is capped by here.
        Ok(Json(context.within(byte_budget)))
    }

    #[tool(
        name = "mem_save_prompt",
        description = "Save a user prompt in an existing session. Answers with the prompt's id, session and project, and a storage cut when shortened; the text is not echoed, and a later mem_save links to it without an id.",
        annotations(
            title = "Save User Prompt",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_save_prompt(
        &self,
        Parameters(params): Parameters<SavePromptParams>,
    ) -> Result<Json<PromptResultOutput>, CallToolResult> {
        let mut store = self.lock_store()?;
        let context = self.write_session(
            &mut store,
            params.session_id,
            params.project,
            ProjectChoice {
                reason: params.project_choice_reason,
                recovery_token: params.recovery_token,
            },
        )?;
        let content_cut =
            crate::memory::normalize::cut_length(&params.content, store.max_observation_length());
        let removed = crate::memory::normalize::removed([params.content.as_str()]);
        let prompt = store
            .add_prompt(AddPrompt {
                session_id: context.id.clone(),
                content: params.content,
                project: Some(context.project.clone()),
            })
            .map_err(store_error)?;

        if let Ok(mut current) = self.prompt_context.lock() {
            *current = Some(PromptContext {
                sync_id: prompt.sync_id.clone(),
                project: context.project,
                session_id: context.id,
            });
        }

        let stored_bytes = prompt.content.len();
        Ok(Json(PromptResultOutput {
            project_context: context.envelope,
            prompt: prompt.into(),
            storage_truncation: crate::mcp::output::storage_truncation(content_cut, stored_bytes),
            hint: crate::mcp::output::removed_hint(&removed),
        }))
    }

    #[tool(
        name = "mem_session_start",
        description = "Create a memory session, or return it unchanged if its identifier already exists under that project; an id that exists under another project is refused with session_project_mismatch.",
        annotations(
            title = "Start Session",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_session_start(
        &self,
        Parameters(params): Parameters<SessionStartParams>,
    ) -> Result<Json<SessionResultOutput>, CallToolResult> {
        let requested_directory = params.directory.filter(|value| !value.trim().is_empty());
        let mut store = self.lock_store()?;
        // Published as "create a session, or return it unchanged if its
        // identifier exists", and that idempotency has to come before the drift
        // gate: a second start with the same id in a drifted directory returns
        // the session already opened rather than an ambiguity about a choice
        // already made. `create_session` is `INSERT OR IGNORE`, so this is the
        // same row the gate would otherwise have kept the caller from reaching.
        if let Ok(existing) = store.get_session(&params.id) {
            let owns = crate::memory::normalize::project(&existing.project);
            // A session owns its project for the rest of the conversation: a
            // write that names another one is refused with
            // `session_project_mismatch`, and this door answers the same case
            // the same way. Returning the row while dropping the name the
            // caller gave is the silent mismatch that refusal exists to stop;
            // idempotency is about repeating the same call, not a
            // contradictory one.
            if let Some(requested) = params.project.as_deref() {
                let requested = crate::memory::normalize::project(requested);
                if requested.is_empty() {
                    return Err(structured_error(
                        error_code::INVALID_PROJECT,
                        crate::project::EMPTY_NAME,
                    ));
                }
                if requested != owns {
                    return Err(structured_error(
                        error_code::SESSION_PROJECT_MISMATCH,
                        format!(
                            "session {:?} belongs to project {owns:?}, not {requested:?}",
                            params.id
                        ),
                    ));
                }
                // A hook may have opened this id already. Naming its project
                // here is the caller declaring it, and the flag is raised
                // without touching the row the caller is told comes back
                // unchanged.
                store
                    .declare_session(&params.id, &owns)
                    .map_err(store_error)?;
            }
            return Ok(Json(SessionResultOutput {
                session: existing.into(),
                storage_truncation: None,
            }));
        }
        let detection = requested_directory
            .as_deref()
            .map_or_else(detect_current_project, detect_project);
        let declared = params.project.is_some();
        let settled = self.resolve_session_project(
            &store,
            params.project.or_else(|| self.default_project.clone()),
            &detection,
        )?;
        let project = settled.project.clone();
        let directory = requested_directory.unwrap_or_else(|| detection.path.clone());
        // A session opened here under another project is a conversation about
        // somewhere else, and recording this directory as its own put the
        // directory under two names: every later silent write was then refused
        // as a rename nobody made. The manual-session doors have been routed
        // through this since #405; this one still stamped the directory, which
        // is the door `SERVER_INSTRUCTIONS` names first.
        let recorded = crate::project::session_directory(&project, &settled.detection, &directory);
        let remote = if settled.is_about(&detection) {
            crate::project::detected_remote(&detection).map(|remote| remote.key)
        } else {
            None
        };
        let session = match (declared, remote.as_deref()) {
            (true, Some(remote)) => {
                store.create_declared_session_with_remote(&params.id, &project, recorded, remote)
            }
            (true, None) => store.create_declared_session(&params.id, &project, recorded),
            (false, Some(remote)) => {
                store.create_session_with_remote(&params.id, &project, recorded, remote)
            }
            (false, None) => store.create_session(&params.id, &project, recorded),
        }
        .map_err(store_error)?;

        Ok(Json(SessionResultOutput {
            session: session.into(),
            storage_truncation: None,
        }))
    }

    #[tool(
        name = "mem_session_end",
        description = "End a memory session and optionally attach a summary. Answers with the session's id and end time, and a storage cut when the summary was shortened; the summary is not echoed. A session under another project is refused with project_mismatch when expected_project is given.",
        annotations(
            title = "End Session",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_session_end(
        &self,
        Parameters(params): Parameters<SessionEndParams>,
    ) -> Result<Json<SessionEndOutput>, CallToolResult> {
        let mut store = self.lock_store()?;
        // The same case `mem_pin`, `mem_update` and `mem_delete` answer, at the
        // door that closes a conversation: an id from another project is a
        // misattribution, and ending the session would take the other project's
        // conversation down with it.
        if let Some(expected) = params.expected_project.as_deref() {
            let session = store.get_session(&params.id).map_err(store_error)?;
            let expected = crate::memory::normalize::project(expected);
            let owns = crate::memory::normalize::project(&session.project);
            if expected != owns {
                return Err(structured_error(
                    error_code::PROJECT_MISMATCH,
                    format!(
                        "session {:?} belongs to project {owns:?}, not {expected:?}",
                        params.id
                    ),
                ));
            }
        }
        let summary_cut = params.summary.as_deref().and_then(|summary| {
            crate::memory::normalize::cut_length(summary, store.max_observation_length())
        });
        let removed = crate::memory::normalize::removed(params.summary.as_deref());
        let session = store
            .end_session(&params.id, params.summary.as_deref())
            .map_err(store_error)?;

        let stored_bytes = session.summary.as_deref().map_or(0, str::len);
        Ok(Json(SessionEndOutput {
            id: session.id,
            ended_at: session.ended_at.as_deref().map(crate::mcp::output::sent_at),
            storage_truncation: crate::mcp::output::storage_truncation(summary_cut, stored_bytes),
            hint: crate::mcp::output::removed_hint(&removed),
        }))
    }

    #[tool(
        name = "mem_pin",
        description = "Pin a local observation so it appears before recent observations in memory context.",
        annotations(
            title = "Pin Memory",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_pin(
        &self,
        Parameters(params): Parameters<PinParams>,
    ) -> Result<Json<PinOutput>, CallToolResult> {
        self.set_pin(params.id, Some(params.expected_project.as_str()), true)
    }

    #[tool(
        name = "mem_unpin",
        description = "Unpin a local observation so it returns to normal recency order.",
        annotations(
            title = "Unpin Memory",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_unpin(
        &self,
        Parameters(params): Parameters<PinParams>,
    ) -> Result<Json<PinOutput>, CallToolResult> {
        self.set_pin(params.id, Some(params.expected_project.as_str()), false)
    }

    #[tool(
        name = "mem_timeline",
        description = "Show chronological context around one observation. Bodies come \
                       back as a 400-byte preview marked `content_truncated`; read one in \
                       full with mem_get_observation.",
        annotations(
            title = "Memory Timeline",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_timeline(
        &self,
        Parameters(params): Parameters<TimelineParams>,
    ) -> Result<Json<TimelineOutput>, CallToolResult> {
        let store = self.lock_store()?;
        let ceiling = store.max_context_results();
        let timeline = store
            .timeline(
                params.observation_id,
                Some(params.before),
                Some(params.after),
            )
            .map_err(store_error)?;
        if let Some(project) = params.project {
            let project = normalize::project(&project);
            if timeline.focus.project.as_deref() != Some(project.as_str()) {
                return Err(structured_error(
                    error_code::PROJECT_MISMATCH,
                    format!(
                        "observation {} does not belong to project {project}",
                        params.observation_id
                    ),
                ));
            }
        }
        // The neighbours are the memories an agent reads to decide what held at
        // the time, so a superseded one has to say so on its own line: only the
        // focus did, and a neighbour that had been overturned read as current.
        let named: Vec<String> = std::iter::once(timeline.focus.sync_id.clone())
            .chain(
                timeline
                    .before
                    .iter()
                    .chain(&timeline.after)
                    .map(|entry| entry.sync_id.clone()),
            )
            .collect();
        let (caveats, caveats_note) = crate::mcp::output::read_caveats(&store, &named);
        let mut output = TimelineOutput::new(timeline, &caveats);
        output.hint = caveats_note;
        output.clamped = crate::mcp::output::clamped_limits(&[
            ("before", params.before, params.before.min(ceiling)),
            ("after", params.after, params.after.min(ceiling)),
        ]);
        Ok(Json(output))
    }

    #[tool(
        name = "mem_session_summary",
        description = "Save a structured end-of-session summary as persistent memory.",
        annotations(
            title = "Save Session Summary",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_session_summary(
        &self,
        Parameters(params): Parameters<SessionSummaryParams>,
    ) -> Result<Json<SaveOutput>, CallToolResult> {
        if params.content.trim().is_empty() {
            return Err(structured_error(
                error_code::INVALID_PARAMS,
                "a session summary needs content",
            ));
        }
        let mut store = self.lock_store()?;
        let context = self.write_session(
            &mut store,
            params.session_id,
            params.project,
            ProjectChoice {
                reason: params.project_choice_reason,
                recovery_token: params.recovery_token,
            },
        )?;
        let chosen_session = context.chosen_id();
        let headline = crate::memory::normalize::headline(
            &params.content,
            crate::store::SUMMARY_HEADLINE_CHARS,
        );
        let content_cut =
            crate::memory::normalize::cut_length(&params.content, store.max_observation_length());
        let removed = crate::memory::normalize::removed([params.content.as_str()]);
        let outcome = store
            .add_observation_from(
                AddObservation {
                    session_id: context.id,
                    kind: "session_summary".to_owned(),
                    title: headline
                        .clone()
                        .unwrap_or_else(|| format!("Session summary: {}", context.project)),
                    content: params.content,
                    tool_name: None,
                    project: Some(context.project),
                    scope: "project".to_owned(),
                    topic_key: None,
                    prompt_sync_id: None,
                },
                context.directory.as_deref(),
            )
            .map_err(store_error)?;
        let stored_bytes = outcome.observation.content.len();
        let (caveats, caveats_note) = crate::mcp::output::save_caveats(&store, &outcome);
        let mut saved = SaveOutput::new(outcome, Vec::new(), context.envelope);
        saved.caveats = caveats;
        saved.session_id = chosen_session;
        saved.storage_truncation =
            crate::mcp::output::storage_truncation(content_cut, stored_bytes);
        if headline.is_none() {
            saved.hint = Some(UNNAMED_SUMMARY_HINT.to_owned());
        }
        crate::mcp::output::append_hint(
            &mut saved.hint,
            crate::mcp::output::removed_hint(&removed),
        );
        crate::mcp::output::append_hint(&mut saved.hint, caveats_note);
        Ok(Json(saved))
    }

    #[tool(
        name = "mem_capture_passive",
        description = "Extract and save the Key Learnings items a subagent ended with, in any of the thirteen languages Leteo writes memories in. Each becomes a memory of its own, filed under the tool that produced it.",
        annotations(
            title = "Capture Learnings",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_capture_passive(
        &self,
        Parameters(params): Parameters<CapturePassiveParams>,
    ) -> Result<Json<CapturePassiveOutput>, CallToolResult> {
        if params.content.trim().is_empty() {
            return Err(structured_error(
                error_code::INVALID_PARAMS,
                "content is required for mem_capture_passive",
            ));
        }
        let mut store = self.lock_store()?;
        // Passive capture has no project to name and nobody to prompt, so a
        // drifted directory must not refuse it: the resolution files it under
        // the project that directory's history already uses, keeping the
        // project whole. A capture that names an existing session instead files
        // under that session's project. See `passive_capture_project`.
        let project = self.passive_capture_project(
            &store,
            params.session_id.as_deref(),
            &detect_current_project(),
        )?;
        let context = self.write_session(
            &mut store,
            params.session_id,
            project,
            ProjectChoice::default(),
        )?;
        let chosen_session = context.chosen_id();
        let source = if params.source.trim().is_empty() {
            default_passive_source()
        } else {
            params.source
        };
        let result = store
            .passive_capture_from(
                PassiveCapture {
                    session_id: context.id,
                    content: params.content,
                    project: context.project,
                    source,
                },
                context.directory.as_deref(),
            )
            .map_err(|failure| store_error(failure.error))?;
        let mut captured = CapturePassiveOutput::new(result, context.envelope);
        captured.session_id = chosen_session;
        Ok(Json(captured))
    }

    #[tool(
        name = "mem_merge_projects",
        description = "Merge comma-separated project name variants into one canonical project.",
        annotations(
            title = "Merge Projects",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_merge_projects(
        &self,
        Parameters(params): Parameters<MergeProjectsParams>,
    ) -> Result<Json<MergeProjectsOutput>, CallToolResult> {
        let sources = params
            .from
            .split(',')
            .map(str::trim)
            .filter(|source| !source.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if sources.is_empty() || params.to.trim().is_empty() {
            return Err(structured_error(
                error_code::INVALID_PARAMS,
                "both 'from' and 'to' are required",
            ));
        }
        let result = self
            .lock_store()?
            .merge_projects(&sources, &params.to)
            .map_err(store_error)?;
        Ok(Json(result.into()))
    }

    #[tool(
        name = "mem_current_project",
        description = "Detect the current project without failing on ambiguous or invalid project context.",
        annotations(
            title = "Detect Current Project",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_current_project(
        &self,
        _: Parameters<NoParams>,
    ) -> Result<Json<CurrentProjectOutput>, CallToolResult> {
        let mut detection = detect_current_project();
        if let Some(default_project) = &self.default_project {
            detection.project = default_project.clone();
            detection.source = crate::project::SOURCE_PROCESS_OVERRIDE.to_owned();
            detection.error_hint = None;
        } else if detection.error_hint.is_none()
            && !detection.project.is_empty()
            // The tool exists to answer "which project is this?", so it answers
            // the one a write would file under. A store that cannot be reached
            // is not an error here — the detection is still an answer — but it
            // is also not a reason to present the plain name as settled.
            && let Ok(store) = self.lock_store()
            && let Ok(settled) = store.settle_detected_project(&detection)
        {
            detection.project.clone_from(&settled.project);
            detection.source.clone_from(&settled.source);
            detection.warning = settled.warning.or(detection.warning);
        }
        Ok(Json(detection.into()))
    }

    #[tool(
        name = "mem_doctor",
        description = "Run read-only SQLite, FTS, foreign-key, and mutation-journal diagnostics.",
        annotations(
            title = "Memory Diagnostics",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_doctor(
        &self,
        Parameters(params): Parameters<DoctorParams>,
    ) -> Result<Json<DoctorOutput>, CallToolResult> {
        let requested = params.project.clone();
        let store = self.lock_store()?;
        let (report, stats) = store
            .doctor_scoped(params.check.as_deref(), requested.as_deref())
            .map_err(store_error)?;
        let project = stats.as_ref().map(|stats| stats.name.clone()).or_else(|| {
            let detected = detect_current_project();
            (!detected.project.is_empty()).then_some(detected.project)
        });
        Ok(Json(DoctorOutput::new(
            report,
            project,
            params.check,
            stats,
        )))
    }

    #[tool(
        name = "mem_stats",
        description = "Get aggregate memory store statistics. Takes no arguments and counts the whole store, and lists each project that holds a memory, most recently written first, with its live-memory, session and prompt counts and its last activity. The list is bounded by the store's list ceiling and projects_omitted says how many it left out; for one project's full detail call mem_doctor with that project.",
        annotations(
            title = "Memory Stats",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_stats(
        &self,
        _: Parameters<NoParams>,
    ) -> Result<Json<StatsOutput>, CallToolResult> {
        let store = self.lock_store()?;
        let stats = store.stats().map_err(store_error)?;
        let (projects, omitted) = store
            .project_stats_for(&stats.projects, store.max_context_results())
            .map_err(store_error)?;
        Ok(Json(StatsOutput::new(stats, projects, omitted)))
    }

    #[tool(
        name = "settings_get",
        description = "Read every Leteo setting from settings.json: interface, voice_language, language, voice, context_size and semantic_search, each with the value in force, its source (`set` or `default`) and the values it allows. `language` is free text and lists none.",
        annotations(
            title = "Read Settings",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn settings_get(
        &self,
        _: Parameters<NoParams>,
    ) -> Result<Json<SettingsOutput>, CallToolResult> {
        let store = self.lock_store()?;
        Ok(Json(SettingsOutput {
            settings: crate::settings_edit::describe(store.data_dir())
                .into_iter()
                .map(Into::into)
                .collect(),
        }))
    }

    #[tool(
        name = "settings_set",
        description = "Change one setting, checked as the Setup screen checks it, and read it back; every other byte of settings.json stays as it was. A value the setting does not take is refused and nothing changes; `null` puts it back to its default. Changing `language` is not retroactive: memories already saved keep their language, the reply counts them in `memories_in_other_language`, and the change is written only when `confirm` is true.",
        annotations(
            title = "Change a Setting",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn settings_set(
        &self,
        Parameters(params): Parameters<SettingsSetParams>,
    ) -> Result<Json<SettingsSetOutput>, CallToolResult> {
        let store = self.lock_store()?;
        let data_dir = store.data_dir();
        let requested =
            crate::settings_edit::validate(&params.key, &params.value).map_err(settings_error)?;
        let is_language = params.key == "language";
        let counted = if is_language {
            store
                .stem_language_counts()
                .ok()
                .map(|counts| crate::stemming::memories_outside(&counts, requested.as_str()))
        } else {
            None
        };
        let applied = !is_language || params.confirm;
        let view = if applied {
            crate::settings_edit::set(data_dir, &params.key, &requested).map_err(settings_error)?
        } else {
            crate::settings_edit::describe(data_dir)
                .into_iter()
                .find(|setting| setting.key == params.key)
                .ok_or_else(|| {
                    structured_error(error_code::INVALID_PARAMS, "the setting is not listed")
                })?
        };
        let note = is_language.then(|| {
            let kept = match counted {
                Some(count) => format!("{count} memories are written in another language"),
                None => "the memories written in another language could not be counted".to_owned(),
            };
            if applied {
                format!(
                    "Applied. Not retroactive: {kept} and keep the language they were written in."
                )
            } else {
                format!(
                    "Not applied: {kept} and would keep the language they were written in, because a change of language is not retroactive. Send the same call with confirm: true to write it."
                )
            }
        });
        Ok(Json(SettingsSetOutput {
            setting: view.into(),
            applied,
            requested,
            memories_in_other_language: counted,
            note,
        }))
    }

    #[tool(
        name = "mem_recent",
        description = "List memories newest first, as `leteo recent` does, across every project unless `project` is given. Optional `type`, `limit` (at most the store's list ceiling) and `cursor`: pass the reply's `next_cursor` for the next page. Bodies are a 400-byte preview; read one whole with mem_get_observation. Session summaries are left out unless type is session_summary.",
        annotations(
            title = "Recent Memories",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_recent(
        &self,
        Parameters(params): Parameters<RecentParams>,
    ) -> Result<Json<RecentOutput>, CallToolResult> {
        let offset = match params.cursor.as_deref().map(str::trim) {
            None | Some("") => 0,
            Some(cursor) => cursor.parse::<usize>().map_err(|_| {
                structured_error(
                    error_code::INVALID_PARAMS,
                    format!("cursor {cursor:?} is not one a previous reply gave"),
                )
            })?,
        };
        let store = self.lock_store()?;
        let project = requested_project(params.project.as_deref());
        if project.is_some() {
            read_envelope(&store, params.project.as_deref(), None)?;
        }
        let ceiling = store.max_context_results();
        let limit = params.limit.unwrap_or(ceiling).clamp(1, ceiling);
        let kind = nonempty(params.kind);
        let mut found = store
            .recent_observations_page(
                project.as_deref(),
                kind.as_deref(),
                Some(limit + 1),
                offset,
                false,
            )
            .map_err(store_error)?;
        let next_cursor = (found.len() > limit).then(|| (offset + limit).to_string());
        found.truncate(limit);
        Ok(Json(RecentOutput {
            memories: found
                .into_iter()
                .map(|observation| ObservationOutput::from(observation).preview())
                .collect(),
            limit,
            next_cursor,
        }))
    }

    #[tool(
        name = "mem_projects",
        description = "List every project with its live-memory, session and prompt counts, the directories it has been used from and its last activity, largest first, as `leteo projects list` does. Counts are the ones mem_stats reports.",
        annotations(
            title = "List Projects",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_projects(
        &self,
        _: Parameters<NoParams>,
    ) -> Result<Json<ProjectsOutput>, CallToolResult> {
        let store = self.lock_store()?;
        let projects = store.list_projects_with_stats().map_err(store_error)?;
        Ok(Json(ProjectsOutput {
            projects: projects.into_iter().map(Into::into).collect(),
        }))
    }

    #[tool(
        name = "mem_judge",
        description = "Record a manual verdict on a pending relation surfaced by mem_save; a manual not_conflict verdict is persisted. A verdict where one memory replaces the other also needs superseding_id, the newer memory's id, and names both integer ids in its reply. A reason or evidence cut before storing is reported as `reason_storage_truncation` or `evidence_storage_truncation`.",
        annotations(
            title = "Judge Conflict",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_judge(
        &self,
        Parameters(params): Parameters<JudgeParams>,
    ) -> Result<Json<JudgeOutput>, CallToolResult> {
        if params.judgment_id.trim().is_empty() {
            return Err(structured_error(
                error_code::INVALID_PARAMS,
                "judgment_id is required",
            ));
        }
        if params.relation.trim().is_empty() {
            return Err(structured_error(
                error_code::INVALID_PARAMS,
                "relation is required",
            ));
        }
        let mut store = self.lock_store()?;
        let max_bytes = store.max_observation_length();
        let reason_cut = params
            .reason
            .as_deref()
            .and_then(|reason| crate::memory::normalize::cut_length(reason, max_bytes));
        let evidence_cut = params
            .evidence
            .as_deref()
            .and_then(|evidence| crate::memory::normalize::cut_length(evidence, max_bytes));
        let relation = store
            .judge_relation(JudgeRelationParams {
                judgment_id: params.judgment_id,
                relation: params.relation,
                reason: nonempty(params.reason),
                evidence: nonempty(params.evidence),
                confidence: params.confidence,
                marked_by_actor: "agent".to_owned(),
                marked_by_kind: "agent".to_owned(),
                marked_by_model: None,
                session_id: nonempty(params.session_id),
                superseding_id: params.superseding_id,
            })
            .map_err(store_error)?;
        let reason_stored = relation.reason.as_deref().map_or(0, str::len);
        let evidence_stored = relation.evidence.as_deref().map_or(0, str::len);
        // A direction is only meaningful on `supersedes`, and the stored row
        // already has the superseding memory as its source: `judge_relation`
        // swapped it when the agent's `superseding_id` named the target.
        let (superseding_id, superseded_id) =
            if relation.relation == crate::memory::rules::RELATION_SUPERSEDES {
                (
                    store
                        .observation_id_for_sync_id(&relation.source_id)
                        .map_err(store_error)?,
                    store
                        .observation_id_for_sync_id(&relation.target_id)
                        .map_err(store_error)?,
                )
            } else {
                (None, None)
            };
        let mut output = JudgeOutput {
            relation: relation.relation,
            status: relation.judgment_status,
            superseding_id,
            superseded_id,
            reason_storage_truncation: None,
            evidence_storage_truncation: None,
        };
        output.reason_storage_truncation =
            crate::mcp::output::storage_truncation(reason_cut, reason_stored);
        output.evidence_storage_truncation =
            crate::mcp::output::storage_truncation(evidence_cut, evidence_stored);
        Ok(Json(output))
    }

    #[tool(
        name = "mem_compare",
        description = "Persist a semantic verdict between two observation ids. A replacement verdict makes memory_id_a take over from memory_id_b, hiding b from search and context, and the reply names both ids. Both memories must be live and distinct. A no-conflict verdict stores nothing and carries no sync_id.",
        annotations(
            title = "Compare Memories",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub(super) fn mem_compare(
        &self,
        Parameters(params): Parameters<CompareParams>,
    ) -> Result<Json<CompareOutput>, CallToolResult> {
        if params.memory_id_a <= 0 || params.memory_id_b <= 0 {
            return Err(structured_error(
                error_code::INVALID_PARAMS,
                "memory_id_a and memory_id_b must be positive observation IDs",
            ));
        }
        if params.relation.trim().is_empty() {
            return Err(structured_error(
                error_code::INVALID_PARAMS,
                "relation is required",
            ));
        }
        let mut store = self.lock_store()?;
        let observation_a = store
            .get_observation(params.memory_id_a)
            .map_err(store_error)?;
        let observation_b = store
            .get_observation(params.memory_id_b)
            .map_err(store_error)?;
        let sync_id = store
            .judge_by_semantic(JudgeBySemanticParams {
                source_id: observation_a.sync_id,
                target_id: observation_b.sync_id,
                relation: params.relation.clone(),
                confidence: params.confidence,
                reasoning: params.reasoning.filter(|value| !value.trim().is_empty()),
                model: nonempty(params.model),
            })
            .map_err(store_error)?;
        // Only `supersedes` has a direction, and this door is the one that
        // fixed it: the store keeps the pair as (a, b) for this verb, so the
        // ids the caller sent are the ids the reply names. Saying which one was
        // hidden is the whole difference between a replacement and an accident.
        let (superseding_id, superseded_id) =
            if params.relation == crate::memory::rules::RELATION_SUPERSEDES && sync_id.is_some() {
                (Some(observation_a.id), Some(observation_b.id))
            } else {
                (None, None)
            };
        Ok(Json(CompareOutput {
            sync_id,
            superseding_id,
            superseded_id,
        }))
    }
}
