//! How two memories relate — conflicts, supersessions, judgments.

use super::*;

/// Which relations a listing is about: the joins that name both ends, and the
/// three filters — `?1` project, `?2` status, `?3` since.
///
/// The count and the page it paginates have to describe the same set. They were
/// written out twice, with the same three parameters in the same order, and a
/// filter changed in one and not the other makes the total disagree with what
/// the rows can produce — a pager offering a page the list cannot fill.
const RELATION_LISTING_SOURCE: &str = "FROM memory_relations r
             LEFT JOIN observations src
               ON src.sync_id = r.source_id AND src.deleted_at IS NULL
             LEFT JOIN observations tgt
               ON tgt.sync_id = r.target_id AND tgt.deleted_at IS NULL
             WHERE (?1 = '' OR ifnull(src.project, '') = ?1 OR ifnull(tgt.project, '') = ?1)
               AND (?2 = '' OR r.judgment_status = ?2)
               AND (?3 IS NULL OR datetime(r.created_at) >= datetime(?3))";

/// The extra conditions that make a pending pair one `mem_judge` will accept.
///
/// Appended to [`RELATION_LISTING_SOURCE`], never instead of it, so the set is
/// the same set narrowed further.
///
/// Two ways a pair can be impossible to rule on, and both were measured against
/// the store rather than reasoned about, because reasoning got one of them
/// backwards. `judge_relation` runs `validate_cross_project_guard`, which
/// refuses when a memory is *absent from the table* and when the two ends carry
/// different projects. A **soft**-deleted memory keeps its row, so that pair
/// judges perfectly well — the first draft of this told the agent it could not
/// be ruled on, which is false, and parked it for good on the strength of the
/// claim.
///
/// Filtered out here rather than labelled and offered. These are ordered oldest
/// first so that nothing starves, and a pair no call can ever settle would sit
/// at the head of that queue for good, holding a slot against work that can be
/// done — the property the ordering exists for, inverted.
///
/// Both halves are a last line rather than the fix, and it is worth knowing
/// which. A hard deletion already marks its relations `orphaned`, so the two
/// `EXISTS` clauses cover a state no current path reaches — measured, and
/// `soft_and_hard_delete_are_journaled_and_orphan_relations` is the guard that
/// keeps it that way. They stay because that marking lives at four call sites,
/// and a fifth one that forgets is exactly what `orphan_relations_tx` was
/// extracted to make unlikely rather than impossible. The cross-project clause
/// is now handled at the source too — `strand_relations_tx` retires those the
/// moment a memory changes project — and it stays for the rows stranded before
/// that existed, which no migration goes back to clean.
fn relation_judgeable() -> String {
    let cross_project_scopes = normalize::sql_scope_list(normalize::CROSS_PROJECT_SCOPES);
    format!(
        "
               AND EXISTS(SELECT 1 FROM observations o WHERE o.sync_id = r.source_id)
               AND EXISTS(SELECT 1 FROM observations o WHERE o.sync_id = r.target_id)
               AND NOT EXISTS(
                     SELECT 1 FROM observations a, observations b
                      WHERE a.sync_id = r.source_id AND b.sync_id = r.target_id
                        AND ifnull(a.project, '') <> '' AND ifnull(b.project, '') <> ''
                        AND a.project <> b.project
                        AND NOT (a.scope IN ({cross_project_scopes})
                                 AND b.scope IN ({cross_project_scopes})))"
    )
}

/// An observation a judged `supersedes` relation points at is out of date and
/// does not surface in a listing.
///
/// The hiding rule, written once and read by every door that lists memories —
/// the search stages, the prompt hint, the pinned and recent context, the
/// session summaries and the two pages. One definition, because the alternative
/// is what this codebase keeps finding: a rule applied at one door and not its
/// sibling, so a memory search has just hidden is handed over by the context
/// beside it.
///
/// The `o` alias is the caller's obligation: every statement that interpolates
/// this must carry `observations o`. Built from the verb and status constants
/// rather than a second copy of the words, so a hand-written `'supersedes'`
/// here cannot come to name a verb the graph no longer stores.
///
/// A pending relation hides nothing. Only a verdict does, and reversing it —
/// `mem_judge` changing the verb, or removing the row — restores the memory.
///
/// Neither does a verdict whose source is gone. Consolidating two memories and
/// then soft-deleting the result left both originals live in the table and
/// absent from every search and listing, because the `supersedes` rows
/// survive a soft delete. The source has to be a live observation, which is
/// the same test `collect_caveats` applies; a source that does not exist at
/// all fails it too. The subquery is correlated on `r.source_id` alone, so the
/// full-text index still drives the statements this is interpolated into.
pub(super) fn not_superseded() -> String {
    format!(
        "NOT EXISTS (SELECT 1 FROM memory_relations r \
         WHERE r.judgment_status = '{JUDGMENT_STATUS_JUDGED}' \
           AND r.relation = '{RELATION_SUPERSEDES}' \
           AND r.target_id = o.sync_id \
           AND EXISTS (SELECT 1 FROM observations src \
                       WHERE src.sync_id = r.source_id AND src.deleted_at IS NULL))"
    )
}

impl Store {
    /// Whether somebody has already ruled on this pair.
    ///
    /// `find_candidates` hides settled pairs when it is going to file one, and
    /// turns that off with `skip_insert` — which is right for a preview asking
    /// what is *there*, and is why the two callers that preview have to ask
    /// this for themselves. `scan_project` does, and counts them as
    /// `already_related`; the semantic scan did not, so it paid a model call
    /// for a question the store had already answered and wrote the model's
    /// answer over the one on record.
    pub fn pair_is_judged(&self, source_id: &str, target_id: &str) -> Result<bool, StoreError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM memory_relations
                  WHERE judgment_status = 'judged'
                    AND ((source_id = ?1 AND target_id = ?2)
                      OR (source_id = ?2 AND target_id = ?1))
             )",
            params![source_id, target_id],
            |row| row.get::<_, bool>(0),
        )?)
    }

    pub fn find_candidates(
        &mut self,
        saved_id: i64,
        options: CandidateOptions,
    ) -> Result<Vec<Candidate>, StoreError> {
        let limit = options.limit.unwrap_or(3).max(1);
        // This floor gates almost nothing, and the number cannot be fixed by
        // choosing a different one. bm25 grows with how many terms the query
        // has and how rare they are, so it is not comparable between queries:
        // driving the built binary over the protocol, `Session summary: leteo`
        // scored its best candidate at -8.3 and a ten-word title scored -93.3.
        // Both clear -2.0 without effort. Replaying the query over 400 real
        // memories, 399 of them get the full three proposals past the floor.
        //
        // A gate that meant the same thing for both would have to be relative
        // to the query — the median margin `nearest_observations` uses. What is
        // missing is any way to choose the margin: the pairs an agent judged
        // were proposed by this finder while it compared the floor backwards,
        // so they are a record of the bug rather than of what is worth
        // proposing, and `topic_key` cannot stand in for a label because it is
        // very nearly unique — 2,071 distinct keys across 2,077 memories that
        // have one, and five families with more than a single member.
        //
        // Left alone deliberately. Until the fixed finder has produced verdicts
        // of its own there is nothing to measure a margin against, and a
        // constant chosen without one is a guess wearing a decimal point.
        let floor = options.bm25_floor.unwrap_or(-2.0);
        let (title, stored_project, stored_scope, source_sync_id) = self
            .connection
            .query_row(
                "SELECT title, ifnull(project, ''), scope, ifnull(sync_id, '')
                 FROM observations WHERE id = ?1",
                [saved_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
            .ok_or(StoreError::ObservationNotFound(saved_id))?;
        let project = options
            .project
            .as_deref()
            .map(normalize::project)
            .unwrap_or(stored_project);
        let scope = options
            .scope
            .as_deref()
            .map(normalize::scope)
            .map(str::to_owned)
            .unwrap_or(stored_scope);
        let cross_project = normalize::is_cross_project_scope(&scope);
        let project_filter = (!cross_project).then_some(project.as_str());
        let terms = title_terms(&title);
        let fts_query = candidate_fts_query(&terms);
        if fts_query.is_empty() {
            return Ok(Vec::new());
        }
        // Narrowed to the project inside the index as well as after the join.
        // A conflict is looked for on every single save, and it was looked for
        // against every memory of every project before the `WHERE` threw the
        // other projects away: 6.9ms a save against 1.5ms, on a copy of a real
        // store.
        //
        // Free only because the project column is weighted 0.0 below, and that
        // is not a detail. Measured over 600 real memories, narrowing while the
        // column still counted changed which candidates were proposed for 134
        // of them: matching one more term shifts a document's score by an
        // amount that depends on its length, and the floor here is absolute
        // rather than relative to the other candidates. With the weight at
        // zero, narrowed and not narrowed return the same candidates for all
        // 600. See `normalize::fts_within_project`.
        let fts_query = if cross_project {
            fts_query
        } else {
            normalize::fts_within_project(&fts_query, &project).unwrap_or(fts_query)
        };

        // A pair somebody has already been asked about is not a candidate.
        //
        // Only where this is going to file one. A preview — `scan_project`,
        // the semantic scan — is asking what is *there*, and hiding the judged
        // pairs from it would turn "five candidates, five already related" into
        // "nothing to look at", which is a different lie. What must not happen
        // is a second row for a question already asked: a memory saved again
        // comes back through the dedupe path with the same id, this runs on it
        // again, and the pair is proposed afresh. Fourteen pairs on a real
        // store already carried more than one row, one of them four.
        //
        // In the query rather than in the loop below, so a settled pair does
        // not spend one of the places the limit allows.
        //
        // Either direction, because the relation is symmetric: `A supersedes B`
        // and `B supersedes A` are answers to one question.
        //
        // Null for a preview, which is what switches the clause off — one
        // statement and one shape, with the `OR` short-circuiting before the
        // subquery is evaluated at all.
        let settled = (!options.skip_insert).then_some(source_sync_id.as_str());
        let raw = {
            // The project column is weighted out of the score, which is what
            // every other ranking in this codebase already does — search, the
            // prompt hint and the topic-key lookup all pass `0.0` for it. This
            // one call had it counting at full weight, and the search it scores
            // is already restricted to a single project: the column holds the
            // same value for every candidate, so it cannot tell them apart,
            // while still moving each one by a different amount according to
            // its length. A title that says the project's name — 328 of 600 on
            // a real store, `Session summary: leteo` and every Spanish title
            // that mentions it — matched that column on every candidate at
            // once. Which candidates are proposed changes for 84 of those 600;
            // there is no label that says whether they are better, and the only
            // one available (pairs somebody has already judged) is circular,
            // since this same finder proposed them.
            // A session summary is not a candidate for anything.
            //
            // It narrates what a session did; it does not claim anything about
            // the project. Nothing supersedes it and it conflicts with nothing,
            // so every verdict `mem_judge` offers is the wrong shape for it and
            // the agent's only honest answer is `not_conflict` — a round trip
            // and a stored row to say nothing. `nearest_observations` leaves
            // them out of the third search stage for the same reason.
            //
            // They are a quarter of this store — 901 live rows of 3,769 — and
            // they all carry a session's worth of text, so they match on
            // whatever words a title happens to share. Over the 400 most recent
            // memories, replayed through this query: 106 of the 1,197 proposals
            // were a summary, and 54 of the 399 saves that got any proposal at
            // all got one.
            let summary = crate::memory::model::SESSION_SUMMARY;
            let whole_subject = whole_subject_query(&terms);
            // One statement, asked two questions: which memories share any word
            // of the title, ranked, and which hold every subject word of it
            // somewhere in their text. The second is the whole-document
            // fallback the filter below needs, and it is asked once here rather
            // than as a correlated `MATCH` per returned row: over a store of six
            // hundred memories, one save through this binary's protocol took
            // 2.6ms before this change, 4.5ms with the correlated form, and
            // 3.0ms with the second pass.
            let candidate_sql = format!(
                "SELECT o.id, ifnull(o.sync_id, ''), o.title, o.type, o.topic_key,
                        bm25(observations_fts, 1.0, 1.0, 1.0, 1.0, 0.0, 1.0) AS score
                 FROM observations_fts fts
                 CROSS JOIN observations o ON o.id = fts.rowid
                 WHERE observations_fts MATCH ?1
                   AND o.id != ?2
                   AND o.deleted_at IS NULL
                   AND o.type <> '{summary}'
                   AND (?3 IS NULL OR ifnull(o.project, '') = ?3)
                   AND o.scope = ?4
                   AND (?6 IS NULL OR NOT EXISTS (
                         SELECT 1 FROM memory_relations r
                          WHERE (r.source_id = ?6 AND r.target_id = o.sync_id)
                             OR (r.source_id = o.sync_id AND r.target_id = ?6)
                       ))
                 ORDER BY score
                 LIMIT ?5"
            );
            let mut whole = self.connection.prepare(&candidate_sql)?;
            let whole_ids: std::collections::HashSet<i64> = whole
                .query_map(
                    params![
                        whole_subject,
                        saved_id,
                        project_filter,
                        scope,
                        RECALL_SAMPLE as i64,
                        settled
                    ],
                    |row| row.get(0),
                )?
                .collect::<Result<_, _>>()?;
            let mut statement = self.connection.prepare(&candidate_sql)?;
            let rows = statement.query_map(
                params![
                    fts_query,
                    saved_id,
                    project_filter,
                    scope,
                    // Wide enough to have a median, which is what the margin
                    // below is measured against — the same sample
                    // `nearest_observations` takes for the same reason.
                    RECALL_SAMPLE as i64,
                    settled
                ],
                |row| {
                    Ok(Candidate {
                        id: row.get(0)?,
                        sync_id: row.get(1)?,
                        title: row.get(2)?,
                        kind: row.get(3)?,
                        topic_key: row.get(4)?,
                        score: row.get(5)?,
                        judgment_id: String::new(),
                    })
                },
            )?;
            let mut scored = Vec::new();
            for row in rows {
                scored.push(row?);
            }
            // Better than the ordinary match for *this* query, not better than
            // a number. See `CANDIDATE_MARGIN`, where the measurement is.
            //
            // Only where the sample filled up, which is how this knows there
            // is an ordinary to be better than.
            //
            // Not "at least three", which is the bar `nearest_observations`
            // sets: a median needs a background, and where every match is as
            // good as every other the median sits on top of the best one and
            // the margin throws away the lot. That is the shape of a small
            // store — three revisions of one memory and nothing else — and it
            // is exactly where a proposal is worth most, so the suite caught it
            // as soon as the margin went in. A query that matched fewer
            // memories than the sample asked for has not shown this what an
            // ordinary match looks like, and there the absolute floor is the
            // whole gate, as it was everywhere before.
            if scored.len() >= RECALL_SAMPLE {
                let mut ranks: Vec<f64> = scored.iter().map(|candidate| candidate.score).collect();
                ranks.sort_by(f64::total_cmp);
                let median = ranks[ranks.len() / 2];
                scored.retain(|candidate| candidate.score <= median * CANDIDATE_MARGIN);
            }
            // A shared ordinary word is not a shared subject.
            //
            // The query above still ORs the words, because a phrase of them
            // would miss the pair this exists for: a contradiction restates the
            // subject and substitutes the claim, so "the retry budget is per
            // host" and "the retry budget is per request" do not share every
            // word and a conjunction would throw them apart. What the OR cannot
            // say is *how much* of the title was shared, and that is what tells
            // the two halves of the labelled set apart.
            //
            // Over its forty-two saves: the old query made 107 proposals, 14 of
            // them the labelled contradiction (13%), and proposed something on
            // all 28 unrelated saves. Dropping the function words alone: 85
            // proposals, 16%, 25 of the 28. This rule: 14 proposals, all 14
            // contradictions found, nothing on the unrelated half. Requiring
            // all but one of the words instead of half loses two of the
            // fourteen; a conjunction of every word loses eleven.
            //
            // A title worded differently is not out of reach: a candidate
            // holding every subject word in its text is in `whole_ids`, which
            // is what still proposes an adopted memory titled "Fixed tokenizer"
            // for a save that restates its body. See `whole_subject_query`.
            scored.retain(|candidate| {
                whole_ids.contains(&candidate.id) || title_covers(&terms, &candidate.title)
            });
            let mut candidates = Vec::new();
            for candidate in scored {
                // At least as good as the floor. bm25 in SQLite is negative and
                // more negative is better, so `-2.0` is the weakest match worth
                // anybody's attention — and comparing it the other way round
                // kept exactly the matches nobody wants: the ones that barely
                // match at all, everything genuinely close being thrown away
                // for scoring too well.
                if candidate.score <= floor {
                    candidates.push(candidate);
                    if candidates.len() == limit {
                        break;
                    }
                }
            }
            candidates
        };

        if options.skip_insert || raw.is_empty() {
            return Ok(raw);
        }

        let tx = self.write_transaction()?;
        let mut candidates = Vec::with_capacity(raw.len());
        for mut candidate in raw {
            let judgment_id = normalize::sync_id("rel");
            if tx
                .execute(
                    "INSERT INTO memory_relations
                     (sync_id, source_id, target_id, relation, judgment_status,
                      created_at, updated_at)
                     VALUES (?1, ?2, ?3, 'pending', 'pending', datetime('now'), datetime('now'))",
                    params![judgment_id, source_sync_id, candidate.sync_id],
                )
                .is_ok()
            {
                candidate.judgment_id = judgment_id;
                candidates.push(candidate);
            }
        }
        tx.commit()?;
        Ok(candidates)
    }

    pub fn save_relation(&mut self, input: SaveRelationParams) -> Result<Relation, StoreError> {
        refuse_self_pair(&input.source_id, &input.target_id)?;
        self.connection.execute(
            "INSERT INTO memory_relations
             (sync_id, source_id, target_id, relation, judgment_status, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'pending', 'pending', datetime('now'), datetime('now'))",
            params![input.sync_id, input.source_id, input.target_id],
        )?;
        self.get_relation(&input.sync_id)
    }

    pub fn get_relation(&self, sync_id: &str) -> Result<Relation, StoreError> {
        self.connection
            .query_row(
                &format!("SELECT {RELATION_COLUMNS} FROM memory_relations WHERE sync_id = ?1"),
                [sync_id],
                map_relation,
            )
            .optional()?
            .ok_or_else(|| StoreError::RelationNotFound(sync_id.to_owned()))
    }

    pub fn get_relation_by_id(&self, id: i64) -> Result<RelationListItem, StoreError> {
        self.connection
            .query_row(
                "SELECT r.id, r.sync_id, r.relation, r.judgment_status,
                        ifnull(r.source_id, ''), ifnull(src.title, ''),
                        ifnull(r.target_id, ''), ifnull(tgt.title, ''),
                        r.created_at, r.updated_at
                 FROM memory_relations r
                 LEFT JOIN observations src
                   ON src.sync_id = r.source_id AND src.deleted_at IS NULL
                 LEFT JOIN observations tgt
                   ON tgt.sync_id = r.target_id AND tgt.deleted_at IS NULL
                 WHERE r.id = ?1",
                [id],
                map_relation_list_item,
            )
            .optional()?
            .ok_or_else(|| StoreError::RelationNotFound(id.to_string()))
    }

    pub fn judge_relation(&mut self, input: JudgeRelationParams) -> Result<Relation, StoreError> {
        validate_relation_verb(&input.relation)?;
        validate_optional_confidence(input.confidence)?;
        // Free text from an agent, held to the rules the rest of the store's
        // text is: see `normalize::judgment_text`. Before the transaction, so
        // the borrow of `self` for the budget and the borrow for the write do
        // not overlap.
        let max = self.config.max_observation_length;
        let reason = normalize::judgment_text(input.reason.as_deref(), max);
        let evidence = normalize::judgment_text(input.evidence.as_deref(), max);

        let tx = self.write_transaction()?;
        let current = get_relation_tx(&tx, &input.judgment_id)?;
        let (source_project, target_project) =
            validate_cross_project_guard(&tx, &current.source_id, &current.target_id)?;
        // Only `supersedes` has a direction, and a pending row is filed from
        // whichever memory the scan met first, so the verdict cannot be left to
        // inherit it: that hid the current memory behind the one it replaced.
        // The agent says which memory supersedes; the other verbs keep the
        // order the row was filed in.
        let (source_id, target_id) = if input.relation == RELATION_SUPERSEDES {
            supersession_direction(&tx, &current, input.superseding_id)?
        } else {
            (current.source_id.clone(), current.target_id.clone())
        };
        // A row filed before this rule existed can still join a memory to
        // itself. Answering `not_conflict` on it is the way out — it hides
        // nothing — so that verdict is the one a self-pair row may take, and
        // every other one is refused as the creation doors refuse it.
        if source_id == target_id {
            if input.relation != RELATION_NOT_CONFLICT {
                refuse_self_pair(&source_id, &target_id)?;
            }
        } else if input.relation == RELATION_SUPERSEDES {
            refuse_supersedes_cycle_tx(&tx, &source_id, &target_id)?;
        }
        let marked_by_model = input
            .marked_by_model
            .filter(|value| !value.trim().is_empty());
        let session_id = input.session_id.filter(|value| !value.trim().is_empty());
        // A verdict is provenance as well as a decision, and a session id that
        // names nothing is provenance nobody can follow. The rest of the store
        // refuses an unknown session at its write doors; this one stored it.
        if let Some(session_id) = session_id.as_deref() {
            ensure_session_tx(&tx, session_id)?;
        }
        tx.execute(
            "UPDATE memory_relations
             SET relation = ?1, reason = ?2, evidence = ?3, confidence = ?4,
                 judgment_status = 'judged', marked_by_actor = ?5,
                 marked_by_kind = ?6, marked_by_model = ?7, session_id = ?8,
                 source_id = ?10, target_id = ?11,
                 updated_at = datetime('now')
             WHERE sync_id = ?9",
            params![
                input.relation,
                reason,
                evidence,
                input.confidence,
                input.marked_by_actor,
                input.marked_by_kind,
                marked_by_model,
                session_id,
                input.judgment_id,
                source_id,
                target_id
            ],
        )?;
        let relation = get_relation_tx(&tx, &current.sync_id)?;
        enqueue_relation_if_enrolled(&tx, &relation, &source_project, &target_project)?;
        tx.commit()?;
        Ok(relation)
    }

    pub fn judge_by_semantic(
        &mut self,
        input: JudgeBySemanticParams,
    ) -> Result<Option<String>, StoreError> {
        if input.source_id.trim().is_empty() {
            return Err(invalid_parameter("source_id is required"));
        }
        if input.target_id.trim().is_empty() {
            return Err(invalid_parameter("target_id is required"));
        }
        validate_relation_verb(&input.relation)?;
        validate_optional_confidence(input.confidence)?;
        // Both rules are checked before the `not_conflict` answer, because a
        // no-op is still an answer about a pair: the same id twice and a
        // memory somebody deleted are refused here just as they are when a
        // relation is written. `mem_compare` is the only door that reaches
        // this one, and it reads the two ids before asking the store.
        refuse_self_pair(&input.source_id, &input.target_id)?;
        refuse_deleted_ends(&self.connection, &input.source_id, &input.target_id)?;
        if input.relation == RELATION_NOT_CONFLICT {
            // Nothing is stored, so there is nothing to name.
            return Ok(None);
        }

        // The same door `judge_relation` goes through, and it went through it
        // alone. `<private>` is stripped from a memory's title and body, from a
        // prompt, from a session summary, from a passive capture, and from the
        // reason and evidence of a *manual* verdict — and a semantic one wrote
        // its `reasoning` into the same column with the markers intact. Driven
        // with a secret in every write door at once, this was the one row that
        // came back holding it.
        //
        // Bounded here too, for the reason the manual one is: this is text a
        // caller wrote and the column is read back into replies.
        let reasoning = normalize::judgment_text(
            input.reasoning.as_deref(),
            self.config.max_observation_length,
        );

        let tx = self.write_transaction()?;
        let relation = judge_relation_tx(
            &tx,
            &input.source_id,
            &input.target_id,
            &input.relation,
            input.confidence,
            reasoning,
            input.model.filter(|value| !value.trim().is_empty()),
        )?;
        let sync_id = relation.sync_id.clone();
        tx.commit()?;
        Ok(Some(sync_id))
    }

    pub fn list_relations(
        &self,
        options: ListRelationsOptions,
    ) -> Result<Vec<RelationListItem>, StoreError> {
        let project = options
            .project
            .as_deref()
            .map(normalize::project)
            .unwrap_or_default();
        let status = options.status.unwrap_or_default();
        let limit = options.limit.unwrap_or(usize::MAX).min(i64::MAX as usize) as i64;
        let offset = options.offset.min(i64::MAX as usize) as i64;
        let mut statement = self.connection.prepare(&format!(
            "SELECT r.id, r.sync_id, r.relation, r.judgment_status,
                    ifnull(r.source_id, ''), ifnull(src.title, ''),
                    ifnull(r.target_id, ''), ifnull(tgt.title, ''),
                    r.created_at, r.updated_at
             {RELATION_LISTING_SOURCE}
             ORDER BY datetime(r.created_at) DESC, r.id DESC
             LIMIT ?4 OFFSET ?5"
        ))?;
        let rows = statement.query_map(
            params![project, status, options.since, limit, offset],
            map_relation_list_item,
        )?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// The pairs that have been waiting longest and that `mem_judge` will
    /// accept, with enough of both memories to rule on them.
    ///
    /// Oldest first, and the ordering is the point rather than a preference. A
    /// session opening hands over a few of these; newest-first would offer the
    /// same recent pairs every time while the ones already forgotten stayed
    /// forgotten, which is how the oldest on a real store reached eight weeks.
    /// Ordered this way, a pair not ruled on today is nearer the front tomorrow,
    /// so no pair can starve — which only holds because `relation_judgeable`
    /// keeps out the ones that could never be settled. One of those at the head
    /// of a queue ordered by age stays there.
    ///
    /// Shares [`RELATION_LISTING_SOURCE`] with `count_relations` for the reason
    /// that constant exists, and is narrowed past it, so the two no longer
    /// describe the same set. [`Store::count_pending_judgeable`] is the count
    /// that matches this list; the difference between them is what the opening
    /// block reports as pairs nothing can do anything about.
    pub fn pending_pairs(
        &self,
        project: &str,
        limit: usize,
    ) -> Result<Vec<PendingPair>, StoreError> {
        let project = normalize::project(project);
        let limit = limit.min(i64::MAX as usize) as i64;
        let judgeable = relation_judgeable();
        let mut statement = self.connection.prepare(&format!(
            "SELECT r.sync_id, r.created_at,
                    src.id, src.type, src.title, src.topic_key,
                    tgt.id, tgt.type, tgt.title, tgt.topic_key
             {RELATION_LISTING_SOURCE}{judgeable}
             ORDER BY datetime(r.created_at) ASC, r.id ASC
             LIMIT ?4"
        ))?;
        let rows = statement.query_map(
            params![project, JUDGMENT_STATUS_PENDING, None::<String>, limit],
            |row| {
                Ok(PendingPair {
                    judgment_id: row.get(0)?,
                    created_at: row.get(1)?,
                    source: pending_side(row, 2)?,
                    target: pending_side(row, 6)?,
                })
            },
        )?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// How many pending pairs of this project could actually be ruled on.
    ///
    /// The same narrowing [`Store::pending_pairs`] lists, counted, so the two
    /// cannot come to mean different things. Subtracted from the plain pending
    /// count it gives the pairs no `mem_judge` call will ever settle: a memory
    /// deleted outright, or two memories that ended up in different projects.
    /// Those are worth a sentence and are not worth a slot.
    pub fn count_pending_judgeable(&self, project: &str) -> Result<i64, StoreError> {
        let project = normalize::project(project);
        let judgeable = relation_judgeable();
        Ok(self.connection.query_row(
            &format!("SELECT COUNT(*) {RELATION_LISTING_SOURCE}{judgeable}"),
            params![project, JUDGMENT_STATUS_PENDING, None::<String>],
            |row| row.get(0),
        )?)
    }

    /// What the graph says about memories that are about to be handed over.
    ///
    /// Leteo builds this graph at real cost — a lexical scan proposes pairs and
    /// a language model judges them — and until now nothing read it back on the
    /// way out. A memory that a later one has overturned looked exactly like a
    /// memory that still stands.
    ///
    /// Only judged verdicts count. A pending pair is a guess nobody has
    /// confirmed, and warning on a guess is how a hint turns into noise.
    pub fn caveats_for(
        &self,
        sync_ids: &[String],
    ) -> Result<BTreeMap<String, Vec<Caveat>>, StoreError> {
        let mut result: BTreeMap<String, Vec<Caveat>> = BTreeMap::new();
        for chunk in sync_ids.chunks(CAVEAT_LOOKUP_CHUNK) {
            self.collect_caveats(chunk, &mut result)?;
        }
        Ok(result)
    }

    fn collect_caveats(
        &self,
        sync_ids: &[String],
        result: &mut BTreeMap<String, Vec<Caveat>>,
    ) -> Result<(), StoreError> {
        let named: BTreeSet<&String> = sync_ids.iter().collect();
        if named.is_empty() {
            return Ok(());
        }
        let placeholders = std::iter::repeat_n("?", sync_ids.len())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT r.relation, r.source_id, r.target_id,
                    src.id AS source_row, src.title AS source_title,
                    tgt.id AS target_row, tgt.title AS target_title
             FROM memory_relations r
             JOIN observations src
               ON src.sync_id = r.source_id AND src.deleted_at IS NULL
             JOIN observations tgt
               ON tgt.sync_id = r.target_id AND tgt.deleted_at IS NULL
             WHERE r.judgment_status = '{JUDGMENT_STATUS_JUDGED}'
               AND r.relation IN ('{RELATION_SUPERSEDES}', '{RELATION_CONFLICTS_WITH}')
               AND (r.source_id IN ({placeholders}) OR r.target_id IN ({placeholders}))
             ORDER BY r.id"
        );
        let values = sync_ids.iter().chain(sync_ids.iter());
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
            Ok((
                row.get::<_, String>("relation")?,
                row.get::<_, String>("source_id")?,
                row.get::<_, String>("target_id")?,
                row.get::<_, i64>("source_row")?,
                row.get::<_, String>("source_title")?,
                row.get::<_, i64>("target_row")?,
                row.get::<_, String>("target_title")?,
            ))
        })?;
        for row in rows {
            let (
                relation,
                source_id,
                target_id,
                source_row,
                source_title,
                target_row,
                target_title,
            ) = row?;
            // The same pair can carry more than one judged relation — a real
            // store has two saying the same thing about one memory, from two
            // scans that both found it. Saying it twice reads as two separate
            // problems.
            let mut note = |sync_id: String, caveat: Caveat| {
                let existing: &mut Vec<Caveat> = result.entry(sync_id).or_default();
                if !existing
                    .iter()
                    .any(|seen| seen.verb == caveat.verb && seen.other_id == caveat.other_id)
                {
                    existing.push(caveat);
                }
            };
            // A relation reads in one direction. "A supersedes B" leaves B
            // stale and A perfectly fine, so only the target is warned; a
            // conflict has no direction and both ends are contested.
            if relation == RELATION_SUPERSEDES {
                if named.contains(&target_id) {
                    note(
                        target_id,
                        Caveat {
                            verb: CaveatVerb::SupersededBy,
                            other_id: source_row,
                            other_title: source_title,
                        },
                    );
                }
                continue;
            }
            if named.contains(&source_id) {
                note(
                    source_id,
                    Caveat {
                        verb: CaveatVerb::ConflictsWith,
                        other_id: target_row,
                        other_title: target_title.clone(),
                    },
                );
            }
            if named.contains(&target_id) {
                note(
                    target_id,
                    Caveat {
                        verb: CaveatVerb::ConflictsWith,
                        other_id: source_row,
                        other_title: source_title,
                    },
                );
            }
        }
        Ok(())
    }

    pub fn count_relations(&self, options: ListRelationsOptions) -> Result<i64, StoreError> {
        let project = options
            .project
            .as_deref()
            .map(normalize::project)
            .unwrap_or_default();
        let status = options.status.unwrap_or_default();
        Ok(self.connection.query_row(
            &format!("SELECT COUNT(*) {RELATION_LISTING_SOURCE}"),
            params![project, status, options.since],
            |row| row.get(0),
        )?)
    }

    pub fn relation_stats(&self, project: Option<&str>) -> Result<RelationStats, StoreError> {
        let project = project.map(normalize::project).unwrap_or_default();
        let mut stats = RelationStats {
            project: project.clone(),
            ..RelationStats::default()
        };
        let mut statement = self.connection.prepare(
            "SELECT r.relation, r.judgment_status, COUNT(*)
             FROM memory_relations r
             LEFT JOIN observations src
               ON src.sync_id = r.source_id AND src.deleted_at IS NULL
             LEFT JOIN observations tgt
               ON tgt.sync_id = r.target_id AND tgt.deleted_at IS NULL
             WHERE ?1 = '' OR ifnull(src.project, '') = ?1 OR ifnull(tgt.project, '') = ?1
             GROUP BY r.relation, r.judgment_status",
        )?;
        let rows = statement.query_map([&project], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (relation, status, count) = row?;
            *stats.by_relation.entry(relation).or_default() += count;
            *stats.by_judgment_status.entry(status).or_default() += count;
        }
        stats.deferred = self.connection.query_row(
            "SELECT COUNT(*) FROM sync_deferred_mutations WHERE apply_status = 'deferred'",
            [],
            |row| row.get(0),
        )?;
        stats.dead = self.connection.query_row(
            "SELECT COUNT(*) FROM sync_deferred_mutations WHERE apply_status = 'dead'",
            [],
            |row| row.get(0),
        )?;
        Ok(stats)
    }
}

/// Refuses a relation whose two ends are one memory.
///
/// A self-pair stores happily and then hides the memory it joins: a judged
/// `supersedes` hides its target, and here the target is the source. Nothing
/// downstream can tell that from a memory somebody chose to retire, so the
/// refusal lives at the store's doors rather than in the first tool that could
/// reach them.
pub(super) fn refuse_self_pair(source_id: &str, target_id: &str) -> Result<(), StoreError> {
    if source_id != target_id {
        return Ok(());
    }
    Err(invalid_parameter(
        "a relation needs two different memories, and both ends are the same one; \
         answer not_conflict on the pair instead",
    ))
}

/// Refuses a relation with an end this store has deleted.
///
/// `mem_compare` reads two ids and writes the verdict in the same call, so
/// without this it could file one against a memory somebody had deleted — the
/// same thing `mem_update`, `mem_pin`, `mem_review` and the rest answer
/// `observation_deleted` for. The caveat would then outlive the text it was
/// about, and `mem_context` would show it beside a memory that no longer
/// exists.
///
/// Settlement is deliberately not held to it: `judge_relation` must still be
/// able to answer a pair that was filed before one end was deleted, or that
/// pair stays pending for ever at the head of an oldest-first queue.
pub(super) fn refuse_deleted_ends(
    connection: &Connection,
    source_id: &str,
    target_id: &str,
) -> Result<(), StoreError> {
    for sync_id in [source_id, target_id] {
        let row = connection
            .query_row(
                "SELECT id, deleted_at FROM observations
                 WHERE sync_id = ?1 ORDER BY id DESC LIMIT 1",
                [sync_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        if let Some((id, Some(deleted_at))) = row {
            return Err(StoreError::ObservationDeleted { id, deleted_at });
        }
    }
    Ok(())
}

/// Refuses a `supersedes` verdict that would close a cycle.
///
/// `not_superseded` hides every target of a judged `supersedes`, so A→B→C→A
/// hides all three and no listing shows any of them. The walk follows judged
/// edges from the new target towards the new source; a pending row hides
/// nothing and is refused when somebody tries to judge it into the cycle. The
/// path is carried so the refusal can name the memories already on it: "a
/// cycle" told to an agent that cannot see the other edges leaves it guessing
/// which pair to answer, and guessing wrong hides a fourth memory.
///
/// The walk keeps its route in a JSON array rather than in a joined string,
/// and asks whether a memory is on it with `json_each`.
///
/// A `sync_id` arrives from a peer and may be any text, so `obs-1` occurs
/// inside `xobs-1`: a substring test over a joined path would take a memory
/// for one the walk had already met, prune a legal edge, and let the verdict
/// close the cycle anyway. `json_each` compares whole values. The array is
/// also what keeps the walk finite on a store that already holds a cycle —
/// `UNION` would deduplicate on the route column too, and two routes to one
/// memory are two different routes.
pub(super) fn refuse_supersedes_cycle_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    target_id: &str,
) -> Result<(), StoreError> {
    let path: Option<String> = tx
        .query_row(
            "WITH RECURSIVE chain(sync_id, path) AS (
                 SELECT target_id, json_array(source_id, target_id)
                   FROM memory_relations
                  WHERE source_id = ?1 AND relation = ?3 AND judgment_status = 'judged'
                 UNION ALL
                 SELECT r.target_id, json_insert(c.path, '$[#]', r.target_id)
                   FROM chain c
                   JOIN memory_relations r ON r.source_id = c.sync_id
                  WHERE r.relation = ?3 AND r.judgment_status = 'judged'
                    AND NOT EXISTS (
                          SELECT 1 FROM json_each(c.path) WHERE json_each.value = r.target_id)
             )
             SELECT path FROM chain WHERE sync_id = ?2
              ORDER BY json_array_length(path), path
              LIMIT 1",
            params![target_id, source_id, RELATION_SUPERSEDES],
            |row| row.get(0),
        )
        .optional()?;
    let Some(path) = path else {
        return Ok(());
    };
    let route: Vec<String> = serde_json::from_str(&path)?;
    // The walk runs on `sync_id`, which is what a relation stores; the agent
    // that will answer `not_conflict` holds `id`, which is what a tool takes.
    let mut named = Vec::new();
    for sync_id in &route {
        let id: Option<i64> = tx
            .query_row(
                "SELECT id FROM observations WHERE sync_id = ?1",
                [sync_id],
                |row| row.get(0),
            )
            .optional()?;
        named.push(match id {
            Some(id) => id.to_string(),
            None => sync_id.clone(),
        });
    }
    let closed = format!(
        "{} -> {}",
        named.join(" -> "),
        named.first().cloned().unwrap_or_default()
    );
    Err(invalid_parameter(format!(
        "this supersedes verdict would close a cycle: the judged verdicts already reach \
         {closed}, so every memory on it would supersede itself, and a memory that supersedes \
         itself is hidden from search and from the context; answer not_conflict on one pair of \
         the cycle instead"
    )))
}

/// The source and target a `supersedes` verdict is stored under, from the id
/// of the memory the agent says supersedes.
///
/// A missing or foreign id is refused with the two ids that are acceptable, so
/// the agent's next call is the corrected one rather than a second guess. A
/// pair whose memory is gone from the store cannot be oriented and says so.
fn supersession_direction(
    tx: &Transaction<'_>,
    current: &Relation,
    superseding_id: Option<i64>,
) -> Result<(String, String), StoreError> {
    let id_of = |sync_id: &str| -> Result<Option<i64>, StoreError> {
        Ok(tx
            .query_row(
                "SELECT id FROM observations WHERE sync_id = ?1",
                [sync_id],
                |row| row.get::<_, i64>(0),
            )
            .optional()?)
    };
    let (Some(source), Some(target)) = (id_of(&current.source_id)?, id_of(&current.target_id)?)
    else {
        return Err(invalid_parameter(
            "a supersedes verdict needs both memories of the pair to exist, and one of them is gone; \
             judge this pair not_conflict instead",
        ));
    };
    match superseding_id {
        Some(id) if id == source => Ok((current.source_id.clone(), current.target_id.clone())),
        Some(id) if id == target => Ok((current.target_id.clone(), current.source_id.clone())),
        Some(id) => Err(invalid_parameter(format!(
            "superseding_id {id} is neither memory of this pair; send superseding_id={source} \
             or superseding_id={target}, the id of the memory that supersedes the other"
        ))),
        None => Err(invalid_parameter(format!(
            "a supersedes verdict must say which memory supersedes: send superseding_id={source} \
             if memory {source} supersedes memory {target}, or superseding_id={target} if memory \
             {target} supersedes memory {source}"
        ))),
    }
}

/// Records a judged relation between two memories, inside a caller's
/// transaction.
///
/// Extracted from `judge_by_semantic` so that `mem_consolidate` writes its
/// `supersedes` rows through the same path every other judged relation takes:
/// the cross-project guard, the upsert of an existing pair, the
/// `marked_by_actor` provenance, and the replication journal all in one place.
/// A second hand-written INSERT here is how one relation write path comes to
/// carry a rule the others do not.
pub(super) fn judge_relation_tx(
    tx: &Transaction<'_>,
    source_id: &str,
    target_id: &str,
    relation: &str,
    confidence: Option<f64>,
    reasoning: Option<String>,
    model: Option<String>,
) -> Result<Relation, StoreError> {
    refuse_self_pair(source_id, target_id)?;
    refuse_deleted_ends(tx, source_id, target_id)?;
    let (source_project, target_project) = validate_cross_project_guard(tx, source_id, target_id)?;
    if relation == RELATION_SUPERSEDES {
        refuse_supersedes_cycle_tx(tx, source_id, target_id)?;
    }
    let existing = tx
        .query_row(
            "SELECT sync_id FROM memory_relations
             WHERE (source_id = ?1 AND target_id = ?2)
                OR (source_id = ?2 AND target_id = ?1)
             ORDER BY id LIMIT 1",
            params![source_id, target_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let sync_id = existing.unwrap_or_else(|| normalize::sync_id("rel"));
    if get_relation_tx_optional(tx, &sync_id)?.is_some() {
        // The pair is found in either direction, because a pending row is filed
        // from whichever memory a scan met first. Only `supersedes` has a
        // direction: it hides its target, so a row left as it was filed turned
        // "the new memory overtakes the old" into the opposite and hid the
        // current memory. The other verbs keep the order they were filed in.
        let (stored_source, stored_target) = if relation == RELATION_SUPERSEDES {
            (source_id, target_id)
        } else {
            ("", "")
        };
        tx.execute(
            "UPDATE memory_relations
             SET relation = ?1, judgment_status = 'judged', confidence = ?2,
                 reason = ?3, marked_by_actor = 'leteo', marked_by_kind = 'system',
                 marked_by_model = ?4, updated_at = datetime('now'),
                 source_id = iif(?6 <> '', ?6, source_id),
                 target_id = iif(?7 <> '', ?7, target_id)
             WHERE sync_id = ?5",
            params![
                relation,
                confidence,
                reasoning,
                model,
                sync_id,
                stored_source,
                stored_target
            ],
        )?;
    } else {
        tx.execute(
            "INSERT INTO memory_relations
             (sync_id, source_id, target_id, relation, judgment_status, confidence,
              reason, marked_by_actor, marked_by_kind, marked_by_model,
              created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 'judged', ?5, ?6, 'leteo', 'system', ?7,
                     datetime('now'), datetime('now'))",
            params![
                sync_id, source_id, target_id, relation, confidence, reasoning, model
            ],
        )?;
    }
    let recorded = get_relation_tx(tx, &sync_id)?;
    enqueue_relation_if_enrolled(tx, &recorded, &source_project, &target_project)?;
    Ok(recorded)
}
