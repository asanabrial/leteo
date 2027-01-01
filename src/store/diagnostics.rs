//! Counting, checking and moving the store as a whole.

use sha2::{Digest, Sha256};

use super::*;

/// How many rows one import transaction writes before it commits.
///
/// The bound is a wait, not a work unit: another writer waits at most one
/// batch. Measured on a throwaway store taking a 20,000-memory, 86 MB export,
/// a release build held the write lock for 917 ms at the longest batch, against
/// 5.1 seconds for the same import in one transaction.
pub(crate) const IMPORT_BATCH_ROWS: usize = 500;

/// How long an import leaves the write lock free between batches.
///
/// See the sleep in `import_batch` for the measurement; the number is SQLite's
/// largest busy-handler step and the reason a shorter gap does not work.
const IMPORT_YIELD: std::time::Duration = std::time::Duration::from_millis(100);

/// The counts and pragmas every diagnostic pass starts with.
///
/// Gathered in one place because they are the first statements that touch the
/// tables: on a store whose pages are malformed the first of them fails, and
/// the answer is a report rather than an error. `doctor_run` used `?` on each
/// and lost the whole report to that first failure (#513).
struct DoctorPreamble {
    observations: i64,
    prompts: i64,
    observation_fts_count: Result<i64, rusqlite::Error>,
    prompt_fts_count: Result<i64, rusqlite::Error>,
    pending_mutations: i64,
    journal_mode: String,
    busy_timeout_ms: i64,
}

impl Store {
    pub fn export(&self) -> Result<ExportData, StoreError> {
        self.export_with_project(None)
    }

    /// The whole store, or one project of it.
    ///
    /// "One project or all of them" is a single decision, and it was written
    /// out three times — here, in the `export` command, and in the sync
    /// exporter. The only difference between the branches is that naming a
    /// project validates the name, so a caller that forgot the match would
    /// silently export everything.
    pub fn export_scoped(&self, project: Option<&str>) -> Result<ExportData, StoreError> {
        match project {
            Some(project) => self.export_project(project),
            None => self.export(),
        }
    }

    pub fn export_json(&self, project: Option<&str>) -> Result<String, StoreError> {
        Ok(serde_json::to_string_pretty(&self.export_scoped(project)?)?)
    }

    pub fn import_json(&mut self, json: &str) -> Result<ImportResult, StoreError> {
        self.import_json_with(json, false)
    }

    /// A JSON import that reports what it would write without keeping it.
    ///
    /// The rows are written and counted in one transaction, then rolled back,
    /// so the counts are what the store would hold and nothing survives: not
    /// the rows, not the index entries their triggers wrote.
    pub fn import_json_with(
        &mut self,
        json: &str,
        dry_run: bool,
    ) -> Result<ImportResult, StoreError> {
        let data: ExportData = serde_json::from_str(json)?;
        self.import_with(&data, dry_run)
    }

    pub fn import(&mut self, data: &ExportData) -> Result<ImportResult, StoreError> {
        self.import_with(data, false)
    }

    fn import_with(
        &mut self,
        data: &ExportData,
        dry_run: bool,
    ) -> Result<ImportResult, StoreError> {
        if !data.version.is_empty() && !READABLE_EXPORT_VERSIONS.contains(&data.version.as_str()) {
            return Err(invalid_parameter(format!(
                "unsupported export format {}; this build reads {}",
                data.version,
                READABLE_EXPORT_VERSIONS.join(" or ")
            )));
        }
        // Every session id is read before the first row lands, not when its
        // batch comes up. While the import was one transaction a refused id
        // took the whole import with it; with batches it would take only the
        // batches after it, so a file with one bad id would leave a store that
        // nobody asked for.
        for session in &data.sessions {
            if let Some(refusal) = normalize::session_id_refusal(&session.id) {
                return Err(invalid_parameter(refusal));
            }
        }
        let max_length = self.config.max_observation_length;
        let mut result = ImportResult::default();

        // A preview writes nothing, so it keeps the one transaction it always
        // had: rolling its batches back one at a time would have an observation
        // reference a session the previous batch had already rolled back, and a
        // preview has no writer waiting behind it to justify the work.
        if dry_run {
            self.import_batch(true, |tx| {
                import_sessions(tx, &data.sessions, max_length, &mut result)?;
                import_observations(tx, &data.observations, 0, max_length, &mut result)?;
                import_observation_versions(
                    tx,
                    &data.observation_versions,
                    max_length,
                    &mut result,
                )?;
                import_prompts(tx, &data.prompts, 0, max_length, &mut result)?;
                import_prompt_tombstones(tx, &data.prompt_tombstones, &mut result)?;
                import_observation_tombstones(tx, &data.observation_tombstones, &mut result)?;
                import_relations(tx, &data.relations, max_length, &mut result)
            })?;
            return Ok(result);
        }

        for batch in data.sessions.chunks(IMPORT_BATCH_ROWS) {
            self.import_batch(false, |tx| {
                import_sessions(tx, batch, max_length, &mut result)
            })?;
            yield_after_batch(batch.len());
        }

        for (batch_index, batch) in data.observations.chunks(IMPORT_BATCH_ROWS).enumerate() {
            self.import_batch(false, |tx| {
                import_observations(
                    tx,
                    batch,
                    batch_index * IMPORT_BATCH_ROWS,
                    max_length,
                    &mut result,
                )
            })?;
            yield_after_batch(batch.len());
        }

        // The version history of the memories just restored. Applied through the
        // same helper the live and replicated paths use, so the retention bound
        // and the idempotent identity stay one implementation rather than a
        // third copy that can drift.
        for batch in data.observation_versions.chunks(IMPORT_BATCH_ROWS) {
            self.import_batch(false, |tx| {
                import_observation_versions(tx, batch, max_length, &mut result)
            })?;
            yield_after_batch(batch.len());
        }

        for (batch_index, batch) in data.prompts.chunks(IMPORT_BATCH_ROWS).enumerate() {
            self.import_batch(false, |tx| {
                import_prompts(
                    tx,
                    batch,
                    batch_index * IMPORT_BATCH_ROWS,
                    max_length,
                    &mut result,
                )
            })?;
            yield_after_batch(batch.len());
        }

        // Engram 0.2.0's prompt tombstones, which Leteo has a home for:
        // `prompt_deletions` is the table `mem_delete` writes and the prompt
        // insert above already consults, so a prompt the source had deleted
        // comes back deleted rather than resurrected. `source_inbox_id`, which
        // 0.2.0 also carries here, has no column in this model and is dropped
        // with the rest of the fields Leteo does not hold.
        for batch in data.prompt_tombstones.chunks(IMPORT_BATCH_ROWS) {
            self.import_batch(false, |tx| import_prompt_tombstones(tx, batch, &mut result))?;
            yield_after_batch(batch.len());
        }

        // A memory a hard delete removed. Written before the relations and
        // after the observations, in the same place as the prompt tombstones;
        // what it changes is the next import, which reads the table the same
        // way the prompt path does (#514).
        for batch in data.observation_tombstones.chunks(IMPORT_BATCH_ROWS) {
            self.import_batch(false, |tx| {
                import_observation_tombstones(tx, batch, &mut result)
            })?;
            yield_after_batch(batch.len());
        }

        // Relations last: both ends have to exist before a claim about them can
        // be stored, and the observations were only inserted a moment ago. Every
        // observation batch has committed by now, so a relation can reach any of
        // them whatever chunk it arrived in.
        for batch in data.relations.chunks(IMPORT_BATCH_ROWS) {
            self.import_batch(false, |tx| {
                import_relations(tx, batch, max_length, &mut result)
            })?;
            yield_after_batch(batch.len());
        }
        // A memory is given a vector where it is written, and an import is a
        // write like any other: the rows it restored get vectors now, up to the
        // bound, and the rest are left for the background backfill. Bounded,
        // because an import can be the whole store and its reply must not wait
        // on making vectors for all of it.
        if let Err(error) = self.backfill_vectors(super::semantic_stage::BACKFILL_BUDGET) {
            tracing::warn!(
                %error,
                "the semantic stage could not keep vectors for what was imported"
            );
        }
        Ok(result)
    }

    /// One transaction's worth of an import.
    ///
    /// The commit is what another writer waits for, so this is the unit the
    /// batches exist for. The rows go in with the schema as it stands, triggers
    /// and all, so the index is right at every commit boundary. That costs the
    /// import time — the same 20,000-memory export imports in 17.9 seconds this
    /// way against 5.8 in one transaction, because indexing happens per row
    /// instead of once in a bulk rebuild — and it buys the wait: 917 ms at the
    /// longest batch instead of the whole run.
    pub(super) fn import_batch(
        &mut self,
        dry_run: bool,
        write: impl FnOnce(&Transaction<'_>) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let tx = self.write_transaction()?;
        write(&tx)?;
        if dry_run {
            tx.rollback()?;
        } else {
            tx.commit()?;
        }
        Ok(())
    }

    pub fn doctor(&self) -> Result<DoctorReport, StoreError> {
        self.doctor_run(None, None)
    }

    /// A diagnostic report, optionally narrowed to one check and one project.
    ///
    /// Both narrowings are shared by the CLI and the `mem_doctor` tool so the
    /// same request gives the same answer whichever way it is asked. An unknown
    /// code or project is refused rather than quietly matching nothing, because
    /// a diagnostic that silently reports "all clear" for a typo is worse than
    /// no diagnostic.
    ///
    /// Naming a check runs **only** that check. That is the whole of `--check`:
    /// asking about `busy_timeout` should not pay for `PRAGMA integrity_check`,
    /// which on a 96 MB store is several seconds the one answer does not need.
    /// What a check that did not run would have measured is left absent rather
    /// than zeroed, so no report reads as "the index holds nothing" when the
    /// index was never looked at.
    pub fn doctor_scoped(
        &self,
        check: Option<&str>,
        project: Option<&str>,
    ) -> Result<(DoctorReport, Option<ProjectStats>), StoreError> {
        self.doctor_scoped_citing(check, project, None)
    }

    /// [`Store::doctor_scoped`], with the means to run the opt-in checks.
    ///
    /// `citations` is the directory and project the check that reads the
    /// repository is to look at. With it, an unfiltered report carries that check
    /// as well; without it the check is not part of the report, and naming it
    /// with `check` is an error — it has nowhere to look, and an empty report
    /// would read as every citation resolving.
    pub fn doctor_scoped_citing(
        &self,
        check: Option<&str>,
        project: Option<&str>,
        citations: Option<&crate::citations::Scope>,
    ) -> Result<(DoctorReport, Option<ProjectStats>), StoreError> {
        let report = match check.map(str::trim).filter(|code| !code.is_empty()) {
            Some(code) => {
                if !DoctorCheck::CODES.contains(&code) {
                    return Err(invalid_parameter(format!(
                        "unknown check {code:?}; valid codes are {}",
                        DoctorCheck::CODES.join(", ")
                    )));
                }
                if DoctorCheck::OPT_IN.contains(&code) && citations.is_none() {
                    return Err(invalid_parameter(format!(
                        "check {code:?} reads the repository of the directory it is run from and runs git, so only `leteo doctor --check {code}` can ask for it; it is not part of an unfiltered report"
                    )));
                }
                self.doctor_run(Some(code), citations)?
            }
            None => self.doctor_run(None, citations)?,
        };
        let stats = match project.map(normalize::project).filter(|p| !p.is_empty()) {
            Some(project) => Some(
                self.list_projects_with_stats()?
                    .into_iter()
                    .find(|stats| stats.name == project)
                    .ok_or_else(|| invalid_parameter(format!("unknown project {project:?}")))?,
            ),
            None => None,
        };
        Ok((report, stats))
    }

    /// One diagnostic pass, over every check or over a single one.
    ///
    /// `only` is the requested code and narrows the run to it. Every check is
    /// one `if want(..)` block over the same report, so an added check runs
    /// under `doctor` and is selectable under `--check` with no second list to
    /// keep in step.
    ///
    /// The counts and pragmas below are gathered first and unconditionally. On
    /// a 96 MB file they cost a few milliseconds against the seconds `PRAGMA
    /// integrity_check` costs, and carrying them only when their own check ran
    /// would make `--check` answer a different question than `doctor` for no
    /// time saved.
    fn doctor_run(
        &self,
        only: Option<&str>,
        citations: Option<&crate::citations::Scope>,
    ) -> Result<DoctorReport, StoreError> {
        let want = |code: &str| only.is_none_or(|only| only == code);

        // A store SQLite hands over and will not read — a malformed page, a
        // file holding somebody else's tables — used to stop here, and the `?`
        // took the report with it: the one command that exists to say what is
        // wrong exited with an empty stdout and a line of SQLite's text (#513).
        // Everything below assumes a readable store, so this is the report when
        // there is not one.
        let preamble = match self.doctor_preamble() {
            Ok(preamble) => preamble,
            Err(error) => return Ok(self.unreadable_report(only, &error)),
        };
        let DoctorPreamble {
            observations,
            prompts,
            observation_fts_count,
            prompt_fts_count,
            pending_mutations,
            journal_mode,
            busy_timeout_ms,
        } = preamble;
        // The report's own fields are plain numbers, and keep the `-1` they
        // always held for an index that could not be counted. The checks below
        // read the `Result`s and never the sentinel.
        let observation_fts_rows = observation_fts_count.as_ref().copied().unwrap_or(-1);
        let prompt_fts_rows = prompt_fts_count.as_ref().copied().unwrap_or(-1);

        let mut checks = Vec::new();
        let mut issues = Vec::new();
        let mut record = |check: DoctorCheck| {
            // Only errors are issues. A warning is preserved in `checks` and
            // leaves `healthy` alone, which is the whole difference between the
            // two severities.
            if !check.ok && check.severity == DoctorSeverity::Error {
                issues.extend(check.detail.iter().cloned());
            }
            checks.push(check);
        };

        // The preamble above is the whole of this check: it passed, so the
        // store's tables could be read. Recorded rather than assumed because a
        // report is the list of questions that were answered, and this is the
        // one whose failure is why the others are absent.
        if want("store_readable") {
            record(DoctorCheck::passed("store_readable"));
        }

        // Whether the file can be written at all, asked once and kept: this
        // check reports it, and the four index checks that write run only when
        // it says the file can be written.
        //
        // A read-only copy used to be answered as four broken full-text
        // indexes — `could not be checked: attempt to write a readonly
        // database`, with no file and no permission named — which sends
        // somebody to rebuild an index over a file that is simply not
        // writable, and rebuilds it into nothing (#513). Then the sentence
        // below said every writing check was skipped while those four still
        // ran, so the report contradicted itself (#657).
        let read_only = self.connection.is_readonly("main");
        let writable = matches!(read_only, Ok(false));
        if want("store_writable") {
            record(match &read_only {
                Ok(false) => DoctorCheck::passed("store_writable"),
                Ok(true) => DoctorCheck::failed(
                    "store_writable",
                    format!(
                        "the database file {} is read-only, so nothing can be saved to it and \
                         every check that writes was skipped; make the file writable and run \
                         `leteo doctor` again",
                        self.config.database_path.display()
                    ),
                ),
                Err(error) => {
                    could_not_run("store_writable", "whether the store can be written", error)
                }
            });
        }

        // The search configuration, gathered once and used twice: the two
        // checks below describe it, and the report carries it as fields. Two
        // gathers would let `doctor`'s prose and its `search` object disagree
        // about the same run, which is the drift this object exists to end.
        let settings = crate::settings::load(self.data_dir());
        let semantic_search = settings.semantic_search();
        let model_status = crate::semantic::status(self.data_dir(), self.model_dir());
        let vector_coverage = self.vector_coverage();

        // Whether an index check gave a verdict or could not be made at all.
        //
        // SQLite's FTS5 integrity check is run by writing a magic row into the
        // index, so anything that stops a write stops the check: a database
        // opened read-only, one another process holds, a disk with nothing left
        // on it. Every one of those used to be reported as `observations FTS
        // integrity: <error>`, in the list of what is wrong with the store — so
        // somebody whose only problem was a file permission was told their
        // full-text index had failed, which is the kind of thing people rebuild
        // an index over.
        //
        // `doctor` is the one command that has to keep failing loudly, and that
        // only works if what it says is what happened. The verdict is still
        // unhealthy either way: a store that could not be inspected is not a
        // store that passed. What changes is the sentence.
        let check_index = |index: &str, name: &str| -> Option<String> {
            self.connection
                .execute(
                    &format!("INSERT INTO {index}({index}) VALUES ('integrity-check')"),
                    [],
                )
                .err()
                .map(|error| {
                    // The remedy only where rebuilding is the remedy: see
                    // `REBUILD_REMEDY`.
                    let verdict = why(&error);
                    match verdict {
                        "failed its integrity check" => format!(
                            "the {name} full-text index {verdict}: {error}; {REBUILD_REMEDY}"
                        ),
                        _ => format!("the {name} full-text index {verdict}: {error}"),
                    }
                })
        };

        // The aggregates that only their own check can answer, present exactly
        // when that check ran.
        let mut integrity_check: Option<Vec<String>> = None;
        let mut foreign_key_violations: Option<Vec<ForeignKeyViolation>> = None;
        let mut observation_fts_ok: Option<bool> = None;
        let mut prompt_fts_ok: Option<bool> = None;

        if want("sqlite_integrity") {
            match integrity_verdict(&self.connection) {
                Ok(verdict) => {
                    record(if verdict.as_slice() == ["ok"] {
                        DoctorCheck::passed("sqlite_integrity")
                    } else {
                        DoctorCheck::failed(
                            "sqlite_integrity",
                            format!("SQLite integrity check: {verdict:?}"),
                        )
                    });
                    integrity_check = Some(verdict);
                }
                // The pragma itself failing is the whole-file check answering:
                // on a malformed file this is what SQLite says, and taking the
                // report with `?` is what left `doctor` silent (#513).
                Err(error) => record(DoctorCheck::failed(
                    "sqlite_integrity",
                    format!("SQLite integrity check did not pass: {error}"),
                )),
            }
        }
        if want("foreign_keys") {
            match foreign_key_violation_rows(&self.connection) {
                Ok(violations) => {
                    record(if violations.is_empty() {
                        DoctorCheck::passed("foreign_keys")
                    } else {
                        DoctorCheck::failed(
                            "foreign_keys",
                            format!("{} foreign key violation(s)", violations.len()),
                        )
                    });
                    foreign_key_violations = Some(violations);
                }
                Err(error) => record(could_not_run(
                    "foreign_keys",
                    "the foreign key violations",
                    &error,
                )),
            }
        }
        if want("observation_fts_integrity") {
            if writable {
                let detail = check_index("observations_fts", "observation");
                record(match &detail {
                    None => DoctorCheck::passed("observation_fts_integrity"),
                    Some(detail) => {
                        DoctorCheck::failed("observation_fts_integrity", detail.clone())
                    }
                });
                observation_fts_ok = Some(detail.is_none());
            } else {
                record(index_skipped(
                    "observation_fts_integrity",
                    "the observation index integrity",
                    &read_only,
                    &self.config.database_path,
                ));
            }
        }
        if want("prompt_fts_integrity") {
            if writable {
                let detail = check_index("prompts_fts", "prompt");
                record(match &detail {
                    None => DoctorCheck::passed("prompt_fts_integrity"),
                    Some(detail) => DoctorCheck::failed("prompt_fts_integrity", detail.clone()),
                });
                prompt_fts_ok = Some(detail.is_none());
            } else {
                record(index_skipped(
                    "prompt_fts_integrity",
                    "the prompt index integrity",
                    &read_only,
                    &self.config.database_path,
                ));
            }
        }
        if want("observation_fts_sync") {
            record(match &observation_fts_count {
                Err(error) => could_not_run(
                    "observation_fts_sync",
                    "the observation full-text index row count",
                    error,
                ),
                Ok(rows) if *rows == observations => DoctorCheck::passed("observation_fts_sync"),
                Ok(rows) => DoctorCheck::failed(
                    "observation_fts_sync",
                    format!(
                        "observation FTS row mismatch: table={observations}, fts={rows}; {REBUILD_REMEDY}"
                    ),
                ),
            });
        }
        if want("observation_exact_fts_integrity") {
            if writable {
                let detail = check_index("observations_exact", "unstemmed observation");
                record(match &detail {
                    None => DoctorCheck::passed("observation_exact_fts_integrity"),
                    Some(detail) => {
                        DoctorCheck::failed("observation_exact_fts_integrity", detail.clone())
                    }
                });
            } else {
                record(index_skipped(
                    "observation_exact_fts_integrity",
                    "the unstemmed observation index integrity",
                    &read_only,
                    &self.config.database_path,
                ));
            }
        }
        if want("observation_exact_fts_sync") {
            let exact_fts_rows = indexed_row_count(&self.connection, "observations_exact");
            record(match &exact_fts_rows {
                Err(error) => could_not_run(
                    "observation_exact_fts_sync",
                    "the unstemmed observation full-text index row count",
                    error,
                ),
                Ok(rows) if *rows == observations => {
                    DoctorCheck::passed("observation_exact_fts_sync")
                }
                Ok(rows) => DoctorCheck::failed(
                    "observation_exact_fts_sync",
                    format!(
                        "unstemmed observation FTS row mismatch: table={observations}, fts={rows}; {REBUILD_REMEDY}"
                    ),
                ),
            });
        }
        if want("observation_stems_fts_integrity") {
            if writable {
                let detail = check_index("observations_stemmed", "Snowball observation");
                record(match &detail {
                    None => DoctorCheck::passed("observation_stems_fts_integrity"),
                    Some(detail) => {
                        DoctorCheck::failed("observation_stems_fts_integrity", detail.clone())
                    }
                });
            } else {
                record(index_skipped(
                    "observation_stems_fts_integrity",
                    "the Snowball observation index integrity",
                    &read_only,
                    &self.config.database_path,
                ));
            }
        }
        if want("observation_stems_sync") {
            // Two counts for this one, because it is two things that can drift:
            // the stems table against the memories, and the index against the
            // stems.
            //
            // A count that failed is not a count of -1. Both sides used to fall
            // back to that sentinel, so two failures were equal to each other and
            // to the index's own sentinel, and the check passed.
            let stems_rows =
                query_count(&self.connection, "SELECT COUNT(*) FROM observation_stems");
            // Only a memory with an integer id can have stems, so only those
            // are owed any. A database that predates the baseline can carry a
            // TEXT id, which no repair can give a row here, and counting it
            // would report a mismatch that nothing could clear.
            let stemmable = query_count(
                &self.connection,
                "SELECT COUNT(*) FROM observations WHERE typeof(id) = 'integer'",
            );
            let stems_fts_rows = indexed_row_count(&self.connection, "observations_stemmed");
            record(match (stemmable, stems_rows, stems_fts_rows) {
                (Err(error), _, _) | (_, Err(error), _) => could_not_run(
                    "observation_stems_sync",
                    "the Snowball observation index row counts",
                    &error,
                ),
                (_, _, Err(error)) => could_not_run(
                    "observation_stems_sync",
                    "the Snowball observation index row counts",
                    &error,
                ),
                (Ok(stemmable), Ok(stems_rows), Ok(stems_fts_rows)) => {
                    if stemmable == stems_rows && stems_rows == stems_fts_rows {
                        DoctorCheck::passed("observation_stems_sync")
                    } else {
                        DoctorCheck::failed(
                            "observation_stems_sync",
                            format!(
                                "Snowball observation index row mismatch: memories that can have stems={stemmable}, stems={stems_rows}, fts={stems_fts_rows}; {REBUILD_REMEDY}"
                            ),
                        )
                    }
                }
            });
        }
        if want("prompt_fts_sync") {
            record(match &prompt_fts_count {
                Err(error) => could_not_run(
                    "prompt_fts_sync",
                    "the prompt full-text index row count",
                    error,
                ),
                Ok(rows) if *rows == prompts => DoctorCheck::passed("prompt_fts_sync"),
                Ok(rows) => DoctorCheck::failed(
                    "prompt_fts_sync",
                    format!(
                        "prompt FTS row mismatch: table={prompts}, fts={rows}; {REBUILD_REMEDY}"
                    ),
                ),
            });
        }
        if want("journal_mode") {
            // What makes concurrent access safe, so a database that lost it is
            // worth reporting even though nothing is corrupt — and worth a
            // warning rather than an error, because a store used by one
            // process at a time still works.
            record(if journal_mode.eq_ignore_ascii_case("wal") {
                DoctorCheck::passed("journal_mode")
            } else {
                DoctorCheck::warned(
                    "journal_mode",
                    format!("journal mode is {journal_mode}, not wal"),
                )
            });
        }
        if want("busy_timeout") {
            // Against what this store asked for, not against a number written
            // twice. The wait is a budget now — a hook sets its own, shorter
            // than the time its agent will wait before killing it — so a fixed
            // 5000 here called every hook's store unhealthy. What the check is
            // for is a store that would fail instantly under a second writer,
            // and that is what zero means.
            //
            // And not against how much of that budget is left, because the
            // budget is one deadline for the whole open: the schema pass spends
            // part of it waiting out another process, and what it leaves is what
            // the connection carries. That remainder is *supposed* to be
            // smaller.
            //
            // This allowed a flat second of it and then failed, which is not a
            // check on the store but a claim about the machine. Caught by the
            // suite: with a release build running beside it the open spent 1.5 s
            // of the five, the connection carried 3,451 ms, and `doctor` called
            // a perfectly healthy store unhealthy — twice in twenty-five runs,
            // and it would be every time on a slow disk. The same flat second
            // that Windows sleep granularity ate out of `store_wait` this
            // morning.
            //
            // What is left is the two things that are actually wrong: a
            // connection that cannot wait at all, and one carrying more than was
            // ever asked for, which would mean something reset it behind the
            // store's back. How much of the budget survived the open is reported
            // either way, in `busy_timeout_ms`, for anyone who wants to know.
            let expected_ms = self.config.busy_timeout.as_millis() as i64;
            record(if busy_timeout_ms > 0 && busy_timeout_ms <= expected_ms {
                DoctorCheck::passed("busy_timeout")
            } else if busy_timeout_ms <= 0 {
                DoctorCheck::warned(
                    "busy_timeout",
                    "the store cannot wait for another writer at all".to_owned(),
                )
            } else {
                DoctorCheck::warned(
                    "busy_timeout",
                    format!(
                        "busy timeout is {busy_timeout_ms}ms, more than the {expected_ms}ms this store was opened with"
                    ),
                )
            });
        }
        if want("full_text_triggers") {
            record(
                match crate::store::schema::missing_full_text_triggers(&self.connection) {
                    Err(error) => {
                        could_not_run("full_text_triggers", "the full-text triggers", &error)
                    }
                    Ok(missing) if missing.is_empty() => DoctorCheck::passed("full_text_triggers"),
                    Ok(missing) => DoctorCheck::failed(
                        "full_text_triggers",
                        format!(
                            "{} of the triggers that keep the full-text indexes level with the rows are missing ({}), so edits made since stopped reaching search; `leteo doctor --repair` puts them back and rebuilds",
                            missing.len(),
                            missing.join(", ")
                        ),
                    ),
                },
            );
        }
        if want("settings_readable") {
            // The file a person edits by hand, and the one thing here that is
            // not in the database. Serde rejects the whole document over one bad
            // value, so a `context_size` of "slimm" does not quietly fall back
            // to the default size: it discards the language, the voice and every
            // other answer in that file. `load` answers with the defaults
            // whatever happens — a hook must not fail because somebody is
            // mid-edit — and until now nothing anywhere ever said the file was
            // being ignored.
            let ignored = self
                .config
                .database_path
                .parent()
                .map(crate::settings::ignored)
                .unwrap_or_else(|| Ok(Vec::new()));
            record(match ignored {
                Err(error) => could_not_run("settings_readable", "the settings file", &error),
                Ok(ignored) if ignored.is_empty() => DoctorCheck::passed("settings_readable"),
                Ok(ignored) => DoctorCheck::warned(
                    "settings_readable",
                    format!(
                        "the settings beside this database are being read past and the default used instead, on: {}; every other answer in the file still counts",
                        ignored.join("; ")
                    ),
                ),
            });
        }
        if want("cloud_config") {
            // The one optional file here that used to decide whether the memory
            // tools existed at all. `leteo mcp` and `leteo serve` propagated a
            // parse error, so a typo in a configuration for a feature somebody
            // may not even be using took the product's core away, with the
            // reason on a stream most hosts hide (#504). The servers now start
            // without replication; this is where the reason is said.
            //
            // A warning, not an error: the store is healthy and every memory
            // tool works. The check is about a feature being off, which is
            // what `doctor` exists to tell apart from a store being broken.
            let problem = crate::cloud::ClientConfig::problem(crate::cloud::ClientConfig::path_in(
                self.data_dir(),
            ));
            record(match problem {
                Some(detail) => DoctorCheck::warned("cloud_config", detail),
                None => DoctorCheck::passed("cloud_config"),
            });
        }
        if want("memory_language") {
            // The rows already in the store keep the language they were written
            // under, and which language that is is a different question from the
            // one the setting answers. It is the question somebody is asking
            // when they change the setting and wonder what became of their
            // history: a later change to a named language leaves the older half
            // stemmed for search in a language nothing now says.
            //
            // Information and not a fault. A store in two languages works, and
            // `--repair` deliberately does not re-stem it while a language is
            // named: the row was recorded under a language somebody chose, and
            // there is no other answer this check could name.
            //
            // With no language set the question is a different one: each row
            // is recorded under the language its words are in, so a row that is
            // not is one the triggers did not write that way (it predates
            // migration 23, or was imported), and `--repair` can say what the
            // answer is by reading it again.
            // Both queries ask SQLite to read a row's title and content as
            // text, and a BLOB makes that function answer an error rather than
            // a language. Every other check here wraps such a failure in
            // `could_not_run`; this one used `?`, so the first odd row stopped
            // the whole report — the one store a diagnostic exists for.
            let verdict = (|| -> Result<DoctorCheck, StoreError> {
                let effective = self.memory_language();
                let misrecorded = self.rows_in_another_language()?;
                let outside: Vec<(String, i64)> = if self.detects_language() {
                    Vec::new()
                } else {
                    self.stem_language_counts()?
                        .into_iter()
                        .filter(|(code, _)| code != effective.code())
                        .collect()
                };
                Ok(if misrecorded > 0 {
                    DoctorCheck::noted(
                        "memory_language",
                        format!(
                            "{misrecorded} memories are recorded under a language other than the one their words are in, so search stems them wrongly; `leteo doctor --repair` re-stems them"
                        ),
                    )
                } else if outside.is_empty() {
                    DoctorCheck::passed("memory_language")
                } else {
                    let held = outside
                        .iter()
                        .map(|(code, count)| format!("{count} in {code}"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    DoctorCheck::noted(
                        "memory_language",
                        format!(
                            "a new memory is written in {}, but {held} memories already saved keep the language they were written in and are not converted",
                            effective.code()
                        ),
                    )
                })
            })();
            record(match verdict {
                Ok(check) => check,
                Err(error) => {
                    could_not_run("memory_language", "the language of the memories", &error)
                }
            });
        }
        if want("semantic_model") {
            // The model semantic search reads, which lives in a file and not in
            // the database, and which three different things can be wrong with.
            // Naming which is the point: "search is by words only" is the
            // symptom of all three, and the fix differs. A missing or unverified
            // model is a warning — the store works, one capability is gone —
            // and never an error, because an optional thing that is not there is
            // not a broken store.
            record(semantic_model_check(semantic_search, &model_status));
        }
        if want("semantic_vectors") {
            // How much of the store the semantic stage can see.
            //
            // A warning rather than a note, like the missing model: a store with
            // no vectors searches by words alone, and this is the one place that
            // says so — a search that finds nothing by meaning looks exactly like
            // a store with nothing to find. Turned off by the setting, nothing
            // embeds and nothing reads, so the count would name a repair that
            // does nothing and it says so instead.
            record(if !semantic_search {
                DoctorCheck::noted(
                    "semantic_vectors",
                    "semantic search is turned off by the semantic_search setting, so no vector is made or read",
                )
            } else {
                match &vector_coverage {
                    Ok((covered, total)) if covered == total => DoctorCheck::noted(
                        "semantic_vectors",
                        format!(
                            "every one of the {total} memories the stage can reach has a current vector"
                        ),
                    ),
                    Ok((covered, total)) => DoctorCheck::warned(
                        "semantic_vectors",
                        format!(
                            "{covered} of {total} memories the stage can reach have a current vector; the rest are found by their words only until the background backfill or `leteo doctor --repair` embeds them"
                        ),
                    ),
                    Err(error) => DoctorCheck::failed(
                        "semantic_vectors",
                        format!("the vector coverage could not be read: {error}"),
                    ),
                }
            });
        }
        if want("topic_key_uniqueness") {
            // One live memory per key, per project, per scope — which is what
            // the revision lookup a save runs already assumes.
            //
            // Merging two projects can leave two live memories under one key,
            // because each may have had its own, and the merge reports how many
            // rather than choosing which to keep. That report is a number in one
            // reply. After it, the store carries an ambiguity nothing mentions
            // again, and the cost is not theoretical: the next save under that
            // key revises whichever row the lookup reaches first and the other
            // can never be revised by its own key again. Driven on a merged
            // store, that is exactly what happens, and `doctor` called it
            // healthy.
            //
            // No `--repair`, deliberately. Which of the two keeps the key is a
            // question about what they say, and Leteo does not read them.
            record(match shared_topic_keys(&self.connection, None) {
                Err(error) => could_not_run("topic_key_uniqueness", "the topic keys", &error),
                Ok(0) => DoctorCheck::passed("topic_key_uniqueness"),
                Ok(shared) => DoctorCheck::failed(
                    "topic_key_uniqueness",
                    format!(
                        "{shared} topic key(s) name more than one live memory in the same project and scope, so a save under one of them revises whichever comes first and leaves the rest unreachable by that key; read them with `leteo search <key>` and give one of each pair a key of its own"
                    ),
                ),
            });
        }
        if want("supersession_cycles") {
            // The graph's two ways of hiding everything it names. No `--repair`:
            // which relation of a cycle to retire is a question about what the
            // memories say, and an automatic answer would choose one memory to
            // show again and could choose wrong.
            record(match supersession_cycles(&self.connection) {
                Err(error) => could_not_run("supersession_cycles", "the relation graph", &error),
                Ok((0, 0)) => DoctorCheck::passed("supersession_cycles"),
                Ok((self_pairs, cycles)) => {
                    let mut findings = Vec::new();
                    if self_pairs > 0 {
                        findings.push(format!("{self_pairs} relation(s) join a memory to itself"));
                    }
                    if cycles > 0 {
                        findings.push(format!(
                            "{cycles} memory(s) supersede themselves through a chain of verdicts"
                        ));
                    }
                    DoctorCheck::warned(
                        "supersession_cycles",
                        format!(
                            "{}; every one of those memories is hidden from search and from the \
                             context, so answer not_conflict on each pair, with `leteo conflicts \
                             list --project <project>` to find its judgment id",
                            findings.join(" and ")
                        ),
                    )
                }
            });
        }
        if want("observation_type_searchable") {
            // A memory filed under a word no filter can ask for.
            //
            // The category is a search filter, and the save door folds an
            // unknown word onto `discovery` — `normalize::kind` again — because
            // a memory nothing can filter to is a memory nothing finds. A store
            // written before that fold still holds the old words, and this is
            // where it is said. A warning rather than an error: the memories are
            // there and a full-text search still reaches them.
            //
            // `doctor --repair` folds them through the same `normalize::kind`
            // the door uses, which is the one place the rule lives.
            record(match unsearchable_kinds(&self.connection).as_deref() {
                Err(error) => {
                    could_not_run("observation_type_searchable", "the memory types", error)
                }
                Ok([]) => DoctorCheck::passed("observation_type_searchable"),
                Ok(kinds) => {
                    let total: i64 = kinds.iter().map(|(_, count)| count).sum();
                    let named = kinds
                        .iter()
                        .take(UNSEARCHABLE_KIND_EXAMPLES)
                        .map(|(kind, count)| format!("{kind} ({count})"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let rest = kinds.len().saturating_sub(UNSEARCHABLE_KIND_EXAMPLES);
                    let and_more = if rest > 0 {
                        format!(", and {rest} more word(s)")
                    } else {
                        String::new()
                    };
                    DoctorCheck::warned(
                        "observation_type_searchable",
                        format!(
                            "{total} memories carry a type no filtered search can name: {named}{and_more}. The save door now folds an unknown type onto {}; `leteo doctor --repair` folds these too",
                            crate::memory::rules::KINDS.join(", ")
                        ),
                    )
                }
            });
        }
        if want("observation_hash_sync") {
            // The hash is what dedupe compares — a save whose body matches an
            // existing one bumps that row instead of writing a second — so a
            // hash that has stopped matching its own content is a memory nothing
            // can ever be deduplicated against, silently and for good.
            //
            // It happens. A real store of 3,940 held three, all from one project
            // on one day five weeks earlier, none of them ever revised, and the
            // text their hashes were taken of is in no row of that store.
            // Whatever wrote them is gone; what was missing was anything that
            // would notice.
            record(match stale_hash_count(&self.connection) {
                Err(error) => could_not_run("observation_hash_sync", "the memory hashes", &error),
                Ok(0) => DoctorCheck::passed("observation_hash_sync"),
                Ok(stale) => DoctorCheck::failed(
                    "observation_hash_sync",
                    format!(
                        "{stale} memories carry a hash that no longer describes them, so nothing can be deduplicated against them; run `leteo doctor --repair` to take it again"
                    ),
                ),
            });
        }
        if want("orphan_versions") {
            // Version rows whose memory is gone: the text a hard delete made
            // before #332 left behind, which nothing swept. A warning and not an
            // error, because the store works; what it holds is text somebody
            // asked to have removed. A replica that has pulled a memory's
            // versions and not yet its upsert shows them here for a moment too,
            // which is why `--repair` is a choice and no open does it.
            record(match orphan_version_count(&self.connection) {
                Err(error) => could_not_run("orphan_versions", "the version history", &error),
                Ok(0) => DoctorCheck::passed("orphan_versions"),
                Ok(orphans) => DoctorCheck::warned(
                    "orphan_versions",
                    format!(
                        "{orphans} version rows belong to no memory, the earlier text of memories deleted before hard deletes removed it; `leteo doctor --repair` removes them"
                    ),
                ),
            });
        }
        if want("stored_harness_prompts") {
            // Messages the harness wrote, which older builds stored as prompts.
            // Nothing shows them any more — the recent listing skips them and
            // 0.5.0 stopped storing new ones — but no open removes them, so
            // they stay indexed, replicated and read by every walk of the
            // table. A warning rather than an error: the store works, and what
            // it holds is text nobody wrote.
            record(match self.stored_harness_prompts() {
                Err(error) => could_not_run("stored_harness_prompts", "the stored prompts", &error),
                Ok(stored) if stored.prompts == 0 => DoctorCheck::passed("stored_harness_prompts"),
                Ok(stored) => DoctorCheck::warned(
                    "stored_harness_prompts",
                    format!(
                        "{} prompt(s) are messages the harness wrote and an older build saved, \
                         hidden from every listing and replicated as though somebody typed \
                         them: {} of stored text; `leteo doctor --repair` removes them",
                        stored.prompts,
                        describe_bytes(stored.bytes)
                    ),
                ),
            });
        }
        if want("stored_credentials") {
            // A warning like the two above it: the store works, and what it
            // holds is text that should never have been kept.
            record(match self.stored_credentials() {
                Err(error) => could_not_run("stored_credentials", "the stored texts", &error),
                Ok(stored) if stored.texts == 0 && stored.left_in_file.is_none() => {
                    DoctorCheck::passed("stored_credentials")
                }
                Ok(stored) => DoctorCheck::warned("stored_credentials", stored.describe()),
            });
        }
        if want("hook_spool") {
            // Texts a busy store could not take and no later open has replayed:
            // a subagent's learnings, or a prompt somebody typed. A busy store
            // is not damage, and the check says so with work waiting rather than
            // with a fault, as a warning: the count, the age of the oldest, and
            // the flag that replays them.
            record(
                match crate::hooks::spool::pending(&crate::hooks::spool::directory(self.data_dir()))
                {
                    Err(error) => could_not_run("hook_spool", "the hook spool", &error),
                    Ok(spool) if spool.entries == 0 => DoctorCheck::passed("hook_spool"),
                    Ok(spool) => DoctorCheck::warned(
                        "hook_spool",
                        format!(
                            "{} hook entr{} waiting beside the store to be stored and the oldest is {} old; `leteo doctor --repair` replays them",
                            spool.entries,
                            if spool.entries == 1 {
                                "y is"
                            } else {
                                "ies are"
                            },
                            spool
                                .oldest
                                .map(crate::hooks::spool::describe_age)
                                .unwrap_or_else(|| "a moment".to_owned())
                        ),
                    ),
                },
            );
        }
        if want(DoctorCheck::STALE_CITATIONS)
            && let Some(scope) = citations
        {
            record(self.stale_citations(scope));
        }

        Ok(DoctorReport {
            healthy: !checks
                .iter()
                .any(|check| !check.ok && check.severity == DoctorSeverity::Error),
            search: search_config(
                &self.config,
                semantic_search,
                &model_status,
                vector_coverage.ok(),
            ),
            version: crate::build_info::version().to_owned(),
            schema_version: schema_version(&self.connection)?,
            schema_supported: SCHEMA_VERSION,
            checks,
            integrity_check,
            foreign_key_violations,
            observation_fts_ok,
            prompt_fts_ok,
            observations,
            observation_fts_rows,
            prompts,
            prompt_fts_rows,
            pending_mutations,
            journal_mode,
            busy_timeout_ms,
            issues,
        })
    }

    /// The counts and pragmas [`Store::doctor_run`] starts with, or the reason
    /// it cannot.
    fn doctor_preamble(&self) -> Result<DoctorPreamble, StoreError> {
        Ok(DoctorPreamble {
            observations: query_count(&self.connection, "SELECT COUNT(*) FROM observations")?,
            prompts: query_count(&self.connection, "SELECT COUNT(*) FROM prompts")?,
            // Counted from the shadow table rather than from the index itself.
            // These are external-content tables, so `SELECT COUNT(*) FROM
            // observations_fts` reads through to `observations` and agrees with
            // it even when the index holds nothing at all — which made the
            // check report a healthy store while every search came back empty.
            observation_fts_count: indexed_row_count(&self.connection, "observations_fts"),
            prompt_fts_count: indexed_row_count(&self.connection, "prompts_fts"),
            pending_mutations: query_count(
                &self.connection,
                "SELECT COUNT(*) FROM sync_mutations WHERE acked_at IS NULL",
            )?,
            journal_mode: self
                .connection
                .query_row("PRAGMA journal_mode", [], |row| row.get(0))?,
            busy_timeout_ms: self
                .connection
                .query_row("PRAGMA busy_timeout", [], |row| row.get(0))?,
        })
    }

    /// The report for a store that cannot be read at all.
    ///
    /// Three outcomes are told apart, because they send somebody to three
    /// different places: the file is not something SQLite can answer for, and
    /// `PRAGMA integrity_check`'s verdict is the report's; the file is SQLite's
    /// and holds no Leteo schema, which is an empty or foreign database rather
    /// than damage; and something else stopped the read. The first becomes the
    /// `sqlite_integrity` check and all three become `store_readable`. The
    /// checks that could not run are absent rather than passed, which is what a
    /// report of zeroes would have claimed.
    ///
    /// `store_readable` is recorded whatever `only` names. It is not a check
    /// that ran and found something: it is the reason there is no other, and a
    /// report narrowed to `busy_timeout` that said only "could not be checked"
    /// would leave out what stopped it.
    fn unreadable_report(&self, only: Option<&str>, error: &StoreError) -> DoctorReport {
        let want = |code: &str| only.is_none_or(|only| only == code);
        let mut checks = Vec::new();
        let mut issues = Vec::new();

        let mut integrity_check = None;
        if want("sqlite_integrity") {
            let check = match integrity_verdict(&self.connection) {
                Ok(verdict) => {
                    let check = if verdict.as_slice() == ["ok"] {
                        DoctorCheck::passed("sqlite_integrity")
                    } else {
                        DoctorCheck::failed(
                            "sqlite_integrity",
                            format!("SQLite integrity check: {verdict:?}"),
                        )
                    };
                    integrity_check = Some(verdict);
                    check
                }
                Err(error) => DoctorCheck::failed(
                    "sqlite_integrity",
                    format!("SQLite integrity check did not pass: {error}"),
                ),
            };
            if !check.ok && check.severity == DoctorSeverity::Error {
                issues.extend(check.detail.iter().cloned());
            }
            checks.push(check);
        }

        let path = self.config.database_path.display().to_string();
        let holds_our_tables = self
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master \
                 WHERE type = 'table' AND name = 'observations')",
                [],
                |row| row.get::<_, bool>(0),
            )
            .ok();
        let detail = match holds_our_tables {
            Some(false) => format!(
                "the file at {path} holds no Leteo schema — an empty or foreign database, not \
                 a store with memories — so nothing was read and nothing was created"
            ),
            _ => format!(
                "{path} could not be read: {error}; the checks that need to read it did not run"
            ),
        };
        checks.push(DoctorCheck::failed("store_readable", detail.clone()));
        issues.push(detail);

        if let Some(code) =
            only.filter(|code| !matches!(*code, "sqlite_integrity" | "store_readable"))
        {
            let check = could_not_run(code, "the store", error);
            if !check.ok {
                issues.extend(check.detail.iter().cloned());
            }
            checks.push(check);
        }

        unreadable_store(
            self.connection
                .query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
                .unwrap_or_default(),
            self.connection
                .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
                .unwrap_or_default(),
            schema_version(&self.connection).unwrap_or_default(),
            checks,
            issues,
            integrity_check,
            // What the store would have searched under. The coverage is absent
            // because the query behind it is what just failed, and a zero would
            // read as a store whose vectors are all missing.
            search_config(
                &self.config,
                crate::settings::load(self.data_dir()).semantic_search(),
                &crate::semantic::status(self.data_dir(), self.model_dir()),
                None,
            ),
        )
    }

    pub fn stats(&self) -> Result<Stats, StoreError> {
        let total_sessions =
            self.connection
                .query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?;
        let total_observations = self.connection.query_row(
            "SELECT COUNT(*) FROM observations WHERE deleted_at IS NULL",
            [],
            |row| row.get(0),
        )?;
        let total_prompts =
            self.connection
                .query_row("SELECT COUNT(*) FROM prompts", [], |row| row.get(0))?;
        // The projects, newest first, without reading every memory to find out.
        //
        // Grouping the whole table by project and taking `MAX(created_at)` per
        // group is 7.7 ms of the 9.4 this call costs on a real store of 4,121
        // memories — nine tenths of it, for seventeen names. The plan says why:
        // `SEARCH observations USING INDEX idx_obs_project` walks every live row
        // through an index that holds the project and nothing else, so each row
        // costs a lookup into the table for `deleted_at` and `created_at`, and
        // then a temporary B-tree sorts the groups.
        //
        // The distinct names come out of that index without touching the table
        // at all, and each one's newest memory is one seek into
        // `idx_obs_project_order`, which is `(project, datetime(created_at)
        // DESC, id DESC)` and therefore already has that row first. Seventeen
        // seeks instead of four thousand lookups: 0.02 ms, the same seventeen
        // names in the same order.
        //
        // `MAX(datetime(...))` rather than `MAX(...)` so the ordering can use
        // that index, which is built on the expression; every other ordering in
        // this codebase already reads the column that way. The `EXISTS` says in
        // the query what the ordering would only imply — a project whose every
        // memory is deleted is not a project this lists — and the name breaks
        // ties, which the old shape left to whatever order the group scan
        // happened to produce.
        let mut statement = self.connection.prepare(PROJECTS_BY_RECENCY)?;
        let projects = statement
            .query_map([], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        Ok(Stats {
            total_sessions,
            total_observations,
            total_prompts,
            projects,
        })
    }

    /// How many live memories the store holds under each recorded stem
    /// language, in code order.
    ///
    /// The language is stored on `observation_stems`, one row per memory, and it
    /// is fixed when the memory is written: a later change of the
    /// memory-writing setting re-stems only the rows it touches. So this answers
    /// both halves of what such a change costs — how many memories stay behind,
    /// and under which language.
    ///
    /// A memory whose `id` is not an integer has no stems row (migration 21),
    /// which is why the sum can be short of the store's live count; those rows
    /// have no language anything recorded, so they are absent rather than
    /// counted under one.
    pub fn stem_language_counts(&self) -> Result<Vec<(String, i64)>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT s.language, COUNT(*)
               FROM observations o
               JOIN observation_stems s ON s.observation_id = o.id
              WHERE o.deleted_at IS NULL
              GROUP BY s.language
              ORDER BY s.language",
        )?;
        let counts = statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<(String, i64)>, _>>()?;
        Ok(counts)
    }

    /// How many rows are recorded under a language other than the one their
    /// words are in.
    ///
    /// Zero when the setting names a language: a named language is what every
    /// row is meant to be recorded under, detection is not consulted, and a row
    /// kept from an earlier setting is reported by the check that counts
    /// languages instead. Otherwise every row is compared, deleted ones too,
    /// because [`Store::restem_to_detected_language`] repairs every row and the
    /// two must be counting the same set.
    pub fn rows_in_another_language(&self) -> Result<i64, StoreError> {
        if !self.detects_language() {
            return Ok(0);
        }
        Ok(self.connection.query_row(
            "SELECT COUNT(*)
               FROM observation_stems s
               JOIN observations o ON o.id = s.observation_id
              WHERE s.language IS NOT leteo_memory_language(o.title, o.content)",
            [],
            |row| row.get(0),
        )?)
    }

    /// Records every row under the language its words are in and stems it there.
    ///
    /// The recorded language is moved first and the stems are then taken by the
    /// path every repair of them uses, which keeps a row's language and rewrites
    /// what differs from it, so there is one place that knows how a stems row is
    /// built. A row whose language was already right is not written.
    ///
    /// Does nothing when the setting names a language, and answers zero: the
    /// registered function would then answer that language for every row, and
    /// moving all of them onto it is a different act that no one asked for.
    /// Returns how many rows changed language.
    pub fn restem_to_detected_language(&mut self) -> Result<i64, StoreError> {
        if !self.detects_language() {
            return Ok(0);
        }
        let tx = self.write_transaction()?;
        let moved = tx.execute(
            "UPDATE observation_stems SET language = detected.code
               FROM (SELECT o.id AS id, leteo_memory_language(o.title, o.content) AS code
                       FROM observations o WHERE typeof(o.id) = 'integer') AS detected
              WHERE detected.id = observation_stems.observation_id
                AND observation_stems.language IS NOT detected.code",
            [],
        )? as i64;
        crate::store::schema::restem_observations(&tx)?;
        tx.commit()?;
        Ok(moved)
    }
}

impl Store {
    /// The `stale_citations` check: memories of one project that cite a commit
    /// or a path which no longer resolves in that project's repository.
    ///
    /// A warning when it finds any, never an error. It is a statement about the
    /// world, not about the store: the memories are intact, they are merely
    /// about something that has moved, and `healthy` is a verdict on the store.
    /// Nothing is hidden or marked and nothing is written; the memory text is
    /// only read.
    ///
    /// Every way it cannot answer is also a warning, with the reason in the
    /// sentence, and none is a pass: no git, no repository, a directory whose
    /// project is not the one being checked. The last matters most. Run from
    /// another repository this would test a project's hashes against history
    /// that never held them and call nearly all of them dead.
    fn stale_citations(&self, scope: &crate::citations::Scope) -> DoctorCheck {
        let code = DoctorCheck::STALE_CITATIONS;
        let unable = |reason: String| {
            DoctorCheck::warned(
                code,
                format!("stale citations could not be checked: {reason}"),
            )
        };

        let detection = crate::project::detect_project(&scope.directory);
        let project = scope
            .project
            .as_deref()
            .map(normalize::project)
            .unwrap_or_else(|| detection.project.clone());
        let root = match checkout_of(&detection, &scope.directory, &project) {
            Ok(root) => root,
            Err(reason) => return unable(reason),
        };

        let memories = match self.project_memory_text(&project) {
            Ok(memories) => memories,
            Err(error) => {
                return could_not_run(code, "the memories of the project", &error);
            }
        };
        match crate::citations::assess(&root, &memories) {
            Err(reason) => unable(reason),
            Ok(assessment) if assessment.stale.is_empty() => {
                DoctorCheck::noted(code, assessment.describe(&project))
            }
            Ok(assessment) => DoctorCheck::warned(code, assessment.describe(&project)),
        }
    }

    /// The live memories of one project at project scope, as the text a citation
    /// can be in: the title and the body. Personal-scope memories are not read,
    /// because they are not about this repository.
    fn project_memory_text(&self, project: &str) -> Result<Vec<(i64, String)>, rusqlite::Error> {
        let mut statement = self.connection.prepare(
            "SELECT id, title, content FROM observations
              WHERE deleted_at IS NULL AND project = ?1 AND scope = 'project'
              ORDER BY id",
        )?;
        let rows = statement.query_map([project], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                format!("{}\n{}", row.get::<_, String>(1)?, row.get::<_, String>(2)?),
            ))
        })?;
        rows.collect()
    }
}

/// The checkout that `project`'s citations can be tested against from
/// `directory`, or why there is none.
pub(crate) fn checkout_of(
    detection: &crate::project::ProjectDetection,
    directory: &Path,
    project: &str,
) -> Result<PathBuf, String> {
    if detection.project.is_empty() {
        return Err(detection
            .error_hint
            .clone()
            .unwrap_or_else(|| format!("no project is detected for {}", directory.display())));
    }
    if detection.is_guess() {
        return Err(format!(
            "the project of {} is only a guess ({}), so it is not known to be the one whose memories would be read",
            directory.display(),
            detection.warning.as_deref().unwrap_or_default()
        ));
    }
    if project != detection.project {
        return Err(format!(
            "{} belongs to project {:?}, not {project:?}; run it from inside the repository of {project:?}",
            directory.display(),
            detection.project
        ));
    }
    crate::project::repository_root(directory)
        .ok_or_else(|| format!("{} is not inside a git repository", directory.display()))
}

/// Whether a relation with this identifier is already stored.
///
/// Distinguishes the two reasons an insert changed nothing: the relation was
/// already here, which is a re-import doing its job, and its ends are missing,
/// which is a hole in the restored graph and worth counting.
fn relation_is_present(tx: &Transaction<'_>, sync_id: &str) -> Result<bool, StoreError> {
    Ok(tx
        .query_row(
            "SELECT 1 FROM memory_relations WHERE sync_id = ?1",
            [sync_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .is_some())
}

/// Whether an integrity check gave a verdict or could not be made at all.
///
/// SQLite's FTS5 integrity check is run by writing a magic row into the index,
/// so anything that stops a write stops the check: a database opened read-only,
/// one another process holds, a disk with nothing left on it. Every one of
/// those used to be reported as `observations FTS integrity: <error>`, in the
/// list of what is wrong with the store — so somebody whose only problem was a
/// file permission was told their full-text index had failed, which is the kind
/// of thing people rebuild an index over.
///
/// `doctor` is the one command that has to keep failing loudly, and that only
/// works if what it says is what happened. The verdict is still unhealthy
/// either way: a store that could not be inspected is not a store that passed.
/// What changes is the sentence.
///
/// Only `SQLITE_CORRUPT` and the notice that the index is out of date with its
/// content are the index answering. Anything else is the check not running.
fn why(error: &rusqlite::Error) -> &'static str {
    let corrupt = matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.code == rusqlite::ErrorCode::DatabaseCorrupt
    );
    if corrupt {
        "failed its integrity check"
    } else {
        "could not be checked"
    }
}

/// What to do about a full-text index that has gone wrong, said once.
///
/// Every check that `--repair` fixes ends with this sentence, and the two that
/// it does not fix say something else. `--repair` was built for the index
/// rebuild first — a `doctor` that could see a broken index and offer nothing
/// was the defect that motivated the flag — and then the two checks written
/// after it named the remedy while the five it exists for did not. Somebody
/// reading "observation FTS row mismatch: table=3948, fts=3940" is being told
/// what is wrong and left to guess what to do, which is the same defect wearing
/// different words.
///
/// Only where it is true. An index whose check *could not run* — a locked file,
/// a permission — is not repaired by rebuilding it, and sending somebody to
/// rebuild over a permission error is how a healthy index gets thrown away.
/// The projects a store holds, newest memory first.
///
/// A constant because the guard on it reads the plan rather than the rows: a
/// result-based test cannot tell these two shapes apart, which is exactly why
/// the old one sat here costing nine tenths of `stats` unnoticed.
pub(crate) const PROJECTS_BY_RECENCY: &str = "SELECT p.project
   FROM (SELECT DISTINCT project FROM observations WHERE project IS NOT NULL) p
  WHERE EXISTS (SELECT 1 FROM observations o
                 WHERE o.project = p.project AND o.deleted_at IS NULL)
  ORDER BY (SELECT MAX(datetime(o.created_at)) FROM observations o
             WHERE o.project = p.project AND o.deleted_at IS NULL) DESC,
           p.project";

const REBUILD_REMEDY: &str = "`leteo doctor --repair` rebuilds it from the rows it covers";

/// How many unfiled words the check names before it counts the rest.
///
/// A published limit is the limit that is applied: the words are what somebody
/// acts on, and a store that collected forty of them would otherwise put forty
/// into one line of a reply that has a size budget.
pub(crate) const UNSEARCHABLE_KIND_EXAMPLES: usize = 8;

impl Store {
    /// Rebuilds every full-text index from the rows it covers, and says what
    /// each one held before and after.
    ///
    /// `doctor` has always been able to see this break — `observation FTS row
    /// mismatch: table=3769, fts=0` — and there was nothing anybody could do
    /// about it. A store whose index has gone empty answers every search with
    /// nothing and tells the caller its words did not match, which is advice no
    /// rewording can act on, and the only path back was to write to every row
    /// until the triggers had caught up.
    ///
    /// Cheap enough to be the obvious thing to try: 483 ms for all three on a
    /// real store of 3,769 memories, after which its searches worked again.
    /// Recomputes any hash that has stopped describing its own body.
    ///
    /// Derived data, and the body is the source of truth: a hash that disagrees
    /// with the text it was taken of is wrong by definition, and taking it
    /// again is the whole repair. Returns how many were put back.
    ///
    /// Beside the index rebuild rather than in a command of its own, because
    /// they are the same act — `doctor` can see both breaks and could fix
    /// neither.
    pub fn recompute_stale_hashes(&mut self) -> Result<i64, StoreError> {
        let stale: Vec<(i64, String)> = {
            let mut statement = self.connection.prepare(
                "SELECT id, content, normalized_hash FROM observations WHERE deleted_at IS NULL",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?;
            let mut stale = Vec::new();
            for row in rows {
                let (id, content, hash) = row?;
                let taken = normalize::normalized_hash(&content);
                if hash.as_deref() != Some(taken.as_str()) {
                    stale.push((id, taken));
                }
            }
            stale
        };
        if stale.is_empty() {
            return Ok(0);
        }
        let tx = self.write_transaction()?;
        for (id, hash) in &stale {
            tx.execute(
                "UPDATE observations SET normalized_hash = ?1 WHERE id = ?2",
                params![hash, id],
            )?;
        }
        tx.commit()?;
        Ok(stale.len() as i64)
    }

    /// Removes the version rows that name no memory, and says how many.
    ///
    /// Hard deletes made before #332 removed the observation and kept its
    /// history, and nothing has swept those since. The same predicate the
    /// `orphan_versions` check counts with, so the two cannot disagree about
    /// what an orphan is.
    pub fn remove_orphan_versions(&mut self) -> Result<i64, StoreError> {
        let tx = self.write_transaction()?;
        let removed = tx.execute(
            &format!("DELETE FROM observation_versions WHERE {ORPHAN_VERSION_PREDICATE}"),
            [],
        )?;
        tx.commit()?;
        Ok(removed as i64)
    }

    /// Folds the types an adoption copied before it folded them.
    ///
    /// A store adopted by an earlier build holds Engram's words — `bug`,
    /// `manual`, `learning` — and `doctor` reports it unhealthy for exactly
    /// that: a filtered search can never return those memories. New adoptions
    /// fold as they copy; this recovers the ones already in.
    ///
    /// Only the synonyms [`normalize::kind`] maps onto a documented kind are
    /// written, so a type outside the vocabulary — `implementation`, `feature`
    /// — is left as the word somebody meant, which is what the save door does.
    /// No migration: a released one is never edited, and a new one would run
    /// once and leave every store opened before it to another path.
    pub fn fold_observation_types(&mut self) -> Result<i64, StoreError> {
        let kinds: Vec<String> = {
            let mut statement = self
                .connection
                .prepare("SELECT DISTINCT type FROM observations")?;
            let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let changes: Vec<(String, String)> = kinds
            .into_iter()
            .filter_map(|kind| {
                let folded = normalize::kind(&kind);
                (folded != kind && crate::memory::rules::KINDS.contains(&folded.as_str()))
                    .then_some((kind, folded))
            })
            .collect();
        if changes.is_empty() {
            return Ok(0);
        }
        let tx = self.write_transaction()?;
        let mut moved = 0_i64;
        for (from, to) in &changes {
            moved += tx.execute(
                "UPDATE observations SET type = ?1 WHERE type = ?2",
                params![to, from],
            )? as i64;
        }
        tx.commit()?;
        Ok(moved)
    }

    /// Puts back any full-text trigger this database has lost.
    ///
    /// Returns their names — an empty list is the ordinary answer, and the
    /// caller rebuilds the indexes straight after either way: a trigger that
    /// was missing for a week left the index short of a week of edits, and
    /// putting the trigger back does not go and fetch them.
    pub fn restore_full_text_triggers(&self) -> Result<Vec<String>, StoreError> {
        Ok(
            crate::store::schema::restore_full_text_triggers(&self.connection)?
                .into_iter()
                .map(str::to_owned)
                .collect(),
        )
    }

    pub fn rebuild_full_text_indexes(&self) -> Result<Vec<IndexRebuild>, StoreError> {
        let before: Vec<i64> = crate::store::schema::FULL_TEXT_INDEXES
            .iter()
            .map(|index| indexed_row_count(&self.connection, index).unwrap_or(-1))
            .collect();
        crate::store::schema::rebuild_present_indexes(&self.connection)?;
        Ok(crate::store::schema::FULL_TEXT_INDEXES
            .iter()
            .zip(before)
            .map(|(index, rows_before)| IndexRebuild {
                index: (*index).to_owned(),
                rows_before,
                rows_after: indexed_row_count(&self.connection, index).unwrap_or(-1),
            })
            .collect())
    }
}

/// How many topic keys name more than one live memory in one project and scope.
///
/// Served by `idx_obs_topic`, the index the revision lookup already uses — the
/// check asks the same question that lookup asks, and counts the answers it
/// should never have more than one of. The superseded test is the `NOT EXISTS`
/// every listing already pays, so a keyed row is read here the way the save path
/// reads it.
///
/// A superseded memory is not a holder. It is hidden from every listing, and
/// the revision lookup treats the key it left as the replacement's, so counting
/// it would call a store unhealthy for a consolidation — a documented operation
/// whose whole result is one of these relations. `project` narrows the question
/// to one name, because a merge asks it about the project it just filled.
pub(super) fn shared_topic_keys(
    connection: &Connection,
    project: Option<&str>,
) -> Result<i64, rusqlite::Error> {
    let not_superseded = super::relations::not_superseded();
    connection.query_row(
        &format!(
            "SELECT COUNT(*) FROM (
                 SELECT 1 FROM observations o
                  WHERE o.topic_key IS NOT NULL AND trim(o.topic_key) <> ''
                    AND o.deleted_at IS NULL
                    AND (?1 IS NULL OR ifnull(o.project, '') = ?1)
                    AND {not_superseded}
                  GROUP BY o.topic_key, o.project, o.scope
                 HAVING COUNT(*) > 1
             )"
        ),
        [project],
        |row| row.get(0),
    )
}

/// The groups holding more than one live memory in one project, and how many
/// each holds.
///
/// `shared_topic_keys` answers how many such groups there are; a merge has to
/// tell a group it made from one an older build left behind, and a count alone
/// cannot. Asked before the sources move and again after, the difference is
/// what this merge did, and only that is refused (#661).
///
/// Keyed by `(topic_key, scope)` because that and the project are the triple
/// the revision lookup finds a memory by: two scopes are two groups.
pub(super) fn shared_topic_key_counts(
    connection: &Connection,
    project: &str,
) -> Result<BTreeMap<(String, String), i64>, rusqlite::Error> {
    let not_superseded = super::relations::not_superseded();
    let mut statement = connection.prepare(&format!(
        "SELECT o.topic_key, o.scope, COUNT(*) FROM observations o
          WHERE o.topic_key IS NOT NULL AND trim(o.topic_key) <> ''
            AND o.deleted_at IS NULL
            AND ifnull(o.project, '') = ?1
            AND {not_superseded}
          GROUP BY o.topic_key, o.project, o.scope
         HAVING COUNT(*) > 1"
    ))?;
    let groups = statement
        .query_map([project], |row| {
            Ok((
                (row.get::<_, String>(0)?, row.get::<_, String>(1)?),
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    Ok(groups)
}

/// The relations that join a memory to itself, and the memories a chain of
/// judged `supersedes` makes supersede themselves.
///
/// Both hide what they name: `not_superseded` hides every target of a judged
/// supersedes, so a self-pair hides its only memory and a cycle hides every
/// memory in it, from search, from the context block and from the prompt hint.
/// Counted apart because the repair differs — one relation to answer
/// `not_conflict` on, against one pair in a chain.
fn supersession_cycles(connection: &Connection) -> Result<(i64, i64), rusqlite::Error> {
    // Judged `supersedes` only, because that pair is the one that hides
    // something: a pending row hides nothing until somebody judges it, and a
    // self-pair answered with any other verb hides nothing at all. Counting
    // those would report a store as unhealthy for carrying a row that cannot
    // hurt it.
    let self_pairs: i64 = connection.query_row(
        &format!(
            "SELECT COUNT(*) FROM memory_relations
              WHERE source_id = target_id
                AND relation = '{RELATION_SUPERSEDES}'
                AND judgment_status = '{JUDGMENT_STATUS_JUDGED}'"
        ),
        [],
        |row| row.get(0),
    )?;
    let cycles: i64 = connection.query_row(
        &format!(
            // A self-pair is the other number, so its own edge does not seed a
            // walk: counting it in both would report one row as two findings.
            "WITH RECURSIVE chain(start, sync_id) AS (
                 SELECT source_id, target_id FROM memory_relations
                  WHERE relation = '{RELATION_SUPERSEDES}'
                    AND judgment_status = '{JUDGMENT_STATUS_JUDGED}'
                    AND source_id <> target_id
                 UNION
                 SELECT c.start, r.target_id FROM memory_relations r
                   JOIN chain c ON r.source_id = c.sync_id
                  WHERE r.relation = '{RELATION_SUPERSEDES}'
                    AND r.judgment_status = '{JUDGMENT_STATUS_JUDGED}'
                    AND r.target_id <> c.sync_id
             )
             SELECT COUNT(DISTINCT start) FROM chain WHERE sync_id = start"
        ),
        [],
        |row| row.get(0),
    )?;
    Ok((self_pairs, cycles))
}

/// The kinds this store holds that no filtered search can name, with how many
/// memories carry each, commonest first.
///
/// Read as every distinct kind and then filtered through
/// [`crate::memory::rules::is_searchable_kind`], rather than written as a `NOT
/// IN` list in the SQL. The list of kinds is one list, and a second copy here is
/// how it would come to disagree with the door that writes them — which is the
/// mistake `REVIEW_WINDOWS` made with a third hand-written copy of three names.
fn unsearchable_kinds(connection: &Connection) -> Result<Vec<(String, i64)>, rusqlite::Error> {
    let mut statement = connection.prepare(
        "SELECT type, COUNT(*) FROM observations WHERE deleted_at IS NULL GROUP BY type",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
    })?;
    let mut found = Vec::new();
    for row in rows {
        let (kind, count) = row?;
        if !crate::memory::rules::is_searchable_kind(&kind) {
            found.push((kind, count));
        }
    }
    found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    Ok(found)
}

/// A version row no memory of this store owns. A soft-deleted memory still has
/// its row, so its history is not an orphan.
const ORPHAN_VERSION_PREDICATE: &str = "NOT EXISTS (SELECT 1 FROM observations WHERE observations.sync_id = observation_versions.observation_sync_id)";

fn orphan_version_count(connection: &Connection) -> Result<i64, rusqlite::Error> {
    connection.query_row(
        &format!("SELECT COUNT(*) FROM observation_versions WHERE {ORPHAN_VERSION_PREDICATE}"),
        [],
        |row| row.get(0),
    )
}

/// How many memories carry a hash that no longer describes their body.
///
/// Reads every live body, which is what makes it honest: the hash is derived
/// from the text and the only way to know they still agree is to take it again.
///
/// A memory with no hash at all is stale: a database adopted from an early
/// Engram schema gets the column added nullable and never filled, and reading it
/// as a non-null string dropped exactly those rows from the count.
fn stale_hash_count(connection: &Connection) -> Result<i64, rusqlite::Error> {
    let mut statement = connection
        .prepare("SELECT content, normalized_hash FROM observations WHERE deleted_at IS NULL")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    let mut stale = 0;
    for row in rows {
        let (content, hash) = row?;
        if hash.as_deref() != Some(normalize::normalized_hash(&content).as_str()) {
            stale += 1;
        }
    }
    Ok(stale)
}

/// What a check reports when its query failed, so it is not read as a pass.
///
/// An error is not an answer: turning one into zero is how a store that could
/// not be read came to be reported as one with nothing wrong. The severity is an
/// error for the reason the index checks give — a store that could not be
/// inspected has not passed — and the sentence says it did not run, which is not
/// the same as having found a fault.
fn could_not_run(code: &str, what: &str, error: &dyn std::fmt::Display) -> DoctorCheck {
    DoctorCheck::failed(code, format!("{what} could not be checked: {error}"))
}

/// The line for an index check that did not run because the file cannot be
/// written.
///
/// SQLite's FTS5 integrity check is a write, so a file opened read-only is a
/// check that cannot be made — and each check says so for itself. It used to be
/// enough that `store_writable` said it for all of them at once, and that is
/// still the sentence an unrestricted report carries; but a scoped request that
/// asked for one index check and not for `store_writable` came back with an
/// empty list, and an empty list reads as a pass (#687).
fn index_skipped(
    code: &str,
    what: &str,
    read_only: &Result<bool, rusqlite::Error>,
    path: &Path,
) -> DoctorCheck {
    match read_only {
        Ok(_) => could_not_run(
            code,
            what,
            &format!(
                "the database file {} is read-only, and the integrity check writes a row, so \
                 nothing can be told until it is writable",
                path.display()
            ),
        ),
        Err(error) => could_not_run(code, what, error),
    }
}

/// `PRAGMA integrity_check`'s rows, or the error SQLite answered instead.
///
/// Split out because it is the one check that has to run on a store the rest of
/// the report cannot read: on a malformed file the pragma is often the only
/// statement that answers, and its answer — a list of the damage, or the
/// "database disk image is malformed" error — is what the report needs.
fn integrity_verdict(connection: &Connection) -> Result<Vec<String>, rusqlite::Error> {
    let mut statement = connection.prepare("PRAGMA integrity_check")?;
    statement.query_map([], |row| row.get(0))?.collect()
}

/// `PRAGMA foreign_key_check`'s rows, typed.
fn foreign_key_violation_rows(
    connection: &Connection,
) -> Result<Vec<ForeignKeyViolation>, rusqlite::Error> {
    let mut statement = connection.prepare("PRAGMA foreign_key_check")?;
    statement
        .query_map([], |row| {
            Ok(ForeignKeyViolation {
                table: row.get(0)?,
                row_id: row.get(1)?,
                parent: row.get(2)?,
                foreign_key_index: row.get(3)?,
            })
        })?
        .collect()
}

/// A report for a store nothing could read, from whatever was still readable.
///
/// The counts are `-1` rather than `0` for the reason the index counts already
/// use that sentinel: a store whose rows nobody could count is not a store with
/// none, and a report saying zero would be read as an empty one.
fn unreadable_store(
    journal_mode: String,
    busy_timeout_ms: i64,
    schema_version: i32,
    checks: Vec<DoctorCheck>,
    issues: Vec<String>,
    integrity_check: Option<Vec<String>>,
    search: crate::memory::model::SearchConfig,
) -> DoctorReport {
    DoctorReport {
        healthy: !checks
            .iter()
            .any(|check| !check.ok && check.severity == DoctorSeverity::Error),
        search,
        version: crate::build_info::version().to_owned(),
        schema_version,
        schema_supported: SCHEMA_VERSION,
        checks,
        integrity_check,
        foreign_key_violations: None,
        observation_fts_ok: None,
        prompt_fts_ok: None,
        observations: -1,
        observation_fts_rows: -1,
        prompts: -1,
        prompt_fts_rows: -1,
        pending_mutations: -1,
        journal_mode,
        busy_timeout_ms,
        issues,
    }
}

/// What `doctor` says about the model, from the setting and the status gathered
/// for it.
///
/// Split out of the pass because it is the one check an installation can answer
/// before anybody has saved a memory: whether the model this build pins is
/// installed and verified is a fact about the installation, not about a store.
/// The install scripts ask `doctor` exactly that on a fresh prefix — a cold
/// install has no database yet — and it is also what a report without a store
/// carries.
///
/// The setting and the status are arguments rather than a `StoreConfig` because
/// the report carries both as fields: read a second time here, the check could
/// describe a different run than the `search` object beside it.
fn semantic_model_check(semantic_search: bool, status: &crate::semantic::Status) -> DoctorCheck {
    if !semantic_search {
        return DoctorCheck::noted(
            "semantic_model",
            "semantic search is turned off by the semantic_search setting, so the model is not looked for",
        );
    }
    match status {
        status @ crate::semantic::Status::Verified(_) => {
            DoctorCheck::noted("semantic_model", status.explain())
        }
        status => DoctorCheck::warned("semantic_model", status.explain()),
    }
}

/// The search a store at `config` would run under, as the facts a report and a
/// benchmark both need.
///
/// `status` and `vectors` are passed in rather than read here: `doctor_run` has
/// already gathered them for the checks that describe them, and a second read
/// would let the report's fields and its prose describe two different runs —
/// which is the drift this object exists to end. A path with no store behind it
/// passes `None` for the coverage, and it is then absent rather than a zero
/// nobody counted.
fn search_config(
    config: &StoreConfig,
    semantic_search: bool,
    status: &crate::semantic::Status,
    vectors: Option<(i64, i64)>,
) -> crate::memory::model::SearchConfig {
    let (language, language_detected) = language_of(memory_language_for(config));
    crate::memory::model::SearchConfig {
        semantic_search,
        language: language.code().to_owned(),
        language_detected,
        model: match status {
            crate::semantic::Status::Verified(directory) => Some(directory.display().to_string()),
            _ => None,
        },
        vectors: vectors
            .map(|(covered, total)| crate::memory::model::VectorCoverage { covered, total }),
    }
}

/// The report `doctor` prints when there is no store to open at all.
///
/// A missing path is an answer, not a failed command, and it is not damage
/// either: an installation nobody has saved a memory in yet is what a fresh
/// install looks like, and the question the install scripts ask it — is this
/// binary's model the one it pins? — is answerable without a store. So the
/// store's absence is a note and `healthy` stays true, while a file that exists
/// and will not open, or holds no Leteo schema, is an error and reaches
/// `unreadable_report` instead, because those open.
///
/// Nothing is created, and the counts are `-1` rather than `0`: a store that is
/// not there is not a store holding nothing. Before this, `doctor` made the
/// store it was asked about and called the result healthy (#513).
pub fn report_without_store(
    config: &StoreConfig,
    only: Option<&str>,
    error: &StoreError,
) -> DoctorReport {
    let path = &config.database_path;
    let want = |code: &str| only.is_none_or(|only| only == code);
    let missing = matches!(error, StoreError::NoStore { .. });
    let detail = if missing {
        format!(
            "there is no Leteo store at {}: nothing was read and nothing was created; the \
             first save makes one, and --data-dir names where an existing one is",
            path.display()
        )
    } else {
        format!(
            "{} could not be opened: {error}; nothing was read and nothing was created",
            path.display()
        )
    };
    let mut checks = vec![if missing {
        DoctorCheck::noted("store_readable", detail.clone())
    } else {
        DoctorCheck::failed("store_readable", detail.clone())
    }];
    let mut issues = Vec::new();
    if !checks[0].ok && checks[0].severity == DoctorSeverity::Error {
        issues.push(detail);
    }
    // Gathered whether or not `--check` asked for them: the report's `search`
    // object is there for every run, and the benchmark reads it to know what a
    // store it could not open would have searched under.
    let data_dir = config
        .database_path
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();
    let semantic_search = crate::settings::load(&data_dir).semantic_search();
    let status = crate::semantic::status(&data_dir, config.model_dir.as_deref());
    if want("semantic_model") {
        checks.push(semantic_model_check(semantic_search, &status));
    }
    if let Some(code) = only.filter(|code| !matches!(*code, "store_readable" | "semantic_model")) {
        checks.push(could_not_run(code, "the store", error));
    }
    unreadable_store(
        String::new(),
        0,
        0,
        checks,
        issues,
        None,
        search_config(config, semantic_search, &status, None),
    )
}

/// Bytes as the unit somebody compares against a file size.
///
/// A mebibyte is called a megabyte here because that is what every file manager
/// calls it, and the point of the number is to be recognised next to the size
/// of the database.
pub(super) fn describe_bytes(bytes: i64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    let bytes_as_float = bytes as f64;
    if bytes_as_float >= MIB {
        format!("{:.1} MB", bytes_as_float / MIB)
    } else if bytes_as_float >= KIB {
        format!("{:.1} KB", bytes_as_float / KIB)
    } else {
        format!("{bytes} bytes")
    }
}

/// The id an import gives a row the file did not name.
///
/// A random id would make a resumed import write the row again: the only guard
/// against a duplicate is the sync id, so a row committed before a kill would
/// come back under a new one. Deriving it from the row and its place in the
/// file gives the same file the same ids on every run — and not from the
/// export's `id` column, which is unique only within the store that wrote it.
fn imported_sync_id(prefix: &str, position: usize, fields: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for field in fields {
        hasher.update(field.as_bytes());
        // A separator no field can contain, so `("ab", "c")` and `("a", "bc")`
        // are not one row.
        hasher.update([0_u8]);
    }
    hasher.update(position.to_le_bytes());
    format!("{prefix}-import-{}", hex::encode(&hasher.finalize()[..8]))
}

/// Leaves the write lock free after a batch that filled, because another follows.
///
/// SQLite has no lock queue: it hands the lock to whichever connection retries
/// next, and its busy handler backs off to a 100 ms step, so a gap shorter than
/// that is one a waiting writer misses again and again. Measured with a probe
/// beside the import, batches committed back to back and the probe sat out the
/// whole import, waiting for a lock that was free for microseconds between
/// them. A tenth of a second is the step. Only a full batch is followed by one:
/// a partial batch ends its table, and an import of a few rows pays nothing.
fn yield_after_batch(rows: usize) {
    if rows == IMPORT_BATCH_ROWS {
        std::thread::sleep(IMPORT_YIELD);
    }
}

/// The export's sessions, written in one batch.
fn import_sessions(
    tx: &Transaction<'_>,
    sessions: &[Session],
    max_length: usize,
    result: &mut ImportResult,
) -> Result<(), StoreError> {
    for session in sessions {
        // The id names a state file, so it is refused rather than cut — above,
        // before any row landed. The row keeps the spelling it arrived with:
        // the observations, prompts and tombstones of this file point at that
        // spelling.
        //
        // Bounded rather than refused: a file written before the bound existed
        // still has to come back, and every table is cut the same way so one
        // project does not split in two.
        let project = normalize::adopted_project(&session.project);
        let started_at = nonempty_or_now(&session.started_at);
        // The summary is read back in every `mem_context`, so the import door
        // applies the same redaction and bound the local and replicated doors
        // do. Without it a `<private>` span planted in a handwritten or older
        // export came back in every opening context.
        let summary = normalize::session_summary(session.summary.as_deref(), max_length);
        // A relative directory names whatever place the reader stands in, so
        // every local creator blanks it; the import door was the one that did
        // not, and the drift check then resolved it against wherever the agent
        // happened to run.
        let directory = crate::project::recordable_directory(&session.directory);
        // The repository the session was opened in, when the file says. An
        // export from before the column, or from a checkout with no origin,
        // says nothing, and nothing is not a claim.
        let remote = session.remote.trim();
        let remote = if remote.len() <= crate::project::REMOTE_MAX_BYTES {
            remote
        } else {
            ""
        };
        result.sessions_imported += tx.execute(
            "INSERT OR IGNORE INTO sessions
             (id, project, directory, started_at, ended_at, summary, remote)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                session.id,
                project,
                directory,
                started_at,
                session.ended_at,
                summary,
                remote
            ],
        )? as i64;
    }
    Ok(())
}

/// The export's memories, written in one batch.
fn import_observations(
    tx: &Transaction<'_>,
    observations: &[Observation],
    offset: usize,
    max_length: usize,
    result: &mut ImportResult,
) -> Result<(), StoreError> {
    for (index, observation) in observations.iter().enumerate() {
        let sync_id = if observation.sync_id.trim().is_empty() {
            imported_sync_id(
                "obs",
                offset + index,
                &[
                    &observation.session_id,
                    &observation.title,
                    &observation.content,
                    observation.created_at.as_str(),
                ],
            )
        } else {
            observation.sync_id.trim().to_owned()
        };
        // A title is one line and inside the published bound on every door.
        // This one stripped the private span and stopped there, so an export
        // could plant a newline followed by a bullet that a later listing
        // renders as if it were another memory.
        let title = normalize::title(&observation.title);
        let content =
            normalize::truncate_content(normalize::strip_private(&observation.content), max_length);
        let project = observation
            .project
            .as_deref()
            .map(normalize::adopted_project)
            .filter(|value| !value.is_empty());
        let scope = normalize::scope(&observation.scope);
        let topic_key = normalize::topic_key(observation.topic_key.as_deref());
        let created_at = nonempty_or_now(&observation.created_at);
        let updated_at = nonempty_or_now(&observation.updated_at);
        // The type is folded the same way the local and replicated doors fold
        // it. An export written by a build that stored the caller's word
        // verbatim — `manual`, `bug` — restores a memory filed where no filtered
        // search asks for it, which `doctor` then reports as an unhealthy store.
        // Reading the format back has to apply the rules writing it applies.
        let kind = normalize::kind(&observation.kind);
        result.observations_imported += tx.execute(
            "INSERT INTO observations
             (sync_id, session_id, type, title, content, tool_name, project, scope, topic_key,
              normalized_hash, revision_count, duplicate_count, last_seen_at, review_after,
              prompt_sync_id, directory, pinned, created_at, updated_at, deleted_at)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                    ?19, ?20, ?15, ?16, ?17, ?18
             WHERE NOT EXISTS (SELECT 1 FROM observations WHERE sync_id = ?1)
               AND NOT EXISTS (SELECT 1 FROM observation_deletions WHERE sync_id = ?1)",
            params![
                sync_id,
                observation.session_id,
                kind,
                title,
                content,
                observation.tool_name,
                project,
                scope,
                topic_key,
                normalize::normalized_hash(&content),
                observation.revision_count.max(1),
                observation.duplicate_count.max(1),
                observation.last_seen_at,
                observation.review_after,
                observation.pinned,
                created_at,
                updated_at,
                observation.deleted_at,
                observation.prompt_sync_id,
                normalize::directory(observation.directory.as_deref())
            ],
        )? as i64;
    }
    Ok(())
}

/// The export's superseded revisions, written in one batch.
fn import_observation_versions(
    tx: &Transaction<'_>,
    versions: &[ExportObservationVersion],
    max_length: usize,
    result: &mut ImportResult,
) -> Result<(), StoreError> {
    for version in versions {
        if version.observation_sync_id.trim().is_empty() || version.revision <= 0 {
            continue;
        }
        // The history of a memory a hard delete removed. The row itself is
        // refused by the insert below, but its earlier titles and bodies are
        // what a secret-filled revision lives in, and they would land here with
        // nothing to reach them — and become reachable the moment the memory
        // was saved again under the same id. The replication path asks the same
        // question of the same table; an import is a door like any other (#514).
        let deleted: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM observation_deletions WHERE sync_id = ?1)",
            [version.observation_sync_id.trim()],
            |row| row.get(0),
        )?;
        if deleted {
            continue;
        }
        let title = normalize::title(&version.title);
        let content =
            normalize::truncate_content(normalize::strip_private(&version.content), max_length);
        let replaced_at = nonempty_or_now(&version.replaced_at);
        result.observation_versions_imported +=
            crate::store::observations::snapshot_observation_version_tx(
                tx,
                version.observation_sync_id.trim(),
                version.revision,
                &title,
                &content,
                &replaced_at,
            )? as i64;
    }
    Ok(())
}

/// The export's prompts, written in one batch.
fn import_prompts(
    tx: &Transaction<'_>,
    prompts: &[Prompt],
    offset: usize,
    max_length: usize,
    result: &mut ImportResult,
) -> Result<(), StoreError> {
    for (index, prompt) in prompts.iter().enumerate() {
        let sync_id = if prompt.sync_id.trim().is_empty() {
            imported_sync_id(
                "prompt",
                offset + index,
                &[
                    &prompt.session_id,
                    &prompt.content,
                    prompt.created_at.as_str(),
                ],
            )
        } else {
            prompt.sync_id.trim().to_owned()
        };
        let content =
            normalize::truncate_content(normalize::strip_private(&prompt.content), max_length);
        let project = normalize::adopted_project(&prompt.project);
        let created_at = nonempty_or_now(&prompt.created_at);
        result.prompts_imported += tx.execute(
            "INSERT INTO prompts (sync_id, session_id, content, project, created_at)
             SELECT ?1, ?2, ?3, ?4, ?5
             WHERE NOT EXISTS (SELECT 1 FROM prompts WHERE sync_id = ?1)
               AND NOT EXISTS (SELECT 1 FROM prompt_deletions WHERE sync_id = ?1)",
            params![sync_id, prompt.session_id, content, project, created_at],
        )? as i64;
    }
    Ok(())
}

/// The export's prompt tombstones, written in one batch.
fn import_prompt_tombstones(
    tx: &Transaction<'_>,
    tombstones: &[crate::memory::model::PromptTombstone],
    result: &mut ImportResult,
) -> Result<(), StoreError> {
    for tombstone in tombstones {
        let sync_id = tombstone.sync_id.trim();
        if sync_id.is_empty() {
            continue;
        }
        let project = tombstone
            .project
            .as_deref()
            .map(normalize::adopted_project)
            .unwrap_or_default();
        result.prompt_tombstones_imported += tx.execute(
            "INSERT OR IGNORE INTO prompt_deletions (sync_id, session_id, project, deleted_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                sync_id,
                tombstone.session_id,
                project,
                nonempty_or_now(&tombstone.deleted_at)
            ],
        )? as i64;
    }
    Ok(())
}

/// The export's memory tombstones, written in one batch.
///
/// The row a hard delete removed is not in the file, so the tombstone is the
/// only thing that can say the memory was deleted on purpose. Importing it is
/// what makes a restore of an older file refuse the row instead of bringing it
/// back; `import_observations` and `import_observation_versions` are the two
/// readers of the table.
fn import_observation_tombstones(
    tx: &Transaction<'_>,
    tombstones: &[crate::memory::model::ObservationTombstone],
    result: &mut ImportResult,
) -> Result<(), StoreError> {
    for tombstone in tombstones {
        let sync_id = tombstone.sync_id.trim();
        if sync_id.is_empty() {
            continue;
        }
        result.observation_tombstones_imported += tx.execute(
            "INSERT OR IGNORE INTO observation_deletions (sync_id, deleted_at)
             VALUES (?1, ?2)",
            params![sync_id, nonempty_or_now(&tombstone.deleted_at)],
        )? as i64;
    }
    Ok(())
}

/// The export's judged graph, written in one batch.
fn import_relations(
    tx: &Transaction<'_>,
    relations: &[Relation],
    max_length: usize,
    result: &mut ImportResult,
) -> Result<(), StoreError> {
    for relation in relations {
        let sync_id = relation.sync_id.trim();
        let source_id = relation.source_id.trim();
        let target_id = relation.target_id.trim();
        // A pair that joins a memory to itself is refused at the doors that
        // write relations, so an export holding one came from a build that did
        // not: dropped and counted, like a relation whose ends are not here,
        // rather than restored into a store where it would hide the memory it
        // names.
        if sync_id.is_empty() || source_id.is_empty() || target_id.is_empty() {
            result.relations_skipped += 1;
            continue;
        }
        if source_id == target_id {
            result.relations_skipped += 1;
            continue;
        }
        // The same rules the local and replicated doors apply to a judged
        // relation: an out-of-range confidence is stored as no confidence, and
        // both texts are redacted and bounded. `judge_relation` and
        // `apply_relation_tx` already did this; an import could put back
        // whatever a handsomer file held.
        let confidence = relation
            .confidence
            .filter(|value| crate::memory::rules::is_confidence(*value));
        let reason = normalize::judgment_text(relation.reason.as_deref(), max_length);
        let evidence = normalize::judgment_text(relation.evidence.as_deref(), max_length);
        let inserted = tx.execute(
            &format!(
                "INSERT INTO memory_relations ({RELATION_INSERT_COLUMNS})
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14
             WHERE NOT EXISTS (SELECT 1 FROM memory_relations WHERE sync_id = ?1)
               AND EXISTS (SELECT 1 FROM observations WHERE sync_id = ?2)
               AND EXISTS (SELECT 1 FROM observations WHERE sync_id = ?3)"
            ),
            params![
                sync_id,
                source_id,
                target_id,
                relation.relation,
                reason,
                evidence,
                confidence,
                relation.judgment_status,
                relation.marked_by_actor,
                relation.marked_by_kind,
                relation.marked_by_model,
                relation.session_id,
                nonempty_or_now(&relation.created_at),
                nonempty_or_now(&relation.updated_at),
            ],
        )? as i64;
        if inserted == 0 && !relation_is_present(tx, sync_id)? {
            result.relations_skipped += 1;
        } else {
            result.relations_imported += inserted;
        }
    }
    Ok(())
}
