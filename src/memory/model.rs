use std::collections::BTreeMap;

/// The observation type a session summary is saved under.
///
/// Named in the model rather than beside one of its readers: the store filters
/// on it, the opening context folds on it, and two spellings of the same string
/// is one typo away from a filter that silently matches nothing.
pub const SESSION_SUMMARY: &str = "session_summary";

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub project: String,
    pub directory: String,
    pub started_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The repository this session was opened in, folded to `host/owner/name`.
    ///
    /// Empty on a session opened where nothing could say which remote it
    /// belongs to — a folder named project, a `.leteo/config.json`, a peer that
    /// predates the column — and empty is not a claim: it neither collides with
    /// nor owns a bare project name. See `migrations/0028_session_remote.sql`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub remote: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: String,
    pub project: String,
    pub started_at: String,
    /// When this session last did anything — its newest memory, or its start if
    /// it saved none. Every listing of sessions orders by it, and a session can
    /// stay open for a week: `manual-save-leteo` on a real store began on the
    /// 28th of July and was still saving on the 5th of August.
    pub last_activity: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub observation_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Observation {
    pub id: i64,
    pub sync_id: String,
    pub session_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_key: Option<String>,
    pub revision_count: i64,
    pub duplicate_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_after: Option<String>,
    /// The prompt that motivated this memory, when one was in flight.
    ///
    /// A memory without the request behind it loses why it exists, so a save
    /// that happens while a prompt is known records that link.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_sync_id: Option<String>,
    /// The directory the memory was written from, when the write knew one.
    ///
    /// A memory joins whichever session is live in its project, and a session
    /// keeps the directory of whoever opened it, so `sessions.directory` says
    /// nothing about where a given memory came from: on a real store one manual
    /// session recorded a deleted worktree for 585 memories. Absent for every
    /// memory written before this existed, whose origin cannot be recovered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directory: Option<String>,
    /// Whether this store shows the memory first.
    ///
    /// Written down, but not sent. The two are different questions and this
    /// field used to answer neither: `#[serde(skip)]` kept it out of the wire
    /// *and* out of an export, so `leteo export` followed by `leteo import`
    /// came back with every pin lost, silently — while the import statement
    /// has always had a column ready for it.
    ///
    /// Replication leaves it alone on purpose, and Engram decided the same
    /// with a test saying so: pinning is where this store looks, not what the
    /// memory is, and one machine's shelf should not rearrange everybody
    /// else's. The wire strips it in `enqueue_observation`, which is where the
    /// rule can be read.
    ///
    /// An export is not another machine's view; it is this store, written
    /// down, and a backup that quietly drops what somebody chose to keep in
    /// front is a lossy backup.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
}

impl Observation {
    /// What condition this memory is in, in one word.
    ///
    /// Deletion is asked about first. A deleted memory is not `active`
    /// whatever its review window says, and it used to answer that it was:
    /// `mem_get_observation` is the one surface that still hands a deleted
    /// memory over — search excludes it, the context excludes it, and
    /// `mem_timeline` refuses outright — so it came back with `deleted_at`
    /// filled in and `state: "active"` beside it, the two fields contradicting
    /// each other in one payload.
    ///
    /// Told rather than refused. An id in an agent's hand is usually one it
    /// read in an older context, and "that memory was deleted" is a more
    /// useful answer than an error, as long as it is said out loud.
    pub fn state(&self) -> &'static str {
        if self.deleted_at.is_some() {
            return "deleted";
        }
        if review_due(self.review_after.as_deref()) {
            "needs_review"
        } else {
            "active"
        }
    }
}

/// Whether a review deadline has passed.
///
/// One comparison, because the deadline is read in two shapes: a whole
/// `Observation` in the opening block and a `MemoryRef` in the per-prompt hint.
/// Written twice, the two surfaces could disagree about whether one memory was
/// due, and the answer would depend on which route an agent met it by.
///
/// A date that cannot be parsed is not a deadline: the store writes these
/// itself, and a memory marked due by a value nothing reads would blame the
/// memory for a broken row.
pub fn review_due(review_after: Option<&str>) -> bool {
    review_after
        .and_then(crate::timestamp::parse)
        .is_some_and(|deadline| deadline <= chrono::Utc::now().naive_utc())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SearchResult {
    #[serde(flatten)]
    pub observation: Observation,
    /// How well this ranked, lower being better, on the scale of the stage that
    /// answered: a bm25 for the full-text stages, the negated cosine when the
    /// semantic stage answered an empty question, the negated fused score when it
    /// was merged into a `nearest` answer. It orders the rows of one answer and
    /// is comparable with nothing outside it -- not another answer, not another
    /// stage's.
    pub rank: f64,
    /// Whether this was found by matching only *some* of the words asked for.
    ///
    /// Absent from the output when false, which is the ordinary case. It is
    /// there so the answer can say which kind of match it is: a memory that
    /// matched four words out of eight is worth handing over, and worth
    /// handing over labelled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
    /// Whether the semantic stage had a hand in finding this, by meaning
    /// rather than by the words asked for.
    ///
    /// Absent from the output when false, the way `partial` is, and for the
    /// same reason: the reader is entitled to know which kind of match it has.
    /// A memory that matched by meaning shares no promise about its words — it
    /// may contain none of them — and an agent that is told so can check the
    /// body before relying on it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub semantic: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TimelineEntry {
    pub id: i64,
    /// What a caller asks the graph about: a neighbour that was overturned has
    /// to be found by the same key every other surface finds it by.
    #[serde(default)]
    pub sync_id: String,
    pub session_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_key: Option<String>,
    pub revision_count: i64,
    pub duplicate_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<String>,
    pub is_focus: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TimelineResult {
    pub focus: Observation,
    pub before: Vec<TimelineEntry>,
    pub after: Vec<TimelineEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_info: Option<Session>,
    /// How many of the session come before the focus, and how many after.
    ///
    /// Not how many are listed: `before` and `after` are capped by the window
    /// the caller asked for, so a full list and an exhausted one are the same
    /// shape. These say which side has more, which is what decides whether to
    /// ask again — a focus can be the first memory of a long session or the
    /// last.
    ///
    /// They replace a single `total_in_range` that held the whole session's
    /// count: 221 on a real store, for every focus, whatever window was asked
    /// for. The session total is still available — it is these two and the
    /// focus — and now nothing is named after a range it never counted.
    pub before_total: i64,
    pub after_total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Prompt {
    pub id: i64,
    pub sync_id: String,
    pub session_id: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddObservation {
    pub session_id: String,
    pub kind: String,
    pub title: String,
    pub content: String,
    pub tool_name: Option<String>,
    pub project: Option<String>,
    pub scope: String,
    pub topic_key: Option<String>,
    pub prompt_sync_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateObservation {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// A span of the stored body to replace, rather than the whole of it.
    ///
    /// The body is read and edited inside the same write transaction, so what
    /// this counts against is what the row holds at that moment. The count is
    /// what makes the edit safe: a `find` that is absent or names more than one
    /// span is refused rather than guessed at, and the caller's `content` and
    /// `find` are two ways to write the body and are refused together.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub find: Option<String>,
    /// What replaces the single span `find` names. Absent means the span is
    /// removed, and `replace` without `find` is refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddPrompt {
    pub session_id: String,
    pub content: String,
    pub project: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AddOutcomeKind {
    Inserted,
    Revised,
    Deduplicated,
}

/// What a content-changing write replaced, and whether the replacement shrank.
///
/// Carried on the write outcome rather than computed by each reply, so the
/// threshold is decided once and every door that answers a write reads the same
/// answer — including the CLI, which serialises the outcome directly.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReplacedContent {
    /// Bytes of the body this write overwrote.
    pub bytes: usize,
    /// Whether the new body is under [`SHRINK_THRESHOLD_PERCENT`] of the one it
    /// replaced, which a reply calls out.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shrunk: bool,
}

/// How far a body must shrink before a write calls it out, as a percentage of
/// the body it replaced.
///
/// A revision that replaces a paragraph with a sentence is the ordinary way a
/// memory is corrected and costs nothing to miss; a revision that replaces a
/// page with a line is usually a paste that went wrong or a caller that sent
/// the wrong id, and the reply should say so while the old text is still
/// readable. Half is the boundary the issue names.
pub const SHRINK_THRESHOLD_PERCENT: usize = 50;

/// Whether `new_bytes` is under [`SHRINK_THRESHOLD_PERCENT`] of `replaced_bytes`.
///
/// The one place the rule is applied. Multiplication is done in `u128` because
/// a body may be tens of kilobytes and a caller may hold a much longer one
/// before the storage bound cuts it.
pub fn content_shrank(replaced_bytes: usize, new_bytes: usize) -> bool {
    replaced_bytes > 0
        && (new_bytes as u128) * 100 < (replaced_bytes as u128) * SHRINK_THRESHOLD_PERCENT as u128
}

/// What to say when a write replaced a body with something far shorter.
///
/// A revision that turns a page into a line is usually a paste that went wrong
/// or a caller acting on the wrong id, and it is worth saying while the
/// previous text is still readable. One function, so the tool reply and the
/// command line say the same thing; whether to say it at all is
/// [`content_shrank`], decided by the store.
pub fn shrink_hint(replaced_bytes: usize) -> String {
    format!(
        "This replaced {replaced_bytes} bytes with under half as many. Read the previous version with mem_get_observation include_history if that was not intended."
    )
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AddOutcome {
    pub kind: AddOutcomeKind,
    pub observation: Observation,
    /// The text this save replaced, when it landed on an existing topic key and
    /// changed its content. Absent on an insert, a metadata-only revision, and
    /// a deduplicated save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<ReplacedContent>,
    /// The memory this save matched and did not land on, because a judged
    /// relation has hidden it from every listing. A save under that memory's
    /// topic key, or a repeat of its text inside the dedupe window, inserts a
    /// new row instead of writing where nothing reads; this names the hidden
    /// copy so the reply can still say the text was overturned. Absent when
    /// nothing hidden matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overturned: Option<String>,
}

/// One `mem_update`, and what it replaced.
///
/// The observation alone was enough while an update could not lose text. Now
/// that it can, the reply needs the size of what was overwritten, and the store
/// is the only place that knows it — the read happens inside the same
/// transaction as the write.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateOutcome {
    pub observation: Observation,
    /// The text this update replaced, when it changed the title or body. Absent
    /// for a metadata-only change, which is out of the version history's scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced: Option<ReplacedContent>,
    /// The length the storage bound saw for a body a find/replace edited, when
    /// it cut it.
    ///
    /// A full-body write hands the tool the text it sent, so the tool computes
    /// its own cut from that; a find/replace never holds the edited text, so
    /// the store — which does — reports it. Absent when the bound cut nothing,
    /// and always absent for a write that was not a find/replace, whose cut
    /// the caller measures from its own `content`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_cut: Option<usize>,
    /// What storing that edited body took out of it, for the same reason: the
    /// fragment the caller sent can complete a credential with the words around
    /// it, or land in a body that has held one since before they were redacted.
    #[serde(skip)]
    pub edited_removed: Option<crate::memory::normalize::Removed>,
    /// Set when the call asked for what was already stored, so nothing was
    /// written: `revision_count` and `updated_at` did not move, and no version
    /// was recorded.
    ///
    /// A field rather than something the caller infers from `replaced` being
    /// absent, because a metadata-only change is also a write with no replaced
    /// text — the two answers mean opposite things and both are worth saying.
    #[serde(default)]
    pub unchanged: bool,
}

/// The title and body a later write replaced, as a read hands them back.
///
/// Byte-identical to what was stored: this is the previous version, not a
/// summary of it. Keyed by the revision it supersedes, so `revision` is the
/// `revision_count` the live row carried before the change that replaced it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ObservationVersion {
    pub revision: i64,
    pub title: String,
    pub content: String,
    pub replaced_at: String,
}

/// One superseded revision as an export carries it, tagged with the memory it
/// belongs to.
///
/// The store's own [`ObservationVersion`] does not carry the owning id because
/// every read already knows which memory it asked about; an export does not, so
/// the owner travels beside the version rather than being inferred.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExportObservationVersion {
    pub observation_sync_id: String,
    pub revision: i64,
    pub title: String,
    pub content: String,
    pub replaced_at: String,
}

/// One call that replaces several memories with a single new one.
///
/// Engram's plan soft-deletes the sources and inserts a replacement; Leteo does
/// not. It inserts the replacement and records a judged `supersedes` relation
/// to each source, so the merge is traceable — the graph says which memory
/// overtook which — and reversible, because reversing a relation brings its
/// source back into search and context. Nothing is deleted and nothing is lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsolidateObservations {
    pub session_id: String,
    pub kind: String,
    pub title: String,
    pub content: String,
    pub tool_name: Option<String>,
    /// Where the replacement is filed. `None` means the project of the first
    /// source, which is what a caller acting on ids alone — the command line —
    /// wants: a merge must not move the memories to wherever it happened to be
    /// run from.
    pub project: Option<String>,
    pub scope: String,
    pub topic_key: Option<String>,
    /// The memories being replaced, by the numeric id a caller holds.
    pub source_ids: Vec<i64>,
    /// The project every source is expected to belong to, refused when it does
    /// not. `None` makes no assertion, the way the CLI and the TUI act on an id
    /// a person chose rather than on an id copied out of a cross-project read.
    pub expected_project: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConsolidateOutcome {
    pub observation: Observation,
    /// One judged `supersedes` row per source, in the order the sources were
    /// asked for.
    pub relations: Vec<Relation>,
    /// The sources that were replaced, in the order they were asked for.
    pub sources: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Candidate {
    pub id: i64,
    pub sync_id: String,
    pub title: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topic_key: Option<String>,
    pub score: f64,
    pub judgment_id: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CandidateOptions {
    pub project: Option<String>,
    pub scope: Option<String>,
    pub limit: Option<usize>,
    pub bm25_floor: Option<f64>,
    pub skip_insert: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Relation {
    /// A local SQLite key in Leteo's own export, and absent from Engram 0.2.0's.
    ///
    /// Engram's `BackupRelation` has no `id` — the key is a local autoincrement
    /// that does not travel, and supersession is named by the other relation's
    /// `sync_id` instead. `default` lets that shape deserialize; the import
    /// assigns ids by inserting, so the value here is never read.
    #[serde(default)]
    pub id: i64,
    pub sync_id: String,
    pub source_id: String,
    pub target_id: String,
    pub relation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    pub judgment_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marked_by_actor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marked_by_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub marked_by_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// One end of a pair somebody still has to rule on.
///
/// Deliberately without the body. A pair is handed over unasked, on a surface
/// whose whole point is to cost less than what it saves, and the body is where
/// the bytes are: two previews of 300 characters made a pair cost about four
/// times the rest of its entry. What a verdict actually turns on is cheaper
/// than that — the category, the title, and above all the topic key, since two
/// memories under one key are a revision of each other and two under different
/// keys almost never conflict. The numeric `id` is here because
/// `mem_get_observation` takes that and not a `sync_id`, so reading either one
/// whole is one call away for the pairs where the titles genuinely are not
/// enough.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingSide {
    pub id: i64,
    pub kind: String,
    pub title: String,
    pub topic_key: Option<String>,
}

/// A pair a save proposed and nobody ruled on.
///
/// Either side is `None` when that memory has been deleted since the pair was
/// proposed. Such a pair cannot be ruled on at all — `mem_judge` will not find
/// the memory — so it is named as unjudgeable rather than handed to an agent
/// that would spend two calls discovering the same thing.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PendingPair {
    pub judgment_id: String,
    pub created_at: String,
    pub source: Option<PendingSide>,
    pub target: Option<PendingSide>,
}

impl PendingPair {
    pub fn judgeable(&self) -> bool {
        self.source.is_some() && self.target.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelationListItem {
    pub id: i64,
    pub sync_id: String,
    pub relation: String,
    pub judgment_status: String,
    pub source_id: String,
    pub source_title: String,
    pub target_id: String,
    pub target_title: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelationStats {
    pub project: String,
    pub by_relation: BTreeMap<String, i64>,
    pub by_judgment_status: BTreeMap<String, i64>,
    pub deferred: i64,
    pub dead: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListRelationsOptions {
    pub project: Option<String>,
    pub status: Option<String>,
    pub since: Option<String>,
    pub limit: Option<usize>,
    pub offset: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanOptions {
    pub project: String,
    pub since: Option<String>,
    pub apply: bool,
    pub max_insert: Option<usize>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScanResult {
    pub project: String,
    pub dry_run: bool,
    pub inspected: i64,
    pub candidates_found: i64,
    /// Pairs skipped because the store already holds a relation between them,
    /// judged or not.
    pub already_related: i64,
    /// Relations this scan wrote — or would have written, when `dry_run` is
    /// true.
    ///
    /// One number for one question, with the flag beside it saying whether it
    /// happened. A dry run used to answer zero here and zero in
    /// `already_related` because it never asked, which made the preview a
    /// count of candidates and nothing else: 2,400 proposed on a real project,
    /// 299 of them already known.
    pub relations_inserted: i64,
    /// Whether `max_insert` stopped the scan before it ran out of candidates.
    pub capped: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectStats {
    pub name: String,
    pub observation_count: i64,
    pub session_count: i64,
    pub prompt_count: i64,
    pub directories: Vec<String>,
    /// The newest instant anything happened in this project: its latest live
    /// memory, the start or end of its latest session, or its latest prompt.
    ///
    /// `None` only for a project whose every row lacks a timestamp, which the
    /// schema's `NOT NULL DEFAULT (datetime('now'))` columns make unreachable
    /// today. It stays an `Option` because a reply must not declare required a
    /// field it can leave out, and the value is compared as a string: SQLite's
    /// `datetime(...)` writes one fixed `YYYY-MM-DD HH:MM:SS` shape, which is
    /// the shape this whole codebase orders by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PruneResult {
    pub project: String,
    pub sessions_deleted: i64,
    pub prompts_deleted: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeleteSessionResult {
    pub session: String,
    pub observations_deleted: i64,
    pub prompts_deleted: i64,
    pub hard_delete: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeleteProjectResult {
    pub project: String,
    pub observations_deleted: i64,
    pub prompts_deleted: i64,
    pub sessions_deleted: i64,
    /// Sessions of this project that still hold rows belonging to another one.
    ///
    /// A session belongs to one project but the rows inside it carry their own,
    /// so an agent that saved a prompt under a different name than the session
    /// it was working in leaves that prompt behind. Removing the session would
    /// orphan it, so the session stays — and this says how many did, because a
    /// delete that quietly left something is worse than one that says it did.
    #[serde(default)]
    pub sessions_kept: i64,
    /// Whether prompts went for good while the memories only went soft.
    ///
    /// A prompt has no tombstone that could restore it — `prompt_deletions`
    /// records that one was deleted, not what it said — so a delete without
    /// `--hard` removes the project's prompts permanently and tombstones only
    /// its memories. Said in the reply, because "soft" is the word that makes
    /// somebody expect the opposite (#515).
    #[serde(default)]
    pub prompts_removed_permanently: bool,
    pub hard_delete: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListDeferredOptions {
    pub status: Option<String>,
    pub limit: Option<usize>,
    pub offset: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReplayDeferredResult {
    pub retried: i64,
    pub succeeded: i64,
    pub failed: i64,
    pub dead: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeferredRow {
    pub sync_id: String,
    pub entity: String,
    pub payload: String,
    pub payload_valid: bool,
    pub apply_status: String,
    pub retry_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_attempted_at: Option<String>,
    pub first_seen_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveRelationParams {
    pub sync_id: String,
    pub source_id: String,
    pub target_id: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct JudgeRelationParams {
    pub judgment_id: String,
    pub relation: String,
    pub reason: Option<String>,
    pub evidence: Option<String>,
    pub confidence: Option<f64>,
    pub marked_by_actor: String,
    pub marked_by_kind: String,
    pub marked_by_model: Option<String>,
    pub session_id: Option<String>,
    /// The integer id of the memory that supersedes the other one. Required
    /// for a `supersedes` verdict and ignored for every other verb.
    pub superseding_id: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct JudgeBySemanticParams {
    pub source_id: String,
    pub target_id: String,
    pub relation: String,
    /// How sure, when whoever judged is willing to say.
    ///
    /// Optional because the column is, because `judge_relation` — the other
    /// way the same verdict is recorded — has always taken it that way, and
    /// because a number a language model produces only to satisfy a required
    /// field is noise in a column every reader treats as a probability.
    pub confidence: Option<f64>,
    pub reasoning: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchMode {
    #[default]
    All,
    Any,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchOptions {
    pub kind: Option<String>,
    pub project: Option<String>,
    pub scope: Option<String>,
    pub limit: Option<usize>,
    pub mode: SearchMode,
    /// Whether the semantic stage may run after the lexical ones.
    ///
    /// Off for a caller that does not say, which keeps every library caller and
    /// every test on the lexical search it had. The two surfaces an agent or a
    /// person searches through set it from the `semantic_search` setting, which
    /// is on unless somebody turned it off: the default is the setting's, and
    /// lives there.
    pub semantic: bool,
}

/// A memory named, without its body.
///
/// For the places that list memories rather than read them: an id, what kind it
/// is, and what it is called. The prompt hook ranked twenty-four candidates to
/// print three lines and was fetching every column of all of them — on a real
/// store, fifty-eight kilobytes of content to use nothing but the titles, which
/// turned a three-millisecond query into a hundred and sixty-five.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemoryRef {
    pub id: i64,
    /// The replication identifier, which is what relations are keyed on.
    ///
    /// Carried even though nothing prints it, because a memory named without it
    /// cannot be asked what its neighbours say about it.
    pub sync_id: String,
    pub kind: String,
    pub title: String,
    /// When this memory wants rereading, when its kind goes stale at all.
    ///
    /// The hint prints a title and nothing else, and a title with no deadline
    /// beside it made a memory somebody scheduled for a revisit look exactly
    /// like one nobody had questioned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_after: Option<String>,
}

impl MemoryRef {
    /// Whether the review deadline this memory carries has passed.
    pub fn needs_review(&self) -> bool {
        review_due(self.review_after.as_deref())
    }
}

/// A reason to treat a named memory with care.
///
/// Only the two verbs that change what an agent should do. `related`,
/// `compatible` and `scoped` say two memories belong together, which is true
/// and does not change the answer; a memory that has been overturned or is
/// being argued with is a different matter, and handing one over without
/// saying so is worse than handing over nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caveat {
    pub verb: CaveatVerb,
    /// The memory on the other end, by the number a person can look up.
    pub other_id: i64,
    pub other_title: String,
}

impl Caveat {
    /// What identifies this caveat on `memory_id`: the memory, the other memory
    /// it names, and the verb. The title is left out on purpose — a retitled
    /// memory has not been said against again.
    ///
    /// Written into the per-session hint state, so a caveat already handed over
    /// can be told from a new one. The format is therefore stored data.
    pub fn key(&self, memory_id: i64) -> String {
        format!("{memory_id}>{}>{}", self.other_id, self.verb.phrase())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaveatVerb {
    SupersededBy,
    ConflictsWith,
}

impl CaveatVerb {
    pub const fn phrase(self) -> &'static str {
        match self {
            Self::SupersededBy => "superseded by",
            Self::ConflictsWith => "conflicts with",
        }
    }
}

/// One page of a list, and how long the whole list is.
///
/// The total is what makes a page navigable. "Page three" on its own says
/// nothing about whether there is a fourth, and a screen that cannot say how
/// much is left is one somebody scrolls hoping. It also lets a heading say
/// `1–100 of 3312` rather than `100`, which was a truncation reported as a
/// count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing<T> {
    pub rows: Vec<T>,
    pub total: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Stats {
    pub total_sessions: i64,
    pub total_observations: i64,
    pub total_prompts: i64,
    /// Projects that hold at least one live memory, most recently written
    /// first.
    ///
    /// Not the projects the store knows, which is what a bare `projects`
    /// beside three totals reads as: one holding only a session or a prompt is
    /// absent, and on a real store of nineteen that is two of them. The order
    /// is the useful part — it answers "where has anything been happening" —
    /// and `leteo projects list` is the inventory.
    ///
    /// `mem_stats` answers these same projects, in this same order, with their
    /// counts and last activity, bounded by the list ceiling; it reads them from
    /// here rather than grouping the whole table.
    pub projects: Vec<String>,
}

/// One prompt Engram 0.2.0 records as deleted.
///
/// Leteo's `prompt_deletions` is the home for it: the same table `mem_delete`
/// writes and the import already consults, so a prompt the source deleted comes
/// back deleted. `source_inbox_id`, which 0.2.0 also carries here, has no
/// column in this model and is dropped.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptTombstone {
    pub sync_id: String,
    #[serde(default)]
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub deleted_at: String,
}

/// One memory a hard delete removed, as an export carries it.
///
/// The row itself is gone — that is what a hard delete is — so the only thing
/// left to write down is the identity `observation_deletions` keeps. Without it
/// an import of a file taken before the delete brings the memory back, and its
/// versions with it, which is how a secret somebody removed on purpose returns
/// from the backup.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ObservationTombstone {
    pub sync_id: String,
    pub deleted_at: String,
}

/// The prompts a harness wrote and an older build stored as if a person had.
///
/// Both numbers, because the count says how many rows nothing shows and the
/// bytes say what they cost: on the store the issue measured, 7,183 rows held
/// 37.5 MB of the 39.8 MB of prompt text. Bytes are UTF-8, which is what a file
/// size is measured in.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredHarnessPrompts {
    pub prompts: i64,
    pub bytes: i64,
}

/// The credentials a store holds from before writes redacted them.
///
/// Kinds and places, and never a value: this is printed by `doctor`, and what a
/// command prints is kept in places nobody cleans.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredCredentials {
    /// Texts, rather than memories: a prompt or a summary can hold one too.
    pub texts: i64,
    /// How many of those texts hold each kind.
    pub kinds: std::collections::BTreeMap<String, i64>,
    /// The memories among them, deleted ones included, by the id to open.
    pub memories: Vec<i64>,
    /// Why the old bytes may still be in the database file although the rows
    /// were redacted. Absent once the file has been rewritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_in_file: Option<String>,
}

impl StoredCredentials {
    /// The one sentence for a file that still has to be rewritten, which the
    /// check and the failed repair both print.
    pub fn rewrite_owed(&self) -> Option<String> {
        self.left_in_file.as_ref().map(|reason| {
            format!(
                "credentials were redacted and their old bytes may still be in the database \
                 file: {reason}; close what is using the store and run `leteo doctor --repair` \
                 again"
            )
        })
    }

    pub fn describe(&self) -> String {
        if let (0, Some(owed)) = (self.texts, self.rewrite_owed()) {
            return owed;
        }
        let kinds = self
            .kinds
            .iter()
            .map(|(kind, texts)| format!("{kind}: {texts}"))
            .collect::<Vec<_>>()
            .join(", ");
        let shown = crate::citations::EXAMPLE_IDS;
        let mut memories = self
            .memories
            .iter()
            .take(shown)
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(", ");
        if let Some(more) = self.memories.len().checked_sub(shown).filter(|n| *n > 0) {
            memories.push_str(&format!(" and {more} more"));
        }
        if !memories.is_empty() {
            memories = format!(", in memories {memories}");
        }
        format!(
            "{} stored text(s) hold a credential ({kinds}){memories}; revoke it where it was \
             issued, because backups, exports and synchronised copies may have it too, and \
             `leteo doctor --repair` redacts it here",
            self.texts
        )
    }
}

// No `Eq`: a relation carries a confidence, and a float has no total equality.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExportData {
    pub version: String,
    pub exported_at: String,
    #[serde(default, deserialize_with = "nullable_sequence")]
    pub sessions: Vec<Session>,
    #[serde(default, deserialize_with = "nullable_sequence")]
    pub observations: Vec<Observation>,
    #[serde(default, deserialize_with = "nullable_sequence")]
    pub prompts: Vec<Prompt>,
    /// The judged graph, which used to be left behind.
    ///
    /// An export was sessions, observations and prompts — so a store exported
    /// and imported back came home without a single relation. That is the
    /// expensive half of the data: a lexical scan proposes each pair and a
    /// language model rules on it, and since recall started reading the graph it
    /// is also what tells an agent a memory has been overturned.
    ///
    /// Adding the field keeps the format readable in both directions. Engram
    /// ignores a key it does not know, and `default` covers an export written
    /// before this existed — which is every Engram one, and every Leteo one so
    /// far.
    #[serde(default, deserialize_with = "nullable_sequence")]
    pub relations: Vec<Relation>,
    /// The version history, which used to be left behind.
    ///
    /// `leteo export` is this store written down, and a table added to the store
    /// and left out of the export is the same lossy backup pinning once was: history replicates but would not
    /// survive a backup and restore. The field is `default`, so an Engram or
    /// older-Leteo export without it reads back with no versions.
    #[serde(default, deserialize_with = "nullable_sequence")]
    pub observation_versions: Vec<ExportObservationVersion>,
    /// Prompt tombstones, which Engram 0.2.0 added.
    ///
    /// `prompt_deletions` is where Leteo keeps a deleted prompt, and a backup
    /// that dropped it brought every deleted prompt back. The field is
    /// `default`, so an export written before this reads back with none.
    #[serde(
        default,
        deserialize_with = "nullable_sequence",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub prompt_tombstones: Vec<PromptTombstone>,
    /// Memory tombstones, which Leteo added after a backup restored one.
    ///
    /// A hard delete removes the row and keeps the identity in
    /// `observation_deletions`; an export that carried only the surviving rows
    /// could not tell an import that the memory was removed on purpose, so a
    /// restore brought back the text the delete was meant to erase. `default`
    /// covers every export written before the section existed.
    #[serde(
        default,
        deserialize_with = "nullable_sequence",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub observation_tombstones: Vec<ObservationTombstone>,
}

/// Reads a list that may arrive as `null` instead of `[]`.
///
/// Go marshals an empty slice as `null`, so an export produced by Engram — the
/// project Leteo is compatible with — writes `"prompts": null` whenever there
/// are no prompts. `#[serde(default)]` alone does not cover that: it fills in a
/// missing field, not a present-but-null one.
fn nullable_sequence<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportResult {
    pub sessions_imported: i64,
    pub observations_imported: i64,
    pub prompts_imported: i64,
    pub relations_imported: i64,
    /// Relations whose source or target is not in this store.
    ///
    /// Counted rather than dropped in silence: an export of one project can
    /// hold a relation reaching a memory that lives in another, and somebody
    /// restoring it deserves to know the graph came back with holes.
    pub relations_skipped: i64,
    /// Prompt tombstones carried into `prompt_deletions` from an export.
    pub prompt_tombstones_imported: i64,
    /// Memory tombstones carried into `observation_deletions` from an export.
    pub observation_tombstones_imported: i64,
    /// Superseded revisions restored into `observation_versions`. Zero for an
    /// export written before the table existed.
    pub observation_versions_imported: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct SyncMutation {
    pub seq: i64,
    pub target_key: String,
    pub entity: String,
    pub entity_key: String,
    pub op: String,
    pub payload: String,
    pub source: String,
    pub project: String,
    pub occurred_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acked_at: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncState {
    pub target_key: String,
    pub lifecycle: String,
    pub last_enqueued_seq: i64,
    pub last_acked_seq: i64,
    pub last_pulled_seq: i64,
    pub consecutive_failures: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backoff_until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease_until: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub updated_at: String,
}

/// One replicated project's own queue, as `leteo cloud status` reports it.
///
/// The target's [`SyncState`] answers whether this peer is talking to the
/// cloud. This answers which project is not moving, and why: a refusal names
/// one project, and folding it into the target's state reported a peer that had
/// stopped when one project had, leaving every other project's queue behind it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectSyncStatus {
    pub project: String,
    /// `refused`, `pending` or `current`; see `store::PROJECT_SYNC_*`.
    pub lifecycle: String,
    pub pending_mutations: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_message: Option<String>,
    /// When a refused project will be offered to the cloud again.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refused_until: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncExportResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_id: Option<String>,
    pub sessions_exported: usize,
    pub observations_exported: usize,
    pub prompts_exported: usize,
    pub mutations_exported: usize,
    pub is_empty: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncImportResult {
    pub chunks_imported: usize,
    pub chunks_skipped: usize,
    pub sessions_imported: usize,
    pub observations_imported: usize,
    pub prompts_imported: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SyncStatus {
    pub local_chunks: usize,
    pub remote_chunks: usize,
    pub pending_import: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MergeResult {
    pub canonical: String,
    /// Every name the merge moved, not only the spelling the caller typed, in
    /// lexicographic order.
    ///
    /// A merge also folds the separator variants of a source that no store
    /// uses as a project of its own, and the caller has to be able to see that
    /// it happened: merging `my-app` used to take a live `my_app` with it,
    /// memories and enrolment both, and this list was the only place the
    /// second project could have shown up.
    pub sources_merged: Vec<String>,
    pub observations_updated: i64,
    pub sessions_updated: i64,
    pub prompts_updated: i64,
    /// Whether the canonical project had to take over a source's enrolment.
    ///
    /// Reported because it is a change to what leaves this machine, and the
    /// caller asked to merge two names rather than to start replicating one.
    /// Said out loud, it reads as what it is: replication followed the
    /// memories.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enrolment_moved: bool,
    /// Topic keys that name more than one live memory in the canonical
    /// project.
    ///
    /// A topic key holds one memory per project and scope, and revising one
    /// finds it by that triple. Two projects may each have a memory under
    /// `architecture/wizard-split` — legitimately, they were different
    /// projects — and merging them would put both under the same triple, which
    /// is the state `doctor` reports as `topic_key_uniqueness` failing.
    ///
    /// So the merge refuses in that case (`StoreError::MergeTopicKeys`, naming
    /// the keys) and nothing is moved; a successful merge therefore always
    /// answers zero here. The field stays in the shape because callers read
    /// it, and because zero is the honest answer: this merge left no key
    /// shared. The one field it used to report a count through is the refusal
    /// now.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub topic_key_collisions: i64,
    /// Whether the name everything moved into held nothing before the merge.
    ///
    /// Merging into a name the store has never seen is a rename, and there is
    /// no other way to perform one, so it is allowed. It is also what a typo in
    /// `to` looks like, and the two are the same call: a whole project walks
    /// into a misspelling, the reply says it succeeded, and the memories are
    /// findable only under the mistake. Every other write refuses a project
    /// name nobody invented — `project_exists` was written for exactly that and
    /// this path never asked it.
    ///
    /// Reported rather than refused, for the reason the collisions above are:
    /// which of the two this was is the caller's to know, and a merge that
    /// refused the rename would remove the only way to do it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub canonical_created: bool,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ForeignKeyViolation {
    pub table: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_id: Option<i64>,
    pub parent: String,
    pub foreign_key_index: i64,
}

/// How much a failing check weighs.
///
/// `healthy` is the absence of an `error`; everything else is a store that
/// works. The two used to be one word, and the failure ran both ways: `doctor`
/// called a healthy store unhealthy for a type one of its own save doors had
/// written, and called a store whose meaning-based search was silently off
/// healthy. A check that cannot affect whether the store works is a `warning`,
/// and one whose only problem is that it found nothing to complain about is
/// `info`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DoctorSeverity {
    /// Something is broken or lost: the store is not healthy.
    Error,
    /// A capability is degraded or worth a look; the store still works.
    Warning,
    /// No finding: a check that passed, with or without a note.
    Info,
}

impl DoctorSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

/// The configuration a search ran under, as facts rather than prose.
///
/// The fields are what someone else needs to know before comparing two runs:
/// whether the meaning stage could run at all, the language a new memory is
/// recorded under (and whether that is a setting or each memory's own words),
/// where the verified model was found, and how much of the store the stage can
/// see. `doctor` reports it and so does `mem_doctor`; the benchmark harness
/// reads it instead of re-deriving the same answers from the settings file and
/// the model's lookup order, which is how a page came to quote a number without
/// saying what it measured.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchConfig {
    /// Whether the semantic stage may run at all — the `semantic_search`
    /// setting, which is on unless somebody turned it off.
    pub semantic_search: bool,
    /// The language a new memory is recorded under, as an ISO 639-1 code.
    pub language: String,
    /// Whether that language follows each memory's words rather than a setting.
    pub language_detected: bool,
    /// Where a verified model was found, absent when none was: search is then
    /// by words only, whatever `semantic_search` says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// How many memories the stage can reach have a current vector, absent when
    /// the count could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vectors: Option<VectorCoverage>,
}

/// The two numbers a coverage is: what has a current vector, out of what the
/// stage can reach.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct VectorCoverage {
    pub covered: i64,
    pub total: i64,
}

/// One named diagnostic.
///
/// The code is stable and is what `leteo doctor --check` and the `check`
/// argument of `mem_doctor` select on, so a caller can ask about one thing
/// instead of reading the whole report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DoctorCheck {
    pub code: String,
    /// Whether the check holds. A `warning` is a finding — `ok` is false — that
    /// leaves the store healthy; only an `error` makes it unhealthy.
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// The weight of the finding, or `info` when there is none.
    ///
    /// Last, and not beside `ok` where it reads, because the fields above it
    /// are a wire shape somebody reads by position: `tools/semantic/check_install.sh`
    /// greps `"code":"…","ok":true,"detail":"…"` out of `leteo doctor`, and a
    /// field inserted between `ok` and `detail` failed every installer check
    /// that asks whether doctor verifies the model. A new field is appended.
    pub severity: DoctorSeverity,
}

/// What one full-text index held before a rebuild and after it.
///
/// Both numbers, because the one that matters is the difference: a rebuild that
/// changes nothing says the index was fine and the problem is elsewhere, and
/// that is worth as much as one that fills an empty index.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct IndexRebuild {
    pub index: String,
    pub rows_before: i64,
    pub rows_after: i64,
}

impl DoctorCheck {
    pub fn passed(code: &str) -> Self {
        Self {
            code: code.to_owned(),
            ok: true,
            severity: DoctorSeverity::Info,
            detail: None,
        }
    }

    /// A check that holds and has something to say: where a thing was found, or
    /// that an optional thing is not there. Not an issue, so `healthy` is
    /// unchanged, and the sentence is in the report for whoever asks.
    pub fn noted(code: &str, detail: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            ok: true,
            severity: DoctorSeverity::Info,
            detail: Some(detail.into()),
        }
    }

    /// A finding that degrades something without breaking it. `healthy` stays
    /// true, the sentence is kept, and a reader who cares can act on it — which
    /// is what the missing model and the nonstandard types always needed and
    /// did not get.
    pub fn warned(code: &str, detail: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            ok: false,
            severity: DoctorSeverity::Warning,
            detail: Some(detail.into()),
        }
    }

    /// A finding that the store does not work as promised.
    pub fn failed(code: &str, detail: impl Into<String>) -> Self {
        Self {
            code: code.to_owned(),
            ok: false,
            severity: DoctorSeverity::Error,
            detail: Some(detail.into()),
        }
    }

    /// Every code the doctor can report, so an unknown `--check` can say what
    /// it accepts instead of silently matching nothing.
    pub const CODES: &'static [&'static str] = &[
        "store_readable",
        "store_writable",
        "sqlite_integrity",
        "foreign_keys",
        "observation_fts_integrity",
        "observation_exact_fts_integrity",
        "prompt_fts_integrity",
        "observation_fts_sync",
        "observation_exact_fts_sync",
        "observation_stems_fts_integrity",
        "observation_stems_sync",
        "prompt_fts_sync",
        "observation_hash_sync",
        "observation_type_searchable",
        "topic_key_uniqueness",
        "supersession_cycles",
        "settings_readable",
        "cloud_config",
        "memory_language",
        "semantic_model",
        "semantic_vectors",
        "full_text_triggers",
        "journal_mode",
        "busy_timeout",
        "orphan_versions",
        "stored_harness_prompts",
        "stored_credentials",
        "hook_spool",
        Self::STALE_CITATIONS,
    ];

    /// The check that reads the project's repository, so it runs `git` and the
    /// filesystem, and is therefore carried out only when asked for.
    pub const STALE_CITATIONS: &'static str = "stale_citations";

    /// The codes in [`Self::CODES`] that an unfiltered report leaves out.
    ///
    /// A check that costs a process and reads a directory outside the store is
    /// not one every `doctor` should pay, and not one the MCP tool can answer at
    /// all, since it has no repository to look in. Naming it with `--check`
    /// without the means to run it is refused rather than answered with an empty
    /// report that reads as all clear.
    pub const OPT_IN: &'static [&'static str] = &[Self::STALE_CITATIONS];
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DoctorReport {
    pub healthy: bool,
    /// The search a measurement made here was made against.
    ///
    /// `tools/memory-bench` publishes tables of what a search returned, and a
    /// table measured by words alone next to one measured with the semantic
    /// stage on is two measurements wearing one heading: the page quoted a
    /// figure that could have come from either, and nothing on it said which.
    /// The harness reads these facts rather than deriving them again, so the
    /// configuration a page records is the one this binary reported.
    pub search: SearchConfig,
    /// What this build is: its version, the commit it was built from, and the
    /// schema it supports, as `leteo --version` prints it.
    ///
    /// Here for the same reason the two numbers below are: when a store is
    /// refused, the first question is which binary refused it, and between
    /// releases the version alone does not answer.
    pub version: String,
    /// What this database is stamped at, and what the running build reads.
    ///
    /// Facts rather than a check: a store whose version this build does not
    /// understand is refused at `open`, so by the time a report exists the two
    /// agree. They are here because the numbers were nowhere else at all —
    /// answering "what is my store at?" meant opening it with something that
    /// was not Leteo, and the only place either number ever appeared was in
    /// the error raised by the binary that could not open it.
    ///
    /// That is the moment they are least useful. A newer build migrates a
    /// store the first time it opens one, silently and one way, and every
    /// older binary on the machine stops opening it from then on. Reported
    /// here, somebody can see what they have before installing rather than
    /// after.
    pub schema_version: i32,
    pub schema_supported: i32,
    /// Named diagnostics, in a stable order.
    pub checks: Vec<DoctorCheck>,
    /// The whole-file check's verdict, absent when that check was not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrity_check: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign_key_violations: Option<Vec<ForeignKeyViolation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observation_fts_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_fts_ok: Option<bool>,
    pub observations: i64,
    pub observation_fts_rows: i64,
    pub prompts: i64,
    pub prompt_fts_rows: i64,
    pub pending_mutations: i64,
    pub journal_mode: String,
    pub busy_timeout_ms: i64,
    pub issues: Vec<String>,
}

impl DoctorReport {
    /// Whether any check found an error — what `healthy` is the negation of.
    ///
    /// A warning is a finding and is not one of these: the report carries it in
    /// `checks`, `healthy` stays true, and no script acting on the exit code
    /// treats a degraded capability as a broken store.
    pub fn has_error(&self) -> bool {
        self.checks
            .iter()
            .any(|check| !check.ok && check.severity == DoctorSeverity::Error)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PassiveCapture {
    pub session_id: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PassiveCaptureResult {
    pub extracted: usize,
    pub saved: usize,
    pub duplicates: usize,
    /// Learnings past [`normalize::MAX_LEARNINGS`], which this capture did not
    /// keep.
    ///
    /// Counted rather than swallowed. The subagent's context is gone, but the
    /// agent reading the hook's answer still has the text it was handed, so
    /// this is the one number here it can act on.
    ///
    /// [`normalize::MAX_LEARNINGS`]: crate::memory::normalize::MAX_LEARNINGS
    pub dropped: usize,
}
