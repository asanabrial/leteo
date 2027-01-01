//! What each tool sends back, and how much of a memory it shows.

use super::*;

/// Cuts a body down to what a listing shows, and says whether it cut.
///
/// One function rather than one per output type: the two that needed it were
/// written a fortnight apart with identical bodies, which is how a preview
/// length ends up meaning two different things.
fn preview_of(content: String) -> (String, bool) {
    if content.len() <= PREVIEW_BYTES {
        return (content, false);
    }
    (normalize::truncate_content(content, PREVIEW_BYTES), true)
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct Truncation {
    /// The length of the text the bound saw, after any private span was removed.
    pub(super) original_bytes: usize,
    /// The length of what was actually stored.
    pub(super) stored_bytes: usize,
}

/// Builds the storage-cut report from the pre-cut length and what was stored.
///
/// One place, so the tools that report a cut do it the same way and none
/// invents its own pair of numbers.
pub(super) fn storage_truncation(
    original: Option<usize>,
    stored_bytes: usize,
) -> Option<Truncation> {
    original.map(|original_bytes| Truncation {
        original_bytes,
        stored_bytes,
    })
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SaveOutput {
    pub(super) status: String,
    /// Set by `mem_session_summary` when a summary was saved without a name
    /// anybody could find it by; `mem_save` never sets it.
    ///
    /// A summary takes its title from the first line of its body that is not a
    /// heading, is not a bare date, and is at least four words long. When there
    /// is no such line — a heading and a date, which is what the server
    /// instructions warn about in as many words — the memory
    /// falls back to `Session summary: <project>`, which is what several
    /// hundred of them were called before they had headlines, and what made
    /// them unfindable: 9.6% could be retrieved by their own words against
    /// 99.9% of memories with a title of their own.
    ///
    /// The agent that wrote it is the only one who can fix it, and only while
    /// it still remembers what the session was for. So it is told there and
    /// then rather than left to notice months later that a summary has no name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
    /// Set when the title bound cut the title: what was stored is shorter
    /// than what was written. The title is a name, so the cut is reported
    /// beside the body's rather than folded into it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) title_storage_truncation: Option<Truncation>,
    #[serde(flatten)]
    pub(super) project_context: ProjectEnvelope,
    pub(super) observation: SavedMemory,
    /// The memories this one may conflict with, each with the `judgment_id`
    /// `mem_judge` takes. Empty when there is nothing to judge.
    pub(super) candidates: Vec<CandidateOutput>,
    /// Set when the storage bound cut the body: what was stored is shorter than
    /// what was written and the tail was not kept, so the caller has to split
    /// the memory to keep it all. A different cut from `content_truncated`,
    /// which describes the reply's 400-byte preview.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_truncation: Option<Truncation>,
    /// Bytes of the body this save replaced, when it landed on an existing
    /// topic key and changed its content. Absent on an insert, a deduplicated
    /// save, and a change that kept the same text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) replaced_bytes: Option<usize>,
    /// The session this went to, said only when no session_id was passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session_id: Option<String>,
    /// What the relation graph says about the memory this save resolved to, or
    /// about the hidden copy whose text it repeated. A save that names an older
    /// memory — deduplicated, revised, or inserted beside a superseded one —
    /// would otherwise present it as standing, so `caveats` says what a later
    /// memory ruled. Absent when nothing older is involved.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) caveats: Vec<CaveatOutput>,
}

// The rule lives in `crate::recall`, which the opening block, the hint and the
// terminal interface reach without depending on this layer.
pub(super) use crate::recall::read_caveats;

/// [`read_caveats`] for the one memory a reply is about.
pub(super) fn read_caveats_of(
    store: &crate::store::Store,
    sync_id: &str,
) -> (Vec<crate::memory::model::Caveat>, Option<String>) {
    let (mut caveats, note) = read_caveats(store, &[sync_id.to_owned()]);
    (caveats.remove(sync_id).unwrap_or_default(), note)
}

/// Puts a note after whatever a reply's hint already says, so that one line of
/// advice never replaces another.
pub(super) fn append_hint(hint: &mut Option<String>, note: Option<String>) {
    let Some(note) = note else { return };
    *hint = Some(match hint.take() {
        Some(said) => format!("{said} {note}"),
        None => note,
    });
}

/// What an opened memory says once its review date has passed.
///
/// Said here, where the memory, the code and a reason to look are together, and
/// not as a session opens. The state beside it was all an agent got, and no call
/// to `mem_review` was found in the transcripts of two clients.
pub(super) const DUE_HINT: &str = "This memory is due for a reread: check it against what is \
     true now, correct it with mem_update if it is not, then set its next date with mem_review \
     (action mark_reviewed).";

/// The caveats a save's reply carries: those of the memory it resolved to, and
/// only when that memory was there before the save, with the note to add to
/// the hint when the lookup failed.
///
/// An insert can carry them too. When the only memory whose text this save
/// repeated was one a judged relation hides, the save inserts rather than
/// writing where nothing reads, and `overturned` names that hidden copy: the
/// reply then says what happened to the text instead of presenting it as new.
///
/// One function for `mem_save` and `mem_session_summary`, so the two cannot
/// disagree about when a reply speaks for an older memory. A store that cannot
/// answer costs the caveats rather than the save, which has already landed.
pub(super) fn save_caveats(
    store: &crate::store::Store,
    outcome: &AddOutcome,
) -> (Vec<CaveatOutput>, Option<String>) {
    let named: &str = if outcome.kind == AddOutcomeKind::Inserted {
        match outcome.overturned.as_deref() {
            Some(overturned) => overturned,
            None => return (Vec::new(), None),
        }
    } else {
        outcome.observation.sync_id.as_str()
    };
    let (caveats, note) = read_caveats_of(store, named);
    (caveats.into_iter().map(Into::into).collect(), note)
}

impl SaveOutput {
    pub(super) fn new(
        value: AddOutcome,
        candidates: Vec<Candidate>,
        project_context: ProjectEnvelope,
    ) -> Self {
        Self {
            status: outcome_label(value.kind).to_owned(),
            hint: None,
            project_context,
            observation: value.observation.into(),
            candidates: candidates.into_iter().map(Into::into).collect(),
            storage_truncation: None,
            title_storage_truncation: None,
            replaced_bytes: value.replaced.map(|replaced| replaced.bytes),
            session_id: None,
            caveats: Vec::new(),
        }
    }
}

// What a save says about the memory it wrote: enough to confirm what landed
// and to name it in the next call, and none of the body.
//
// The reply used to echo the memory with a 400-byte preview of the caller's
// own words, which bills for the text twice. Measured on five saves, dropping
// the echo and the candidates' sync_ids took the mean reply from 508 to 292
// tokens. On a deduplicated or revised save the memory returned is the one
// already stored, so the title and `type` here are what tell the caller which
// one that was. A body cut by the storage bound is reported by
// `storage_truncation`, not by this.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SavedMemory {
    pub(super) id: i64,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) topic_key: Option<String>,
    /// `active`, `needs_review` or `deleted`. Absent when active.
    #[serde(default = "active_state", skip_serializing_if = "is_active_state")]
    pub(super) state: String,
}

impl From<Observation> for SavedMemory {
    fn from(value: Observation) -> Self {
        let state = value.state().to_owned();
        Self {
            id: value.id,
            kind: value.kind,
            title: value.title,
            topic_key: value.topic_key,
            state,
        }
    }
}

/// What a write answers: the memory it wrote, named.
///
/// `mem_save` has answered this way since its reply was bounded, and this is
/// the same shape. The other five write tools each handed the caller's own text
/// back — a preview of the body or summary it had just sent — which is bytes
/// spent on something already in its context. What it cannot know is which row
/// now holds the text and what the graph says against that row, so that is the
/// whole reply.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct WrittenMemory {
    #[serde(flatten)]
    pub(super) memory: SavedMemory,
    /// Where the memory is filed, which an update can move.
    ///
    /// Omitted when it has no project, which is only a store that never knew
    /// one. A caller that left `project` out of an update does not know which
    /// project the store resolved, and this is the sentence that tells it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project: Option<String>,
    /// When it comes round for a reread, when that is set.
    ///
    /// Marking a memory reviewed is the write that winds this clock, so the
    /// new date is the one thing that write produces and the caller did not
    /// already have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) review_after: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) caveats: Vec<CaveatOutput>,
}

impl WrittenMemory {
    pub(super) fn new(value: Observation, caveats: Vec<crate::memory::model::Caveat>) -> Self {
        Self {
            project: value.project.clone(),
            review_after: value.review_after.as_deref().map(sent_at),
            memory: value.into(),
            caveats: caveats.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct CandidateOutput {
    pub(super) id: i64,
    pub(super) title: String,
    #[serde(rename = "type")]
    pub(super) kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) topic_key: Option<String>,
    pub(super) score: f64,
    pub(super) judgment_id: String,
}

impl From<Candidate> for CandidateOutput {
    fn from(value: Candidate) -> Self {
        Self {
            id: value.id,
            title: value.title,
            kind: value.kind,
            topic_key: value.topic_key,
            score: value.score,
            judgment_id: value.judgment_id,
        }
    }
}

/// What a verdict answers, in the ids the agent gave and can check.
///
/// The full relation record repeated the request — relation, confidence,
/// session and the caller's own reason and evidence — and named the two
/// memories by sync ids the agent never holds, so a wrong direction in a
/// `supersedes` verdict could not be seen. This says the verdict, whether it
/// was stored, and which integer id replaced which.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct JudgeOutput {
    /// The verdict, in the vocabulary `mem_judge` accepts.
    pub(super) relation: String,
    /// `judged` once the verdict is stored; a pair is `pending` until then.
    pub(super) status: String,
    /// On a `supersedes` verdict, the integer id of the memory that replaces
    /// the other — the same id `mem_save` and `mem_search` give.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) superseding_id: Option<i64>,
    /// On a `supersedes` verdict, the integer id of the memory it hides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) superseded_id: Option<i64>,
    /// Set when the storage bound cut the reason before it was stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) reason_storage_truncation: Option<Truncation>,
    /// The same, for the evidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) evidence_storage_truncation: Option<Truncation>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct CompareOutput {
    /// The relation's id, absent on `not_conflict`, which stores nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) sync_id: Option<String>,
    /// On `supersedes`, the integer id of the memory that replaces the other —
    /// `memory_id_a` on this door, the same integer `mem_save` and `mem_search`
    /// give.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) superseding_id: Option<i64>,
    /// On `supersedes`, the integer id of the memory it hides — `memory_id_b`
    /// on this door.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) superseded_id: Option<i64>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ReviewOutput {
    pub(super) action: String,
    /// How many memories this answer carries — the length of `observations`.
    ///
    /// One meaning, not one per action. `mark_reviewed` used to report 1 here
    /// with an empty list beside it, because the number was answering a
    /// different question — how many were marked — in the same field a listing
    /// uses for how many are listed. An agent doing the obvious thing with the
    /// two together, `observations[..count]`, read one and found none.
    ///
    /// The memory that was marked is in `observation`, singular, which is
    /// where a caller that asked to mark one should look.
    pub(super) count: usize,
    /// How many memories are due that this page does not carry.
    ///
    /// The session opening names the whole queue - "eighteen memories to read
    /// again, open it with mem_review" - and the tool it points at answers with
    /// its own page, ten by default against a ceiling of twenty. So an agent
    /// that was told eighteen, obeyed, and saw ten had nothing telling it the
    /// other eight existed: it marks the ten and the queue looks done.
    ///
    /// The same defect `MORE_MATCHED_HINT` exists for on search, and worse
    /// here, because there the caller chose the limit and here another surface
    /// named a number first.
    ///
    /// Counted rather than folded into `count`, which means the length of
    /// `observations` and nothing else - a number that answered a different
    /// question in that field is what this type's own comment above is about.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub(super) due_omitted: usize,
    pub(super) observations: Vec<ObservationOutput>,
    /// The memory that was marked, when this is the answer to marking one.
    ///
    /// It used to be a preview of the body, which the list action had already
    /// sent for the caller to read before marking — a body it already had. One
    /// marked memory came back at 5,499 bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) observation: Option<WrittenMemory>,
    /// Said when the relation graph could not be read, so the memories here
    /// carry no caveats because none were looked up and not because none
    /// exist. Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
    /// The limits this answer had to change from what the caller asked for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) clamped: Vec<ClampedLimit>,
}

impl ReviewOutput {
    pub(super) fn listing(
        value: Vec<Observation>,
        caveats: &std::collections::BTreeMap<String, Vec<crate::memory::model::Caveat>>,
        due: usize,
    ) -> Self {
        let observations = value
            .into_iter()
            .map(|observation| {
                let said = caveats
                    .get(&observation.sync_id)
                    .cloned()
                    .unwrap_or_default();
                let mut output = ObservationOutput::from(observation).preview();
                output.caveats = said.into_iter().map(Into::into).collect();
                output
            })
            .collect::<Vec<_>>();
        Self {
            action: "list".to_owned(),
            count: observations.len(),
            due_omitted: due.saturating_sub(observations.len()),
            observations,
            observation: None,
            hint: None,
            clamped: Vec::new(),
        }
    }

    pub(super) fn marked(value: Observation, caveats: Vec<crate::memory::model::Caveat>) -> Self {
        Self {
            action: "mark_reviewed".to_owned(),
            count: 0,
            // Nothing was listed, so nothing was left out. Marking one reviewed
            // answers about that one; how much queue remains is what a listing
            // is for, and a number here would be the same mistake `count` made.
            due_omitted: 0,
            observations: Vec::new(),
            observation: Some(WrittenMemory::new(value, caveats)),
            hint: None,
            clamped: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SuggestTopicKeyOutput {
    pub(super) topic_key: String,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct DeleteOutput {
    pub(super) id: i64,
    pub(super) hard_delete: bool,
    pub(super) status: String,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ConsolidateOutput {
    pub(super) observation: WrittenMemory,
    /// Set when the storage bound cut the new body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_truncation: Option<Truncation>,
    /// Set when the title bound cut the new title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) title_storage_truncation: Option<Truncation>,
    /// Set when invisible or bidirectional characters were removed before the
    /// replacement was stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct PinOutput {
    pub(super) id: i64,
    pub(super) sync_id: String,
    pub(super) pinned: bool,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct TimelineOutput {
    pub(super) focus: ObservationOutput,
    pub(super) before: Vec<TimelineEntryOutput>,
    pub(super) after: Vec<TimelineEntryOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session_info: Option<SessionOutput>,
    /// How many of the session come before the focus, and how many after.
    /// `before` and `after` are capped by the window you asked for, so these
    /// say whether there is more on either side.
    pub(super) before_total: i64,
    pub(super) after_total: i64,
    /// Said when the relation graph could not be read, so the neighbours carry
    /// no caveats because none were looked up and not because none exist.
    /// Absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
    /// The limits this answer had to change from what the caller asked for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) clamped: Vec<ClampedLimit>,
}

impl TimelineOutput {
    pub(super) fn new(
        value: TimelineResult,
        caveats: &std::collections::BTreeMap<String, Vec<crate::memory::model::Caveat>>,
    ) -> Self {
        let said = |sync_id: &str| -> Vec<CaveatOutput> {
            caveats
                .get(sync_id)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect()
        };
        let entry = |entry: TimelineEntry| {
            let caveats = said(&entry.sync_id);
            let mut output = TimelineEntryOutput::from(entry).preview();
            output.caveats = caveats;
            output
        };
        let focus_caveats = said(&value.focus.sync_id);
        let mut focus = ObservationOutput::from(value.focus).preview();
        focus.caveats = focus_caveats;
        Self {
            // Previewed like its neighbours, and this used to be the one
            // exception.
            //
            // The reasoning was that the caller named this memory by id, so it
            // should arrive whole. Two things say otherwise. The tool's own
            // description promises "a 400-byte preview marked
            // `content_truncated`; read one in full with mem_get_observation",
            // which was false for the very memory the call is about — a
            // published limit that is not the applied one. And the three-layer
            // pattern this module documents puts opening a body whole in
            // `mem_get_observation`, not here: search finds an id, the timeline
            // shows what surrounded it, and that one opens it.
            //
            // Measured with a 20,000-byte body: the reply was 20,851 bytes,
            // which is the whole memory plus its neighbours' previews. It was
            // found by a guard that gives every surface something huge and
            // requires a small answer, rather than by reading this line.
            focus,
            before: value.before.into_iter().map(entry).collect(),
            after: value.after.into_iter().map(entry).collect(),
            session_info: value.session_info.map(Into::into),
            before_total: value.before_total,
            after_total: value.after_total,
            hint: None,
            clamped: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct TimelineEntryOutput {
    pub(super) id: i64,
    pub(super) session_id: String,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) title: String,
    pub(super) content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project: Option<String>,
    pub(super) scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) topic_key: Option<String>,
    #[serde(default = "once", skip_serializing_if = "is_once")]
    pub(super) revision_count: i64,
    #[serde(default = "once", skip_serializing_if = "is_once")]
    pub(super) duplicate_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_seen_at: Option<String>,
    pub(super) created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) deleted_at: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) is_focus: bool,
    // Not described: every tool that previews says so in its own description,
    // and a guard holds it there — this was the same sentence a third time, in
    // ten schemas, for 118 bytes each.
    //
    // Present and true when `content` is a preview rather than the whole
    // memory. Read it in full with `mem_get_observation`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) content_truncated: bool,
    /// What the graph says about this memory, when anything does. Omitted when
    /// empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) caveats: Vec<CaveatOutput>,
}

impl TimelineEntryOutput {
    /// The same preview rule as every other listing.
    ///
    /// A timeline of ten neighbours came to 18,251 tokens because each one
    /// carried its whole body — more than a ten-result search cost before any
    /// of this. The memory the caller named by id keeps its full text; its
    /// neighbours are a list to choose from.
    pub(super) fn preview(mut self) -> Self {
        (self.content, self.content_truncated) = preview_of(self.content);
        self
    }
}

/// A stored instant as a reply sends it: to the minute.
///
/// The opening block and two fields here already cut the seconds, and every
/// other reply still paid for them: about 26 tokens a search, over 59 recorded
/// ones. Only a reply is cut. What decides whether `updated_at` is worth
/// sending compares the stored values, so a memory revised within the minute it
/// was written still says so.
pub(super) fn sent_at(stored: &str) -> String {
    normalize::to_the_minute(stored).to_owned()
}

impl From<TimelineEntry> for TimelineEntryOutput {
    fn from(value: TimelineEntry) -> Self {
        Self {
            id: value.id,
            session_id: value.session_id,
            kind: value.kind,
            title: value.title,
            content: value.content,
            tool_name: value.tool_name,
            project: value.project,
            scope: value.scope,
            topic_key: value.topic_key,
            revision_count: value.revision_count,
            duplicate_count: value.duplicate_count,
            last_seen_at: value
                .last_seen_at
                .filter(|seen| *seen != value.created_at)
                .as_deref()
                .map(sent_at),
            updated_at: (value.updated_at != value.created_at).then(|| sent_at(&value.updated_at)),
            created_at: sent_at(&value.created_at),
            deleted_at: value.deleted_at.as_deref().map(sent_at),
            is_focus: value.is_focus,
            content_truncated: false,
            caveats: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct CapturePassiveOutput {
    #[serde(flatten)]
    pub(super) project_context: ProjectEnvelope,
    pub(super) extracted: usize,
    pub(super) saved: usize,
    pub(super) duplicates: usize,
    /// Learnings past the ceiling, which this capture did not keep.
    ///
    /// The hook has said this since the ceiling went in; this door, which is
    /// the same door one layer up, did not. Without it the three numbers above
    /// stop adding up — five hundred extracted, eighty saved, none duplicate —
    /// and four hundred and twenty memories go missing with nothing said.
    ///
    /// Always sent, like the three it belongs with: a zero here is an answer,
    /// not an absence.
    pub(super) dropped: usize,
    /// Why nothing came out, when nothing did.
    ///
    /// Three zeros and no explanation is what this used to answer, and an
    /// agent reading them has no way to tell "there was nothing worth keeping
    /// in that text" from "you wrote the section in a shape I do not read".
    /// It is the second far more often: extraction wants a markdown heading on
    /// its own line and a numbered or bulleted list under it, and text that
    /// says `Key learnings: the pool leaked` inline yields nothing at all.
    ///
    /// Measured on 872 real subagent outputs from this machine's transcripts,
    /// **none** carried that heading — the sections agents actually write are
    /// `Verification`, `Blocking`, `Summary`, `Verdict`. So the silent-zero
    /// answer is the normal answer, not the rare one. `mem_search` has said
    /// why it came back empty since the day it was written; this had not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
    /// The session these went to, said only when no session_id was passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session_id: Option<String>,
}

impl CapturePassiveOutput {
    pub(super) fn new(value: PassiveCaptureResult, project_context: ProjectEnvelope) -> Self {
        Self {
            project_context,
            extracted: value.extracted,
            saved: value.saved,
            duplicates: value.duplicates,
            dropped: value.dropped,
            // The ceiling first, because it is the one an agent can do
            // something about: the text is still in front of it. Nothing
            // extracted is the commoner answer and the quieter one.
            hint: if value.dropped > 0 {
                Some(learnings_dropped_hint(value.extracted, value.dropped))
            } else {
                (value.extracted == 0).then(|| NOTHING_EXTRACTED_HINT.to_owned())
            },
            session_id: None,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct MergeProjectsOutput {
    pub(super) canonical: String,
    /// Every name the merge moved, not only the spelling the caller typed.
    ///
    /// A separator variant that no store uses as a project of its own is
    /// folded with its source, and the caller has to be able to see that it
    /// happened without counting rows.
    pub(super) sources_merged: Vec<String>,
    pub(super) observations_updated: i64,
    pub(super) sessions_updated: i64,
    pub(super) prompts_updated: i64,
    /// Said when the canonical project had to take over a source's enrolment.
    ///
    /// A merge is a request to join two names, not to start replicating one,
    /// and this is the part of it that changes what leaves the machine. Absent
    /// when nothing was being replicated, which is most merges.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) enrolment_moved: bool,
    /// How many topic keys now name two live memories in the merged project.
    ///
    /// Each project may have had its own memory under one key, legitimately.
    /// Together they share the key, and revising one finds only the most
    /// recently updated of the two — so the other stops being reachable by its
    /// own key. Absent when a merge left none, which is most merges.
    #[serde(default, skip_serializing_if = "is_zero_count")]
    pub(super) topic_key_collisions: i64,
    /// Said when everything moved into a name the store did not hold.
    ///
    /// A rename and a typo in `to` are the same call, and this is what tells
    /// them apart. Absent on an ordinary merge into a project that was already
    /// there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) canonical_created: bool,
}

fn is_zero_count(value: &i64) -> bool {
    *value == 0
}

impl From<MergeResult> for MergeProjectsOutput {
    fn from(value: MergeResult) -> Self {
        Self {
            canonical: value.canonical,
            sources_merged: value.sources_merged,
            enrolment_moved: value.enrolment_moved,
            observations_updated: value.observations_updated,
            sessions_updated: value.sessions_updated,
            prompts_updated: value.prompts_updated,
            topic_key_collisions: value.topic_key_collisions,
            canonical_created: value.canonical_created,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct CurrentProjectOutput {
    pub(super) project: String,
    pub(super) project_source: String,
    pub(super) project_path: String,
    pub(super) cwd: String,
    pub(super) available_projects: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) error_hint: Option<String>,
}

impl From<ProjectDetection> for CurrentProjectOutput {
    fn from(value: ProjectDetection) -> Self {
        Self {
            project: value.project,
            project_source: value.source,
            project_path: value.path,
            cwd: std::env::current_dir()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            available_projects: value.available_projects,
            warning: value.warning,
            error_hint: value.error_hint,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct DoctorOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) check: Option<String>,
    /// Present only when a project was explicitly requested and matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project_stats: Option<ProjectStatsOutput>,
    pub(super) healthy: bool,
    /// What this build is: its version, the commit it was built from, and the
    /// schema it supports, as `leteo --version` prints it.
    pub(super) version: String,
    /// What the store is stamped at, and what this build reads. Carried so an
    /// agent can say which of the two is behind when a binary refuses a store.
    pub(super) schema_version: i32,
    pub(super) schema_supported: i32,
    /// The search this run's answers are searched under: whether the semantic
    /// stage may run, the language a new memory is recorded in, where a
    /// verified model was found and how much of the store it can see.
    ///
    /// The same object `leteo doctor` prints, because a benchmark that records
    /// what it measured must not read one report and a person another.
    pub(super) search: SearchConfigOutput,
    pub(super) checks: Vec<DoctorCheckOutput>,
    /// The whole-file check's verdict, absent when that check was not run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) integrity_check: Option<Vec<String>>,
    /// The violations, as examples rather than as an inventory.
    ///
    /// `PRAGMA foreign_key_check` answers one row per orphaned row, and this
    /// list carried every one of them into an agent's context: 300 orphans made
    /// a 54.7 KB reply, and the number scales with the damage — which is to say
    /// the reply is largest exactly when something is wrong and an agent is
    /// trying to read what. Nothing is lost by cutting it. The count is already
    /// a sentence in `issues`, the repair is `leteo doctor --repair` rather
    /// than anything done per row, and a person who wants the inventory has
    /// `leteo doctor` at a terminal, where there is no context window to spend
    /// and the store's own report is uncut.
    pub(super) foreign_key_violations: Option<Vec<ForeignKeyViolationOutput>>,
    /// How many violations there were beyond the ones listed.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub(super) foreign_key_violations_omitted: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) observation_fts_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) prompt_fts_ok: Option<bool>,
    pub(super) observations: i64,
    pub(super) observation_fts_rows: i64,
    pub(super) prompts: i64,
    pub(super) prompt_fts_rows: i64,
    pub(super) pending_mutations: i64,
    pub(super) journal_mode: String,
    pub(super) busy_timeout_ms: i64,
    pub(super) issues: Vec<String>,
}

impl DoctorOutput {
    pub(super) fn new(
        report: DoctorReport,
        project: Option<String>,
        check: Option<String>,
        project_stats: Option<crate::memory::model::ProjectStats>,
    ) -> Self {
        Self {
            project,
            check,
            project_stats: project_stats.map(Into::into),
            healthy: report.healthy,
            search: report.search.into(),
            version: report.version,
            schema_version: report.schema_version,
            schema_supported: report.schema_supported,
            checks: report.checks.into_iter().map(Into::into).collect(),
            integrity_check: report.integrity_check,
            foreign_key_violations: report.foreign_key_violations.as_ref().map(|violations| {
                violations
                    .iter()
                    .take(VIOLATION_EXAMPLES)
                    .cloned()
                    .map(Into::into)
                    .collect()
            }),
            foreign_key_violations_omitted: report
                .foreign_key_violations
                .as_ref()
                .map(|violations| violations.len().saturating_sub(VIOLATION_EXAMPLES))
                .unwrap_or(0),
            observation_fts_ok: report.observation_fts_ok,
            prompt_fts_ok: report.prompt_fts_ok,
            observations: report.observations,
            observation_fts_rows: report.observation_fts_rows,
            prompts: report.prompts,
            prompt_fts_rows: report.prompt_fts_rows,
            pending_mutations: report.pending_mutations,
            journal_mode: report.journal_mode,
            busy_timeout_ms: report.busy_timeout_ms,
            issues: report.issues,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SearchConfigOutput {
    /// Whether the semantic stage may run at all; on unless it was turned off.
    pub(super) semantic_search: bool,
    /// The language a new memory is recorded under, as an ISO 639-1 code.
    pub(super) language: String,
    /// Whether that language follows each memory's words instead of a setting.
    pub(super) language_detected: bool,
    /// Where a verified model was found. Absent when there is none, and search
    /// is then by words only whatever `semantic_search` says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) model: Option<String>,
    /// Memories with a current vector out of the memories the stage can reach.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) vectors: Option<VectorCoverageOutput>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct VectorCoverageOutput {
    pub(super) covered: i64,
    pub(super) total: i64,
}

impl From<crate::memory::model::SearchConfig> for SearchConfigOutput {
    fn from(value: crate::memory::model::SearchConfig) -> Self {
        Self {
            semantic_search: value.semantic_search,
            language: value.language,
            language_detected: value.language_detected,
            model: value.model,
            vectors: value.vectors.map(|coverage| VectorCoverageOutput {
                covered: coverage.covered,
                total: coverage.total,
            }),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct DoctorCheckOutput {
    pub(super) code: String,
    pub(super) ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) detail: Option<String>,
    /// `error`, `warning` or `info`. Only an `error` makes the report
    /// unhealthy; a `warning` is a degraded capability and is kept here.
    ///
    /// Appended after `detail`, as on [`crate::memory::model::DoctorCheck`],
    /// so the two reports carry the same fields in the same order.
    pub(super) severity: String,
}

impl From<crate::memory::model::DoctorCheck> for DoctorCheckOutput {
    fn from(value: crate::memory::model::DoctorCheck) -> Self {
        Self {
            code: value.code,
            ok: value.ok,
            severity: value.severity.as_str().to_owned(),
            detail: value.detail,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ProjectStatsOutput {
    pub(super) name: String,
    pub(super) observation_count: i64,
    pub(super) session_count: i64,
    pub(super) prompt_count: i64,
    /// The newest instant anything happened in this project, carried so the
    /// per-project detail `mem_stats` sends an agent to can answer the same
    /// question its bounded list does. Absent only for a project whose every row
    /// lacks a timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_activity: Option<String>,
    pub(super) directories: Vec<String>,
}

impl From<crate::memory::model::ProjectStats> for ProjectStatsOutput {
    fn from(value: crate::memory::model::ProjectStats) -> Self {
        Self {
            name: value.name,
            observation_count: value.observation_count,
            session_count: value.session_count,
            prompt_count: value.prompt_count,
            last_activity: value.last_activity.as_deref().map(sent_at),
            directories: value.directories,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ForeignKeyViolationOutput {
    pub(super) table: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) row_id: Option<i64>,
    pub(super) parent: String,
    pub(super) foreign_key_index: i64,
}

impl From<ForeignKeyViolation> for ForeignKeyViolationOutput {
    fn from(value: ForeignKeyViolation) -> Self {
        Self {
            table: value.table,
            row_id: value.row_id,
            parent: value.parent,
            foreign_key_index: value.foreign_key_index,
        }
    }
}

/// What to say when one turn left more learnings than a turn may leave.
///
/// The bound is `normalize::MAX_LEARNINGS` and the reason it exists is that a
/// capture writes a row and three full-text triggers per learning inside a call
/// somebody is waiting on. What matters here is that the caller still has the
/// text the subagent no longer has, so the rest are not lost yet — the same
/// reasoning the hook uses when the store refuses a capture outright.
pub(super) fn learnings_dropped_hint(extracted: usize, dropped: usize) -> String {
    let rest = if dropped == 1 {
        "one was not stored. If it matters, save it".to_owned()
    } else {
        format!("{dropped} were not stored. If any of them matter, save them")
    };
    format!(
        "That text left {extracted} learnings and Leteo kept the first {}; {rest} with mem_save while you still have it.",
        crate::memory::normalize::MAX_LEARNINGS
    )
}

/// What to say when a capture found nothing to keep.
///
/// Named rather than written where it is used, so the guard that checks every
/// sentence an agent reads can find it — and it needed finding: written inline,
/// it carried eighteen spaces of Rust indentation into the middle of itself.
pub(super) const NOTHING_EXTRACTED_HINT: &str = "No learnings were extracted. This reads a \
    markdown heading on a line of its own - `## Key Learnings` or `## Aprendizajes \
    Clave` - followed by a numbered or bulleted list, and keeps items of at least \
    four words. To save one fact you already have, call mem_save instead.";

/// What to say when an update asked for what the memory already holds.
///
/// The write used to run anyway, so `revision_count` and `updated_at` moved and
/// `include_history` showed nothing new — a revision nobody performed, counted
/// by every reader that trusts the number. Nothing is written now, and the
/// reply says so rather than looking like an ordinary update that happened to
/// change nothing visible.
pub(super) const UNCHANGED_UPDATE_HINT: &str = "Nothing you asked for differs from \
    what the memory already holds, so it was left as it was: its revision count did \
    not move and no version was written.";

/// What to say when a summary could not be named after itself.
pub(super) const UNNAMED_SUMMARY_HINT: &str = "This summary was saved without a \
    headline, so it is called after its project and nobody will find it by what it \
    was about. A summary takes its title from the first line of its body that is \
    not a heading, is not a bare date, and is at least four words long. Call \
    mem_update on it with a title, or save it again opening with a line that says \
    what the session was for.";

/// What to say when the scope somebody sent is not one of the three.
///
/// A scope Leteo does not know is *replaced* — `normalize::scope` folds
/// anything else onto `project`, because losing a memory at the door over a
/// label is a worse answer than filing it where almost all of them belong — so
/// the caller's own value is discarded, and a read narrowed to the scope they
/// asked for will never return the memory they believe they filed there.
///
/// Said to whoever wrote it, while they still know what the memory was. A type
/// Leteo does not know is folded the same way and needs no sentence: it becomes
/// a documented kind, which a filter can reach.
pub(crate) fn refiled_scope_hint(asked: &str) -> String {
    format!(
        "Scope {asked:?} is not one of {}, so this memory was filed as {}. A read narrowed to the scope you asked for will not return it.",
        crate::memory::normalize::SCOPES.join(", "),
        crate::memory::normalize::SCOPES[0]
    )
}

/// What to say when a write stored less than it was given, and nobody asked it to.
///
/// Invisible and bidirectional Unicode is stripped before storage because a
/// memory is replayed into every future session, and a bidirectional override
/// makes a line read differently from the bytes search indexes. A credential is
/// replaced because the store is copied into backups and peers. Nothing is
/// blocked and nothing is otherwise changed, so the note is the whole cost of
/// the write going through rather than being refused.
///
/// It names the kind of credential and never the value: a reply is text that
/// is kept too.
pub(crate) fn removed_hint(removed: &crate::memory::normalize::Removed) -> Option<String> {
    let mut said = Vec::new();
    if removed.invisible > 0 {
        let verb = if removed.invisible == 1 {
            "character was"
        } else {
            "characters were"
        };
        said.push(format!(
            "{} invisible or bidirectional {verb} removed before storing.",
            removed.invisible
        ));
    }
    if !removed.credentials.is_empty() {
        said.push(format!(
            "Redacted before storing: {}. Leteo does not keep credentials; say where it is kept instead.",
            removed.credentials.join(", ")
        ));
    }
    (!said.is_empty()).then(|| said.join(" "))
}

/// What to say when a search matched nothing.
///
/// Full-text search matches words, not meanings, and the two languages in play
/// are rarely the same one: memories are written by an agent and are usually in
/// English, while the question often is not. Measured on a real store of 3525
/// memories, an English term finds between 2 and 20 of them where its Spanish
/// equivalent finds none — `test` 20 against `prueba` 0, `warning` 9 against
/// `aviso` 0. Nothing about `{"count": 0}` says any of that, so it reads
/// exactly like "this was never saved" and the reader stops looking.
///
/// Said to whoever asked, on both surfaces. An agent gets it in the answer; a
/// person at a terminal gets it on stderr, because `leteo search` answers with
/// a JSON array that something may be parsing and a sentence does not belong
/// in it.
pub(crate) const NO_MATCH_HINT: &str = "No memory matched those words. Full-text search \
    matches words, not meanings: try identifiers, paths, numbers or error \
    strings, which carry across languages unchanged, or the same idea in the \
    language the memories are written in - the session context says which. \
    mem_context lists recent work without needing a query.";

/// What to say when the words matched, in a project this is not.
///
/// An empty answer has two reasons and they call for opposite actions.
/// [`NO_MATCH_HINT`] says the store has never heard of this — rewrite the
/// question. But when the project was chosen by the directory rather than
/// asked for, the answer may be empty because the memory is filed elsewhere,
/// and telling somebody to use fewer, more distinctive words sends them to
/// rewrite a question that was already right.
///
/// Worse for an agent than for a person: it will rewrite, come back empty
/// again, and report that the store does not know.
///
/// One sentence for both surfaces, with each naming its own way of widening —
/// `--all-projects` at a terminal, `all_projects` in a tool call. The reason is
/// one fact and was written out on one surface only, which is how the two came
/// to disagree about what an empty answer means.
/// `cap` is what the count was measured against, and it decides whether the
/// number is a count or a floor.
///
/// Two callers ask this and they measure differently. The opening block and
/// `mem_context` count memories outside the project up to [`ELSEWHERE_CAP`], so
/// a hundred means "a hundred or more". A search counts the strict pass with the
/// project narrowing lifted, capped at the caller's own limit — the words have
/// to be there, so every row it counts is one `--all-projects` will show. It
/// used to run the whole search again and count the page that came back, nearest
/// and semantic stages included: on a query matching 332 memories in other
/// projects that said "1" at `limit: 1`, "3" at 3, "10" at 10 and "20" at 20 —
/// the number was the question restated — and the rows it counted were the
/// nearest stage's guesses, which answer 67.9% of questions the store cannot
/// answer.
///
/// It cannot say more than its cap either way, so what it says is that: `N` for
/// a number the cap did not touch, and `N or more` for one it did.
/// How many orphaned rows a diagnosis shows before it starts counting instead.
///
/// Enough to see the shape of the damage — which table, which parent — and few
/// enough that a reply about a broken store does not itself become the problem.
/// The same number every other list on this surface stops at.
pub(super) const VIOLATION_EXAMPLES: usize = 20;

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

pub(crate) fn no_match_here_hint(
    project: &str,
    elsewhere: usize,
    cap: usize,
    widen: &str,
) -> String {
    let elsewhere = if elsewhere >= cap {
        format!("{elsewhere} or more")
    } else {
        elsewhere.to_string()
    };
    format!(
        "Nothing in {project}, which is the project this directory belongs to, but {elsewhere} elsewhere - pass {widen} to search the whole store."
    )
}

/// A limit the caller sent and the value the store actually applied.
///
/// The schemas publish their maxima, and every one of them was enforced by
/// quietly reducing the number: `limit: 21` became twenty, `before: 21` became
/// twenty, `byte_limit: 49001` became the setting's ceiling. A caller comparing
/// counts had no way to tell a short answer from a shortened request, and a
/// number the tool chose for itself is one it has to say. Structured rather
/// than a hint sentence, because a hint carries one line of advice and the
/// search's own is already spoken for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub(super) struct ClampedLimit {
    /// The argument, as the schema names it.
    pub(super) field: String,
    /// What the caller asked for.
    pub(super) requested: usize,
    /// What the store applied.
    pub(super) applied: usize,
}

/// Every limit the answer had to change, in argument order.
///
/// `requested != applied` rather than `>`: the published minimums are floors
/// too, and `limit: 0` on a page was raised to one without a word, which is the
/// same silent substitution at the other end of the range.
pub(super) fn clamped_limits(asked: &[(&str, usize, usize)]) -> Vec<ClampedLimit> {
    asked
        .iter()
        .filter(|(_, requested, applied)| requested != applied)
        .map(|(field, requested, applied)| ClampedLimit {
            field: (*field).to_owned(),
            requested: *requested,
            applied: *applied,
        })
        .collect()
}

/// What to say when the caller's own limit is what ended the list.
///
/// A full page and an exhausted one are the same shape, and the reply only ever
/// said which when the *store's* maximum was the one that ended it. The default
/// limit is ten: over sixty real questions eighteen came back with exactly ten
/// and seventeen of those had more, so an agent reading a full page was, nine
/// times in ten, reading part of an answer and being told nothing.
pub(crate) const MORE_MATCHED_HINT: &str = "More matched than were returned. Ask again with a higher limit for the rest, or narrow the query - by type or project - to see the ones that matter first.";

/// What to say when the *store's* maximum is what ended the list.
///
/// Its sibling above, for the caller's own limit. This one lives here rather
/// than inline beside the reply because two surfaces reach the cap and only one
/// used to mention it: `mem_search` said so and `leteo search --limit 50`
/// printed twenty rows in silence, which reads as twenty matches. Asking again
/// with a higher limit — which is what the sibling sentence advises — cannot
/// work here, so the two sentences must not be swapped for one another.
pub(crate) fn clamped_hint(cap: usize) -> String {
    format!(
        "This is the most a single search returns ({cap}), not everything that matched. \
         Narrow the query, or filter by type or project, to see the rest."
    )
}

/// How far the count behind that sentence goes before it stops.
///
/// `project <> ?` is not a range, so no index answers it and an exact count
/// reads every live row of the store. Bounding it makes the answer constant in
/// the size of the store; saying "100 or more" rather than a number that was
/// never counted keeps the published limit and the applied one the same.
pub(crate) const ELSEWHERE_CAP: usize = 100;

/// What to say when the widened retry is what found these.
///
/// Nothing matched every word, so the search asked again for any of them.
/// Measured over two hundred questions against a real store that retry found
/// the right memory every time it ran — but it also answers a question nobody
/// quite asked, and an agent that reads these as exact matches will overstate
/// what the store actually says. So they arrive labelled, one line, once.
pub(crate) const PARTIAL_MATCH_HINT: &str = "No memory matched every word, so these \
    matched some of them — check each one against the question before relying \
    on it. Fewer, more distinctive words usually match exactly.";

/// What to say when the semantic stage had a hand in the answer.
///
/// The words found nothing, or only the weakest of what they can find, so the
/// search went on to look by meaning — and a memory found that way may contain
/// none of the words asked for. An agent that reads it as a match on those
/// words will quote a memory for something it never says, so the rows arrive
/// labelled `semantic` and the page says why once.
///
/// The page can be mixed. On a `nearest` answer the rows the words found are
/// `partial` and the rows the stage added are `semantic`, so the sentence says
/// which is which and claims about each row only what is true of it: a
/// sentence saying "these were found by meaning" would be false of the others.
pub(crate) const SEMANTIC_MATCH_HINT: &str = "No memory matched every word. A result marked \
    semantic was found by meaning rather than by your words and may contain none \
    of them; any other matched only some of them. Check each one against the \
    question before relying on it.";

/// What to say when the search had to correct a term to answer.
///
/// A corrected answer is not a strict one: the words that came back match
/// *other* words than the ones typed, and an agent that reads the page without
/// knowing that will treat a typo's answer as an exact one. So every
/// substitution is named, in the caller's own order, with the word the store
/// read and the word it was asked for.
///
/// Built here and only here, so the tool and the command line cannot come to
/// word the same fact differently — the defect the "nothing in this project"
/// sentence already paid for once.
pub(crate) fn corrected_terms_hint(corrections: &[crate::store::Correction]) -> String {
    let substitutions = corrections
        .iter()
        .map(|correction| {
            format!(
                "\"{}\" instead of \"{}\"",
                correction.used, correction.asked
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "No memory matched every word as typed, so the search used corrected terms: searched for {substitutions}."
    )
}

/// One row of a search page, cut the way both doors show it.
///
/// The first three rows carry a 400-byte preview and the rest carry the title,
/// type and id only. The rule lived inside `SearchOutput::new` while
/// `leteo search` printed the whole body of every row — a measured 55,529-byte
/// reply for one memory where the tool sent 400 — so it moved here and both
/// surfaces read it.
fn search_row(
    result: SearchResult,
    rank: usize,
    envelope_project: Option<&str>,
    query: &str,
) -> (SearchHit, bool, bool) {
    let (partial, semantic) = (result.partial, result.semantic);
    let mut observation = ObservationOutput::from(result.observation);
    if rank < crate::mcp::SEARCH_PREVIEW_ROWS {
        (observation.content, observation.content_truncated) =
            search_preview_of(observation.content, query, semantic);
    } else {
        observation.content = String::new();
        observation.content_truncated = false;
    }
    (
        SearchHit::new(observation, envelope_project),
        partial,
        semantic,
    )
}

/// A leading row's preview, preferring a complete late paragraph whose
/// distinct query-term coverage beats the prefix.
///
/// A literal match past the 400-byte cut used to be invisible while the row
/// ranked first on those same words, which sent the agent to a second read for
/// text the page could show. The excerpt is a whole paragraph from the body, so
/// a negation or condition around the match stays with it. The
/// highest-coverage paragraph wins before the budget check: an oversized winner
/// gives its own best sentences rather than falling to a less relevant
/// paragraph that happens to fit, and the prefix stands when those cover no
/// more than it does. Semantic-only rows and queries with no content terms keep
/// the prefix too, because no lexical passage is evidence for them.
fn search_preview_of(content: String, query: &str, semantic: bool) -> (String, bool) {
    if semantic || content.len() <= PREVIEW_BYTES {
        return preview_of(content);
    }
    let terms = query_terms(query);
    if terms.is_empty() {
        return preview_of(content);
    }
    let prefix = normalize::truncate_content(content.clone(), PREVIEW_BYTES);
    let prefix_body = prefix
        .strip_suffix(normalize::TRUNCATED_MARKER)
        .unwrap_or(&prefix);
    let prefix_coverage = coverage(&words_in(prefix_body), &terms);
    let mut winner: Option<(&str, usize)> = None;
    for paragraph in paragraphs(&content) {
        let covered = coverage(&words_in(paragraph), &terms);
        if winner.is_none_or(|(_, best)| covered > best) {
            winner = Some((paragraph, covered));
        }
    }
    if let Some((paragraph, covered)) = winner
        && covered > prefix_coverage
    {
        let room =
            PREVIEW_BYTES - SEARCH_OMITTED_PREFIX.len() - 1 - normalize::TRUNCATED_MARKER.len();
        let excerpt = if paragraph.len() <= room {
            Some(paragraph)
        } else {
            best_sentences(paragraph, &terms, room, prefix_coverage)
        };
        if let Some(excerpt) = excerpt {
            return (
                format!(
                    "{SEARCH_OMITTED_PREFIX}{excerpt} {}",
                    normalize::TRUNCATED_MARKER
                ),
                true,
            );
        }
    }
    (prefix, true)
}

/// The run of whole, adjacent sentences that covers the most query terms within
/// `room`, or nothing when none covers more than `to_beat`.
///
/// Replayed over 86 recorded searches, the paragraph that matched best was too
/// long to show in 94 of 224 previews, and the row fell back to an opening that
/// matched less. A sentence is never cut and two that are apart are never
/// joined. The room left over goes to the sentence before the run first,
/// because that is where a condition or a negation usually is, and then to the
/// ones after it. What still does not fit is what the two markers are for.
fn best_sentences<'a>(
    paragraph: &'a str,
    terms: &[Vec<String>],
    room: usize,
    to_beat: usize,
) -> Option<&'a str> {
    let spans = sentences(paragraph);
    let covered: Vec<Vec<usize>> = spans
        .iter()
        .map(|span| {
            let words = words_in(&paragraph[span.clone()]);
            (0..terms.len())
                .filter(|&term| terms[term].iter().all(|word| words.contains(word)))
                .collect()
        })
        .collect();
    let fits = |first: usize, last: usize| spans[last].end - spans[first].start <= room;
    let mut best: Option<(usize, usize)> = None;
    let mut most = to_beat;
    for first in (0..spans.len()).filter(|&first| !covered[first].is_empty()) {
        let mut seen: std::collections::HashSet<usize> = std::collections::HashSet::new();
        for last in (first..spans.len()).take_while(|&last| fits(first, last)) {
            seen.extend(&covered[last]);
            if seen.len() > most {
                most = seen.len();
                best = Some((first, last));
            }
        }
    }
    let (mut first, mut last) = best?;
    if first > 0 && fits(first - 1, last) {
        first -= 1;
    }
    while last + 1 < spans.len() && fits(first, last + 1) {
        last += 1;
    }
    Some(&paragraph[spans[first].start..spans[last].end])
}

/// Where each sentence of a paragraph starts and ends, edge whitespace left out.
///
/// A line break ends one too, which is what separates the items of a list. A
/// colon and a semicolon do not: they often join a condition to what it governs.
fn sentences(paragraph: &str) -> Vec<std::ops::Range<usize>> {
    let mut spans = Vec::new();
    let mut start = 0;
    let mut close = |end: usize, start: &mut usize| {
        let raw = &paragraph[*start..end];
        let text = raw.trim_start();
        let from = end - text.len();
        let text = text.trim_end();
        if !text.is_empty() {
            spans.push(from..from + text.len());
        }
        *start = end;
    };
    let mut characters = paragraph.char_indices().peekable();
    while let Some((at, character)) = characters.next() {
        let end = at + character.len_utf8();
        let stops = matches!(character, '.' | '!' | '?')
            && characters
                .peek()
                .is_some_and(|(_, next)| next.is_whitespace());
        if stops || character == '\n' {
            close(end, &mut start);
        }
    }
    close(paragraph.len(), &mut start);
    spans
}

/// Complete paragraphs separated by blank lines, with only edge whitespace
/// trimmed so the excerpt stays a verbatim slice of the body.
fn paragraphs(content: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        if line.trim().is_empty() {
            let paragraph = content[start..line_start].trim();
            if !paragraph.is_empty() {
                found.push(paragraph);
            }
            start = offset;
        }
    }
    let paragraph = content[start..].trim();
    if !paragraph.is_empty() {
        found.push(paragraph);
    }
    found
}

/// The query's content terms as lowercase alphanumeric word tokens, so a term
/// matches a paragraph once without rescanning the paragraph for each term.
fn query_terms(query: &str) -> Vec<Vec<String>> {
    normalize::content_terms(query)
        .into_iter()
        .map(|term| {
            normalize::unquote_fts_term(&term)
                .split(|character: char| !character.is_alphanumeric())
                .filter(|word| !word.is_empty())
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
        })
        .filter(|term: &Vec<String>| !term.is_empty())
        .collect()
}

fn words_in(text: &str) -> std::collections::HashSet<String> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn coverage(words: &std::collections::HashSet<String>, terms: &[Vec<String>]) -> usize {
    terms
        .iter()
        .filter(|term| term.iter().all(|word| words.contains(word)))
        .count()
}

/// The page `leteo search` prints: the tool's rows, as JSON.
///
/// As JSON rather than as [`SearchHit`] so the terminal and the tool cannot
/// drift apart without a test failing, and so the CLI does not have to grow a
/// second copy of the preview rule.
pub(crate) fn search_page(results: Vec<SearchResult>, query: &str) -> Vec<serde_json::Value> {
    results
        .into_iter()
        .enumerate()
        .map(|(rank, result)| {
            let (observation, partial, semantic) = search_row(result, rank, None, query);
            serde_json::to_value(SearchResultOutput {
                observation,
                partial,
                semantic,
            })
            .unwrap_or(serde_json::Value::Null)
        })
        .collect()
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SearchOutput {
    #[serde(flatten)]
    pub(super) project_context: ProjectEnvelope,
    /// How many memories are in `results` — the length of that list, not how
    /// many matched. When more matched than were returned, the hint says so.
    pub(super) count: usize,
    pub(super) results: Vec<SearchResultOutput>,
    /// Carried when nothing matched, when only some of the words did, or when a
    /// term was read as another word to answer.
    ///
    /// The wording is in [`NO_MATCH_HINT`], [`PARTIAL_MATCH_HINT`],
    /// [`SEMANTIC_MATCH_HINT`] and [`corrected_terms_hint`]. Also carried, after
    /// any of those, when the relation graph could not be read and the results
    /// therefore carry no caveats. Below the blank line because everything above
    /// it is shipped to every client that lists the tools, and an intra-doc
    /// link arrives there as brackets around a name that resolves to nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
    /// The limits this answer had to change from what the caller asked for:
    /// a value above the published maximum, or below its minimum.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) clamped: Vec<ClampedLimit>,
}

/// How the page ended, so the hint order and the store cap stay one fact.
pub(super) enum SearchEnd {
    Complete,
    More,
    Clamped,
}

impl SearchOutput {
    /// `clamped` says the store's own maximum, not the caller's `limit`, is
    /// what ended this list.
    ///
    /// `caveats` is what the graph says about the memories being handed back.
    /// A superseded decision looks exactly like one that still holds, and this
    /// was the third route to hand one over without saying — the session-start
    /// context and `mem_context` were fixed one at a time, and search, the most
    /// used of the three, was still quiet.
    ///
    /// `elsewhere` is how many the same question found with the project
    /// narrowing lifted, and the limit it was counted against, because that
    /// limit is what the number can reach — see [`no_match_here_hint`]. Only
    /// asked for when the answer came back empty and nobody named a project.
    ///
    /// `corrections` are the terms the store had to read as other words to
    /// answer, and they are the first thing a non-empty answer says, because
    /// they change what the rows below them mean.
    pub(super) fn new(
        value: Vec<SearchResult>,
        project_context: ProjectEnvelope,
        query: &str,
        end: SearchEnd,
        caveats: &std::collections::BTreeMap<String, Vec<crate::memory::model::Caveat>>,
        elsewhere: Option<(String, usize, usize)>,
        corrections: Vec<crate::store::Correction>,
    ) -> Self {
        let widened = value.iter().any(|result| result.partial);
        let by_meaning = value.iter().any(|result| result.semantic);
        let envelope_project = project_context.project.clone();
        let results: Vec<SearchResultOutput> = value
            .into_iter()
            .enumerate()
            .map(|(rank, result)| {
                let said = caveats
                    .get(&result.observation.sync_id)
                    .cloned()
                    .unwrap_or_default();
                let (mut observation, partial, semantic) =
                    search_row(result, rank, Some(&envelope_project), query);
                observation.caveats = said.into_iter().map(Into::into).collect();
                SearchResultOutput {
                    observation,
                    partial,
                    semantic,
                }
            })
            .collect();
        // At most one line of advice, and the one that changes what to do next.
        // An empty result and a clamped one cannot both be true; a widened
        // result that also filled the cap is possible, and being told the words
        // were relaxed matters more than being told there may be a few more of
        // them.
        let hint = if results.is_empty() {
            match elsewhere {
                Some((project, found, cap)) if found > 0 => {
                    Some(no_match_here_hint(&project, found, cap, "all_projects"))
                }
                _ => Some(NO_MATCH_HINT.to_owned()),
            }
        } else if !corrections.is_empty() {
            // Before the relaxed-answer sentence: a corrected page matched every
            // word, just not the ones typed, and "these matched some of them"
            // would describe it wrongly.
            Some(corrected_terms_hint(&corrections))
        } else if by_meaning {
            Some(SEMANTIC_MATCH_HINT.to_owned())
        } else if widened {
            Some(PARTIAL_MATCH_HINT.to_owned())
        } else if matches!(end, SearchEnd::Clamped) {
            Some(clamped_hint(results.len()))
        } else if matches!(end, SearchEnd::More) {
            Some(MORE_MATCHED_HINT.to_owned())
        } else {
            None
        };
        Self {
            project_context,
            count: results.len(),
            hint,
            results,
            clamped: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SearchResultOutput {
    #[serde(flatten)]
    pub(super) observation: SearchHit,
    /// Present only on a memory that matched some of the words rather than all
    /// of them, so a widened answer can be read row by row.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) partial: bool,
    /// Present only on a memory found by meaning, not by the words asked for,
    /// so it may contain none of them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) semantic: bool,
}

// A memory as a search result shows it: `ObservationOutput` without what an
// agent cannot act on from a hit.
//
// A separate type rather than optional fields on `ObservationOutput`, because
// that one is the shape of eight other tools and a `mem_get_observation` is
// where a caller goes for the whole record. `sync_id` is taken by no tool's
// input, `session_id` is mostly `manual-save-<project>`, and the order of
// `results` already carries the rank, whose raw BM25 or fused score means
// nothing to a reader. `project` and `scope` are sent only when they say
// something the reply does not already: the envelope names the project, and
// `project` is the default scope.
//
// `content` is absent below the previewed rows. A body on every row made a full
// page the largest thing this tool sent, and the tail of a page is where an
// agent chooses between memories rather than reads them: the title, type and id
// are what it needs, and `mem_get_observation` reads the rest.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SearchHit {
    pub(super) id: i64,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) title: String,
    /// The memory's body, for the page's leading rows, as a 400-byte preview
    /// when it is longer; absent on the rows after them, which carry the title,
    /// type and id only. Read one in full with mem_get_observation.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) tool_name: Option<String>,
    /// Present only when the memory is from a project other than the reply's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project: Option<String>,
    /// Present only when the scope is not `project`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) topic_key: Option<String>,
    #[serde(default = "once", skip_serializing_if = "is_once")]
    pub(super) revision_count: i64,
    #[serde(default = "once", skip_serializing_if = "is_once")]
    pub(super) duplicate_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_seen_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) review_after: Option<String>,
    /// `active`, `needs_review` or `deleted`. Absent when active.
    #[serde(default = "active_state", skip_serializing_if = "is_active_state")]
    pub(super) state: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pinned: bool,
    pub(super) created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) deleted_at: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) content_truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) caveats: Vec<CaveatOutput>,
}

impl SearchHit {
    /// `envelope_project` is the project the reply names, when the reply names
    /// one. A row from it omits the project and the default scope, because the
    /// envelope already carries them; `None` keeps both, for the terminal,
    /// which prints an array with no envelope above it.
    fn new(value: ObservationOutput, envelope_project: Option<&str>) -> Self {
        let project = match envelope_project {
            Some(envelope) => value.project.filter(|project| project != envelope),
            None => value.project,
        };
        let scope = match envelope_project {
            Some(_) => Some(value.scope).filter(|scope| scope != "project"),
            None => Some(value.scope),
        };
        Self {
            id: value.id,
            kind: value.kind,
            title: value.title,
            content: value.content,
            tool_name: value.tool_name,
            project,
            scope,
            topic_key: value.topic_key,
            revision_count: value.revision_count,
            duplicate_count: value.duplicate_count,
            last_seen_at: value.last_seen_at,
            review_after: value.review_after,
            state: value.state,
            pinned: value.pinned,
            created_at: value.created_at,
            updated_at: value.updated_at,
            deleted_at: value.deleted_at,
            content_truncated: value.content_truncated,
            caveats: value.caveats,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ObservationResultOutput {
    /// The memory, carrying whatever the graph says against it.
    ///
    /// The caveats used to sit beside this rather than on it, and that is one
    /// place too many. `mem_search` flattens each memory into its result, so a
    /// superseded memory comes back with `caveats` among its own fields;
    /// `mem_context` puts them on each listed memory the same way. Here they
    /// were a sibling of `observation`, so an agent that saw the warning in a
    /// search and followed the id here to read the whole thing looked where it
    /// had just seen one and found nothing — and "nothing said against it" is
    /// the reading that presents an overturned decision as current, which is
    /// the single thing caveats exist to prevent.
    ///
    /// One path now: the caveats are on the memory, wherever the memory is.
    pub(super) observation: ObservationOutput,
    /// Where the memory was written from, when that was recorded. Read from
    /// mem_get_observation only: listings leave it out because a path on every
    /// line is the reply size they are bounded against.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) directory: Option<String>,
    /// Set when the storage bound cut the new body: what was stored is shorter
    /// than what was written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_truncation: Option<Truncation>,
    /// Set when the title bound cut a new title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) title_storage_truncation: Option<Truncation>,
    /// Bytes of the body this update replaced, when it changed the title or
    /// body. Absent for a read, and for a change that only moved metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) replaced_bytes: Option<usize>,
    /// Set when the replacement was under half the body it replaced, naming the
    /// read that returns the previous text, when the relation graph could not
    /// be read, so `observation` carries no caveats because none were looked up
    /// and not because none exist, and when the memory cites files that
    /// this repository has since deleted or moved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
    /// The titles and bodies earlier writes replaced, newest first. Empty
    /// unless the read asked for history with include_history.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) versions: Vec<ObservationVersionOutput>,
}

/// What revising a memory answers.
///
/// The body and the ids came back before — a preview of text the caller had
/// just sent, and the fields it had just set — for 550 bytes on a one-line
/// edit. It answers with the memory's name now, and with what the write could
/// not keep: a body or title the storage bound cut, how much it replaced, and
/// the hint a shrink or an unreadable graph produces.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct UpdateOutput {
    pub(super) observation: WrittenMemory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_truncation: Option<Truncation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) title_storage_truncation: Option<Truncation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) replaced_bytes: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
}

/// One title and body a later write replaced.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ObservationVersionOutput {
    /// The revision_count the live memory held before the write replaced it.
    pub(super) revision: i64,
    pub(super) title: String,
    /// The previous body, whole rather than previewed.
    pub(super) content: String,
    /// When the write that replaced this version happened.
    pub(super) replaced_at: String,
}

impl From<ObservationVersion> for ObservationVersionOutput {
    fn from(value: ObservationVersion) -> Self {
        Self {
            revision: value.revision,
            title: value.title,
            content: value.content,
            replaced_at: sent_at(&value.replaced_at),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct CaveatOutput {
    /// `superseded_by` or `conflicts_with`, as this memory sees it.
    pub(super) relation: String,
    pub(super) other_id: i64,
    pub(super) other_title: String,
}

impl From<crate::memory::model::Caveat> for CaveatOutput {
    fn from(value: crate::memory::model::Caveat) -> Self {
        use crate::memory::model::CaveatVerb;
        Self {
            relation: match value.verb {
                CaveatVerb::SupersededBy => "superseded_by",
                CaveatVerb::ConflictsWith => "conflicts_with",
            }
            .to_owned(),
            other_id: value.other_id,
            other_title: value.other_title,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ContextOutput {
    #[serde(flatten)]
    pub(super) project_context: ProjectEnvelope,
    /// How many memories this answer found, across both lists.
    ///
    /// Not the length of `observations`: the newest few come with their bodies
    /// and the rest arrive in `also_remembered` as titles. Asking for fifty
    /// gives `count: 50`, five in `observations` and forty-five in
    /// `also_remembered` — reading only the first list and trusting this
    /// number would look like forty-five went missing.
    pub(super) count: usize,
    /// What language to write and search memories in.
    ///
    /// Carried here because the session-start hook is not a delivery route most
    /// agents have. Of the fifteen Leteo configures, four run hooks —
    /// Claude Code, Codex, ZCode, and OpenCode through its plugin — and the
    /// other eleven are configured over MCP alone. The language setting was
    /// offered to all fifteen in the setup wizard and reached four of them.
    ///
    /// This is the one place that covers the rest. Every instruction file Leteo
    /// writes tells the agent to call `mem_context` before acting, so it is
    /// what an MCP-only client reads first, and being read from the store on
    /// each call it cannot go stale the way a line written into a file at setup
    /// time would.
    pub(super) memory_language: String,
    /// Carried when this project answered with nothing and the store did not.
    ///
    /// The wording is in `no_match_here_hint`, shared with search: an empty
    /// answer that does not say which of its two reasons it is sends the
    /// reader to solve the wrong problem. Also carried, after that, when the
    /// relation graph could not be read and the memories therefore carry no
    /// caveats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
    /// The newest few, with a preview, in the shape a search hit has.
    ///
    /// They were the whole record, which carried `sync_id` (no tool takes it),
    /// `session_id` (mostly `manual-save-<project>`), the project the envelope
    /// already names, the default scope, and the prompt's `sync_id`, on every
    /// entry of the reply every session opens with. `SearchHit` is the shape
    /// already argued down to what an agent can act on from a listing, and
    /// `mem_get_observation` still returns the whole record.
    pub(super) observations: Vec<SearchHit>,
    /// Everything behind the newest few, as an index rather than a recital.
    ///
    /// A memory's opening is almost never the answer: measured over 2,547
    /// memories of a real store, **91% of the paths, identifiers, numbers and
    /// quoted strings fall past the first 400 characters**, and not one memory
    /// fits inside them — the median runs to 1,991. So a preview of everything
    /// spends the budget reciting openings, where a list of titles says what is
    /// remembered and `mem_get_observation` fetches whichever one matters.
    ///
    /// The session-start hook has worked this way since it was measured there —
    /// "an index of fifty beats a recital of twenty" — and this tool, which is
    /// the only route the eleven clients of fifteen without hooks have, kept the
    /// recital.
    pub(super) also_remembered: Vec<MemoryLineOutput>,
    /// How many pinned memories did not fit, when the shelf outgrew the block.
    ///
    /// Pins are listed on top of the budget rather than inside it, so that
    /// deciding a memory matters never costs the room recent work needs — but
    /// on top of a bound is not outside every bound. Said rather than
    /// swallowed: dropping a deliberate choice in silence is worse than the
    /// bytes it would have cost.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub(super) pinned_omitted: usize,
    pub(super) sessions: Vec<SessionSummaryOutput>,
    pub(super) prompts: Vec<PromptLineOutput>,
    /// How many of the two memory lists the byte budget left out.
    ///
    /// The count ceiling and the byte budget are different bounds, and a store
    /// whose titles or bodies are long can outgrow the byte budget while every
    /// list is still inside its count. The answer says how many it dropped
    /// rather than growing without a ceiling, the same way `pinned_omitted`
    /// does. `count` stays the number found, so carried = `count` minus this
    /// and `pinned_omitted`.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub(super) memories_omitted: usize,
    /// How many prompts the byte budget left out.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub(super) prompts_omitted: usize,
    /// How many sessions the byte budget left out.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub(super) sessions_omitted: usize,
    /// Set when the byte bound asked for was still not met after every entry
    /// was dropped, because the envelope alone is larger than the bound.
    ///
    /// `byte_limit` can shrink the answer but cannot shrink it past what it
    /// always carries — the project, the language, the empty lists. A value
    /// under that floor is answered as well as it can be and says so, rather
    /// than reporting a bound it did not keep.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) byte_limit_unmet: bool,
    /// The limits this answer had to change from what the caller asked for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) clamped: Vec<ClampedLimit>,
}

/// The bytes a `mem_context` answer carries before it holds any memory, session
/// or prompt — the floor a `byte_limit` cannot shrink past.
///
/// Measured by serializing the empty answer with the default language, which
/// came to 350 bytes. `within` drops entries but never the envelope, so a bound
/// below this cannot be met and the reply says so with `byte_limit_unmet`. The
/// floor is the *default* envelope; a chosen language directive is longer and
/// moves the true floor, which is why the not-met answer is decided by
/// measuring the reply rather than by comparing against this number.
pub(crate) const CONTEXT_ENVELOPE_FLOOR: usize = 350;

/// A memory named rather than quoted: what it is, and how to fetch it.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct MemoryLineOutput {
    pub(super) id: i64,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) title: String,
    /// What the graph says about it, when anything does — the same warning the
    /// detailed entries carry, because a superseded decision is no less
    /// superseded for being listed briefly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) caveats: Vec<CaveatOutput>,
}

/// A prompt as the opening context needs it: what was asked, and when.
///
/// The full record answers `mem_save_prompt`, where the caller has just written
/// one and `sync_id` is what a later `mem_save` links itself to. Listed as
/// context it answers nothing: no tool anywhere takes a prompt's `id` or
/// `sync_id`, the `session_id` and `project` are the ones the reply already
/// names once at the top, and an agent reading "what has this person been
/// asking" can do nothing with any of them.
///
/// It is not free. Measured on a real store, the ten prompts in one
/// `mem_context` cost 2,268 bytes to carry 420 bytes of what somebody actually
/// typed — 227 bytes a prompt for 42 of content, and 22.6% of the whole reply.
/// The markdown the session-start hook renders made this choice already: it
/// prints the date and the words and nothing else. This is the same handover in
/// typed form, so it says the same thing.
///
/// [`MemoryLineOutput`] keeps its `id` for the reason this one drops it —
/// `mem_get_observation` takes it, and there is no such tool for a prompt.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct PromptLineOutput {
    pub(super) content: String,
    pub(super) created_at: String,
}

impl From<Prompt> for PromptLineOutput {
    fn from(value: Prompt) -> Self {
        Self {
            // Cut like every other preview this surface sends.
            //
            // A prompt is whatever somebody typed, and people paste. The
            // markdown block has cut them to 200 characters since it was
            // written; this one sent them whole, so the same handover for the
            // same project came to 1,166 bytes of prompts as markdown and
            // 45,807 as JSON — 87% of a 52,765-byte reply, one prompt of it
            // 13,974 bytes long.
            //
            // At `PREVIEW_BYTES` rather than the markdown's 200, because the
            // two surfaces are allowed to preview differently — a tool result
            // is fetched deliberately, the opening blob is spent whether or not
            // it is read. What they are not allowed to be is unbounded.
            content: normalize::truncate_content(value.content, PREVIEW_BYTES),
            // To the minute, as the markdown block prints it: the seconds are
            // bytes on every prompt and nothing an agent acts on.
            created_at: sent_at(&value.created_at),
        }
    }
}

/// What a context answer says about itself rather than about the memories.
///
/// Three fields that travel together and are not content: where the answer
/// looked, what language to write in, and — when it found nothing — whether
/// the store or the directory is what was empty. Grouped because they arrived
/// one at a time and `new` reached eight arguments, which is the point at
/// which a caller starts passing them in the wrong order.
pub(super) struct ContextEnvelope {
    pub(super) project: ProjectEnvelope,
    pub(super) memory_language: String,
    pub(super) elsewhere: Option<(String, usize)>,
}

impl ContextOutput {
    /// `pinned` says how many of `observations` are pinned, and they lead it.
    ///
    /// Pinning is a deliberate act, so a pinned memory keeps its content
    /// however many there are; the split falls after them and after the newest
    /// [`crate::recall::DETAILED`] of the rest. That is the rule the
    /// session-start hook renders, applied to the same handover in typed form.
    pub(super) fn new(
        observations: Vec<Observation>,
        pinned: usize,
        pinned_omitted: usize,
        sessions: Vec<SessionSummary>,
        prompts: Vec<Prompt>,
        envelope: ContextEnvelope,
        caveats: &std::collections::BTreeMap<String, Vec<crate::memory::model::Caveat>>,
    ) -> Self {
        let said = |sync_id: &str| -> Vec<CaveatOutput> {
            caveats
                .get(sync_id)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect()
        };
        let count = observations.len();
        let detailed = pinned
            .saturating_add(crate::recall::DETAILED)
            .min(observations.len());
        let mut observations = observations;
        let listed = observations.split_off(detailed);
        let envelope_project = envelope.project.project.clone();
        Self {
            project_context: envelope.project,
            count,
            memory_language: envelope.memory_language,
            hint: envelope.elsewhere.map(|(project, held)| {
                no_match_here_hint(&project, held, ELSEWHERE_CAP, "all_projects")
            }),
            pinned_omitted,
            observations: observations
                .into_iter()
                .map(|observation| {
                    let caveats = said(&observation.sync_id);
                    let mut output = ObservationOutput::from(observation).preview();
                    output.caveats = caveats;
                    SearchHit::new(output, Some(&envelope_project))
                })
                .collect(),
            also_remembered: listed
                .into_iter()
                .map(|observation| MemoryLineOutput {
                    caveats: said(&observation.sync_id),
                    id: observation.id,
                    kind: observation.kind,
                    title: observation.title,
                })
                .collect(),
            sessions: sessions.into_iter().map(Into::into).collect(),
            prompts: prompts.into_iter().map(Into::into).collect(),
            memories_omitted: 0,
            prompts_omitted: 0,
            sessions_omitted: 0,
            byte_limit_unmet: false,
            clamped: Vec::new(),
        }
    }

    /// Drops the least important entries until the serialized answer fits
    /// `budget_bytes`, and counts what it dropped.
    ///
    /// The budget is on the bytes the agent receives, so it is measured on the
    /// serialized answer rather than on the number of entries: a count ceiling
    /// is not a size bound, which is the defect this answers. Dropping from the
    /// oldest end and the least informative list first keeps the newest work
    /// and the pinned memories longest — the same order the markdown block uses,
    /// so the two surfaces agree about what a budget costs.
    pub(super) fn within(mut self, budget_bytes: usize) -> Self {
        loop {
            if serde_json::to_string(&self)
                .map(|json| json.len())
                .unwrap_or(0)
                <= budget_bytes
            {
                return self;
            }
            if self.also_remembered.pop().is_some() {
                self.memories_omitted += 1;
                continue;
            }
            if self.observations.pop().is_some() {
                self.memories_omitted += 1;
                continue;
            }
            if self.prompts.pop().is_some() {
                self.prompts_omitted += 1;
                continue;
            }
            if self.sessions.pop().is_some() {
                self.sessions_omitted += 1;
                continue;
            }
            // Nothing left to drop and the answer is still over the bound: the
            // envelope alone is larger than what was asked for. Reported rather
            // than returned as though the bound had been kept.
            self.byte_limit_unmet = true;
            return self;
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SessionSummaryOutput {
    pub(super) id: String,
    pub(super) project: String,
    /// When the session last did something, not when it opened.
    ///
    /// Every listing of sessions orders by the last activity. The markdown the
    /// hook renders was printing the start date against that order — a list
    /// sorted by one date and labelled with another, which reads as a list that
    /// is not sorted at all — and was fixed; this, the same handover in typed
    /// form, was left saying the start. Side by side on a real store, same
    /// order, same five sessions:
    ///
    /// ```text
    ///   mem_context     markdown
    ///   2026-08-05      2026-08-05     2 memories
    ///   2026-07-28      2026-08-05   148 memories  <- saved one an hour before
    ///   2026-07-31      2026-08-01     6 memories
    /// ```
    ///
    /// This is the surface the eleven clients of fifteen that run no hooks
    /// actually read, so the misleading date outlived the fix on the one that
    /// eleven of them never see.
    pub(super) last_activity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) ended_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) summary: Option<String>,
    pub(super) observation_count: i64,
}

impl From<SessionSummary> for SessionSummaryOutput {
    fn from(value: SessionSummary) -> Self {
        Self {
            id: value.id,
            project: value.project,
            last_activity: sent_at(&value.last_activity),
            ended_at: value.ended_at.as_deref().map(sent_at),
            // Cut like every other preview this surface sends, and for the
            // same reason its sibling above is.
            //
            // A summary is written by whoever closed the session and nothing
            // bounded it here. The markdown block has cut these to 200
            // characters since it was written; five of them are listed in every
            // opening context, so one long one is the whole reply: measured
            // against a copy of a real store, a single session's summary came
            // to 43,499 bytes of a 48,840-byte answer — 91% — where the
            // markdown rendered the same session in 249.
            //
            // Found immediately after fixing the prompt beside it, which is the
            // lesson rather than the bug: the two are the same shape in the
            // same reply, and only one was looked at.
            summary: value
                .summary
                .map(|summary| normalize::truncate_content(summary, PREVIEW_BYTES)),
            observation_count: value.observation_count,
        }
    }
}

/// The value `revision_count` and `duplicate_count` carry when nothing has
/// happened to a memory, which is nearly every memory.
///
/// Omitted rather than repeated: on a real store the four fields defaulted
/// here were 1,580 bytes of a 22,620-byte context and 16% of a search result,
/// saying "this was never revised, never duplicated, is active and is not
/// pinned" once per memory. `default` is what makes the schema mark them
/// optional, so a reader still knows what absence means.
fn once() -> i64 {
    1
}

fn is_once(value: &i64) -> bool {
    *value == 1
}

fn active_state() -> String {
    "active".to_owned()
}

fn is_active_state(value: &str) -> bool {
    value == "active"
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ObservationOutput {
    pub(super) id: i64,
    pub(super) sync_id: String,
    pub(super) session_id: String,
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) title: String,
    pub(super) content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project: Option<String>,
    pub(super) scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) topic_key: Option<String>,
    // Not described to the agent: the name carries it, and the sentence cost
    // 99 bytes in each of the eight tools that embed this type. See the note on
    // `preview` about what an output description has to earn.
    //
    // How many times this memory has been revised. Absent when it never has
    // been, which is nearly always.
    #[serde(default = "once", skip_serializing_if = "is_once")]
    pub(super) revision_count: i64,
    // Not described: the name carries it. How many times the same memory was
    // offered again, absent at one.
    #[serde(default = "once", skip_serializing_if = "is_once")]
    pub(super) duplicate_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_seen_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) review_after: Option<String>,
    /// The prompt this memory answers, when one was in flight when it was saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) prompt_sync_id: Option<String>,
    /// `active`, `needs_review` or `deleted`. Absent when active.
    #[serde(default = "active_state", skip_serializing_if = "is_active_state")]
    pub(super) state: String,
    // Not described: `pinned` says it, and absence says false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) pinned: bool,
    pub(super) created_at: String,
    // Not described: absence is the schema's own word for "not present", and
    // the sentence cost 122 bytes in each of eight tools.
    //
    // Absent when a memory has not been touched since it was written, which is
    // what the same instant in three fields was saying.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) updated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) deleted_at: Option<String>,
    // Not described: every tool that previews says so in its own description,
    // and a guard holds it there — this was the same sentence a third time, in
    // ten schemas, for 118 bytes each.
    //
    // Present and true when `content` is a preview rather than the whole
    // memory. Read it in full with `mem_get_observation`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) content_truncated: bool,
    /// What the graph says about this memory, when anything does.
    ///
    /// Empty on nearly every entry and omitted when empty, so it reads as a
    /// warning rather than as noise on every line.
    ///
    /// Filled by the context, which is the surface most clients have: of the
    /// fifteen agents Leteo configures, four run hooks and the other eleven reach
    /// context through `mem_context` alone, which every instruction file tells
    /// them to call before acting. An agent is told a memory has been
    /// overturned on a prompt, at a session opening and when it fetches one
    /// whole — and that was the one route left handing over a superseded
    /// decision as though it still held.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) caveats: Vec<CaveatOutput>,
}

impl ObservationOutput {
    /// Cuts `content` down to a preview, and says so.
    ///
    /// For the tools that list memories. `mem_get_observation` does not call
    /// this: asking for one memory by id is asking to read it.
    pub(super) fn preview(mut self) -> Self {
        (self.content, self.content_truncated) = preview_of(self.content);
        self
    }
}

impl From<Observation> for ObservationOutput {
    fn from(value: Observation) -> Self {
        let state = value.state().to_owned();
        Self {
            id: value.id,
            sync_id: value.sync_id,
            session_id: value.session_id,
            kind: value.kind,
            title: value.title,
            content: value.content,
            tool_name: value.tool_name,
            project: value.project,
            scope: value.scope,
            topic_key: value.topic_key,
            revision_count: value.revision_count,
            duplicate_count: value.duplicate_count,
            // A memory nobody has touched carries the same instant three
            // times. Only what says something new is sent: 1,520 bytes of a
            // 22,620-byte context were `updated_at` and `last_seen_at`
            // repeating `created_at`.
            last_seen_at: value
                .last_seen_at
                .filter(|seen| *seen != value.created_at)
                .as_deref()
                .map(sent_at),
            review_after: value.review_after.as_deref().map(sent_at),
            prompt_sync_id: value.prompt_sync_id,
            state,
            pinned: value.pinned,
            updated_at: (value.updated_at != value.created_at).then(|| sent_at(&value.updated_at)),
            created_at: sent_at(&value.created_at),
            deleted_at: value.deleted_at.as_deref().map(sent_at),
            content_truncated: false,
            // Filled by the caller that has them, because fetching them per
            // memory would be one query per row: the context asks for all of
            // them in one go.
            caveats: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct PromptResultOutput {
    #[serde(flatten)]
    pub(super) project_context: ProjectEnvelope,
    pub(super) prompt: PromptOutput,
    /// Set when the storage bound cut the prompt's content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_truncation: Option<Truncation>,
    /// Set when invisible or bidirectional characters were removed before the
    /// prompt was stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct PromptOutput {
    pub(super) id: i64,
    pub(super) session_id: String,
    /// The project the prompt was asked in, when it carries one.
    ///
    /// `Option` for the same reason as [`ProjectEnvelope::project_path`]: serde
    /// omits an empty `String` while `schemars` declares it required, so a
    /// prompt saved without a project produced a reply its own schema forbade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) project: Option<String>,
    pub(super) created_at: String,
}

impl From<Prompt> for PromptOutput {
    fn from(value: Prompt) -> Self {
        // The words are the caller's own — it typed them in this call, and a
        // long paste comes back at 13,974 bytes on a real store. The `sync_id`
        // is not returned either: no tool takes one from the caller, and the
        // link it was meant for is made by `mem_save` from the session's last
        // prompt. What it cannot know is the row the text landed in.
        Self {
            id: value.id,
            session_id: value.session_id,
            project: Some(value.project).filter(|project| !project.is_empty()),
            created_at: sent_at(&value.created_at),
        }
    }
}

/// What ending a session answers: the one thing it changed.
///
/// The caller knows the session's id, project and start; it cannot know when
/// the end was recorded, nor whether the summary it attached was stored whole.
/// The summary itself is its own text and is not echoed.
#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SessionEndOutput {
    pub(super) id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) ended_at: Option<String>,
    /// Set when the storage bound cut the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_truncation: Option<Truncation>,
    /// Set when invisible or bidirectional characters were removed before the
    /// summary was stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) hint: Option<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SessionResultOutput {
    pub(super) session: SessionOutput,
    /// Set when the storage bound cut the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) storage_truncation: Option<Truncation>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SessionOutput {
    pub(super) id: String,
    pub(super) project: String,
    pub(super) directory: String,
    pub(super) started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) ended_at: Option<String>,
    /// The session's summary, cut like every other body this surface sends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) summary: Option<String>,
    /// Whether `summary` was cut. Absent when it was not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) summary_truncated: bool,
}

impl From<Session> for SessionOutput {
    fn from(value: Session) -> Self {
        // The caller of `mem_session_end` wrote this summary in the same call.
        //
        // It came back whole: a 12,000-byte summary made a 12,171-byte reply,
        // which is the caller's own text billed twice. The listing of sessions
        // a context hands over was bounded when the same thing was found
        // there; this, the reply to writing one, was not.
        let summary = value.summary.map(preview_of);
        let summary_truncated = summary.as_ref().is_some_and(|(_, cut)| *cut);
        Self {
            summary: summary.map(|(text, _)| text),
            summary_truncated,
            id: value.id,
            project: value.project,
            directory: value.directory,
            started_at: sent_at(&value.started_at),
            ended_at: value.ended_at.as_deref().map(sent_at),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct StatsOutput {
    pub(super) total_sessions: i64,
    pub(super) total_observations: i64,
    pub(super) total_prompts: i64,
    /// Each project that holds at least one live memory, most recently written
    /// first, at most the store's list ceiling — the same one every other list
    /// here is bounded by. `projects_omitted` says how many it left out, so a
    /// bounded list is not read as the whole inventory.
    pub(super) projects: Vec<ProjectStatOutput>,
    /// How many projects the ceiling left out. Absent when nothing was cut.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub(super) projects_omitted: usize,
}

impl StatsOutput {
    pub(super) fn new(
        stats: Stats,
        projects: Vec<crate::memory::model::ProjectStats>,
        projects_omitted: usize,
    ) -> Self {
        Self {
            total_sessions: stats.total_sessions,
            total_observations: stats.total_observations,
            total_prompts: stats.total_prompts,
            projects: projects.into_iter().map(Into::into).collect(),
            projects_omitted,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ProjectStatOutput {
    pub(super) name: String,
    pub(super) observation_count: i64,
    pub(super) session_count: i64,
    pub(super) prompt_count: i64,
    /// The newest instant anything happened in this project. Absent only for a
    /// project whose every row lacks a timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_activity: Option<String>,
}

impl From<crate::memory::model::ProjectStats> for ProjectStatOutput {
    fn from(value: crate::memory::model::ProjectStats) -> Self {
        Self {
            name: value.name,
            observation_count: value.observation_count,
            session_count: value.session_count,
            prompt_count: value.prompt_count,
            last_activity: value.last_activity.as_deref().map(sent_at),
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SettingOutput {
    pub(super) key: String,
    /// What is in force: the stored answer, or what the default resolves to.
    /// `null` for a `language` that follows the conversation.
    pub(super) value: serde_json::Value,
    /// `set` when somebody chose it, `default` otherwise.
    pub(super) source: String,
    /// The values the setting takes. Absent for `language`, which is free text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) allowed: Option<Vec<String>>,
}

impl From<crate::settings_edit::SettingView> for SettingOutput {
    fn from(view: crate::settings_edit::SettingView) -> Self {
        Self {
            key: view.key,
            value: view.value,
            source: if view.set { "set" } else { "default" }.to_owned(),
            allowed: view.allowed,
        }
    }
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SettingsOutput {
    pub(super) settings: Vec<SettingOutput>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct SettingsSetOutput {
    #[serde(flatten)]
    pub(super) setting: SettingOutput,
    /// Whether the file was written. False only for a `language` change sent
    /// without `confirm`.
    pub(super) applied: bool,
    /// The value asked for, as it would be written; `null` is the default.
    pub(super) requested: serde_json::Value,
    /// For `language`: the memories already written in another language than
    /// the one asked for. Absent when the store could not be counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) memories_in_other_language: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) note: Option<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct RecentOutput {
    /// Newest first, bodies cut to a preview.
    pub(super) memories: Vec<ObservationOutput>,
    /// How many were asked for, after the ceiling.
    pub(super) limit: usize,
    /// Pass it back as `cursor` for the next page. Absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) next_cursor: Option<String>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub(super) struct ProjectsOutput {
    /// Largest first, then by name.
    pub(super) projects: Vec<ProjectStatsOutput>,
}
