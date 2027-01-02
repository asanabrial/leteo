//! How large a conversation has become, and how the one before it ended.
//!
//! Reading the conversation again is 64% of what an agent costs, weighted by
//! price over 97,409 requests of one month, and writing it to the cache another
//! 23%; everything Leteo hands over is under 1%. So the saving is not in saying
//! less. It is in a person starting again when the next task does not need the
//! last one, and only the person can do that: the line here goes to them and
//! never to the model.
//!
//! The other half is what makes starting again cheap to try. A stored summary is
//! what one would hand over, and at the 334 points of that month where a
//! conversation passed [`HEAVY_TOKENS`] only 73 had one, six hours old at the
//! median. The last exchange is always there and costs no turn to write.
//!
//! Both read Claude Code's transcript, whose shape is not a published contract.
//! Whatever does not parse is skipped and nothing is said, which is also what
//! happens on every host that writes another format.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{Store, memory::normalize};

/// The size at which a conversation is worth a word, in tokens.
///
/// Replayed over the same month, starting again at every prompt above this
/// saved 8 to 11% of everything and above 300,000 it saved 8 to 9.5%. Claude
/// Code compacts by itself near 367,000, so a later line would hardly be seen.
pub(super) const HEAVY_TOKENS: u64 = 200_000;
/// How much it has to grow before the line is worth repeating.
pub(super) const HEAVY_STEP_TOKENS: u64 = 100_000;

/// How long after the last answer the prompt cache is taken as gone.
///
/// Over 21 days of conversations past [`PAUSED_TOKENS`], it was lost in 76 of 76
/// requests that came later than this, in 6 of the 19 that came between 60
/// minutes and here, and in none of the 121 between 30 and 60. The line states it
/// as a fact, so it waits until it is one.
pub(super) const PAUSE_MINUTES: i64 = 70;
/// The size at which a pause is worth a word, in tokens.
///
/// Lower than [`HEAVY_TOKENS`], because here the whole of it is paid for at full
/// price and the person is more likely to be starting something else. Starting
/// again at each such return saved 4.7% of everything, against 3.7% from 200,000.
pub(super) const PAUSED_TOKENS: u64 = 100_000;

/// How much of the end of a transcript is read.
///
/// From a prompt back to the last answer's row is 46 KB at the 95th percentile
/// and 344 KB at the 99th. The longest measured was 1.3 MB, and there the line
/// waits for a later prompt rather than making every prompt read that much.
const TAIL_BYTES: u64 = 512 * 1024;

/// How long a cleared conversation waits for the one that replaces it.
///
/// The two hooks run seconds apart: 16 at the most over the clears recorded.
const RELAY_SECONDS: i64 = 120;

/// How many of the project's latest questions are looked through for one of the
/// cleared conversation. It is the first unless another agent is being talked
/// to in the same project at the same moment.
const PROMPTS_LOOKED_THROUGH: usize = 20;

/// How much of the last question and of the last answer is handed over.
///
/// An answer is 1,130 bytes at the median and 2,089 at the 90th percentile.
/// Small on purpose: after a real `/clear` the next conversation touched almost
/// none of the files of the one before it, so most of the time this is read
/// once and not used.
pub(super) const ASKED_BYTES: usize = 400;
pub(super) const ANSWERED_BYTES: usize = 2_100;

/// The rows at the end of a transcript, newest first.
///
/// The first row of the tail is usually cut in half; it does not parse and is
/// dropped with anything else that is not a row.
fn rows_from_the_end(path: &Path) -> Vec<Value> {
    let Some(tail) = tail_of(path) else {
        return Vec::new();
    };
    tail.rsplit(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter(|row| row["isSidechain"] != true)
        .collect()
}

fn tail_of(path: &Path) -> Option<Vec<u8>> {
    // Asked before opening: the path comes from a payload, and opening a pipe
    // would hang the prompt on whoever holds its other end.
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(metadata.len().saturating_sub(TAIL_BYTES)))
        .ok()?;
    let mut tail = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut tail).ok()?;
    Some(tail)
}

/// The last request of this conversation: what it carried, and when it was
/// answered if the row says so in a way that can be read.
pub(super) struct LastRequest {
    pub(super) tokens: u64,
    pub(super) answered: Option<NaiveDateTime>,
}

impl LastRequest {
    /// How long the conversation has been quiet, when that was long enough and
    /// the conversation large enough to say so.
    pub(super) fn pause(&self, now: NaiveDateTime) -> Option<i64> {
        let minutes = (now - self.answered?).num_minutes();
        (self.tokens >= PAUSED_TOKENS && minutes >= PAUSE_MINUTES).then_some(minutes)
    }
}

/// Nothing right after a compaction: the last answer before the boundary
/// measures a context that no longer exists.
pub(super) fn last_request(transcript: &str) -> Option<LastRequest> {
    for row in rows_from_the_end(Path::new(transcript)) {
        if row["subtype"] == "compact_boundary" {
            return None;
        }
        if row["type"] != "assistant" {
            continue;
        }
        let usage = &row["message"]["usage"];
        let tokens: u64 = [
            "input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .filter_map(|field| usage[field].as_u64())
        .sum();
        // An error Claude Code writes in the agent's name carries zeros.
        if tokens > 0 {
            return Some(LastRequest {
                tokens,
                answered: row["timestamp"].as_str().and_then(crate::timestamp::parse),
            });
        }
    }
    None
}

/// The step a conversation of this size is on: zero below [`HEAVY_TOKENS`].
pub(super) fn heavy_step(tokens: u64) -> u64 {
    if tokens < HEAVY_TOKENS {
        return 0;
    }
    1 + (tokens - HEAVY_TOKENS) / HEAVY_STEP_TOKENS
}

fn relay_path(store: &Store, directory: &str) -> Option<PathBuf> {
    let name = hex::encode(Sha256::digest(directory.as_bytes()));
    Some(
        store
            .database_path()
            .parent()?
            .join("hooks")
            .join(format!("{name}.relay")),
    )
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Relay {
    session: String,
    transcript: String,
    at: i64,
}

/// Leaves word of where a cleared conversation is written.
///
/// The path and not the text: what was said stays in the one file that already
/// holds it.
pub(super) fn leave(
    store: &Store,
    directory: &str,
    session: &str,
    transcript: &str,
) -> std::io::Result<()> {
    let Some(path) = relay_path(store, directory) else {
        return Ok(());
    };
    let relay = Relay {
        session: session.to_owned(),
        transcript: transcript.to_owned(),
        at: chrono::Utc::now().timestamp(),
    };
    crate::files::replace_private(&path, &serde_json::to_vec(&relay)?)
}

/// What the conversation just cleared in this directory ended with, once.
pub(super) fn take(store: &Store, directory: &str, project: &str) -> Option<String> {
    let path = relay_path(store, directory)?;
    let written = std::fs::read(&path).ok()?;
    let _ = std::fs::remove_file(&path);
    let relay: Relay = serde_json::from_slice(&written).ok()?;
    let waited = chrono::Utc::now().timestamp() - relay.at;
    if !(0..=RELAY_SECONDS).contains(&waited) {
        return None;
    }
    last_exchange(store, project, &relay)
}

fn last_exchange(store: &Store, project: &str, relay: &Relay) -> Option<String> {
    // From the store and not the transcript: half the time the last question is
    // further back than the tail, behind everything the agent did to answer it.
    // A question that cannot be read costs the question and not the answer.
    let asked = store
        .recent_distinct_prompts(Some(project), Some(PROMPTS_LOOKED_THROUGH), None)
        .unwrap_or_default()
        .into_iter()
        .find(|prompt| prompt.session_id == relay.session)
        .map(|prompt| prompt.content);
    let answered = rows_from_the_end(Path::new(&relay.transcript))
        .iter()
        .find_map(answer);
    if asked.is_none() && answered.is_none() {
        return None;
    }
    let mut block = String::from(
        "## How the conversation before this one ended\n\n\
         The user cleared it a moment ago, so this may well be a new task: use it only if they \
         carry on with the same work.\n",
    );
    for (label, text, limit) in [
        ("They last asked", asked, ASKED_BYTES),
        ("The last answer was", answered, ANSWERED_BYTES),
    ] {
        if let Some(text) = text {
            // Quoted before it is cut: the marks are bytes too, and a list of
            // short lines has many of them.
            let quoted = format!("> {}", text.replace('\n', "\n> "));
            let quoted = normalize::truncate_content(quoted, limit);
            block.push_str(&format!("\n{label}:\n\n{quoted}\n"));
        }
    }
    Some(block)
}

/// What the agent said in this row, or nothing when it said nothing.
fn answer(row: &Value) -> Option<String> {
    if row["type"] != "assistant" || row["message"]["model"] == "<synthetic>" {
        return None;
    }
    let text = row["message"]["content"]
        .as_array()?
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let text = normalize::strip_private(&text);
    (!text.is_empty()).then_some(text)
}
