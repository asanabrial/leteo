//! The reminder to save, and the clock that keeps it from nagging.
//!
//! One line at most, and only when a project has gone quiet for long enough
//! that something worth keeping has probably happened. The debounce lives in a
//! file per session beside the database, because the hook is a fresh process
//! every time and has nowhere else to remember it.

use std::path::PathBuf;

use crate::Store;

/// Minutes of silence after which the save reminder may fire again.
pub(super) const NUDGE_COOLDOWN_MINUTES: i64 = 15;
/// Minutes a session must run before any reminder is considered.
const NUDGE_WARMUP_MINUTES: i64 = 5;
/// Days after which reminder state is treated as a dead session's leftovers.
const NUDGE_STATE_MAX_AGE_DAYS: u64 = 7;
/// Stored non-harness prompts between review checkpoints.
pub(super) const CHECKPOINT_PROMPTS: usize = 10;

/// The review checkpoint, when this prompt is the one it falls on.
///
/// Every [`CHECKPOINT_PROMPTS`] stored prompts the agent is asked to look back
/// at what happened, save what is missing and correct what is wrong. It is
/// skipped when something was saved since the previous window, because the
/// agent already kept what it learned; the counter starts a new window either
/// way so the next chance is ten prompts later and not every prompt after the
/// first skip.
pub(super) fn review_checkpoint(
    store: &Store,
    project: &str,
    session_id: &str,
    state: &mut SessionState,
) -> Option<String> {
    // The baseline starts at the session's first stored prompt and then moves
    // to whatever the store held at each checkpoint, so a save made between
    // two checkpoints is counted against the next one whether it landed during
    // the window or in the turn right after the previous checkpoint.
    if state.save_baseline.is_none() {
        state.save_baseline = Some(store.last_write_marker(Some(project)).ok()?);
    }
    state.prompts_since_checkpoint += 1;
    if state.prompts_since_checkpoint < CHECKPOINT_PROMPTS {
        return None;
    }
    state.prompts_since_checkpoint = 0;
    let latest = Some(store.last_write_marker(Some(project)).ok()?);
    let saved_since_checkpoint = latest != state.save_baseline;
    state.save_baseline = latest;
    if saved_since_checkpoint {
        return None;
    }
    let fetched = store.session_fetched_ids(session_id).unwrap_or_default();
    Some(checkpoint_text(&fetched))
}

fn checkpoint_text(fetched: &[i64]) -> String {
    let mut text = format!(
        "Review checkpoint (every {CHECKPOINT_PROMPTS} prompts): look back over the last \
         stretch and call `mem_save` now for anything worth keeping — a decision, a \
         bugfix, a discovery, or a procedure that solved something hard (type \
         `procedure`, topic_key `procedure/<slug>`) — and fix with `mem_update` or \
         `mem_judge` any memory you used that was wrong or out of date."
    );
    if !fetched.is_empty() {
        let ids = fetched
            .iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(", ");
        text.push_str(&format!(" Memories fetched in this session: {ids}."));
    }
    text.push_str(
        " If nothing is worth keeping, \"Nothing worth keeping\" is a valid answer. \
         Reply to the user first, then save or judge anything that matters.",
    );
    text
}

/// Reminds the agent to persist work when a project has been quiet for a while.
///
/// The line is addressed to the model, so it travels in the hook's
/// `additionalContext`: that is the field every client passes on. It used to go
/// out in `systemMessage` alone, which Claude Code renders to the person and not
/// the model, and which the OpenCode and Pi plugins do not read at all — the one
/// mechanism that prompts an agent to save stopped at somebody who could do
/// nothing about it, or reached nobody.
///
/// The reminder is debounced per session so a session with nothing worth saving
/// is not nagged on every prompt.
pub(super) fn save_nudge(
    store: &Store,
    language: crate::settings::Interface,
    project: &str,
    session_id: &str,
    state: &mut SessionState,
) -> Option<String> {
    let session = store.get_session(session_id).ok()?;
    let started_at = parse_sqlite_timestamp(&session.started_at)?;
    let now = chrono::Utc::now().naive_utc();
    if (now - started_at).num_minutes() < NUDGE_WARMUP_MINUTES {
        return None;
    }
    // The latest write of any kind, not the newest row's creation: a revision
    // keeps `created_at` and moves `updated_at`, and reading the first meant a
    // session that spent half an hour on one memory was told it had kept
    // nothing.
    let last_save = store
        .last_write_at(Some(project))
        .ok()?
        .and_then(|at| parse_sqlite_timestamp(&at));
    // Counted from whichever came later: the last thing saved, or the moment
    // this conversation began.
    //
    // The reminder means "you have been working and have kept none of it", and
    // it was measuring "this project has not been saved to in a while" — which
    // is also true, and says nothing, when the work has not started. Opening a
    // project untouched for a week and typing one sentence fired it, because
    // the project's last memory was a week old; on a real store it announced
    // 7,504 minutes, which is five days in which nothing had happened yet.
    //
    // Measured from the session, the sentence is true again: the number is how
    // long *this* conversation has gone without keeping anything, and the
    // reminder cannot fire before there has been time to learn something.
    let since = match last_save {
        Some(last_save) => last_save.max(started_at),
        None => started_at,
    };
    let quiet_minutes = (now - since).num_minutes();
    if quiet_minutes < NUDGE_COOLDOWN_MINUTES {
        return None;
    }

    // The clock is stamped on the state the caller holds and the caller writes
    // it, because the memories this session has already been handed live in the
    // same file. Reading it again here and writing back a bare timestamp is
    // exactly how that list would be lost.
    if let Some(last_nudge) = state
        .last_nudge
        .as_deref()
        .and_then(|value| parse_sqlite_timestamp(value.trim()))
        && (now - last_nudge).num_minutes() < NUDGE_COOLDOWN_MINUTES
    {
        return None;
    }
    state.last_nudge = Some(crate::timestamp::format(now));
    Some(crate::sardi::nudge(language, project, quiet_minutes))
}

/// Clears reminder state left behind by sessions that never stopped cleanly.
///
/// `SessionEnd` removes the file for a conversation that ends the ordinary way,
/// but a killed terminal or a crashed agent never fires it, and one file per
/// conversation accumulates for the life of the install.
///
/// Only files far too old to belong to a live session are removed. The debounce
/// is written when a reminder fires and never touched again, so a young file may
/// well belong to a session still running, and deleting it would hand that
/// session a reminder on its very next prompt.
pub(super) fn sweep_stale_nudges(store: &Store) {
    let Some(directory) = store
        .database_path()
        .parent()
        .map(|root| root.join("hooks"))
    else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return;
    };
    let cutoff = std::time::Duration::from_secs(NUDGE_STATE_MAX_AGE_DAYS * 24 * 60 * 60);
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        // State files, and the temporary a `SessionState::write` leaves behind
        // when the hook is killed between the create and the rename. The
        // temporary used to be skipped — its extension is the sequence number,
        // not `nudge` — so thirty SIGKILLs of the prompt hook left twelve of
        // them in this directory for good (#501). `is_temporary_for` reads the
        // same shape `create_temporary_file` writes, so the two cannot drift.
        //
        // A hand-over is normally taken seconds after it is left; one nobody
        // came for is swept like the rest.
        let ours = path
            .extension()
            .is_some_and(|suffix| suffix == "nudge" || suffix == "relay")
            || [".nudge", ".relay"]
                .iter()
                .any(|suffix| crate::files::is_temporary_for(name, suffix));
        if !ours {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > cutoff);
        if stale {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Per-session reminder state, kept beside the database so several databases
/// never share one debounce clock.
pub(super) fn nudge_state_path(store: &Store, session_id: &str) -> Option<PathBuf> {
    let safe_session: String = session_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                character
            } else {
                '_'
            }
        })
        .collect();
    Some(
        store
            .database_path()
            .parent()?
            .join("hooks")
            .join(format!("{safe_session}.nudge")),
    )
}

pub(super) fn parse_sqlite_timestamp(value: &str) -> Option<chrono::NaiveDateTime> {
    crate::timestamp::parse(value)
}

/// Which memories the per-prompt hint has already handed this conversation.
///
/// The hint is chosen by what the current prompt is about, and a conversation
/// stays about the same thing for a while — so it kept naming memories the
/// agent had already been given. Replayed over six real sessions in five
/// projects, 134 of 273 memories handed over were repeats of one already
/// handed over in the same session: 36%, 36%, 41%, 41%, 58% and 81%.
///
/// A repeat is not free and it is not neutral. It spends the same room as a new
/// one and says "here is something you should know" about something the agent
/// was told twenty minutes ago, which is how a hint that is usually right stops
/// being read.
///
/// It lives in the file the reminder clock already uses, because the hook is a
/// fresh process every time and has nowhere else to remember: one file per
/// session, swept when it outlives any live conversation, deleted when the
/// session ends. A file that cannot be read is not an error — the hint simply
/// repeats itself, which is what it did before.
///
/// Cleared on compaction. The agent's context is rewritten there, so a memory
/// named before it is genuinely gone and naming it again is the right thing.
///
/// What the opening block listed is recorded here too, at session start and
/// again after a compaction rebuilds it: the agent holds those memories from
/// the first turn, and without them in the list the first matching prompt named
/// one of them a second time.
///
/// Every field defaults, so a file written by an older Leteo reads as that
/// Leteo's state plus "nothing delivered yet" — at worst one repeat on a
/// conversation that was already running.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct SessionState {
    /// When the reminder last fired. `None` on a file written before this
    /// carried anything else, which is read as "no reminder yet" — one extra
    /// reminder on a conversation that was already running, and nothing worse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) last_nudge: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) shown: Vec<i64>,
    /// The caveats the agent has been handed, by [`Caveat::key`], so a caveat
    /// lifts the already-shown rule once and not on every matching prompt.
    ///
    /// [`Caveat::key`]: crate::memory::model::Caveat::key
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) caveats: Vec<String>,
    /// Whether the full header sentence of the hint is in the agent's context.
    /// Cleared on compaction, which is what takes it away.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) headed: bool,
    /// Stored non-harness prompts seen in the current checkpoint window.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub(super) prompts_since_checkpoint: usize,
    /// The project's write marker at the last checkpoint (or first prompt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) save_baseline: Option<String>,
    /// The size step the person was last told about; see `relay::heavy_step`.
    /// Cleared on compaction, which is what makes the conversation small again.
    #[serde(default, skip_serializing_if = "is_zero_step")]
    pub(super) heavy_step: u64,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn is_zero_step(value: &u64) -> bool {
    *value == 0
}

/// The longest conversation anybody has actually held, when this was last
/// measured.
///
/// A fact rather than a decision, and the only thing here that is. Measured on
/// a real store of 1,198 prompts across 135 sessions: half hold one prompt, 90%
/// hold thirteen or fewer, 95% hold twenty-five, and the two longest hold 315
/// and this.
///
/// It is written down so the sizing below has something to be held to. Sized
/// from a number nobody records, the sizing can be lowered back to what it was
/// and every test still passes — which is exactly what happened when this was
/// one constant instead of two.
pub(super) const LONGEST_CONVERSATION_MEASURED: usize = 351;

/// The longest conversation this has to cover.
///
/// The measurement with room, because the next long conversation will be longer
/// than the last one. A number to re-measure rather than a law: raising the
/// figure above is what changes it, and a guard holds this one to it.
pub(super) const LONGEST_CONVERSATION_PROMPTS: usize = 400;

/// The sizing has to cover the measurement, and the compiler is what says so.
///
/// This was a line in a test, which is the wrong place twice over: a test can
/// only fail once somebody runs it, and the constant it reads was otherwise
/// unused, so the build warned about a fact written down on purpose. Held here
/// it cannot be lowered past the measurement at all.
const _: () = assert!(LONGEST_CONVERSATION_PROMPTS >= LONGEST_CONVERSATION_MEASURED);

/// How many memories one conversation remembers having been handed.
///
/// The list is written on every prompt, so it cannot grow without bound — but
/// the bound has to cover a whole conversation, or the promise it exists for
/// stops holding. Past it the oldest ids fall off and become eligible again, so
/// the hint offers the same memory a second time in the same conversation,
/// which is the one thing it promises never to do.
///
/// It was 128, sized against sessions of 45 prompts, which was the longest this
/// store held when it was written. It now holds one of 351 — three memories a
/// prompt against that is a thousand, and 128 covers a third of it.
///
/// Derived rather than chosen, so the arithmetic in the paragraph above is the
/// arithmetic in the code. Twelve hundred ids is a 7.2 KB file and 0.07 ms to
/// read and write, against the 13 ms this hook costs end to end; at 128 it was
/// 0.8 KB and 0.01 ms, and the difference is not a thing anybody can measure
/// from outside.
const MAX_REMEMBERED: usize = super::context::RECALL_LIMIT * LONGEST_CONVERSATION_PROMPTS;

impl SessionState {
    pub(super) fn read(path: Option<&PathBuf>) -> Self {
        let Some(contents) = path.and_then(|path| std::fs::read_to_string(path).ok()) else {
            return Self::default();
        };
        // The file used to be a bare timestamp and some are still on disk.
        serde_json::from_str(&contents).unwrap_or_else(|_| Self {
            last_nudge: Some(contents.trim().to_owned()).filter(|value| !value.is_empty()),
            ..Self::default()
        })
    }

    /// Written through a temporary file and a rename, because a prompt hook and
    /// a session hook can run at the same moment and `fs::write` truncates
    /// before it fills: a reader in between saw an empty file, took it for "no
    /// reminder yet, nothing shown", and handed the conversation everything
    /// again.
    pub(super) fn write(&self, path: Option<&PathBuf>) -> Result<(), std::io::Error> {
        let Some(path) = path else {
            return Ok(());
        };
        crate::files::replace(
            path,
            serde_json::to_string(self).unwrap_or_default().as_bytes(),
        )
    }

    /// Nothing recorded at all, which is what a conversation with no state file
    /// looks like.
    pub(super) fn is_blank(&self) -> bool {
        self.last_nudge.is_none()
            && self.shown.is_empty()
            && self.caveats.is_empty()
            && !self.headed
            && self.prompts_since_checkpoint == 0
            && self.save_baseline.is_none()
            && self.heavy_step == 0
    }

    pub(super) fn remember(&mut self, ids: impl IntoIterator<Item = i64>) {
        remember_bounded(&mut self.shown, ids);
    }

    /// Records caveat lines the agent has now read.
    pub(super) fn remember_caveats(&mut self, keys: impl IntoIterator<Item = String>) {
        remember_bounded(&mut self.caveats, keys);
    }

    /// Records what an opening block listed, for a session start or a
    /// compaction.
    pub(super) fn remember_listed(&mut self, listed: &crate::recall::Listed) {
        self.remember(listed.memories.iter().copied());
        self.remember_caveats(listed.caveats.iter().cloned());
    }

    /// The agent's context was rewritten: what the hint named, said against, and
    /// explained about itself is gone from it. The reminder's clock is about how
    /// long somebody has been quiet, which a compaction says nothing about.
    pub(super) fn forget_context(&mut self) {
        self.shown.clear();
        self.caveats.clear();
        self.headed = false;
        self.heavy_step = 0;
    }
}

fn remember_bounded<T: PartialEq>(list: &mut Vec<T>, items: impl IntoIterator<Item = T>) {
    for item in items {
        if !list.contains(&item) {
            list.push(item);
        }
    }
    if list.len() > MAX_REMEMBERED {
        list.drain(..list.len() - MAX_REMEMBERED);
    }
}
