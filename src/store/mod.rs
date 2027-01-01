use chrono::Utc;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;

use crate::{
    memory::model::{
        AddObservation, AddOutcome, AddOutcomeKind, AddPrompt, Candidate, CandidateOptions, Caveat,
        CaveatVerb, ConsolidateObservations, ConsolidateOutcome, DeferredRow, DeleteProjectResult,
        DeleteSessionResult, DoctorCheck, DoctorReport, DoctorSeverity, ExportData,
        ExportObservationVersion, ForeignKeyViolation, ImportResult, IndexRebuild,
        JudgeBySemanticParams, JudgeRelationParams, ListDeferredOptions, ListRelationsOptions,
        Listing, MemoryRef, MergeResult, Observation, ObservationVersion, PassiveCapture,
        PassiveCaptureResult, PendingPair, PendingSide, ProjectStats, ProjectSyncStatus, Prompt,
        PruneResult, Relation, RelationListItem, RelationStats, ReplacedContent,
        ReplayDeferredResult, SaveRelationParams, ScanOptions, ScanResult, SearchMode,
        SearchOptions, SearchResult, Session, SessionSummary, Stats, StoredHarnessPrompts,
        SyncMutation, SyncState, TimelineEntry, TimelineResult, UpdateObservation, UpdateOutcome,
    },
    memory::normalize,
};

/// How much better than an ordinary match the best hit must be.
///
/// Swept against a hundred and twenty prompt-to-memory pairs taken from a real
/// store, where the memory saved in the same session right after a prompt is
/// taken to be what that prompt was about. That is a proxy rather than a label,
/// but it comes from the data instead of from somebody's eye, and there are
/// enough of them to draw a curve:
///
/// | margin | fires | delivers the memory | of what it fires |
/// |--------|-------|---------------------|------------------|
/// | 1.0    | 100%  | 28%                 | 28%              |
/// | 1.4    |  69%  | 24%                 | 34%              |
/// | 1.6    |  52%  | 22%                 | 42%              |
/// | 2.0    |  33%  | 14%                 | 42%              |
/// | 2.5    |  19%  |  9%                 | 47%              |
///
/// 1.6 is the knee. It is no less accurate than 2.0 in what it chooses to say —
/// both are right about two times in five — and it says it half as often again,
/// so half the cases 2.0 threw away come back. Below 1.6 accuracy falls away
/// without buying much more reach, which is the point where a hint turns into
/// noise the agent learns to skip.
///
/// The ceiling is 28%: what the top three give with no test at all. That is the
/// limit of matching words rather than meanings, not of this number — a third
/// of the misses are a prompt written in Spanish against a memory written in
/// English, which no threshold can fix.
pub(crate) const RECALL_MARGIN: f64 = 1.6;

/// How many searchable words a prompt needs before the hint searches at all.
///
/// A one-word prompt is an acknowledgement or a command far more often than a
/// question: "dale", "continua", "hecho", "/login". It still ran the search,
/// and two common words clear a relative bar that means nothing for them. On
/// 2026-12-04, 120 real typed prompts of one or two searchable words, drawn
/// from a copy of a store in daily use and labelled before any of this ran by
/// the run that measured it (checked by nobody else), were replayed through
/// the prompt hook on that copy, cut back to each prompt's time:
///
/// ```text
///                     hint on the 109     bytes on       prompts with a subject
///                     with no subject     those 109      silenced where it spoke
///   no minimum (was)        30              8,613                 -
///   two                     22              6,532                 0
///   three                    0                  0                 5
/// ```
///
/// Three silences every prompt of two words, and five of those had a subject
/// the hint was answering, some of them rightly: "son 22 o 19 herramientas?"
/// named the memory that counts them. Two loses none of the eleven labelled
/// subjects, which is the bar this was chosen by, and drops a quarter of what
/// the hint said to prompts that asked for nothing.
pub(crate) const MIN_PROMPT_TERMS: usize = 2;

/// The looser bar the typed-search fallback keeps.
///
/// Only `nearest_observations` reads it. The per-prompt hint is decided by
/// `RECALL_MARGIN` alone, for the reason written in `prompt_matches`; it used
/// to apply this looser number to memories outside the opening block, and that
/// distinction is gone. The fallback is a different question -- somebody asked,
/// and the stage runs only after every stricter one found nothing -- so it
/// keeps the number it was built on.
pub(crate) const FALLBACK_RECALL_MARGIN: f64 = 1.2;

/// How much better than the ordinary a memory must score to be proposed as
/// something a save might contradict.
///
/// `find_candidates` gated on an absolute bm25 floor, and the note that stood
/// where this is now said why that could not work: bm25 grows with how many
/// terms a query has and how rare they are, so no fixed number means the same
/// thing for two different titles, and 399 of 400 real saves got the full three
/// proposals. It also said what was missing — a margin relative to the query,
/// the way `nearest_observations` does it — and that there was no label to
/// choose one against, since the only pairs on record were proposed by this
/// same finder while it compared its floor backwards.
///
/// The label is two sets neither of which this finder chose. The positives are
/// restatements of memories the store already holds, where the right answer is
/// known because it was built from it: sixty-six of them at two difficulties,
/// one dropping a word from the title and one keeping two words in three and
/// reversing them. The control is nineteen memories written about things the
/// project has never had anything to do with — a paella, the moons of Jupiter,
/// a slate roof — where the right answer is silence. Measured through this
/// crate on a copy of a real store, 1,712 memories in the project:
///
/// ```text
///                     restated found      off-domain memories
///                    reworded  rewritten   that got a proposal  proposals
///   absolute floor      92%       95%          19 of 19             57
///   median × 1.15       92%       95%          14 of 19             34
///   median × 1.25       91%       95%           9 of 19             17
///   median × 1.40       89%       94%           8 of 19             11
/// ```
///
/// 1.25 costs one restatement in sixty-six and takes forty of the fifty-seven
/// noise proposals with it. The noise is the expensive side: the skill tells an
/// agent to judge every candidate, so a memory about a paella was raising three
/// questions about git branch flow. When that was measured the skill also sent
/// those questions to the *user*, which is what made the noise unbearable
/// rather than merely wasteful; the verdicts are the agent's own now, and the
/// margin still earns its keep, because every proposal is a `mem_judge` call
/// and forty fewer of them is forty calls nobody makes.
///
/// It halves the noise rather than ending it, because every one of those
/// matches shared a word of the title and no margin can say *how much* of the
/// title was shared. The subject-coverage rule beside `find_candidates` is what
/// ends it: on the labelled set in `tools/memory-bench/conflict_corpus.py` the
/// margin alone still proposed something on all twenty-eight unrelated saves,
/// and with coverage none of them asks while all fourteen contradictions are
/// still found. The margin keeps its measured number — all fourteen survived it
/// — and coverage is what now decides which of the survivors is worth a
/// question.
const CANDIDATE_MARGIN: f64 = 1.25;

/// How many candidates the per-prompt hint scores before it judges any of them.
///
/// This is what "an ordinary match for this query" means: the floor is the
/// median of these, so the number of them decides where the floor lands. It is
/// a real optimum and not a plateau. Over 277 real prompts against a
/// leak-free label, held-out half:
///
/// ```text
///   depth    speaks   right
///      8      49.7%    6.3%
///     12      69.9%   18.2%
///     24      86.7%   31.5%
///     40      87.4%   24.5%
///    100      90.2%   25.9%
/// ```
///
/// Deeper is looser, because bm25 is negative and the tail of a candidate list
/// is close to zero: adding worse matches pulls the median toward zero, which
/// pulls the floor with it. The hint then speaks more and is right less.
///
/// It was `(limit * 8).max(24)`, which is the same 24 at today's limit of
/// three and a trap at any other. Naming five from a sample of 24 measures
/// *better* than naming three — 39.2% against 36.0% — but the old expression
/// would have deepened the sample to 40 at the same time and landed on 24.5%.
/// Somebody raising the limit would have watched the hint get worse and
/// concluded that naming more memories is what hurt. How many are named and
/// what an ordinary match looks like are two questions, and only one of them
/// is the caller's.
pub(crate) const RECALL_SAMPLE: usize = 24;

/// Longest question the widened retry will relax.
///
/// It runs one query per word it leaves out, so the cost is linear in the
/// question. Past a dozen words, omitting one relaxes almost nothing anyway.
const MAX_WIDENED_TERMS: usize = 12;
/// Fewest matches worth calling a distribution.
pub(crate) const MIN_RECALL_SAMPLE: usize = 3;

/// Every column an [`Observation`] is built from.
///
/// Expressions are aliased so the result set always exposes the plain column
/// name, which is what `map_observation` reads. Rows are mapped by name rather
/// than by position: a list this long was mapped by index until adding one
/// column silently shifted a neighbouring value onto the wrong field.
const OBSERVATION_COLUMNS: &str = "id, ifnull(sync_id, '') AS sync_id, session_id, type, title, content, tool_name, project, scope, topic_key, revision_count, duplicate_count, last_seen_at, review_after, prompt_sync_id, directory, pinned, created_at, updated_at, deleted_at";

/// The same columns, qualified for a join where bare names would be ambiguous.
///
/// `observations_fts` shares several column names with `observations`, so the
/// full-text search has to qualify them. The aliases keep the result set
/// identical to [`OBSERVATION_COLUMNS`], and a test holds the two in step.
const OBSERVATION_COLUMNS_JOINED: &str = "o.id, ifnull(o.sync_id, '') AS sync_id, o.session_id, o.type, o.title, o.content, o.tool_name, o.project, o.scope, o.topic_key, o.revision_count, o.duplicate_count, o.last_seen_at, o.review_after, o.prompt_sync_id, o.directory, o.pinned, o.created_at, o.updated_at, o.deleted_at";

/// Every column an [`ObservationVersion`] is built from.
const OBSERVATION_VERSION_COLUMNS: &str = "revision, title, content, replaced_at";

/// How many superseded revisions one observation keeps.
///
/// A bound rather than all of them: a topic key is revised for the life of a
/// project, and an unrevised store that keeps every intermediate body is a
/// store that grows without anyone asking it to. Twenty is deep enough to walk
/// back through a day's corrections — a real store's busiest topic key was
/// rewritten a handful of times — and small enough that the retention rule is
/// one the tests can drive past.
///
/// Applied on every insert by `store::observations::snapshot_observation_version_tx`,
/// which both the local write path and the replicated one call, so the number
/// governs both.
pub(crate) const OBSERVATION_VERSION_RETENTION: usize = 20;

/// The narrowings a listing query applies, and the values they bind.
///
/// Every listing in the store takes an optional project, and the obvious way to
/// serve both cases with one prepared statement is
/// `WHERE (?1 IS NULL OR project = ?1)`. It reads well, and it costs a full
/// table scan on every call — including the calls that do name a project and
/// could have been answered from `idx_obs_project` in microseconds.
///
/// SQLite chooses its plan when the statement is prepared, before it knows what
/// `?1` will be bound to. A column inside a disjunction with a parameter is
/// therefore not a usable index term at plan time, and the plan it settles on
/// is the one that works whichever way the parameter goes: `SCAN`. Binding a
/// project does not rescue it, because the decision was already made.
///
/// On a store of 3,587 memories that is 5.7 ms against 0.015 ms, and the
/// session-opening context pays it four times over — recent sessions, pinned,
/// recent observations, recent prompts.
///
/// So the clause is present or absent rather than conditional, which means
/// building the SQL per call. That gives up one prepared-statement shape for
/// two; SQLite's statement cache holds both, and each is a plan that can use an
/// index.
struct Narrowing<'a> {
    clauses: String,
    values: Vec<&'a dyn rusqlite::ToSql>,
}

impl<'a> Narrowing<'a> {
    fn new() -> Self {
        Self {
            clauses: String::new(),
            values: Vec::new(),
        }
    }

    /// `AND <column> = ?n` when there is a value, and nothing at all when there
    /// is not — never a clause that has to be true for every row.
    fn equals(&mut self, column: &str, value: Option<&'a impl rusqlite::ToSql>) {
        if let Some(value) = value {
            self.values.push(value);
            let index = self.values.len();
            self.clauses.push_str(&format!(" AND {column} = ?{index}"));
        }
    }

    /// `AND <column> <> ?n` when there is a value, and nothing when there is
    /// not. The mirror of [`Self::equals`], for the one query that has to leave
    /// a row out rather than pick rows in.
    fn not_equals(&mut self, column: &str, value: Option<&'a impl rusqlite::ToSql>) {
        if let Some(value) = value {
            self.values.push(value);
            let index = self.values.len();
            self.clauses.push_str(&format!(" AND {column} <> ?{index}"));
        }
    }

    /// A value every call binds, such as `LIMIT`. Returns its placeholder
    /// number, because that depends on how many narrowings came first.
    fn bind(&mut self, value: &'a dyn rusqlite::ToSql) -> usize {
        self.values.push(value);
        self.values.len()
    }

    fn clauses(&self) -> &str {
        &self.clauses
    }

    fn values(self) -> impl Iterator<Item = &'a dyn rusqlite::ToSql> {
        self.values.into_iter()
    }
}

/// What each column of a memory is worth when a query is scored.
///
/// Title, content, tool name, type, project, topic key — in the order the
/// index declares them. Written once because it was written three times, and a
/// ranking rule that lives in three places is one edit away from a search that
/// disagrees with the hint that answers the same question.
///
/// The body is worth half a title word, not a fifth of one, and that number is
/// the measured part. Bodies here average three thousand characters, so a long
/// memory matches a handful of an ordinary question's words by coincidence
/// alone, and bm25's length normalisation does not fully undo it: what the
/// weight does is stop a paragraph that happens to contain your words from
/// outranking a title that states them.
///
/// Over 253 real prompts against a leak-free label — the memories saved
/// earlier in the same session, marked by the clock rather than by bm25:
///
/// ```text
///   content weight   speaks   right   right when it speaks
///        1.0 (was)    87.0%   24.1%          27.7%
///        0.5          91.3%   34.0%          37.2%
///        0.25         91.7%   34.4%          37.5%
///        0.0          89.3%   14.6%          16.4%
/// ```
///
/// It wins while speaking *more*, so this is not a floor loosened in disguise:
/// it is right more often on the prompts it answers. And 0.0 is there to show
/// the shape — the body carries what no title says, and dropping it entirely
/// costs more than the weight ever bought. 0.25 measures a case better than
/// 0.5 out of 253; 0.5 is taken for standing further from that cliff.
///
/// Six words lifted from a body — the case this weight exists for — are
/// answered first 87.7% of the time at 0.5, against 86.8% at 1.0 and 85.5% at
/// 0.0. Six from a title, 98.6% against 98.2%. So nothing is traded away.
pub const BM25_WEIGHTS: &str = "5.0, 0.5, 0.0, 0.0, 0.0, 3.0";

/// The columns of `observations_fts`, in the order the index declares them and
/// `BM25_WEIGHTS` weighs them. A test reads the live table and holds this to it.
pub(crate) const OBSERVATION_INDEX_COLUMNS: [&str; 6] = [
    "title",
    "content",
    "tool_name",
    "type",
    "project",
    "topic_key",
];

/// An FTS5 column filter naming the columns `BM25_WEIGHTS` gives any weight.
///
/// A row matched only in a zero-weight column scores exactly `-0.0` under
/// `bm25()`, so it can be found but never ranked. Where a relative floor is
/// computed from the rows found, those rows drag the median to zero and every
/// one of them clears it: on a store of 40 `discovery` memories in project
/// `alpha`, none saying either word, the prompts `discovery` and `alpha` each
/// named three of them, and the sample's minimum, median and maximum were all
/// `-0.0`. Asked only of the weighted columns, the same prompts matched no row,
/// and a word from the bodies matched the same 24 rows at the same ranks.
///
/// Derived from the weights rather than listed, so a column that gains or loses
/// its weight gains or loses its place here in the same edit.
pub(crate) fn weighted_index_columns() -> String {
    let weighted: Vec<&str> = OBSERVATION_INDEX_COLUMNS
        .iter()
        .zip(BM25_WEIGHTS.split(','))
        .filter(|(_, weight)| {
            weight
                .trim()
                .parse::<f64>()
                .is_ok_and(|weight| weight > 0.0)
        })
        .map(|(column, _)| *column)
        .collect();
    format!("{{{}}}", weighted.join(" "))
}

/// Every column a [`Prompt`] is built from.
const PROMPT_COLUMNS: &str = "id, ifnull(sync_id, '') AS sync_id, session_id, content, ifnull(project, '') AS project, created_at";

/// The same columns, qualified for the full-text join.
const PROMPT_COLUMNS_JOINED: &str = "p.id, ifnull(p.sync_id, '') AS sync_id, p.session_id, p.content, ifnull(p.project, '') AS project, p.created_at";

/// Every column a [`Relation`] is built from.
const RELATION_COLUMNS: &str = "id, sync_id, ifnull(source_id, '') AS source_id, ifnull(target_id, '') AS target_id, relation, reason, evidence, confidence, judgment_status, marked_by_actor, marked_by_kind, marked_by_model, session_id, created_at, updated_at";

/// Every column a relation is written with, in the order `params!` must follow.
///
/// The read counterpart above has been shared since it was written; the write
/// side was spelled out twice — once where an import inserts a relation and
/// refuses to overwrite one, once where replication upserts it. The two
/// statements differ on purpose and should not be merged, but the column list
/// is the one part that has to stay identical: adding a column to one and not
/// the other stores a relation with a field missing, and the fourteen
/// placeholders behind it make the mismatch silent rather than a syntax error.
const RELATION_INSERT_COLUMNS: &str = "sync_id, source_id, target_id, relation, reason, evidence, confidence, judgment_status, marked_by_actor, marked_by_kind, marked_by_model, session_id, created_at, updated_at";

/// Every column a [`SyncMutation`] is built from.
const SYNC_MUTATION_COLUMNS: &str = "seq, target_key, entity, entity_key, op, payload, source, ifnull(project, '') AS project, occurred_at, acked_at";

/// The version stamped into an export, and the only one an import accepts.
///
/// This describes the shape of the file, not the build that wrote it. It used
/// to be `CARGO_PKG_VERSION`, which meant the first version bump would have made
/// Leteo refuse both its own earlier exports and every Engram one — the two
/// formats are byte-compatible today only because the numbers happened to
/// coincide. Engram stamps this same value, so the interoperability is now
/// deliberate rather than accidental. Change it only when the format itself
/// changes in a way older readers cannot handle.
const EXPORT_FORMAT_VERSION: &str = "0.1.0";

/// The export formats this build can read, oldest first.
///
/// Engram moved its direct backup to `0.2.0` in v3.0.0: relations stopped
/// carrying a local `id`, and it added `prompt_tombstones`. Leteo reads both
/// shapes and still writes `0.1.0` — producing `0.2.0` is not this build's job.
/// A version outside this list is refused by name, so a future format fails
/// loudly rather than being half-read.
const READABLE_EXPORT_VERSIONS: [&str; 2] = ["0.1.0", "0.2.0"];

pub use crate::memory::rules::{
    RELATION_COMPATIBLE, RELATION_CONFLICTS_WITH, RELATION_NOT_CONFLICT, RELATION_RELATED,
    RELATION_SCOPED, RELATION_SUPERSEDES,
};

/// Memories asked about in one caveat lookup.
///
/// Each one costs two bound parameters — it may be either end of a relation —
/// and SQLite refuses a statement past 32766 of them. `leteo context --limit`
/// takes any number, so a project big enough would have turned the whole
/// opening context into an error about SQL variables. Four hundred keeps the
/// statement well inside the oldest limit anybody ships.
const CAVEAT_LOOKUP_CHUNK: usize = 400;

pub const JUDGMENT_STATUS_PENDING: &str = "pending";
pub const JUDGMENT_STATUS_JUDGED: &str = "judged";
pub const JUDGMENT_STATUS_ORPHANED: &str = "orphaned";

/// Every status a relation can carry, as `conflicts list --status` names it.
///
/// One list for the three constants and the command's parser, so a status the
/// store can write is always one the CLI can ask for, and a word outside the
/// three is a usage error instead of a filter that matches nothing (#516).
pub const JUDGMENT_STATUSES: [&str; 3] = [
    JUDGMENT_STATUS_PENDING,
    JUDGMENT_STATUS_JUDGED,
    JUDGMENT_STATUS_ORPHANED,
];

/// The statuses a deferred mutation can carry in its `apply_status` column.
///
/// An applied row is deleted rather than kept as `applied`, so these two are the
/// only values `sync_deferred_mutations` holds. The list is what
/// `conflicts deferred --status` accepts.
pub const DEFERRED_APPLY_DEFERRED: &str = "deferred";
pub const DEFERRED_APPLY_DEAD: &str = "dead";
pub const DEFERRED_APPLY_STATUSES: [&str; 2] = [DEFERRED_APPLY_DEFERRED, DEFERRED_APPLY_DEAD];

/// The judgment statuses the replication journal carries.
///
/// The live path journals a relation where a verdict is recorded —
/// `judge_relation_tx` is the only writer that reaches
/// `enqueue_relation_if_enrolled` — and a `pending` candidate stays on the
/// machine that proposed it, because the server requires the provenance a
/// verdict writes. The journal and the enrolment backfill both read this list,
/// so enrolling cannot queue a state the live path never would.
pub const JOURNALED_JUDGMENT_STATUSES: [&str; 1] = [JUDGMENT_STATUS_JUDGED];

pub const LOCAL_SYNC_TARGET: &str = "local";
/// Days an acknowledged journal row is kept before it is pruned.
const ACKED_MUTATION_RETENTION_DAYS: i64 = 7;
/// Deferred relation mutations retried per explicit replay.
const DEFERRED_REPLAY_BATCH: i64 = 50;
/// Attempts after which a deferred relation mutation is retired as dead.
const DEFERRED_DEAD_THRESHOLD: i64 = 5;

/// What a delete would remove, live rows and tombstones apart.
///
/// One shape for a session and for a project, because the rule is the same for
/// both and the terminal's confirmation is where it broke: the number on a
/// confirmation is the number that goes. A soft delete leaves a tombstone and
/// only touches what is live, so `erased` is zero; a hard delete erases the
/// tombstones as well, and those rows are the ones somebody could still have
/// recovered.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeleteCounts {
    pub live: i64,
    pub erased: i64,
    pub sessions: i64,
    pub prompts: i64,
}

impl DeleteCounts {
    /// Everything a hard delete removes.
    pub fn total_memories(&self) -> i64 {
        self.live + self.erased
    }
}

#[derive(Debug, Clone)]
pub struct StoreConfig {
    pub database_path: PathBuf,
    /// How long a writer waits for whoever holds the lock before giving up.
    ///
    /// Five seconds for everything that is not a hook. A hook sets its own,
    /// because it is the one caller with somebody standing over it: see
    /// `HookEvent::store_wait`.
    pub busy_timeout: Duration,
    pub max_observation_length: usize,
    pub max_context_results: usize,
    pub max_search_results: usize,
    pub dedupe_window: Duration,
    /// A directory to look for the semantic model in before anywhere else.
    ///
    /// From `LETEO_MODEL_DIR` unless a caller sets it; see
    /// [`crate::semantic::locations`] for the rest of the list, which is the only
    /// place the order is written.
    pub model_dir: Option<PathBuf>,
    /// The language this connection stems the memories it writes in.
    ///
    /// `None` reads the memory-writing setting beside the database, which is
    /// what every caller but a test wants. See [`crate::stemming`].
    pub memory_language: Option<crate::settings::Interface>,
    /// Whether `busy_timeout` is a deadline for the whole process rather than a
    /// fresh wait for each statement.
    ///
    /// A hook sets this. Its budget is the time its agent will wait before
    /// killing it, and an event that writes twice — a session created and then
    /// a prompt, or one learning after another — must not spend that budget
    /// twice. Every other caller keeps the per-statement meaning the MCP server
    /// has always had, so nothing but a hook changes.
    pub single_busy_budget: bool,
    /// Whether a write makes the vector for what it wrote.
    ///
    /// A hook sets this off. Its budget is what its agent will wait before
    /// killing it, and loading a 13 MB model and running it inside that budget
    /// is work the backfill can do afterwards with nobody waiting — the memory
    /// is written either way, and a hook that ran out of time would lose the
    /// write for a vector. Every other caller keeps it on: the MCP server is
    /// long-lived and embeds in the background, and a one-shot command that
    /// writes a memory was asked to write that memory.
    ///
    /// What fills the vectors of what a hook wrote, for somebody who runs the
    /// CLI and no MCP server: the background backfill of `leteo mcp serve`, or
    /// `leteo doctor --repair`, which is the command that says "do it now".
    pub embed_on_write: bool,
}

impl StoreConfig {
    pub fn new(database_path: impl Into<PathBuf>) -> Self {
        Self {
            database_path: database_path.into(),
            busy_timeout: Duration::from_secs(5),
            max_observation_length: 50_000,
            max_context_results: 20,
            max_search_results: 20,
            dedupe_window: Duration::from_secs(15 * 60),
            model_dir: crate::semantic::explicit_dir(),
            memory_language: None,
            single_busy_budget: false,
            embed_on_write: true,
        }
    }

    pub fn in_data_dir(data_dir: impl AsRef<Path>) -> Self {
        Self::new(data_dir.as_ref().join("leteo.db"))
    }
}

impl StoreError {
    /// Whether this is another writer holding the lock rather than a failure.
    ///
    /// The one store error with a next step: the call did not happen, nothing
    /// is half-written, and doing it again in a moment is the whole of the
    /// remedy. Every other `Database` error is the store being broken, which is
    /// not something a caller can retry its way out of.
    /// What a busy store means, for whoever is reading.
    ///
    /// Three surfaces say it and each said something different: the tool
    /// surface named `store_busy` and a next step, the hooks printed whatever
    /// SQLite said, and the command line handed a person `Error code 5:
    /// database is locked` three times over with a cause chain. That last one
    /// is the prose of a corrupt file, about a store another process was merely
    /// writing to.
    ///
    /// One sentence, so the three agree. The fact behind it is the same
    /// everywhere: the call did not happen, nothing is half-written, and doing
    /// it again in a moment is the whole of the remedy.
    /// What to do when a subagent's learnings could not be written down.
    ///
    /// Beside `BUSY_ADVICE` because it is the same fact with a different
    /// remedy: there, call again; here, the caller has to call something else,
    /// with words only it still holds.
    pub const CAPTURE_RETRY: &'static str = "Leteo could not keep this subagent's learnings: another process was writing to the store. That text is gone with the subagent unless you send it — call mem_capture_passive with the subagent's final message.";

    /// The same loss said out loud, whatever refused the write — and whatever
    /// was kept before it did.
    ///
    /// A busy store is the one cause a retry mends. Since #202 it is also the
    /// one cause whose text is not lost at all: the hook writes the capture to
    /// the spool beside the database and a later open replays it, so `spooled`
    /// is the difference between "send it again" and "nothing to do". A capture
    /// that stopped part way has already committed the learnings before the one
    /// that failed, so `saved` is said rather than claiming the whole text is
    /// gone — each learning is its own transaction, and there is nothing to
    /// roll back.
    pub fn capture_lost(&self, saved: usize, spooled: bool) -> String {
        let kept = match saved {
            0 => String::new(),
            1 => "One learning was stored before it stopped. ".to_owned(),
            saved => format!("{saved} learnings were stored before it stopped. "),
        };
        if spooled {
            let kept_for_later = if saved == 0 {
                "It is kept for later"
            } else {
                "The rest are kept for later"
            };
            return format!(
                "Leteo could not store this subagent's learnings yet, because another process is \
                 writing to the store. {kept}{kept_for_later} and stored when the store is free; \
                 nothing to do."
            );
        }
        if self.is_busy() {
            if saved == 0 {
                return Self::CAPTURE_RETRY.to_owned();
            }
            return format!(
                "Leteo could not keep the rest of this subagent's learnings: another process was \
                 writing to the store. {kept}What is left is gone with the subagent unless you \
                 send it — call mem_capture_passive with the subagent's final message."
            );
        }
        format!(
            "Leteo could not keep this subagent's learnings: {self}. {kept}That text is gone with \
             the subagent, and sending it again will fail the same way until this is fixed — run \
             `leteo doctor`."
        )
    }
    pub const BUSY_ADVICE: &'static str = "another process is writing to the store, so this did nothing and nothing was half-written; try again in a moment";

    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Database(rusqlite::Error::SqliteFailure(failure, _))
                if matches!(
                    failure.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                )
        )
    }
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database path must be absolute: {0}")]
    RelativeDatabasePath(PathBuf),
    /// A store that is not there, and was not created because nothing asked.
    ///
    /// Before this, every open created the directory and the database, so a
    /// read in a mistyped data directory answered `[]` against a store it had
    /// just made, and `leteo.db` emptied by an editor was filled with a fresh
    /// schema and reported healthy (#513). The sentence names the path, the
    /// two things that did not happen, and the two ways to get a store: a
    /// command that writes, or `--data-dir` naming the one that is already
    /// there.
    #[error(
        "no Leteo store at {}: nothing was read and nothing was created; a command that writes, or `leteo setup`, makes one, and --data-dir names where an existing one is",
        path.display()
    )]
    NoStore { path: PathBuf },
    #[error("session not found: {0}")]
    SessionNotFound(String),
    /// An ended session cannot be ended again with a summary.
    ///
    /// `leteo session-end` on a session that had already ended overwrote the
    /// summary and exited 0, so a stop hook or a second run silently replaced
    /// what the first one recorded (#516). Ending again without a summary stays
    /// idempotent, because that is what a stop hook does when it runs twice.
    #[error(
        "session {0} has already ended, and its summary is kept as written; start a new session, or call this without --summary"
    )]
    SessionAlreadyEnded(String),
    #[error("observation not found: {0}")]
    ObservationNotFound(i64),
    #[error("search query cannot be empty")]
    EmptySearch,
    /// A query longer than the store will tokenise.
    ///
    /// The raw query string had no bound at all, so a pasted log was tokenised
    /// whole and the strict stage built a conjunction with one term per distinct
    /// word. The cap and the measurement behind it are in
    /// `search::MAX_QUERY_BYTES`; this is the refusal, and it names both numbers
    /// because "too long" without the ceiling leaves a caller guessing at the
    /// next attempt. Its own error code (`query_too_long`) rather than
    /// `invalid_search`, so a refusal a caller can fix by trimming is not
    /// confused with the empty query that is a different mistake.
    #[error("search query is {bytes} bytes, over the {cap}-byte maximum")]
    QueryTooLong { bytes: usize, cap: usize },
    #[error("relation not found: {0}")]
    RelationNotFound(String),
    #[error(
        "invalid relation verb {given:?}; expected one of {}",
        crate::memory::rules::RELATION_VERBS.join(", ")
    )]
    InvalidRelationVerb { given: String },
    /// Two memories that do not belong to the same project.
    ///
    /// It said "cross-project relations are not allowed" and nothing else, so
    /// the caller was told the claim was refused and not which of the two ends
    /// was the odd one — with a pair of opaque sync ids in hand, that is a
    /// refusal nobody can act on. Naming both projects is the whole of the next
    /// step: either the wrong memory was named, or one of them is filed in the
    /// wrong place.
    #[error(
        "a relation joins two memories of one project, and these are in {source_project} and {target_project}"
    )]
    CrossProjectRelation {
        source_project: String,
        target_project: String,
    },
    #[error("project not found: {0}")]
    ProjectNotFound(String),
    /// A mutating call asserted a project and the memory is filed elsewhere.
    ///
    /// Ids travel across projects — `mem_search` with `all_projects`, the
    /// elsewhere-count retry — so an agent in one repository can hold another
    /// repository's id and revise, pin or delete it by mistake. The four
    /// mutating tools take an `expected_project` for that reason and this is
    /// the refusal when it does not match. Both projects are named because
    /// either the id was wrong or the memory is filed somewhere unexpected, and
    /// only the caller can tell which.
    #[error(
        "observation {id} belongs to {actual}, and expected_project says {expected}; nothing was changed"
    )]
    ProjectMismatch {
        id: i64,
        expected: String,
        actual: String,
    },
    /// A revision would put two live memories under one topic key.
    ///
    /// A key is a memory's identity for a later save: the revision lookup
    /// revises whichever live holder it reaches first, so a second live holder
    /// makes the other unreachable by its own key for good. The holder is
    /// named because naming it is the whole next step — revise that memory, or
    /// write this one under a key of its own.
    #[error(
        "topic key {topic_key:?} is already held by memory {holder} in this project; revise that memory, or write this one under a key of its own"
    )]
    TopicKeyHeld { topic_key: String, holder: i64 },
    #[error("session {0} still has {1} observation(s)")]
    SessionHasObservations(String, i64),
    #[error("prompt not found: {0}")]
    PromptNotFound(i64),
    /// The memory is there and it is deleted, which is not the same as absent.
    ///
    /// Five doors refused a soft-deleted memory with `observation_not_found` —
    /// the same words an id that never existed gets — while
    /// `mem_get_observation` handed the same id back with `state: deleted`. So
    /// the store knew the difference and said it in one place out of six. An
    /// agent holding an id from a caveat or an earlier search reads "not found"
    /// as its own mistake and stops, when what happened is somebody deleted it
    /// and the body is still there to read.
    ///
    /// What it says about the way back was wrong, and wrong in the direction
    /// this codebase names: it reported the nearest hopeful state rather than
    /// what happens. "Saving it again is what brings it back" — nothing brings
    /// it back. Both lookups a save does, the hash and the topic key, filter
    /// `deleted_at IS NULL`, so neither can see the deleted row; driven with
    /// the same title, the same body and the same topic key, the store ends
    /// with two rows, one dead under the old id and one live under a new one.
    /// An agent told this and holding an id from a caveat or an earlier search
    /// would follow the advice, get a different memory, and have no way to know
    /// the old id had not moved.
    #[error(
        "observation {id} was deleted on {deleted_at}; its body is still stored and the MCP tool mem_get_observation returns it, while no leteo command does, and saving the same thing again writes a new memory rather than restoring this one"
    )]
    ObservationDeleted { id: i64, deleted_at: String },
    /// A find/replace whose `find` is not in the stored body.
    ///
    /// Storing the body unchanged and reporting a revision would say an edit
    /// happened when none did, which is the failure the exact count exists to
    /// prevent. Its own code (`edit_not_found`) rather than the ambiguous one,
    /// because the two mistakes call for different next steps: this text is
    /// somewhere else, that text needs to be more specific.
    #[error("find is not in the stored body; nothing was changed")]
    EditNotFound,
    /// A find/replace whose `find` names more than one span.
    ///
    /// Replacing the first and leaving the rest is not what "replace" says, and
    /// which one was meant is the caller's to know, so nothing is changed and
    /// the count says how many there were. Its own code (`edit_ambiguous`)
    /// rather than the not-found one, for the reason above.
    #[error(
        "find matches {matches} times in the stored body; a find/replace edits exactly one span, so nothing was changed"
    )]
    EditAmbiguous { matches: usize },
    /// A merge was asked for with a source list it cannot act on.
    ///
    /// An empty list is a merge of nothing, and a repeated id would record two
    /// `supersedes` relations to one memory — a graph that reads as two
    /// separate merges. Its own code (`consolidation_sources`) rather than
    /// `invalid_params`, so a caller can tell this apart from the field-level
    /// refusals the protocol layer makes before the tool runs.
    #[error("cannot consolidate: {reason}")]
    ConsolidationSources { reason: String },
    /// A merge that would create or enlarge a group of memories sharing a key.
    ///
    /// A key names one live memory per project and scope, which is what makes a
    /// revision find the memory it revises; two of them make `doctor` report
    /// the store unhealthy and leave one of the pair unreachable by its own
    /// key. Which of the two is the memory and which is its twin is a judgment
    /// about what they say, so the merge refuses rather than choosing, and
    /// nothing is moved. Named keys, because "1 collision" leaves the caller to
    /// find it.
    ///
    /// The count is the groups *this* merge would create or grow, not every
    /// group the store holds: a pair an older build committed, or a hand edit,
    /// is `doctor`'s finding and not a reason to refuse a merge that touches
    /// nothing near it (#661).
    #[error(
        "merging into {project} would create or enlarge {collisions} topic key(s) holding more than one live memory ({keys}); change one memory's topic key or consolidate the pair, then merge again — nothing was moved"
    )]
    MergeTopicKeys {
        project: String,
        collisions: i64,
        keys: String,
    },
    #[error(
        "this database is at schema version {found}, but this build of Leteo understands {supported}; upgrade Leteo to open it"
    )]
    SchemaTooNew { found: i32, supported: i32 },
    /// A stamp from the numbering that existed before anything was released.
    ///
    /// Refused rather than migrated, and it is worth saying why the refusal
    /// survived migration 18 raising `SCHEMA_VERSION` past it. Those numbers
    /// stopped being *ambiguous* — below 18 a stamp can only be old — but they
    /// never became *safe*. The content of 0007 through 0017 lives in
    /// `BASELINE_AFTER_TABLES_SQL`, which runs only for a database stamped 0,
    /// so a store stamped 8 would be brought forward without ever receiving the
    /// migrations above its own number — it ran 0002 through 0008 and has never
    /// seen 0009 through 0017 — then stamped current and skipped by the fast
    /// path for ever. The one store in the world in that position
    /// was re-stamped by hand; a loud refusal is the right answer and a silent
    /// mis-stamp is not.
    #[error(
        "this database is at schema version {found}, from Leteo's pre-release numbering, and this build understands {supported}; those versions were folded into the baseline and cannot be migrated forward. Set PRAGMA user_version = 0 and open it with this binary again — adoption rebuilds the baseline — or start a fresh store and save what you still need. Re-stamping to {supported} or to 1 by hand would make it look current while it is still missing everything the migrations above {found} did"
    )]
    SchemaFromPreRelease { found: i32, supported: i32 },
    /// The file is Engram's, and Leteo has a command for that.
    ///
    /// Engram stamps `user_version = 1`, which is also the intermediate stamp
    /// Leteo writes right after the baseline before numbered migrations carry
    /// the file to `SCHEMA_VERSION` — so the version alone cannot tell the two
    /// apart and the shape has to. A finished Leteo store ends at
    /// `SCHEMA_VERSION`, not 1; the shape check still has to hold because a
    /// number is a thing anybody can write into a file. Without this, pointing
    /// any command at an Engram database ran migrations written for Leteo's
    /// baseline against Engram's tables and came back with
    /// `no such table: prompts`: an internal name, a SQLite error code, and no
    /// mention of the one command that exists for exactly this file.
    #[error(
        "this is an Engram database, not a Leteo one: it has `user_prompts` where Leteo has `prompts`. Take its memories over with `leteo import --from-engram --source <path>`, which copies them into a Leteo store and leaves this file alone"
    )]
    EngramDatabase,
    /// A caller asked for something the store cannot do — an empty name, an
    /// unknown check code, a value out of range.
    ///
    /// This used to be smuggled inside `rusqlite::Error::InvalidParameterName`,
    /// which made every such message read as "database error: Invalid parameter
    /// name: ...", blamed SQLite for the caller's mistake, and left the HTTP
    /// layer sniffing message prefixes to tell one case from another.
    #[error("{0}")]
    InvalidParameter(String),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

pub struct Store {
    connection: Connection,
    config: StoreConfig,
    /// The language this connection records a new memory under, resolved once
    /// at `open` from `config.memory_language` or the setting beside the
    /// database.
    ///
    /// Kept here rather than read back on demand because it is already fixed
    /// for the life of the connection: the stem triggers call the registered
    /// [`crate::stemming`] function, and that function answers this value and
    /// not whatever the settings file says later.
    memory_language: crate::settings::Interface,
    /// Whether the setting named no language, so each memory is recorded under
    /// the one its words are in. English in `memory_language` is then only the
    /// fallback, not a choice.
    detects_language: bool,
    /// What `open` had left of its budget once the schema pass was done. See
    /// [`Store::budget_left_after_opening`].
    budget_left_after_opening: Duration,
    /// When the whole process must have stopped waiting for another writer,
    /// for the callers that asked for one budget rather than one per statement.
    /// See [`StoreConfig::single_busy_budget`] and [`Store::wait_deadline`].
    process_deadline: Option<std::time::Instant>,
}

/// What an open is allowed to do to the file it is given.
///
/// Three behaviours that used to be one, and the one that became three
/// separate constructors rather than a boolean on `open`: a store somebody
/// asked to create, a store that has to be there already, and a store that is
/// to be reported on and not touched. `store::open_with` is the one body, so
/// the deadline, the language and the connection flags cannot drift apart
/// between them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Creation {
    /// Make the directory and the file when they are not there.
    Create,
    /// Refuse when there is no store, and never write a schema into one that
    /// holds none. Everything a real store needs — pragmas, migration — still
    /// happens.
    Existing,
    /// Open read-write but write nothing: no pragmas, no migration, no schema.
    Diagnose,
}

/// The language a new memory is recorded under, from the config or the setting
/// beside the database.
fn memory_language_for(config: &StoreConfig) -> Option<crate::settings::Interface> {
    config.memory_language.or_else(|| {
        crate::stemming::named_language(
            crate::settings::load_beside(&config.database_path)
                .language
                .as_deref(),
        )
    })
}

/// The language a new memory is recorded under, and whether it follows each
/// memory's words because the setting named none.
///
/// The store stems its writes with this and `doctor` reports it as two fields,
/// so it is written once: a second projection of the same `Option` is how a
/// report came to name a language the next save would not use.
fn language_of(named: Option<crate::settings::Interface>) -> (crate::settings::Interface, bool) {
    match named {
        Some(named) => (named, false),
        None => (crate::settings::Interface::default(), true),
    }
}

impl Store {
    /// The most results a search will return, whatever it was asked for.
    ///
    /// Exposed because a caller that asked for more has no other way to tell a
    /// clamp from an exhausted store: both come back as a short list.
    pub fn max_search_results(&self) -> usize {
        self.config.max_search_results
    }

    /// The ceiling on a context read, which `mem_timeline` publishes.
    ///
    /// Beside its sibling and not folded into it: the two happen to be twenty
    /// apiece, and a guard that reached for whichever accessor existed would
    /// pass on that coincidence rather than on the number it means. This
    /// repository has already paid for one of those — a context size of twenty
    /// agreed with `slim` by accident and hid a defect for months.
    pub fn max_context_results(&self) -> usize {
        self.config.max_context_results
    }

    /// The byte bound every stored body, summary, prompt and judgment text is
    /// held to. Exposed so a write surface can say how much the bound cut: the
    /// bound itself lives in one place, and a caller reporting it must not keep
    /// a second copy of the number.
    pub fn max_observation_length(&self) -> usize {
        self.config.max_observation_length
    }

    /// The language this connection records a new memory under.
    ///
    /// What [`crate::stemming`] registers on the connection, and so what
    /// `leteo_stem_language()` answers: when the setting names a language, a row
    /// written now is recorded under this, whatever language it is actually
    /// written in. When it names none this is English and says nothing about a
    /// row: see [`Store::detects_language`].
    pub fn memory_language(&self) -> crate::settings::Interface {
        self.memory_language
    }

    /// Whether a new memory is recorded under the language its words are in
    /// because the setting named none.
    pub fn detects_language(&self) -> bool {
        self.detects_language
    }

    pub fn open(config: StoreConfig) -> Result<Self, StoreError> {
        Self::open_with(config, Creation::Create)
    }

    /// Opens a store that already exists, and never brings one into being.
    ///
    /// A missing file, a path that is not a file, an SQLite file holding no
    /// Leteo schema: each is refused with [`StoreError::NoStore`] and none of
    /// them is created. This is what a command that only reads the store uses,
    /// so `leteo search` in a mistyped `--data-dir` answers "there is no store"
    /// instead of creating the directory and the database and returning `[]` —
    /// a confident empty result with the mistake now on disk (#513).
    ///
    /// An existing store is still migrated and still has its pragmas set: a
    /// read after an upgrade brings the schema forward the way it always has.
    /// What is refused is creation, not maintenance.
    pub fn open_existing(config: StoreConfig) -> Result<Self, StoreError> {
        Self::open_with(config, Creation::Existing)
    }

    /// Opens a store for diagnosis, writing nothing at all.
    ///
    /// `doctor` is the command people run when something is wrong, and it was
    /// the one that failed worst: a malformed page made the schema pass fail,
    /// so the command exited with an empty stdout and a line of SQLite's text
    /// while the store stayed unreadable (#513). This connection skips the
    /// schema pass entirely. It can read the store, run `PRAGMA integrity_check`
    /// and answer whether the file is writable; it cannot migrate it, and a
    /// diagnostic that migrated the store it was asked about would be writing
    /// while reporting.
    ///
    /// Used for `doctor` when the ordinary existing open refuses the store.
    /// Repairing is a write and opens through [`Store::open`], and a store the
    /// ordinary open accepts is diagnosed through it, in the shape every other
    /// command sees.
    pub fn open_diagnostic(config: StoreConfig) -> Result<Self, StoreError> {
        Self::open_with(config, Creation::Diagnose)
    }

    fn open_with(config: StoreConfig, creation: Creation) -> Result<Self, StoreError> {
        if !config.database_path.is_absolute() {
            return Err(StoreError::RelativeDatabasePath(config.database_path));
        }
        match creation {
            Creation::Create => {
                if let Some(parent) = config.database_path.parent() {
                    fs::create_dir_all(parent)?;
                }
            }
            // Before SQLite is given the path. `SQLITE_OPEN_READ_WRITE`
            // without `CREATE` refuses a missing file with "unable to open
            // database file", which names no path, and a path that is a
            // directory gets a permissions sentence on some platforms and not
            // on others.
            Creation::Existing | Creation::Diagnose => {
                if !config.database_path.is_file() {
                    return Err(StoreError::NoStore {
                        path: config.database_path,
                    });
                }
            }
        }
        // One deadline for the whole open, not one per thing that waits.
        //
        // `prepare` waits out another process converting the journal, and then
        // every statement after it waits again on `busy_timeout`. Given the
        // same number, those two spend it twice: a hook told it had two seconds
        // took four and a half against a held lock — two in the open, two in
        // the write — which is over the three seconds its agent allows before
        // killing it. So the second wait gets what the first one left.
        let deadline = std::time::Instant::now() + config.busy_timeout;
        let connection = match creation {
            Creation::Create => Connection::open(&config.database_path)?,
            // The flag this drops is the whole of one half of #513: with
            // `CREATE`, a mistyped path and an emptied file both became a store.
            Creation::Existing | Creation::Diagnose => Connection::open_with_flags(
                &config.database_path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE,
            )?,
        };
        connection.busy_timeout(config.busy_timeout)?;
        // Before the schema is prepared, not after: migration 21 stems the rows
        // that exist, and every trigger on `observations` calls these.
        let named = memory_language_for(&config);
        crate::stemming::register(&connection, named)?;
        match creation {
            Creation::Create => prepare(&connection, config.busy_timeout, &config.database_path)?,
            Creation::Existing => {
                prepare_existing(&connection, config.busy_timeout, &config.database_path)?
            }
            Creation::Diagnose => {}
        }
        let (memory_language, detects_language) = language_of(named);
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        connection.busy_timeout(left)?;
        Ok(Self {
            connection,
            memory_language,
            detects_language,
            process_deadline: config.single_busy_budget.then_some(deadline),
            config,
            budget_left_after_opening: left,
        })
    }

    /// How much of the open budget was left for the statements that follow.
    ///
    /// Kept because it is the only honest way to check the rule above. Timing
    /// the whole open instead measures the machine as much as the store: a
    /// budget spent once and a budget spent twice are one budget apart, and a
    /// loaded test runner stalls by more than that — which is how the guard for
    /// this failed three times over one session while the code was correct,
    /// once at 4.13 seconds against a bound of 3.6 that the same machine had
    /// cleared at 2.04 an hour earlier.
    ///
    /// This is the same fact without the clock in it. Against a lock somebody
    /// else holds, `prepare` spends time and what is left has to be *less* than
    /// the budget it started with; a stall only makes that more true, and the
    /// defect — a second full budget — makes it exactly equal.
    pub fn budget_left_after_opening(&self) -> Duration {
        self.budget_left_after_opening
    }

    /// Begins a transaction that is going to write.
    ///
    /// `BEGIN IMMEDIATE` takes the write lock up front. rusqlite's default is
    /// `BEGIN DEFERRED`, which starts as a reader and upgrades on its first
    /// write — and SQLite answers a failed upgrade with `SQLITE_BUSY`
    /// *without consulting the busy handler*, because blocking there could
    /// deadlock two readers that each want to upgrade. The five-second
    /// `busy_timeout` set in `open` therefore never applies to a deferred
    /// writer, and a second one fails instantly with "database is locked".
    ///
    /// Leteo is multi-writer by design: the MCP server, the HTTP server, the
    /// lifecycle hooks, the CLI and the background autosync thread all open the
    /// same file. Taking the lock at `BEGIN` is what makes the timeout mean
    /// what it says.
    pub(crate) fn write_transaction(&mut self) -> Result<Transaction<'_>, StoreError> {
        // A caller that asked for one budget for the whole process gets what is
        // left of it, so a second write cannot wait the full budget again.
        // `busy_timeout(0)` when the deadline has passed is the answer: fail
        // now, which is what "out of budget" means.
        if let Some(deadline) = self.process_deadline {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            self.connection.busy_timeout(left)?;
        }
        Ok(self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?)
    }

    /// The instant this process must stop waiting for another writer.
    ///
    /// A hook's budget belongs to the whole process, so this is the same
    /// instant every write is held to and what the drain at the end of the hook
    /// is bounded by. Every other caller keeps the per-statement meaning and
    /// answers with what a fresh wait would be given.
    pub fn wait_deadline(&self) -> std::time::Instant {
        self.process_deadline
            .unwrap_or_else(|| std::time::Instant::now() + self.config.busy_timeout)
    }

    /// The open connection, for callers that need to reach past the store's
    /// own vocabulary.
    ///
    /// Adoption is the one such caller: it attaches another database and moves
    /// rows across wholesale, which no typed method can express.
    pub(crate) fn connection(&self) -> &Connection {
        &self.connection
    }

    pub fn database_path(&self) -> &Path {
        &self.config.database_path
    }

    /// The directory the database, the settings and an installed model share.
    pub fn data_dir(&self) -> &Path {
        self.config.database_path.parent().unwrap_or(Path::new("."))
    }

    /// Points the store at another model directory, for a test that needs the
    /// directory to be the wrong one after the store is open.
    #[cfg(test)]
    pub(crate) fn set_model_dir_for_tests(&mut self, directory: Option<PathBuf>) {
        self.config.model_dir = directory;
    }

    /// The semantic model's directory as configured, for the surfaces that
    /// report on it.
    pub fn model_dir(&self) -> Option<&Path> {
        self.config.model_dir.as_deref()
    }
}

pub fn suggest_topic_key(kind: &str, title: &str, content: &str) -> String {
    normalize::suggest_topic_key(kind, title, content)
}

pub fn extract_learnings(text: &str) -> Vec<String> {
    normalize::extract_learnings(text)
}

fn sqlite_now() -> String {
    crate::timestamp::now()
}

fn nonempty_or_now(value: &str) -> String {
    let value = value.trim();
    if value.is_empty() {
        sqlite_now()
    } else {
        value.to_owned()
    }
}

fn sync_payload_is_deleted(deleted: bool, hard_delete: bool, deleted_at: Option<&str>) -> bool {
    deleted || hard_delete || deleted_at.is_some_and(|deleted_at| !deleted_at.trim().is_empty())
}

fn normalize_comparable_timestamp(value: &str) -> String {
    let value = value.trim();
    // One parser for every timestamp this store reads. What it knows is
    // compared as the instant it names — a zone-less `T` included, which used
    // to stay raw and beat a tombstone on the same day because `'T' > ' '`;
    // what it does not know stays raw, and the comparison is then the text one
    // it always was.
    crate::timestamp::parse(value)
        .map(crate::timestamp::format)
        .unwrap_or_else(|| value.to_owned())
}

fn ensure_session_tx(tx: &Transaction<'_>, id: &str) -> Result<(), StoreError> {
    let exists = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
        [id],
        |row| row.get::<_, bool>(0),
    )?;
    if exists {
        Ok(())
    } else {
        Err(StoreError::SessionNotFound(id.to_owned()))
    }
}

/// The first column of every row a one-parameter query returns.
///
/// Was two functions with byte-identical bodies, differing only in the type
/// they collected — which is what generics are for.
fn query_column<T: rusqlite::types::FromSql>(
    tx: &Transaction<'_>,
    sql: &str,
    value: &str,
) -> Result<Vec<T>, StoreError> {
    let mut statement = tx.prepare(sql)?;
    let rows = statement.query_map([value], |row| row.get(0))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(StoreError::from)
}

fn query_count(connection: &Connection, sql: &str) -> Result<i64, StoreError> {
    Ok(connection.query_row(sql, [], |row| row.get(0))?)
}

/// The SQL that gives a replication target a row before anything reads it.
///
/// Four call sites opened with the same statement, because every one of them
/// then reads or writes a column of that row and a missing row reads as "never
/// synced". One constant so the four cannot disagree about what an unsynced
/// target looks like.
const ENSURE_SYNC_TARGET: &str =
    "INSERT OR IGNORE INTO sync_state (target_key, lifecycle, updated_at)
     VALUES (?1, 'idle', datetime('now'))";

/// The `sync_state` row that tracks one project's own queue beside the
/// target's, named `<target>:<project>` — in practice `cloud:<project>`.
///
/// Queueing and the rename path both wrote this key by hand, and a status that
/// derived the key its own way would read a row nobody writes.
fn project_sync_target(target_key: &str, project: &str) -> String {
    format!("{target_key}:{}", normalize::project(project))
}

/// Marks every relation that pointed at a memory now permanently gone.
///
/// A hard delete leaves relations whose other end no longer exists. Four places
/// remove a memory for good — one by id, one with its session, one with its
/// project, one because a peer removed it — and each carried its own copy of
/// this statement. Four copies of a rule is three chances to forget it, and
/// forgetting it leaves a relation pointing into nothing.
fn orphan_relations_tx(tx: &Transaction<'_>, sync_id: &str) -> Result<(), StoreError> {
    if sync_id.is_empty() {
        return Ok(());
    }
    tx.execute(
        "UPDATE memory_relations SET judgment_status = 'orphaned',
             updated_at = datetime('now')
         WHERE source_id = ?1 OR target_id = ?1",
        [sync_id],
    )?;
    Ok(())
}

/// Marks the pending proposals a memory leaves behind when it changes project.
///
/// A relation joins two memories of one project — `validate_cross_project_guard`
/// refuses anything else — so moving one end somewhere else leaves a proposal
/// that `mem_judge` will decline for as long as the store exists. Measured, not
/// assumed: two memories in `leteo`, a pair proposed, one moved to `otro`, and
/// the judgment comes back "a relation joins two memories of one project, and
/// these are in leteo and otro". Nothing marked it, so it stayed `pending`,
/// counted forever in a queue nobody could ever empty.
///
/// The same mark a hard deletion uses, because the state is the same one: a
/// relation nothing can judge any more. Reusing the word keeps every
/// `!= 'orphaned'` in the crate correct — the replication export has one —
/// where a second word for the same state would be four places to forget it,
/// which is the reason [`orphan_relations_tx`] exists at all.
///
/// Only the **pending** ones, and that narrowing is the whole care of this
/// function. A judged cross-project verdict is still read: `caveats_for` does
/// not filter by project, so a `supersedes` recorded before the move still
/// hangs its caveat on the memory it overturned, and marking that orphaned
/// would take a real warning off six surfaces to tidy up a proposal.
fn strand_relations_tx(
    tx: &Transaction<'_>,
    sync_id: &str,
    project: &str,
) -> Result<(), StoreError> {
    if sync_id.is_empty() {
        return Ok(());
    }
    let cross_project_scopes = normalize::sql_scope_list(normalize::CROSS_PROJECT_SCOPES);
    tx.execute(
        &format!(
            "UPDATE memory_relations SET judgment_status = '{JUDGMENT_STATUS_ORPHANED}',
                 updated_at = datetime('now')
             WHERE judgment_status = '{JUDGMENT_STATUS_PENDING}'
               AND (source_id = ?1 OR target_id = ?1)
               AND ?2 <> ''
               AND EXISTS(
                     SELECT 1 FROM observations o
                      WHERE o.sync_id = CASE WHEN source_id = ?1 THEN target_id ELSE source_id END
                        AND ifnull(o.project, '') <> ''
                        AND o.project <> ?2
                        AND NOT (o.scope IN ({cross_project_scopes})
                                 AND EXISTS(
                                       SELECT 1 FROM observations m
                                        WHERE m.sync_id = ?1
                                          AND m.scope IN ({cross_project_scopes}))))"
        ),
        params![sync_id, project],
    )?;
    Ok(())
}

fn invalid_parameter(message: impl Into<String>) -> StoreError {
    StoreError::InvalidParameter(message.into())
}

fn validate_relation_verb(relation: &str) -> Result<(), StoreError> {
    if crate::memory::rules::is_relation_verb(relation) {
        Ok(())
    } else {
        Err(StoreError::InvalidRelationVerb {
            given: relation.to_owned(),
        })
    }
}

fn validate_optional_confidence(confidence: Option<f64>) -> Result<(), StoreError> {
    confidence.map_or(Ok(()), validate_confidence)
}

fn validate_confidence(confidence: f64) -> Result<(), StoreError> {
    if crate::memory::rules::is_confidence(confidence) {
        Ok(())
    } else {
        Err(invalid_parameter("confidence must be between 0.0 and 1.0"))
    }
}

/// The words of a title that say what the memory is about.
///
/// The candidate query used to split the title on whitespace and OR every word
/// of it, so a save asking "is this a contradiction?" was answered by whatever
/// shared "the", "de", "a" or "12". On the labelled set in
/// `tools/memory-bench/conflict_corpus.py` — fourteen real contradictions and
/// twenty-eight unrelated saves, half of each in Spanish — the old query
/// proposed a candidate for every one of the forty-two saves, 107 proposals of
/// which 13% were the contradiction the pair was labelled with.
///
/// A function word is not the subject of a title, and neither is a bare number:
/// "de" is in the Spanish and Portuguese lists of [`crate::stemming::STOP_WORDS`]
/// and "per" in the Italian one, which is why the union of the table is used
/// rather than a second list written here. One-character words are dropped by
/// length, because `a`, `y` and `o` are function words in several languages and
/// the table leaves them out rather than count them for one.
fn title_terms(title: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    title
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| word.chars().count() > 1)
        .map(str::to_lowercase)
        .filter(|word| !word.chars().all(|character| character.is_numeric()))
        .filter(|word| !stop_words().contains(word.as_str()))
        .filter(|word| seen.insert(word.clone()))
        .collect()
}

fn stop_words() -> &'static std::collections::HashSet<&'static str> {
    static WORDS: std::sync::OnceLock<std::collections::HashSet<&'static str>> =
        std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        crate::stemming::STOP_WORDS
            .iter()
            .flat_map(|(_, words)| words.iter().copied())
            .collect()
    })
}

/// How many of a saved title's words a candidate's title has to repeat.
///
/// One shared word is what made the old query useless, so a title of any length
/// needs two. Past that it is half the saved title, rounded up: a contradiction
/// restates the subject and substitutes the claim, so a title of six subject
/// words has to share three of them and a title of three has to share two.
/// Measured against the labelled set, this is what separates the two halves —
/// see `find_candidates` for the figures.
fn required_title_terms(terms: usize) -> usize {
    match terms {
        0 | 1 => terms,
        2 => 2,
        other => other.div_ceil(2),
    }
}

/// The words of a title that count as evidence of a shared subject.
///
/// A word of one or two characters stays in the search — it can only narrow
/// what comes back — and does not count as evidence. Two letters are as often a
/// preposition the language-detection table has no use for (`in`, `at`, `as`)
/// as a subject somebody really wrote (`go`, `gc`, `s3`), and on the labelled
/// set counting them made "Migrations are applied automatically at deploy" miss
/// the memory that says they are applied by hand: the two titles share
/// `migrations` and `applied`, and `in`, `at` and `by` were enough extra words
/// to push the pair under the bar. A title with nothing longer than two letters
/// falls back to them, because a short title still has a subject.
fn subject_terms(terms: &[String]) -> Vec<&String> {
    let long: Vec<&String> = terms
        .iter()
        .filter(|term| term.chars().count() > 2)
        .collect();
    if long.is_empty() {
        terms.iter().collect()
    } else {
        long
    }
}

/// Whether a candidate's title repeats enough of the saved one.
fn title_covers(terms: &[String], candidate_title: &str) -> bool {
    let subject = subject_terms(terms);
    if subject.is_empty() {
        return false;
    }
    let candidate = title_terms(candidate_title);
    let shared = subject
        .iter()
        .filter(|term| candidate.contains(*term))
        .count();
    shared >= required_title_terms(subject.len())
}

/// A query that matches only a memory holding every one of the saved title's
/// subject words in its title or its body.
///
/// The half rule above reads titles, and a title is not always where a memory
/// says what it is about: an adopted memory titled "Fixed tokenizer" carries
/// "Normalized tokenizer panic on edge case" as its body, which is a near
/// duplicate of a memory saved under that whole sentence. Requiring every
/// subject word somewhere in the text is the strict version of "this memory
/// restates the same thing", and it keeps `mem_save` seeing the pair a save
/// would otherwise stop proposing. Restricted to `title` and `content`, so a
/// word shared with the project, the type or the topic key cannot open it.
fn whole_subject_query(terms: &[String]) -> String {
    let subject = subject_terms(terms);
    let joined = subject
        .iter()
        .map(|term| format!("\"{term}\""))
        .collect::<Vec<_>>()
        .join(" AND ");
    format!("{{title content}} : ({joined})")
}

fn candidate_fts_query(terms: &[String]) -> String {
    terms
        .iter()
        .map(|term| format!("\"{term}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn get_relation_tx(tx: &Transaction<'_>, sync_id: &str) -> Result<Relation, StoreError> {
    get_relation_tx_optional(tx, sync_id)?
        .ok_or_else(|| StoreError::RelationNotFound(sync_id.to_owned()))
}

fn get_relation_tx_optional(
    tx: &Transaction<'_>,
    sync_id: &str,
) -> Result<Option<Relation>, StoreError> {
    Ok(tx
        .query_row(
            &format!("SELECT {RELATION_COLUMNS} FROM memory_relations WHERE sync_id = ?1"),
            [sync_id],
            map_relation,
        )
        .optional()?)
}

fn observation_project_tx(tx: &Transaction<'_>, sync_id: &str) -> Result<String, StoreError> {
    Ok(tx
        .query_row(
            "SELECT coalesce(nullif(o.project, ''), s.project, '')
             FROM observations o
             LEFT JOIN sessions s ON s.id = o.session_id
             WHERE o.sync_id = ?1",
            [sync_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_default())
}

/// Both ends of a claim, and the two things that have to be true about them.
///
/// A verdict is a claim about two memories, so both have to be there. The
/// replicated door has always said so — a relation whose ends have not arrived
/// is deferred rather than stored — and the two local doors never asked at all:
/// `observation_project_tx` answers with an empty project for a memory that is
/// not there, and an empty project is exactly what the cross-project check
/// below skips over. So a verdict could be recorded about a memory that had
/// been hard-deleted, and `mem_compare` would answer with a `sync_id` as though
/// something had been judged.
///
/// Found by driving four hundred operations in an order nobody wrote by hand:
/// thirteen relations ended up pointing at memories that no longer existed,
/// none of them marked orphaned, because they were created after the deletion
/// that would have marked them.
///
/// Hard deletion is the case that matters. A soft-deleted memory is still a
/// row, and a judgment about it is still about something the store holds; the
/// row going away is what leaves the claim about nothing.
fn validate_cross_project_guard(
    tx: &Transaction<'_>,
    source_id: &str,
    target_id: &str,
) -> Result<(String, String), StoreError> {
    for (label, sync_id) in [("source_id", source_id), ("target_id", target_id)] {
        let present: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM observations WHERE sync_id = ?1)",
            [sync_id],
            |row| row.get(0),
        )?;
        if !present {
            return Err(invalid_parameter(format!(
                "{label} {sync_id} is not a memory this store holds"
            )));
        }
    }
    let source_project = observation_project_tx(tx, source_id)?;
    let target_project = observation_project_tx(tx, target_id)?;
    let scope_of = |sync_id: &str| -> Result<String, StoreError> {
        Ok(tx.query_row(
            "SELECT ifnull(scope, '') FROM observations WHERE sync_id = ?1",
            [sync_id],
            |row| row.get(0),
        )?)
    };
    let source_scope = scope_of(source_id)?;
    let target_scope = scope_of(target_id)?;
    if !source_project.is_empty()
        && !target_project.is_empty()
        && source_project != target_project
        && !(normalize::is_cross_project_scope(&source_scope)
            && normalize::is_cross_project_scope(&target_scope))
    {
        return Err(StoreError::CrossProjectRelation {
            source_project,
            target_project,
        });
    }
    Ok((source_project, target_project))
}

/// The spellings a source's words produce, before anyone asks whether they are
/// projects of their own.
///
/// Candidates, not the final set: `my_app` next to `my-app` is a project, and
/// folding it took its memories and its enrolment while the reply named only
/// `my-app`. The merge filters these through the liveness read in
/// `merge_source_names`.
fn project_merge_variants(raw: &str, normalized: &str, canonical: &str) -> BTreeSet<String> {
    let mut variants = BTreeSet::new();
    let raw = raw.trim().to_lowercase();
    for candidate in [raw, normalized.to_owned()] {
        if !candidate.is_empty() && normalize::project(&candidate) != canonical {
            variants.insert(candidate);
        }
    }
    let parts = normalized
        .split([' ', '-', '_'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>();
    if parts.len() > 1 {
        for separator in [" ", "-", "_"] {
            let candidate = parts.join(separator);
            if normalize::project(&candidate) != canonical {
                variants.insert(candidate);
            }
        }
    }
    variants
}

#[derive(Debug)]
struct TableColumn {
    name: String,
    primary_key: i64,
}

fn collect_sessions_tx(tx: &Transaction<'_>, project: &str) -> Result<Vec<String>, StoreError> {
    query_column(tx, "SELECT id FROM sessions WHERE project = ?1", project)
}

/// The sessions of a project that no observation or prompt references any more.
///
/// A session belongs to one project but the rows inside it carry their own, so
/// deleting every session of a project breaks the foreign key of whatever
/// another project filed into one. Both ways of removing a project's sessions
/// ask here, which is how they stay agreed about what is not theirs to destroy.
fn sessions_holding_nothing_tx(
    tx: &Transaction<'_>,
    project: &str,
) -> Result<Vec<String>, StoreError> {
    query_column(
        tx,
        "SELECT id FROM sessions s WHERE s.project = ?1
           AND NOT EXISTS (SELECT 1 FROM observations o WHERE o.session_id = s.id)
           AND NOT EXISTS (SELECT 1 FROM prompts p WHERE p.session_id = s.id)",
        project,
    )
}

/// Whether this project replicates anywhere.
///
/// An empty project name means the row could not be attributed to one, and
/// those are journalled regardless: dropping a mutation because its project
/// could not be worked out would lose data, while keeping it costs a row.
mod rows;
pub(crate) mod schema;
mod wire;

mod journal;

use rows::*;
use schema::*;
pub(crate) use schema::{SCHEMA_VERSION, SUMMARY_HEADLINE_CHARS};
use wire::*;
pub(crate) mod search;
pub use search::Correction;
pub use search::MAX_QUERY_BYTES;

mod observations;
pub use observations::CaptureFailure;

mod sessions;

mod prompts;
pub use prompts::PROMPT_ATTRIBUTION_MINUTES;

mod projects;

mod relations;

mod uses;
pub use uses::{MEMORY_USE_RETENTION_DAYS, MemoryUseKind};

pub(crate) mod semantic_stage;

mod replication;
pub use replication::{PROJECT_SYNC_CURRENT, PROJECT_SYNC_PENDING, PROJECT_SYNC_REFUSED};

mod credentials;

mod diagnostics;
pub(crate) use diagnostics::checkout_of;
pub use diagnostics::report_without_store;

#[cfg(test)]
mod tests;
