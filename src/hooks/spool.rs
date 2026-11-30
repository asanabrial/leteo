//! Texts kept beside the store when it is too busy to take them.
//!
//! A hook runs on the agent's critical path and gives up on a locked store
//! before the agent kills it. Every event it loses is bookkeeping except two:
//! a `subagent-stop` capture is the text a subagent finished with, and its
//! context is discarded as it stops; a `user-prompt-submit` prompt is what a
//! person typed. When the store is busy past the budget the text is written
//! here instead — one JSON file per entry, under `<database parent>/hooks/spool/`
//! beside the reminder files — and a later session start, subagent stop or
//! session end, or the next start of the MCP server, replays it through the same
//! door the hook would have used. A prompt does not replay on the prompt hook
//! itself, and a compaction does not replay at all: a person is waiting behind
//! those, and the replay costs about 2 ms per entry.
//!
//! The shape is one file per entry rather than one growing log because a drain
//! has to claim work without a lock of its own. A claim renames the entry to a
//! name only that drainer reads, and fences the rename with a marker made by
//! `create_new`: a rename alone is not enough, because on Windows `fs::rename`
//! opens the source and moves that handle, so a drainer that opened an entry
//! just before another renamed it moves the same file afterwards and both
//! replay it.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    Store,
    memory::{model::PassiveCapture, normalize},
};

/// How many entries the spool holds before the oldest are dropped.
///
/// Without a bound a store busy for a long time fills the directory, and each
/// entry is the whole text of a subagent's turn. Read by the tests beside
/// this, so the number that is applied is the number that is named.
pub const SPOOL_CAP: usize = 1_000;

/// Days after which an entry is dropped without being replayed.
///
/// Past this the text is not worth keeping: a subagent's learnings belong to
/// the conversation that produced them, and so does a prompt; replaying either
/// a week later files it into a store that has moved on.
pub const SPOOL_RETENTION_DAYS: i64 = 7;

const RETENTION_MILLIS: i64 = SPOOL_RETENTION_DAYS * 24 * 60 * 60 * 1_000;

/// Distinguishes two entries written in the same millisecond by one process.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The directory the spool lives in, beside the database.
///
/// The same `hooks/` the reminder state uses ([`super::nudge`]), so a store
/// keeps its side files in one place and a move takes them together.
pub(crate) fn directory(data_dir: &Path) -> PathBuf {
    data_dir.join("hooks").join("spool")
}

/// What kind of text an entry holds.
///
/// A capture is a subagent's learnings, which the store takes through
/// `passive_capture`; a prompt is one question, which it takes through
/// `add_prompt`. Both are lost the same way when the store is busy, so both
/// are kept the same way and the replay only differs in the door it calls.
///
/// The default is the capture, so an entry written before this field existed —
/// and every entry the old builds wrote — still reads as what it was.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    #[default]
    Capture,
    Prompt,
}

/// One piece of text waiting to be stored.
///
/// Plain fields rather than a nested [`PassiveCapture`], so the on-disk shape
/// does not move when the model type does and the timestamp can be read without
/// deserialising a subagent's whole turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    #[serde(default)]
    kind: Kind,
    event: String,
    at: String,
    session_id: String,
    project: String,
    /// The directory the session belongs to, so a replay can ensure the session
    /// the busy-open path never got to create.
    directory: String,
    content: String,
    #[serde(default)]
    source: String,
    /// Whether `project` is a detection the busy-open path could not check
    /// against a store. A replay finishes the resolution with the store in hand
    /// instead of keeping the folder's name.
    #[serde(default)]
    guessed: bool,
    /// Whether the session id came from the payload. When it did not, it was
    /// derived from `project`, so a replay that corrects the project derives it
    /// again rather than storing under the guess's session.
    #[serde(default)]
    derived_session: bool,
}

impl Entry {
    fn capture(&self, session_id: &str, project: &str) -> PassiveCapture {
        PassiveCapture {
            session_id: session_id.to_owned(),
            project: project.to_owned(),
            content: self.content.clone(),
            source: self.source.clone(),
        }
    }
}

/// What the doctor reads: how many entries wait and how old the oldest is.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Pending {
    pub entries: usize,
    pub oldest: Option<Duration>,
}

/// What one drain did.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct DrainReport {
    /// Entries this drain took by renaming. An entry it renamed back because
    /// the store was busy is counted here and may be claimed again by another
    /// drain, so across drains this can exceed the entries there were.
    pub claimed: usize,
    /// Claimed entries renamed back because the store was busy, for a later
    /// drain to take again. `claimed - returned` is what this drain replayed,
    /// and across drains it is what says no entry was replayed twice: the
    /// store keeps a replayed learning once whoever replays it, so `stored`
    /// cannot say it.
    pub returned: usize,
    /// Texts that reached the store across those entries: a capture's
    /// learnings, or a kept prompt.
    pub stored: usize,
    /// Entries removed because replay failed for a reason a retry cannot mend.
    pub dropped: usize,
    /// Why those were dropped, and how many went each way, keyed by the reason.
    ///
    /// `doctor --repair` is the command somebody runs when an entry has gone
    /// missing, and a count without a reason tells them only that it did. The
    /// map is kept in step with `dropped` by [`DrainReport::drop_entry`], so the
    /// two cannot disagree about how many entries were lost.
    pub dropped_reasons: BTreeMap<String, usize>,
    /// Entries left behind, for the next drain.
    pub remaining: usize,
}

impl DrainReport {
    /// Removes one entry from the spool's accounting and says why it went.
    ///
    /// The only place `dropped` moves, so a report can never count three entries
    /// and name reasons for two of them.
    fn drop_entry(&mut self, reason: impl Into<String>) {
        self.dropped += 1;
        *self.dropped_reasons.entry(reason.into()).or_default() += 1;
    }
}

/// What the busy-open path had to leave unresolved because it had no store.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Unsettled {
    /// The project is a detection, not a name the agent gave.
    pub guessed: bool,
    /// The session id was derived from that detection.
    pub derived_session: bool,
}

/// Writes one capture beside the database.
///
/// The live `subagent-stop` path calls this before it asks the store to keep
/// the capture, so a hook killed between learnings leaves the whole text for
/// the next drain rather than the part it committed; the caller settles the
/// entry once the capture lands. The busy-open path and the busy-store path
/// call it too, and there the entry is meant to outlive the process.
///
/// The content is redacted before it reaches the disk, so the `<private>`
/// promise holds for a file that outlives the process that wrote it.
///
/// The entry is written to a temporary file in the same directory and renamed
/// into place, so a drain running at the same time never sees half of a turn.
/// See [`temporary_name`] for why the temporary is not a name the drain reads.
///
/// The project and session are settled here. A caller that has a store uses
/// [`spool_unsettled`] with the default, and the busy-open path records what it
/// could only guess so the replay can finish it.
pub(crate) fn spool(
    data_dir: &Path,
    event: &str,
    capture: &PassiveCapture,
    session_directory: &str,
) -> std::io::Result<PathBuf> {
    spool_unsettled(
        data_dir,
        event,
        capture,
        session_directory,
        Unsettled::default(),
    )
}

pub(crate) fn spool_unsettled(
    data_dir: &Path,
    event: &str,
    capture: &PassiveCapture,
    session_directory: &str,
    unsettled: Unsettled,
) -> std::io::Result<PathBuf> {
    write_entry(
        data_dir,
        Entry {
            kind: Kind::Capture,
            event: event.to_owned(),
            at: chrono::Utc::now().to_rfc3339(),
            session_id: capture.session_id.clone(),
            project: capture.project.clone(),
            directory: session_directory.to_owned(),
            content: normalize::strip_private(&capture.content),
            source: capture.source.clone(),
            guessed: unsettled.guessed,
            derived_session: unsettled.derived_session,
        },
    )
}

/// Writes one prompt beside the database.
///
/// Called when `add_prompt` answered busy: the words were typed by a person and
/// the hook's copy of them is the only one, exactly as a subagent's learnings
/// are. The replay takes the same `add_prompt` door the live path would have,
/// and the store's echo window keeps a replay filed twice from becoming two
/// rows when the two happen within seconds of each other.
pub(crate) fn spool_prompt(
    data_dir: &Path,
    event: &str,
    session_id: &str,
    project: &str,
    content: &str,
    session_directory: &str,
    unsettled: Unsettled,
) -> std::io::Result<PathBuf> {
    write_entry(
        data_dir,
        Entry {
            kind: Kind::Prompt,
            event: event.to_owned(),
            at: chrono::Utc::now().to_rfc3339(),
            session_id: session_id.to_owned(),
            project: project.to_owned(),
            directory: session_directory.to_owned(),
            content: normalize::strip_private(content),
            source: String::new(),
            guessed: unsettled.guessed,
            derived_session: unsettled.derived_session,
        },
    )
}

/// The one place an entry reaches the directory.
fn write_entry(data_dir: &Path, entry: Entry) -> std::io::Result<PathBuf> {
    let dir = directory(data_dir);
    fs::create_dir_all(&dir)?;
    sweep(&dir, now_millis());

    let body = serde_json::to_vec(&entry).map_err(std::io::Error::other)?;
    let name = entry_name(now_millis());
    let temporary = dir.join(temporary_name(&name));
    fs::write(&temporary, &body)?;
    fs::rename(&temporary, dir.join(&name))?;

    enforce_cap(&dir);
    Ok(dir.join(name))
}

/// Removes an entry the live path already stored.
///
/// A capture is written here before the store is asked to keep it, so a hook
/// killed between two learnings leaves the whole text for the next drain
/// instead of the part it managed to commit. On success the entry is this
/// caller's to take back; if a drain claimed it first, the remove fails and the
/// replay is harmless — the store keeps a learning once by its hash, not by
/// which writer arrived first.
pub(crate) fn settle(path: &Path) {
    let _ = fs::remove_file(path);
}

/// The name `spool` writes before renaming it into place.
///
/// It ends `.tmp` and not `.json`, because [`entries`] treats every `.json` name
/// as an entry: a temporary that ended in `.json` would be enumerated by a
/// concurrent drain, claimed, and read before the writer had finished it, which
/// is the half-a-turn read the rename exists to prevent.
pub(super) fn temporary_name(name: &str) -> String {
    format!("{name}.tmp")
}

/// Replays what a busy store left behind, oldest first.
///
/// Bounded by `deadline`, which for a hook is what is left of its own budget,
/// so the drain cannot outlast the agent that is waiting. The first busy error
/// stops the drain and leaves the rest for a later open: a busy store is the
/// one failure a retry mends, and replaying the next entry against it would
/// spend the same wait for the same answer. Any other error is one a retry
/// cannot mend, so that entry is counted as dropped and removed.
pub(crate) fn drain(store: &mut Store, deadline: Instant) -> DrainReport {
    let dir = directory(store.data_dir());
    let mut report = DrainReport::default();
    sweep(&dir, now_millis());
    // Before listing: a claim whose owner died is not an entry in progress,
    // and `entries` cannot see it under the name the dead process left.
    release_abandoned_claims(&dir);
    for path in entries_or_report(&dir) {
        if Instant::now() >= deadline {
            break;
        }
        let Some(claimed) = claim(&path) else {
            // Another drainer has this entry: its marker is already there, or it
            // has renamed the entry away. That is the whole point of claiming —
            // this drain takes the entries that one does not.
            continue;
        };
        report.claimed += 1;
        let entry = match fs::read(&claimed)
            .ok()
            .and_then(|body| serde_json::from_slice::<Entry>(&body).ok())
        {
            Some(entry) => entry,
            None => {
                // A file that cannot be read is not an entry to keep waiting
                // for; it is litter, and keeping it would make `doctor` report
                // a spool that can never drain.
                let _ = fs::remove_file(&claimed);
                report.drop_entry("the entry could not be read as hook text");
                continue;
            }
        };
        // The entry can name a session that does not exist yet: the busy-open
        // path spools before `ensure_session` could run, and a fresh store has
        // no session row at all. Ensure it from the entry, exactly as a live
        // `subagent-stop` does, so the replay stores the learnings instead of
        // failing `SessionNotFound` and deleting the subagent's only copy.
        //
        // The entry carries what the busy-open path could only guess. Finishing
        // that resolution here is the whole point: a worktree removed before
        // the store opened files under its folder name instead of the project
        // its sessions use, and the notes split across two names.
        let mut project = entry.project.clone();
        if entry.guessed {
            project = super::recorded_project(store, project, &entry.directory);
        }
        let session_id = if entry.derived_session {
            crate::mcp::manual_session_id(&project)
        } else {
            entry.session_id.clone()
        };
        match store.create_session(&session_id, &project, &entry.directory) {
            Ok(_) => {}
            Err(error) if error.is_busy() => {
                let _ = fs::rename(&claimed, &path);
                report.returned += 1;
                break;
            }
            Err(error) => {
                let _ = fs::remove_file(&claimed);
                report.drop_entry(format!("the session could not be opened: {error}"));
                continue;
            }
        }
        // A session that already exists owns its project, exactly as it does on
        // the live path. This is the case the spool used to lose: the capture
        // was filed under the payload's guess while its session stayed under
        // the project the conversation had always used.
        let project = super::session_project(store, &session_id, project);
        match entry.kind {
            Kind::Capture => match store
                .passive_capture_from(entry.capture(&session_id, &project), Some(&entry.directory))
            {
                Ok(result) => {
                    report.stored += result.saved;
                    let _ = fs::remove_file(&claimed);
                }
                Err(failure) if failure.error.is_busy() => {
                    // Put the name back, so the next drain finds the entry where
                    // it left it rather than in a claimed file nothing looks at.
                    let _ = fs::rename(&claimed, &path);
                    report.returned += 1;
                    break;
                }
                Err(failure) => {
                    let _ = fs::remove_file(&claimed);
                    report.drop_entry(format!("the capture was refused: {}", failure.error));
                }
            },
            Kind::Prompt => match store.add_prompt(crate::AddPrompt {
                session_id: session_id.clone(),
                content: entry.content.clone(),
                project: Some(project.clone()),
            }) {
                Ok(_) => {
                    report.stored += 1;
                    let _ = fs::remove_file(&claimed);
                }
                Err(error) if error.is_busy() => {
                    let _ = fs::rename(&claimed, &path);
                    report.returned += 1;
                    break;
                }
                Err(error) => {
                    let _ = fs::remove_file(&claimed);
                    report.drop_entry(format!("the prompt was refused: {error}"));
                }
            },
        }
    }
    report.remaining = entries_or_report(&dir).len();
    report
}

/// The entries waiting in `dir`, oldest first, with the oldest entry's age.
///
/// A claim in progress counts. It is one of the two states an entry is in
/// between its write and its replay, and `doctor` reads this number to say
/// whether anything is waiting: a claim whose owner was killed sits here until
/// the next drain releases it, and a report of zero would be the silence the
/// issue was filed for.
pub(crate) fn pending(dir: &Path) -> std::io::Result<Pending> {
    let now = now_millis();
    let mut waiting = entries(dir)?;
    waiting.extend(claims(dir)?);
    let oldest = waiting
        .iter()
        .filter_map(|path| entry_millis(path))
        .map(|written| Duration::from_millis(now.saturating_sub(written).max(0) as u64))
        .max();
    Ok(Pending {
        entries: waiting.len(),
        oldest,
    })
}

/// An age in the largest unit that still reads as one.
///
/// The same shape the save reminder gives an age, and for the same
/// reason: "259200 seconds" is a number nobody converts, and the doctor line is
/// read by a person deciding whether to run the repair.
pub(crate) fn describe_age(age: Duration) -> String {
    let seconds = age.as_secs();
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3_600)
    } else {
        format!("{}d", seconds / 86_400)
    }
}

/// The entry files in `dir`, oldest first.
///
/// A directory that does not exist is an empty spool, which is what every store
/// that never met a busy hook has. Any other failure is an error and not an
/// empty list: a spool nobody could read was reported by `doctor` as nothing
/// waiting, with entries sitting in it.
///
/// A claimed file is not one, and neither is a claim's marker: the first is a
/// name this directory made up for an entry already being replayed, ending in
/// `.claimed-<pid>-<millis>`, and the second is the `<entry>.claim` that fences
/// the rename. Neither ends in `.json`.
fn entries(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let read = match fs::read_dir(dir) {
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in read {
        let path = entry?.path();
        if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".json"))
        {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// [`entries`] for a caller that cannot return the error: a replay has to go on
/// without what it could not list, and says so on the way past.
fn entries_or_report(dir: &Path) -> Vec<PathBuf> {
    entries(dir).unwrap_or_else(|error| {
        eprintln!(
            "leteo hook: the hook spool {} could not be read, so nothing was replayed from it: {error}",
            dir.display()
        );
        Vec::new()
    })
}

/// How long a claim may stand before the next drain takes it back whatever its
/// pid says.
///
/// The longest hook budget is about nine seconds (§`HookEvent::store_wait`), so
/// a minute is past any drain that is still running. This is the second answer
/// for a pid check that cannot tell: a process killed and left a zombie answers
/// `kill -0`, and a platform without a probe falls back to "alive".
const CLAIM_STALE_MILLIS: i64 = 60_000;

/// The original name of a claimed entry, the process that claimed it, and when.
///
/// [`claim`] renames `<entry>.json` to `<entry>.json.claimed-<pid>-<millis>`.
/// A name that does not carry a numeric pid is not one of ours, so it is left
/// alone. The time is absent in a claim written by a build before it was
/// recorded, which is why it is optional rather than required.
fn claimed(path: &Path) -> Option<(PathBuf, u32, Option<i64>)> {
    let name = path.file_name()?.to_str()?;
    let (original, rest) = name.rsplit_once(".claimed-")?;
    let mut fields = rest.split('-');
    let pid = fields.next()?;
    if pid.is_empty() || !pid.chars().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    Some((
        path.with_file_name(original),
        pid.parse().ok()?,
        fields.next().and_then(|at| at.parse().ok()),
    ))
}

/// The claims in `dir`, whether or not their owner still runs.
fn claims(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let read = match fs::read_dir(dir) {
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut found = Vec::new();
    for entry in read {
        let path = entry?.path();
        if claimed(&path).is_some() {
            found.push(path);
        }
    }
    found.sort();
    Ok(found)
}

/// Returns the entries a dead drainer left claimed.
///
/// The claim is a rename and the marker that fences it is removed afterwards,
/// so a hook killed between them leaves the entry under a name only that
/// process would ever look for. The entry is the subagent's only copy and
/// `doctor` counted it as nothing waiting. Returning it to its own name is what
/// the next drain needs; a live owner's claim is left exactly where it is.
///
/// The age comes from the claim's own name, not from the file's mtime: the
/// claim is a rename, and a rename does not touch the mtime, so an entry that
/// waited a minute before it was claimed would read as an abandoned claim the
/// moment a live drainer took it. A name written before the time was recorded
/// has none, and is answered by the pid alone.
fn release_abandoned_claims(dir: &Path) {
    let Ok(found) = claims(dir) else {
        return;
    };
    let now = now_millis();
    for path in found {
        let Some((original, pid, claimed_at)) = claimed(&path) else {
            continue;
        };
        let old = claimed_at.is_some_and(|at| now.saturating_sub(at) > CLAIM_STALE_MILLIS);
        // The release can never replace an entry with another one: a claim
        // takes the entry's only name, and an entry name is unique to its
        // write, so once the original is taken it is either this entry
        // returned by another drain — in which case this call's source is gone
        // and the rename fails — or nothing. A failed rename leaves the file
        // where it is.
        if old || !process_is_alive(pid) {
            let _ = fs::rename(&path, &original);
            // The marker outlives the kill and fences the claim that would
            // replay the entry, so it goes too, after the rename.
            if let Some(marker) = marker_path(&original) {
                let _ = fs::remove_file(marker);
            }
        }
    }
}

/// Whether a process still exists, without signalling it.
///
/// `ps -p <pid> -o pid=` prints the number for a process that exists and
/// nothing at all for one that does not, in every locale and for a process the
/// caller does not own. Its messages are never read: only the empty output is.
/// A probe that cannot run at all answers "alive", because taking a live
/// drainer's claim back would replay one entry twice — worse than the age
/// bound below, which releases a claim no drain could still be holding.
#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    match std::process::Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "pid="])
        .output()
    {
        Ok(output) => !String::from_utf8_lossy(&output.stdout).trim().is_empty(),
        Err(_) => true,
    }
}

/// The same question on Windows, through `tasklist`.
///
/// A pid that no longer exists is not listed, so its own number does not appear
/// in the output. The number has to be a whole field of a line rather than a
/// substring, or a short pid could match another process's pid or a column that
/// happens to contain it. A probe that cannot run answers "alive", for the same
/// reason the Unix one does.
#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
    let Ok(output) = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
    else {
        return true;
    };
    let needle = pid.to_string();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| line.split_whitespace().any(|field| field == needle))
}

#[cfg(not(any(unix, windows)))]
fn process_is_alive(_pid: u32) -> bool {
    true
}

/// Removes entries past their retention, and the claimed litter beside them.
fn sweep(dir: &Path, now: i64) {
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        let age = entry_millis(&path)
            .map(|written| now.saturating_sub(written))
            .or_else(|| {
                path.metadata()
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                    .map(|since| now.saturating_sub(since.as_millis() as i64))
            });
        if age.is_some_and(|age| age > RETENTION_MILLIS) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Drops the oldest entries past the cap.
fn enforce_cap(dir: &Path) {
    let mut entries = entries_or_report(dir);
    if entries.len() <= SPOOL_CAP {
        return;
    }
    for path in entries.drain(..entries.len() - SPOOL_CAP) {
        let _ = fs::remove_file(path);
    }
}

/// Takes one entry out of every drainer's reach.
///
/// The rename moves the entry to a name only this drainer looks for, but the
/// rename alone does not exclude. On Windows `fs::rename` opens the source and
/// moves that handle, so a drainer that opened the entry just before another
/// renamed it moves the same file through its own handle afterwards, and both
/// replay it — nine claims of eight entries in the race beside this (#293). The
/// marker is what excludes: `create_new` fails for every drainer but the one
/// that made it, on every platform, two threads in one process included, and it
/// is held across the rename so a drainer arriving after it is gone finds the
/// source name already taken and its own rename failing.
pub(super) fn claim(path: &Path) -> Option<PathBuf> {
    let marker = marker_path(path)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
        .ok()?;
    let mut name = path.file_name()?.to_os_string();
    name.push(format!(".claimed-{}-{}", std::process::id(), now_millis()));
    let claimed = path.with_file_name(name);
    let renamed = fs::rename(path, &claimed);
    // After the rename, never before: the marker has to exist for the whole of
    // it, and removing it earlier reopens the window. A rename that failed
    // clears it too, so a lost claim leaves the entry where the next drain finds
    // it rather than stranded behind a marker nothing removes.
    let _ = fs::remove_file(&marker);
    renamed.ok()?;
    Some(claimed)
}

/// The exclusive marker for one entry: the entry's own name with `.claim`
/// appended.
///
/// Not a `.json` name, so [`entries`] never enumerates it, and the leading
/// millisecond field still reads, so [`sweep`] ages a marker a crash stranded
/// exactly as it ages the entry the marker stands for.
pub(super) fn marker_path(path: &Path) -> Option<PathBuf> {
    let mut name = path.file_name()?.to_os_string();
    name.push(".claim");
    Some(path.with_file_name(name))
}

/// The wall clock the entry names are ordered by.
fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as i64)
        .unwrap_or_default()
}

/// A name that sorts by when the entry was written.
///
/// The millisecond is zero-padded so a lexicographic sort is a chronological
/// one, and the process and counter make two entries written in the same
/// millisecond distinct.
fn entry_name(millis: i64) -> String {
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{millis:013}-{:010}-{counter:06}.json", std::process::id())
}

/// When the entry was written, read back out of its own name.
fn entry_millis(path: &Path) -> Option<i64> {
    path.file_name()?.to_str()?.split('-').next()?.parse().ok()
}
