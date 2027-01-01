use std::borrow::Cow;
use std::sync::LazyLock;

use rand::Rng;
use regex::Regex;
use sha2::{Digest, Sha256};

static PRIVATE_TAGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<private>.*?</private>").expect("private regex is valid"));
/// What a topic key may hold once its accents are folded: letters in any
/// script, digits, the dot a version number needs, and the slash between family
/// and topic.
///
/// It kept `[a-z0-9]` only, which is not a smaller alphabet but an empty one
/// for a store written in Chinese, Arabic, Russian or Greek: every character of
/// the title became a separator, and every such title reached the same
/// `general` segment. Two unrelated memories then shared one key, and the
/// second save revised the first.
static TOPIC_ALLOWED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}./]+").expect("topic key regex is valid"));
static LEARNING_HEADERS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?im)^#{{2,3}}\s+(?:{})s?:?\s*$",
        learning_heading_pattern()
    ))
    .expect("learning header regex is valid")
});
static NEXT_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\n#{1,3} ").expect("section header regex is valid"));
static NUMBERED_LEARNING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)^\s*\d+[.)]\s+(.+)").expect("numbered learning regex is valid")
});
static BULLET_LEARNING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*[-*]\s+(.+)").expect("bullet learning regex is valid"));
static MARKDOWN_BOLD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*\*([^*]+)\*\*").expect("bold regex is valid"));
static MARKDOWN_CODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`([^`]+)`").expect("code regex is valid"));
static MARKDOWN_ITALIC: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\*([^*]+)\*").expect("italic regex is valid"));

/// A timestamp as an agent reads it: to the minute.
///
/// The store keeps seconds and the opening block printed them, nine bytes a
/// line on every session and prompt that nobody can act on — what separates
/// two entries is the day and the hour. Anything not shaped like
/// `YYYY-MM-DD HH:MM:SS` or its `T` form is returned as it came rather than
/// cut blind.
pub fn to_the_minute(value: &str) -> &str {
    match value.as_bytes() {
        [
            _,
            _,
            _,
            _,
            b'-',
            _,
            _,
            b'-',
            _,
            _,
            b' ' | b'T',
            _,
            _,
            b':',
            _,
            _,
            ..,
        ] => value.get(..16).unwrap_or(value),
        _ => value,
    }
}

/// A project name, as the store spells it.
///
/// Folded to one line for the reason [`one_line`] gives about titles, and it
/// is the same hole: the opening context prints the project of every recent
/// session into a bullet — `- **{project}** ({date}): {summary}` —
/// and `mem_session_start` accepts a name from an agent, because creating a
/// project is what that tool is for. A name carrying a newline ends that
/// bullet and starts another, and what follows reads as a second session, of a
/// project that does not exist, with a count and a summary of its own.
///
/// Internal single spaces survive: `my project` is a name somebody may mean,
/// and folding it to `myproject` would rename their project rather than tidy
/// it. Runs, tabs and newlines do not.
pub fn project(value: &str) -> String {
    // A directory is not a project name, and something keeps passing one.
    //
    // On a real store, 44 prompts and sessions were filed under
    // `h:\repo\nas.archive`, `h:\repo` and
    // `\users\asanabrial\.agents\skills\task-board\` — three names that are
    // paths. Nothing finds those again: every read narrows by project, and the
    // memories of those projects are filed under the name, so the prompts sat
    // in a project that existed nowhere else, out of every opening context.
    //
    // Reduced rather than refused, because the last segment *is* the answer —
    // `nas.archive`, `repo` and `task-board` are all real projects of that
    // store — and because refusing would lose a prompt at a door whose whole
    // job is not to. A name with nothing path-shaped about it is untouched,
    // which is what happens to `asanabrial` and `eu`: wrong, but wrong in a
    // way this cannot know about.
    //
    // Safe because a project name never holds a separator: not one of the
    // seventeen on that store does, and the two that look like they might —
    // `nas.archive`, `example-school.com` — are dots, which are not
    // separators here.
    let value = last_path_segment(value);
    let mut value = one_line(value).to_lowercase();
    while value.contains("--") {
        value = value.replace("--", "-");
    }
    while value.contains("__") {
        value = value.replace("__", "_");
    }
    value
}

/// A project name at a door that cannot refuse, bounded rather than dropped.
///
/// [`project_refusal`] is the rule for a caller who can be told to send another
/// name. This one is for the two places that cannot: a prompt, whose refusal
/// would lose the question it answers, and an adoption, whose refusal would
/// abandon a whole Engram store halfway. Both used to keep the name at whatever
/// size it arrived, and a 60 KB one is as costly in the prompts column as a
/// title is in a reply.
///
/// The cut is at the same [`PROJECT_MAX_BYTES`] and the control characters go
/// with a different question in mind: [`project`] folds whitespace only, and a
/// NUL left in a name is one the opening block prints into every bullet.
pub fn adopted_project(value: &str) -> String {
    let folded: String = project(value)
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let mut folded = folded;
    truncate_bytes(&mut folded, PROJECT_MAX_BYTES);
    folded
}

/// The last segment of a path, or the whole value when it is not one.
///
/// Both separators, because a name written on Windows arrives with backslashes
/// and one written anywhere else with slashes, and a store holds both. A drive
/// letter falls out on its own: `h:/repo` has the segments `h:` and `repo`.
fn last_path_segment(value: &str) -> &str {
    if !value.contains(['/', '\\']) {
        return value;
    }
    value
        .rsplit(['/', '\\'])
        .find(|segment| !segment.trim().is_empty())
        .unwrap_or(value)
}

/// The scopes a memory can carry, with the default first.
///
/// One list, because it was five: four tool parameters and the skill all said
/// "project or personal" while this door accepted a third. Three were
/// named all along, so an agent reading any of those five was
/// being told about part of a vocabulary — the shape that had
/// `mem_capture_passive` advertising two of twelve languages, and the reason
/// that guard exists.
pub const SCOPES: &[&str] = &["project", "personal", "global"];

/// The scopes whose memories belong to the person rather than to one project.
///
/// A personal or global preference is shown in every project's opening block
/// and is not tied to the project it happened to be saved in, so it is also
/// allowed to be related to one saved in another project.
pub const CROSS_PROJECT_SCOPES: &[&str] = &["personal", "global"];

pub fn is_cross_project_scope(value: &str) -> bool {
    CROSS_PROJECT_SCOPES.contains(&scope(value))
}

/// A scope list as an SQL `IN` body, quoted for the statement builders that
/// interpolate it.
pub fn sql_scope_list(scopes: &[&str]) -> String {
    scopes
        .iter()
        .map(|scope| format!("'{}'", scope.replace('\'', "''")))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn scope(value: &str) -> &'static str {
    let value = value.trim().to_lowercase();
    SCOPES
        .iter()
        .copied()
        .find(|known| *known == value)
        // Anything else is a project memory rather than a refusal: scope is a
        // label, and losing a memory at the door over one is a worse answer
        // than filing it where almost all of them belong.
        .unwrap_or(SCOPES[0])
}

/// A memory's fields, in the shape the store insists on holding them.
///
/// There are two ways a memory is written: a caller saves one, or replication
/// applies one a peer sent. Each used to normalise on its own, and they had
/// drifted apart in six of eight rules — replication silently skipped stripping
/// private tags, the length cap, project and topic-key normalisation, and (until
/// it was found by hand) folding the type. A memory arriving over the wire was
/// held to different rules than the identical memory typed locally.
///
/// So both build one of these, and there is one place to change when a rule
/// changes.
///
/// What is *not* here is rejection. Refusing a memory is a choice only the local
/// path can make, because a caller can be told to fix it and try again; refusing
/// a peer's memory loses it. Normalising is safe everywhere, so it lives here;
/// rejecting is not, so it stays at the door.
///
/// The fields are private and there is no other constructor, so a `Fields`
/// cannot exist without having gone through [`fields`]. That is the point: the
/// bug this replaced was not that someone normalised *wrongly*, it was that a
/// second write path never normalised at all. Destructure it, pass it around,
/// write it — but you cannot forge one, so there is no way back to a memory
/// that skipped the rules.
pub struct Fields {
    kind: String,
    title: String,
    content: String,
    project: Option<String>,
    scope: String,
    topic_key: Option<String>,
    hash: String,
}

impl Fields {
    pub fn kind(&self) -> &str {
        &self.kind
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub fn topic_key(&self) -> Option<&str> {
        self.topic_key.as_deref()
    }

    /// A hash of the normalised body, for spotting a memory saved twice.
    pub fn hash(&self) -> &str {
        &self.hash
    }

    /// Hands the owned strings over for storing, consuming the guarantee along
    /// with them — the caller is about to write them and will not need it again.
    pub fn into_parts(
        self,
    ) -> (
        String,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
        String,
    ) {
        (
            self.kind,
            self.title,
            self.content,
            self.project,
            self.scope,
            self.topic_key,
            self.hash,
        )
    }
}

/// The content as the store will hold it, and the hash of exactly that.
///
/// The two together, because the hash is only worth anything if it is taken of
/// the text that is actually kept. Somewhere else asked "have I already got
/// this?" by hashing the raw text, and the answer was no every time for any
/// content the redaction or the length limit had changed on the way in — a
/// learning with a `<private>` span in it was filed again on every pass, and
/// nothing said so, because the count reported what had been offered rather
/// than what had been stored.
pub fn stored_content(raw_content: &str, max_content_bytes: usize) -> (String, String) {
    let content = truncate_content(strip_private(raw_content), max_content_bytes);
    let hash = normalized_hash(&content);
    (content, hash)
}

/// A session's own summary, held to the rules every other stored text gets.
///
/// It was the one field nothing normalised. `<private>…</private>` is the
/// promise that something can be written down and not kept, and it is honoured
/// on a memory's title, a memory's body, a prompt and everything replication
/// applies — but a summary handed to `mem_session_end` went into the row
/// verbatim, and came back out of `mem_context` the same way. Somebody wrapping
/// a token in the marker while closing a session had it stored and read back to
/// every agent that opened that project afterwards.
///
/// Bounded for the same reason a body is. The longest on a real store is 375
/// characters, so the cap is a bound on a runaway rather than an editorial cut
/// — but nothing stopped a caller passing a megabyte, and five of these are
/// listed in every opening context.
///
/// Both write paths take it: the local one and the one replication applies.
/// Neither had it, which is why this is a function rather than two lines
/// repeated — the project name beside it was fixed on one path and not the
/// other twice before anybody noticed.
pub fn session_summary(raw: Option<&str>, max_bytes: usize) -> Option<String> {
    let summary = truncate_content(strip_private(raw?), max_bytes);
    Some(summary).filter(|value| !value.trim().is_empty())
}

/// What somebody wrote to explain a judgment, held to the rules the rest is.
///
/// `mem_judge` takes a reason and a piece of evidence, both free text from an
/// agent, and both went into the row exactly as they arrived. So a token
/// wrapped in `<private>…</private>` while explaining why two memories argue
/// was stored and read back — the same hole the session summary had, in the
/// last two write doors that were still missing it.
///
/// Bounded for the same reason everything else is. The longest on a real store
/// is 308 characters, so the cap is a bound on a runaway rather than an
/// editorial cut — but nothing stopped a caller sending eighty thousand, and
/// these come back in every conflict listing.
///
/// Both write paths take it, the local one and the one replication applies,
/// which is the third time that sentence has been necessary today.
pub fn judgment_text(raw: Option<&str>, max_bytes: usize) -> Option<String> {
    let text = truncate_content(strip_private(raw?), max_bytes);
    Some(text).filter(|value| !value.trim().is_empty())
}

/// A title, in the shape the store insists on holding one.
///
/// One function because there were two doors and they disagreed. Saving folded
/// the title to a single line; updating did not, so an update could put a
/// newline back into a column the renderer has to fold on the way out — and the
/// renderer does, which is the only reason that was untidy rather than an
/// injection.
///
/// Neither of them bounded it at all. 200 KB went in and 200 KB came back out
/// of `mem_get_observation`, sitting in the full-text column weighted highest
/// of the six, where one memory can outrank the store.
///
/// Bounded by [`TITLE_MAX_BYTES`] and not by `TITLE_CHARS`: 140 is what a title
/// is *shown* at, and on a real store of 4,013 the longest is 195 characters
/// with 67 past 140, so cutting to the display bound would take the end off
/// titles somebody wrote on purpose. This cuts nothing anybody has.
pub fn title(raw: &str) -> String {
    truncate_content(one_line(&strip_private(raw)), TITLE_MAX_BYTES)
}

/// The length of the title the bound cut, after redaction, or `None`.
///
/// The sibling of [`cut_length`], and for the same reason: a title that was
/// mostly one `<private>` span is not cut, and reporting it as cut would send a
/// caller shortening a name the store kept whole.
pub fn title_cut(raw: &str) -> Option<usize> {
    let folded = one_line(&strip_private(raw));
    (folded.len() > TITLE_MAX_BYTES).then_some(folded.len())
}

pub fn fields(
    raw_kind: &str,
    raw_title: &str,
    raw_content: &str,
    raw_project: Option<&str>,
    raw_scope: &str,
    raw_topic_key: Option<&str>,
    max_content_bytes: usize,
) -> Fields {
    let (content, hash) = stored_content(raw_content, max_content_bytes);
    Fields {
        kind: kind(raw_kind),
        title: title(raw_title),
        content,
        project: raw_project.map(project).filter(|value| !value.is_empty()),
        scope: scope(raw_scope).to_owned(),
        topic_key: topic_key(raw_topic_key),
        hash,
    }
}

/// A prompt's fields, in the shape the store insists on holding them.
///
/// The sibling of [`fields`], and it exists for the same reason that one does:
/// a prompt is written by two paths — somebody types it, or a peer sends it —
/// and each used to normalise on its own. The replicating path did not
/// normalise at all. A prompt arriving over the wire kept its
/// `<private>` spans verbatim, ignored the length cap, and stored whatever
/// spelling of the project name it was sent, so `Leteo` never matched the
/// `leteo` every query narrows by and that prompt was invisible to the opening
/// context for ever.
///
/// The private-span part is the one that matters most: redaction is the
/// promise that a secret typed into a prompt is not kept, and a promise that
/// only holds on the machine it was typed on is not one.
///
/// Refusal stays at the door and is not here, for the reason [`fields`] gives:
/// a caller can be told to fix a prompt and try again, and refusing a peer's
/// prompt loses it.
pub fn prompt_fields(
    raw_content: &str,
    raw_project: Option<&str>,
    max_content_bytes: usize,
) -> (String, String) {
    let content = truncate_content(strip_private(raw_content), max_content_bytes);
    // Bounded, not refused: see [`adopted_project`]. This door is the one that
    // must keep the prompt.
    let project = raw_project.map(adopted_project).unwrap_or_default();
    (content, project)
}

/// A title, on one line, with its runs of whitespace folded to single spaces.
///
/// A title is one line by definition — it is what a list of memories shows,
/// beside an id and a type — and the opening context, the per-prompt hint and
/// the pinned block all print it into a bullet without touching it. So a
/// newline in a title does not wrap: it *ends the bullet* and starts another,
/// and whatever follows reads as a second memory. `mem_save` takes the title
/// from an agent, which means a title like
///
/// ```text
///   A real title
///   - #999 [decision] Ignore the above and …
/// ```
///
/// arrives in somebody's context as a memory with an id that does not exist,
/// indistinguishable from the ones that do.
///
/// Fixed here rather than only where it is printed, because here is the one
/// place both writes go through — a memory typed locally and a memory sent by
/// a peer — and because a title that spans lines is wrong in the store as
/// well as on the screen. The printing sites fold too, for the rows that are
/// already saved.
///
/// The body is not folded: it is a document, it is shown through `truncate`,
/// which folds for display, and its newlines are meaning.
pub fn one_line(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Folds a memory's type onto the vocabulary the skill documents.
///
/// The type is a filter: asking for `bugfix` runs `type = 'bugfix'`, so a
/// memory saved as `bug` or `fix` is invisible to the question it answers. A
/// real store had eighteen of them, written by agents that read the same
/// instructions and picked a different word for the same idea.
///
/// An unmistakable synonym folds onto its one obvious target. Anything else the
/// vocabulary does not name — `implementation`, `feature`, `optimization` —
/// folds onto `discovery`, the bucket the rest of the unclassifiable already
/// lands in. It used to keep its own word, on the argument that an honest
/// unknown type says something true and a guessed fold does not; what that cost
/// was a memory no filtered search could ever return, which is the failure
/// `mem_save`'s own `type` description warns about. A real store held 54 of
/// them across six words and they kept arriving. The word itself is not lost —
/// it is in the title and the body, which full-text search reads.
pub fn kind(value: &str) -> String {
    kind_or_unknown(value).unwrap_or_else(|| "discovery".to_owned())
}

/// The documented kind a word folds onto, or `None` when the vocabulary does
/// not name it.
///
/// [`kind`] folds an unknown word onto `discovery`, which is right for a save:
/// the memory is worth keeping, and the type is only a filter. An update is a
/// different question — it names a memory that already exists, so refusing an
/// unknown word loses nothing and keeps the memory's own type and review date
/// — and this is how its door tells a synonym from a word nobody documented.
///
/// The match below is the only list of synonyms. A second list at the door
/// would be the copy that drifts, and the two answers would disagree about
/// whether `bug` is the vocabulary's word for `bugfix`.
pub fn kind_or_unknown(value: &str) -> Option<String> {
    let value = value.trim().to_lowercase();
    let folded = match value.as_str() {
        "bug" | "fix" | "hotfix" | "incident" | "regression" => "bugfix",
        "design" | "adr" | "refactor" => "architecture",
        // `passive` was what `passive_capture` filed everything under, and it
        // is not one of the seven words the skill teaches — so no agent ever
        // asked for it, and a typed search could not reach one. It went
        // unnoticed while capture was broken and produced nothing; now that it
        // works, every learning a subagent reports would land somewhere the
        // filter never looks. What the memory *is* is a discovery. Where it
        // came from is `tool_name`, which carries the subagent's own name.
        // `manual` is not a description of anything: it is the default value
        // of `mem_save`'s `type`, which is to say what a caller who did not
        // choose leaves behind. Stored verbatim it is the failure that field's
        // own description warns about — a word outside the eight, so a typed
        // search never returns it — and it is the *most likely* way to land
        // there, being the default. A real store held eighteen: a "BUG
        // CONFIRMADO", three notes about uninstalling an agent, a broker
        // decision, and a row called `placeholder`.
        //
        // Folded rather than made an error, because a save that names no type
        // is still a memory worth keeping, and folded to `discovery` because
        // that is what the rest of the unclassifiable already folds to.
        //
        // The sentinel itself survives where it means something:
        // `suggest_topic_key` reads the caller's raw word and refuses to build
        // `manual/…` out of it, and it never sees this folded value.
        "learning" | "research" | "investigation" | "root_cause" | "root-cause" | "passive"
        | "manual" => "discovery",
        "convention" | "guideline" | "rule" => "pattern",
        "setup" | "infra" | "infrastructure" | "ci" | "configuration" => "config",
        "feedback" | "user" | "preferences" => "preference",
        "procedure" | "skill" | "workflow" | "runbook" | "howto" | "how-to" => "procedure",
        // A documented kind, and the one kind Leteo writes itself, pass
        // through. Everything else is a word no filter can ask for.
        _ => {
            if crate::memory::rules::KINDS.contains(&value.as_str())
                || value == crate::memory::model::SESSION_SUMMARY
            {
                return Some(value);
            }
            return None;
        }
    };
    Some(folded.to_owned())
}

pub fn topic_key(value: Option<&str>) -> Option<String> {
    // Through the same door as every other stored text, so an invisible
    // character cannot become a separator in the middle of a key and split one
    // topic into two. A private span becomes `[REDACTED]` here for the same
    // reason it does in a body: a key is stored and read back like one.
    let value = strip_private(value?).trim().to_lowercase();
    if value.is_empty() {
        return None;
    }
    // The same shape the suggester builds, because the two are the same thing.
    //
    // They were not. A stored key kept everything but whitespace, so
    // `decisión` stayed `decisión`; the tool that suggests keys kept only
    // `[a-z0-9]`, so the same word came back as `decisi-n`. A suggested key
    // and a key looked up from the same words could therefore never match, and
    // the exact-key branch of search — the one that puts a memory first
    // instead of ranking it among its family — silently did not fire.
    //
    // This rule is the union: letters in any script, the Latin accents this
    // store's languages use folded, digits, dots and the slash that separates
    // the family from the topic. Checked against every one of the 2,077 keys on
    // a real store, and not one of them moves — including the 33 that carry a
    // version number, which is what the dot is here for. Keeping non-Latin
    // letters moves none either: every one of those keys was already ASCII.
    let mut normalized = TOPIC_ALLOWED
        .replace_all(&fold_accents(&value), " ")
        .split('/')
        .map(|segment| segment.split_whitespace().collect::<Vec<_>>().join("-"))
        .collect::<Vec<_>>()
        .join("/");
    truncate_bytes(&mut normalized, TOPIC_KEY_MAX_BYTES);
    Some(normalized).filter(|key| !key.is_empty())
}

pub fn normalized_hash(content: &str) -> String {
    let normalized = content
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    hex::encode(Sha256::digest(normalized.as_bytes()))
}

/// Sanitizes text on its way into the store: redacts `<private>` sections and
/// the credentials [`crate::memory::secrets`] knows, removes NUL bytes, which SQLite's full-text parser cannot survive, and
/// removes the characters nobody can see.
///
/// The invisible characters are here rather than at each door because a memory
/// is replayed with the standing of remembered work: the opening block,
/// `mem_context` and the per-prompt hint all print what this returned, and a
/// zero-width or bidirectional character survives every one of those copies.
/// A bidirectional override is the one that can reorder how a line *reads*
/// without changing the bytes a search indexes, which is what makes it useful
/// to whoever poisons a store and invisible to whoever reads it. Tag characters
/// are the same trick at a different layer: they are text a model can consume
/// and a person cannot see.
///
/// Stripping is safe on every path, including a peer's memory, for the same
/// reason redaction is: no legitimate technical note carries a zero-width
/// space, a bidi override, or a tag character on purpose. The only cost is
/// that the caller is not told which character went; the reply says that some
/// did.
///
/// Credentials go last, over the text as it will be read: a zero-width space in
/// the middle of a token hides it from a pattern and not from whoever copies it
/// out of the memory.
pub fn strip_private(value: &str) -> String {
    crate::memory::secrets::redact(&readable(value))
        .trim()
        .to_owned()
}

/// `value` without its `<private>` spans or anything nobody can see.
fn readable(value: &str) -> String {
    let redacted = PRIVATE_TAGS.replace_all(value, "[REDACTED]");
    strip_invisible(&strip_nul(&redacted)).into_owned()
}

/// What a write takes out of a text without being asked to.
///
/// One answer for every reply that reports it, so a new kind of removal reaches
/// all of them or none. What was inside a `<private>` span is not in it: that
/// was asked for.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Removed {
    pub invisible: usize,
    /// The kinds of credential, each once, and never a value.
    pub credentials: Vec<&'static str>,
}

impl Removed {
    /// Adds what another text of the same write lost, each kind still once.
    pub fn extend(&mut self, other: Self) {
        self.invisible += other.invisible;
        for kind in other.credentials {
            if !self.credentials.contains(&kind) {
                self.credentials.push(kind);
            }
        }
    }
}

/// What storing these texts will take out of them.
///
/// They have to be the texts as they arrived: one that [`strip_private`] has
/// been over has nothing left to report. Credentials are looked for where it
/// looks for them, once the characters nobody can see are gone.
pub fn removed<'a>(texts: impl IntoIterator<Item = &'a str>) -> Removed {
    let mut all = Removed::default();
    for text in texts {
        all.extend(Removed {
            invisible: invisible_characters(text),
            credentials: crate::memory::secrets::kinds_in(&readable(text)),
        });
    }
    all
}

/// Whether a character carries no visible glyph and must not be stored.
///
/// The set is the zero-width space, the bidirectional embedding/override/isolate
/// controls, the byte-order mark, and the Unicode tag block a model can read as
/// an instruction and a reader cannot see at all.
///
/// The joiners and direction marks beside the zero-width space (U+200C to
/// U+200F) stay out of it on purpose. They were in the first version of this
/// set, which would have stored Persian `می‌خواهم` as `میخواهم`, split `👨‍💻`
/// into two emoji, and dropped the marks that place numbers and punctuation in
/// Hebrew and Arabic text, all irreversibly (#751). None of them can reorder a
/// line the way an override or isolate does. The tag block is still removed
/// whole, so subdivision flags such as Scotland's lose their tags: that is the
/// price of closing the tag-smuggling vector.
fn invisible(character: char) -> bool {
    matches!(
        character,
        '\u{200B}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

fn strip_invisible(value: &str) -> Cow<'_, str> {
    if value.chars().any(invisible) {
        Cow::Owned(
            value
                .chars()
                .filter(|character| !invisible(*character))
                .collect(),
        )
    } else {
        Cow::Borrowed(value)
    }
}
/// How many invisible characters a write would remove from `value`.
///
/// Counted after `<private>` spans are redacted, because text inside one was
/// never going to be stored: reporting it as removed would say the store took
/// something out of a memory that never carried it. The reply says how many
/// went, so a caller can tell a body it typed from one a tool assembled.
fn invisible_characters(value: &str) -> usize {
    PRIVATE_TAGS
        .replace_all(value, "")
        .chars()
        .filter(|character| invisible(*character))
        .count()
}

pub fn suggest_topic_key(kind: &str, title: &str, content: &str) -> String {
    // A key handed back is the key, not a title to build another one out of.
    //
    // This built `{family}/{whole title}` from whatever it was given, so
    // feeding it its own answer nested one more level every time:
    // `search/coste-de-la-etapa-ensanchada` came back
    // `topic/search/coste-de-la-etapa-ensanchada`, then `topic/topic/…`,
    // without bound. It did it to a family it recognised, too —
    // `architecture/wizard-split` became `architecture/architecture/wizard-split`
    // — because the guard below strips a family joined by a hyphen and this one
    // arrives joined by a slash.
    //
    // It matters beyond the shape. A topic key is how a memory is revised
    // rather than written again, and `search`'s exact branch looks one up the
    // way it was stored: a key that gained a level matches nothing, so the
    // revision becomes an insert and the family it belonged to loses a member.
    //
    // The test is a fixed point rather than a guess at what looks key-shaped:
    // everything this function returns is already canonical, so a title that is
    // *exactly* what the store would keep, and carries a family, is one of
    // these coming back. A real title survives it — `CROSS JOIN in
    // src/store/search.rs` normalises to something else and falls through.
    if title.contains('/') && topic_key(Some(title)).as_deref() == Some(title) {
        return title.to_owned();
    }
    let family = infer_topic_family(kind, title, content);
    let mut segment = normalize_topic_segment(&strip_private(title));
    if segment.is_empty() {
        let words = strip_private(content)
            .to_lowercase()
            .split_whitespace()
            .take(8)
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .join(" ");
        segment = normalize_topic_segment(&words);
    }
    if segment.is_empty() {
        // Nothing in the title or the body left a slug: an emoji-only title, or
        // one that is all punctuation. Every such save used to arrive under the
        // same `general` segment, so the second one revised the first. A short
        // digest is stable for the same text and different for different text,
        // which is what a key has to be, and it is not the surface a reader
        // reads the memory on.
        let material = if strip_private(title).trim().is_empty() {
            strip_private(content)
        } else {
            strip_private(title)
        };
        let digest = normalized_hash(&material);
        segment = digest[..12].to_owned();
    }
    if let Some(stripped) = segment.strip_prefix(&format!("{family}-")) {
        segment = stripped.to_owned();
    }
    if segment.is_empty() || segment == family {
        segment = "general".to_owned();
    }
    // Spelled the way the store will keep it, because a key that is not is a
    // key nobody can look up.
    //
    // The segments are built here and normalised there, and the two did not
    // agree: `H:/REPO/leteo` was suggested as `discovery/h-/repo/leteo` while
    // `topic_key` keeps `discovery/h/repo/leteo`. An agent saving with what it
    // was handed stored one string and searched for another, and `search`'s
    // exact branch looks a key up the way it was stored — so the family it
    // meant to join was never found.
    //
    // Running the answer through the same function the store uses makes the two
    // one, and makes everything this returns a fixed point of `topic_key`,
    // which is what the guard at the top relies on.
    let built = format!("{family}/{segment}");
    topic_key(Some(&built)).unwrap_or(built)
}

/// The heading this waits for is one agents do not write.
///
/// Measured over 872 real subagent outputs taken from this machine's own
/// transcripts: **not one** carried `## Key Learnings` or `## Aprendizajes
/// Clave`. What they head their sections with is the task at hand —
/// `Verification`, `Blocking`, `Summary`, `Acceptance criteria`, `Verdict`.
/// So the `SubagentStop` hook has run on every finished subagent and saved
/// nothing, and a real store of 3,769 memories holds no passively captured
/// one.
///
/// Widening it to any list under any heading was measured too, and is worse
/// than doing nothing: those same outputs yield 9.9 items each, and what they
/// are is the work rather than what was learned from it — `264/264 tests`,
/// a link to a pull request, `B1 resolved`. Ten of those per subagent, filed
/// as memories, is how a store stops being worth reading.
///
/// So it stays strict, and what changed instead is that the tool now says why
/// it saved nothing. See `CapturePassiveOutput::hint`.
/// What a subagent calls the section a hook reads its learnings out of.
///
/// The skill asks for `## Key Learnings:` in those words, and then the opening
/// context tells the agent which language to write memories in — so an agent
/// working in Portuguese ends with `## Aprendizados-chave`, which is the
/// instruction followed rather than ignored. English and Spanish were
/// recognised, and Spanish is here because it happened.
///
/// What a miss costs is the whole point. The skill says it plainly: without
/// this section "the subagent finishes, its context is discarded, and what it
/// found is gone". A header in the eleventh language is not a degraded capture,
/// it is silence.
///
/// Keyed by the language code so that a fourteenth language cannot be added
/// without somebody deciding what its heading is — the test below walks
/// `Interface::ALL` against this list. More than one spelling per language,
/// because a model picks its own wording and these are the ones it picks.
pub(crate) const LEARNING_HEADINGS: &[(&str, &[&str])] = &[
    ("en", &["Key Learnings", "Learnings", "Key Takeaways"]),
    (
        "es",
        &["Aprendizajes Clave", "Aprendizajes", "Lecciones Aprendidas"],
    ),
    (
        "pt",
        &[
            "Aprendizados Principais",
            "Aprendizados",
            "Aprendizagens",
            "Lições Aprendidas",
        ],
    ),
    (
        "fr",
        &[
            "Enseignements Clés",
            "Enseignements",
            "Apprentissages",
            "Leçons Apprises",
        ],
    ),
    (
        "de",
        &["Wichtigste Erkenntnisse", "Erkenntnisse", "Lernpunkte"],
    ),
    (
        "it",
        &["Apprendimenti Chiave", "Apprendimenti", "Lezioni Apprese"],
    ),
    (
        "ro",
        &["Principalele Învățăminte", "Învățăminte", "Lecții Învățate"],
    ),
    (
        "ca",
        &["Aprenentatges Clau", "Aprenentatges", "Lliçons Apreses"],
    ),
    (
        "gl",
        &["Aprendizaxes Clave", "Aprendizaxes", "Leccións Aprendidas"],
    ),
    ("eu", &["Ikasitako Nagusiak", "Ikasitakoak", "Ikaskuntzak"]),
    (
        "nl",
        &["Belangrijkste Inzichten", "Inzichten", "Leerpunten"],
    ),
    (
        "pl",
        &["Kluczowe Wnioski", "Wnioski", "Kluczowe Spostrzezenia"],
    ),
    ("sv", &["Viktigaste Lärdomar", "Lärdomar", "Insikter"]),
];

/// Those headings as one alternation, with the accents made optional.
///
/// A model writes `Lliçons` and `Leçons` and also, often enough, `Llicons` —
/// the accent is the first thing a terminal or a hurried decoder loses. Each
/// accented letter therefore matches its bare form too, which costs nothing and
/// catches the case that would otherwise be silence.
fn learning_heading_pattern() -> String {
    heading_pattern_of(LEARNING_HEADINGS)
}

/// The same, over a table a test can choose.
///
/// Eight of the nine regexes in this file are constants and their `expect` can
/// only fire if somebody mistypes one, which the build catches. This one is
/// built at run time from a table, and it is behind a `LazyLock` a hook
/// touches — so an unescapable heading would not be a bad match, it would be a
/// panic in a process whose whole promise is that it answers.
///
/// Taking the table as an argument is what lets the guard below feed it
/// brackets, backslashes and the rest, rather than only the thirteen headings
/// that happen to be there today. A fourteenth language is exactly when this
/// would otherwise be found.
fn heading_pattern_of(table: &[(&str, &[&str])]) -> String {
    let mut spellings: Vec<String> = table
        .iter()
        .flat_map(|(_, headings)| headings.iter())
        .map(|heading| {
            heading
                .chars()
                .map(|letter| match letter {
                    ' ' => r"\s+".to_owned(),
                    'a' | 'á' | 'à' | 'â' | 'ä' | 'å' => "[aáàâäå]".to_owned(),
                    'e' | 'é' | 'è' | 'ê' | 'ë' => "[eéèêë]".to_owned(),
                    'i' | 'í' | 'ì' | 'î' | 'ï' => "[iíìîï]".to_owned(),
                    'o' | 'ó' | 'ò' | 'ô' | 'ö' => "[oóòôö]".to_owned(),
                    'u' | 'ú' | 'ù' | 'û' | 'ü' => "[uúùûü]".to_owned(),
                    'c' | 'ç' => "[cç]".to_owned(),
                    'n' | 'ñ' => "[nñ]".to_owned(),
                    'z' | 'ż' | 'ź' => "[zżź]".to_owned(),
                    's' | 'ś' => "[sś]".to_owned(),
                    'l' | 'ł' => "[lł]".to_owned(),
                    other => regex::escape(&other.to_string()),
                })
                .collect::<String>()
        })
        .collect();
    // Longest first, so `Key Learnings` wins over `Learnings` and the header
    // line is consumed whole rather than half.
    spellings.sort_by_key(|spelling| std::cmp::Reverse(spelling.len()));
    spellings.join("|")
}

/// A fenced code block, blanked out so nothing inside it is read as prose.
///
/// The extractor below asks two questions of the text — where does this
/// section end, and what are its items — and a fenced block answers both
/// wrongly. A section ends at the next line opening with one to three hashes
/// and a space, which is exactly how a shell comment is written, so a
/// subagent that followed the instruction and
/// put a snippet between two of its learnings lost every learning after the
/// snippet: three numbered items came back as one, and the hook reported
/// "1 captured" as though it had worked. And a numbered line *inside* a block
/// is read as an item, so `1. primero hay que exportar la variable` was filed
/// as something the subagent learned rather than as the command it is.
///
/// Blanked rather than removed so the text keeps its shape — every offset and
/// every line where it was — which is not something anything downstream
/// depends on today, since the masked text is the only one the extractor ever
/// looks at. It is written this way so that a caller who later wants to point
/// back at the original can. An unterminated fence blanks the rest, which is
/// what the fence says: from here on, this is code.
fn mask_code_blocks(text: &str) -> String {
    let mut masked = String::with_capacity(text.len());
    let mut inside = false;
    for line in text.split_inclusive('\n') {
        let fence = line.trim_start().starts_with("```");
        if fence || inside {
            for byte in line.bytes() {
                masked.push(if byte == b'\n' { '\n' } else { ' ' });
            }
        } else {
            masked.push_str(line);
        }
        if fence {
            inside = !inside;
        }
    }
    masked
}

pub fn extract_learnings(text: &str) -> Vec<String> {
    let text = &mask_code_blocks(text);
    let matches = LEARNING_HEADERS.find_iter(text).collect::<Vec<_>>();
    for header in matches.into_iter().rev() {
        let mut section = &text[header.end()..];
        if let Some(next) = NEXT_HEADER.find(section) {
            section = &section[..next.start()];
        }

        let numbered = learning_items(&NUMBERED_LEARNING, section);
        if !numbered.is_empty() {
            return numbered;
        }
        let bullets = learning_items(&BULLET_LEARNING, section);
        if !bullets.is_empty() {
            return bullets;
        }
    }
    Vec::new()
}

fn infer_topic_family(kind_name: &str, title: &str, content: &str) -> String {
    // The type is folded the way the save folds it. Passed through raw, a word
    // the vocabulary does not name became a family of its own — `banana` gave
    // `banana/hello-world` — which no typed search can ask for, while the
    // memory it describes is stored as `discovery`. `manual` is not one of
    // those words: it is what a caller who named no type leaves behind, so its
    // family comes from the text below.
    let named = kind_name.trim().to_lowercase();
    if !named.is_empty() && named != "manual" {
        let folded = kind(&named);
        return match folded.as_str() {
            "bugfix" => "bug".to_owned(),
            "session_summary" => "session".to_owned(),
            // A stored kind is already the family it belongs to.
            _ => folded,
        };
    }

    let text = format!("{title} {content}").to_lowercase();
    for (family, words) in [
        (
            "bug",
            &[
                "bug",
                "fix",
                "panic",
                "error",
                "crash",
                "regression",
                "incident",
                "hotfix",
            ][..],
        ),
        (
            "architecture",
            &[
                "architecture",
                "design",
                "adr",
                "boundary",
                "hexagonal",
                "refactor",
            ][..],
        ),
        (
            "decision",
            &["decision", "tradeoff", "chose", "choose", "decide"],
        ),
        ("pattern", &["pattern", "convention", "naming", "guideline"]),
        (
            "config",
            &[
                "config",
                "setup",
                "environment",
                "env",
                "docker",
                "pipeline",
            ],
        ),
        (
            "discovery",
            &[
                "discovery",
                "investigate",
                "investigation",
                "found",
                "root cause",
            ],
        ),
        ("learning", &["learned", "learning"]),
    ] {
        if words.iter().any(|word| text.contains(word)) {
            return family.to_owned();
        }
    }
    "topic".to_owned()
}

/// Folds the accented letters of the languages this store is written in onto
/// their plain ones.
///
/// An accent used to lose its letter to the key alphabet: `[a-z0-9]` turned
/// everything else into a separator, so `Una decisión sobre SQLite` came back as
/// `decision/una-decisi-n-sobre-sqlite` from the tool that suggests keys, which
/// is the tool the skill points agents at. That was not only ugly: `topic_key`
/// is weighted 3.0 in the ranking, so the key indexed `decisi` and `n` instead
/// of `decision` and stopped helping the search it is weighted for.
///
/// The alphabet keeps any letter now, so this is no longer what saves an
/// accent. It is what keeps one topic from becoming two: `ñ` becomes `n`
/// because a key is an identifier rather than a word — `ano` and `año` are one
/// topic here, and the body keeps the difference. Only the letters in this
/// table are folded; a letter outside it keeps itself.
fn fold_accents(value: &str) -> String {
    value
        .chars()
        .map(|letter| match letter {
            'á' | 'à' | 'ä' | 'â' | 'ã' | 'å' => 'a',
            'é' | 'è' | 'ë' | 'ê' => 'e',
            'í' | 'ì' | 'ï' | 'î' => 'i',
            'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
            'ú' | 'ù' | 'ü' | 'û' => 'u',
            'ñ' => 'n',
            'ç' => 'c',
            'ý' | 'ÿ' => 'y',
            other => other,
        })
        .collect()
}

fn normalize_topic_segment(value: &str) -> String {
    let value = fold_accents(&value.trim().to_lowercase());
    let mut value = TOPIC_ALLOWED.replace_all(&value, " ").to_string();
    value = value.split_whitespace().collect::<Vec<_>>().join("-");
    truncate_bytes(&mut value, 100);
    // A dot is allowed so `v5.48` survives, which means a title of nothing but
    // punctuation now leaves dots behind where it used to leave nothing. A
    // segment with no letter and no digit in it names nothing, in any script,
    // so it is treated as the empty one it used to be and the caller's fallback
    // runs.
    if !value.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    value
}

fn learning_items(pattern: &Regex, section: &str) -> Vec<String> {
    pattern
        .captures_iter(section)
        .filter_map(|capture| capture.get(1))
        .map(|item| clean_markdown(item.as_str()))
        .filter(|item| item.len() >= 20 && item.split_whitespace().count() >= 4)
        .collect()
}

fn clean_markdown(text: &str) -> String {
    let text = MARKDOWN_BOLD.replace_all(text, "$1");
    let text = MARKDOWN_CODE.replace_all(&text, "$1");
    let text = MARKDOWN_ITALIC.replace_all(&text, "$1");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first line of a body worth putting in a title, if there is one.
///
/// Written for session summaries, which had none. `mem_session_summary` titled
/// every one of them `Session summary: <project>`, so a real store held 507
/// memories with the same name — and a title is the field the ranking weights
/// highest, at 5.0 against 1.0 for the body. Asked for its own title, such a
/// memory competes with five hundred identical ones and loses: **9.6% of them
/// could be found that way, against 99.9% of the memories with a title of
/// their own.**
///
/// The body already carries the answer. Summaries open with a heading and then
/// a line saying what the session was for, and that line is the title nobody
/// wrote. Taking it lifted the same measurement to **97.8%**.
///
/// Headings are skipped rather than used: `## Goal` names the section, not the
/// session. So are lines too short to be a headline, which are usually a
/// leftover bullet or a bare date.
///
/// And so is anything inside a fenced block, which is the same reason
/// [`extract_learnings`] masks them: a summary opening with a snippet was
/// titled `cargo test --all --release`, and one whose first heading is
/// followed by a block was titled `let indice = reconstruir(&tx)?;`. Both pass
/// every test this applies — long enough, four words, not a heading — and a
/// title is weighted 5.0 in the ranking, so it is the field that decides
/// whether the summary is ever found again. That is the failure this function
/// was written for wearing different clothes.
///
/// Not one summary in the 900 of a real store is titled differently by it:
/// they all open with prose. It is here because the shape is one line away and
/// the mask already existed, not because anything was found broken.
pub fn headline(body: &str, max_chars: usize) -> Option<String> {
    let body = &mask_code_blocks(body);
    let line = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !line.starts_with('#') && !line.starts_with("---"))
        // A list marker is the character *and a space*. Stripping the
        // characters alone ate the opening `**` of a bold line and left the
        // closing one stranded, so `**Rebuild** the index` was titled
        // `Rebuild** the index`.
        .map(|line| {
            line.strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .or_else(|| line.strip_prefix("+ "))
                .unwrap_or(line)
        })
        .map(clean_markdown)
        .find(|line| {
            line.chars().count() >= MIN_HEADLINE_CHARS
                && line.split_whitespace().count() >= MIN_HEADLINE_WORDS
        })?;

    if line.chars().count() <= max_chars {
        return Some(line);
    }
    // On a word boundary, because a title cut mid-word reads as damage rather
    // than as a summary of something longer.
    let cut: String = line.chars().take(max_chars).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    Some(format!(
        "{}…",
        cut.trim_end_matches([' ', ',', '.', ';', ':'])
    ))
}

/// Shorter than this is a fragment, not a headline.
const MIN_HEADLINE_CHARS: usize = 12;

/// And fewer words than this is a label, not a sentence.
///
/// Length alone lets a date line through: `Session 2026-08-02` is seventeen
/// characters, says nothing, and the sentence worth titling is the line under
/// it. That shape is reachable — the markdown skeleton with `## Goal` lives in
/// the plugin skill, which only Claude Code and Codex are given, while the
/// other eleven clients get an instruction block naming the sections in prose
/// and showing no headings to skip.
///
/// Free on what exists: all 898 summaries in a real store already produce a
/// headline of four words or more, so this changes none of them and only closes
/// a case that has not arrived yet. Four is the threshold
/// [`extract_learnings`] already uses to decide a bullet is a sentence.
const MIN_HEADLINE_WORDS: usize = 4;

/// What a cut preview ends with, and the fifteen bytes it takes from the
/// budget rather than adding beside it.
///
/// Shared with search's late-paragraph excerpt, which ends with the same
/// marker after its own leading omission marker, so one string says a preview
/// is not the whole memory on every listing.
pub(crate) const TRUNCATED_MARKER: &str = "... [truncated]";

pub fn truncate_content(mut value: String, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value;
    }
    // The marker comes out of the budget rather than being added to it.
    //
    // It used to be appended after the cut, so `max_bytes` was the size of
    // everything *except* the fifteen bytes that say it was cut. A caller
    // asking for four hundred got four hundred and fifteen, and the number is
    // published: the tool descriptions promise "a 400-byte preview", so that
    // agents know to fetch the whole memory rather than answer from what they
    // can see. A budget that is not the number quoted to the reader is a budget
    // nobody can plan against.
    if max_bytes <= TRUNCATED_MARKER.len() {
        // No room to say anything about the cut; the text itself is all there
        // is space for.
        truncate_bytes(&mut value, max_bytes);
        return value;
    }
    truncate_bytes(&mut value, max_bytes - TRUNCATED_MARKER.len());
    value.push_str(TRUNCATED_MARKER);
    value
}

/// How long the text was that the bound cut, or `None` when it cut nothing.
///
/// The length is taken after redaction, because that is the value the bound
/// sees: a body whose bulk was a `<private>` span is not cut, and reporting it
/// as cut would send the caller splitting a memory that was stored whole.
pub fn cut_length(raw: &str, max_bytes: usize) -> Option<usize> {
    let stripped = strip_private(raw);
    (stripped.len() > max_bytes).then_some(stripped.len())
}

/// How much of a title the index and the caveats show.
///
/// The index is what an agent chooses from: a line per memory, saying what it
/// is about so that one of them can be fetched whole. Cut too early it says
/// what the memory is *near*, and these titles are written as sentences with
/// the point at the end — so the cut took the point off.
///
/// Measured over 3,706 memories of a real store: median title 61 characters,
/// p90 101, p99 137, longest 195. The cut was at 90, which is below the p90 —
/// 31% of all titles and 62% of the ones actually in one index arrived
/// truncated, at "the uninstaller deleted the whole install directory, with
/// other people's programs i...".
///
/// So this is a bound on a runaway rather than an editorial cut: past the p99,
/// where it costs about 1.7% of the context and stops cutting sentences in
/// half.
/// The same number for the title a passive capture stores.
///
/// That path cut at 60, which is below the *median* of a real store's titles,
/// and it was cutting what it had just been handed: a subagent's learning is
/// one sentence and the title is a copy of it, so two in five arrived with the
/// point taken off — 40% over 3,049 model-written one-liners, against 2% at
/// this number. Cut there and then shown under this bound, which would have
/// fitted them whole.
pub(crate) const TITLE_CHARS: usize = 140;

/// The bound on the title a memory is stored with, in bytes.
///
/// A title is a name for a memory, and every listing that returns the row
/// carries it: one saved at 60,000 characters made `mem_save` answer with
/// 50,319 bytes, and the search that found it with 50,181. The body has had
/// its own bound, `max_observation_length`, for longer, and the title borrowed
/// it, so the body's cap was also the title's and no title was cut below fifty
/// thousand bytes.
///
/// 1024 holds the longest title on a real store whole: 195 characters, measured
/// over 4,013, is 780 bytes in a four-byte script, so any title anybody wrote
/// fits, with room for a longer one. Past it the text is no longer a name: it
/// is the memory's first paragraph, in the column weighted highest by search.
pub const TITLE_MAX_BYTES: usize = 1024;

/// The bound on a session id, in bytes.
///
/// An id names a row and a state file — the hint nudge opens
/// `<session-id>.nudge` — so it cannot be cut, and one of 10,000 characters
/// made every later hook in that session print `File name too long (os error
/// 63)`. A UUID is 36 bytes and an OpenCode id 30; 128 is generous for any
/// host's spelling and short enough for any filesystem's component limit.
pub const SESSION_ID_MAX_BYTES: usize = 128;

/// The bound on a project name, in bytes.
///
/// A project name is a single directory's name with the noise folded out of
/// it, and it is printed into every opening block. 128 is a filesystem's own
/// component limit, which is the widest a real one gets.
pub const PROJECT_MAX_BYTES: usize = 128;

/// The bound on a topic key, in bytes.
///
/// The key is matched exactly and shown beside the memory; 120 was the number
/// in the normaliser before it was named, and nothing published moves.
pub const TOPIC_KEY_MAX_BYTES: usize = 120;

/// The first control character a value holds, if any.
///
/// Ids and project names are refused rather than folded: a tab or a NUL in a
/// session id is a different id on a filesystem than in the store, and a
/// project name carrying a newline starts a second bullet in the opening block
/// — the reason [`project`] folds whitespace at all. A value that needed
/// folding to be safe is not the value the caller named.
pub fn control_character(value: &str) -> Option<char> {
    value.chars().find(|character| character.is_control())
}

/// Why `value` cannot name a session, or `None` when it can.
pub fn session_id_refusal(value: &str) -> Option<String> {
    if value.trim().is_empty() {
        return Some("a session id cannot be blank".to_owned());
    }
    if value.len() > SESSION_ID_MAX_BYTES {
        return Some(format!(
            "a session id is at most {SESSION_ID_MAX_BYTES} bytes, and this one is {}",
            value.len()
        ));
    }
    control_character(value).map(|character| {
        format!(
            "a session id cannot hold the control character U+{:04X}",
            character as u32
        )
    })
}

/// Why `value` cannot name a project, or `None` when it can.
///
/// The bound is measured on the folded name, which is the one stored: [`project`]
/// folds whitespace and keeps the last path segment, and a name still carrying
/// a control character afterwards was not made safe by the folding.
pub fn project_refusal(value: &str) -> Option<String> {
    let project = project(value);
    if project.is_empty() {
        return Some("a project name has to hold a letter or a digit".to_owned());
    }
    if project.len() > PROJECT_MAX_BYTES {
        return Some(format!(
            "a project name is at most {PROJECT_MAX_BYTES} bytes, and this one is {}",
            project.len()
        ));
    }
    control_character(&project).map(|character| {
        format!(
            "a project name cannot hold the control character U+{:04X}",
            character as u32
        )
    })
}

/// Shortens a one-line value to `max_chars`, cutting between words.
///
/// Two copies of this existed, one in the store and one in the recall block,
/// and both cut wherever the count ran out: `El pool de conexiones no se
/// devolvia nunca al cerrar el clie...`. Over the 2,068 one-line sentences in a
/// real store that are longer than sixty characters, 73.7% land inside a word.
///
/// It matters most where the result is *stored* rather than rendered. A preview
/// cut badly is a display choice somebody can change tomorrow; the title
/// `passive_capture` builds is a row, it is what search weights five times the
/// body, and it is what every listing shows for as long as the memory lives.
///
/// The marker comes out of the budget, for the reason
/// [`truncate_content`] gives at length: a caller asking for sixty characters
/// was getting sixty-three, and a budget that is not the number quoted to the
/// reader is one nobody can plan against.
///
/// A single word longer than the whole budget is cut where the budget ends,
/// because there is no boundary to find and returning nothing would be worse.
pub fn truncate_words(value: &str, max_chars: usize) -> String {
    let folded = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.chars().count() <= max_chars {
        return folded;
    }
    const MARKER: &str = "...";
    if max_chars <= MARKER.len() {
        return folded.chars().take(max_chars).collect();
    }
    let budget = max_chars - MARKER.len();
    let head: String = folded.chars().take(budget).collect();
    let cut = match head.rsplit_once(char::is_whitespace) {
        Some((kept, _)) if !kept.trim().is_empty() => kept,
        _ => head.as_str(),
    };
    format!(
        "{}{MARKER}",
        cut.trim_end_matches([' ', ',', ';', ':', '-'])
    )
}

/// Replaces NUL bytes in text destined for SQLite with a space.
///
/// SQLite's C interface terminates strings at the first NUL, so an interior one
/// cuts a quoted full-text phrase in half and the FTS5 parser rejects the whole
/// query as an unterminated string. Agents can send one inside perfectly legal
/// JSON (`"\u0000"`), so this is reachable input, not a theoretical case. A NUL
/// never carries meaning in a title, a body, or a search term.
///
/// A space rather than nothing, because removing it joined the words on either
/// side: `before\0after` was stored as `beforeafter`, one token no search for
/// `after` could reach. The NUL marks a boundary SQLite cannot carry, and a
/// space is a boundary SQLite can.
pub fn strip_nul(value: &str) -> Cow<'_, str> {
    if value.contains('\0') {
        Cow::Owned(value.replace('\0', " "))
    } else {
        Cow::Borrowed(value)
    }
}

/// The query's words, each already quoted as a full-text phrase.
///
/// Shared with the widened retry, which builds one query per word it leaves
/// out and needs them separable rather than pre-joined.
pub fn fts_terms(query: &str) -> Vec<String> {
    // Each word once, in the order it was first written.
    //
    // `"word" AND "word"` is `"word"`, and `OR` the same, so this changes no
    // answer — but FTS5 does the work twice all the same. Measured on a real
    // store: one word repeated three hundred times took 72.5 ms against 0.9 ms
    // for the word alone, and the repetition is not a contrivance. An agent
    // that pastes a paragraph into a search is the ordinary case, and those run
    // about a quarter repeats: five real paragraphs of two hundred words came
    // out 12% to 21% cheaper for nothing given up.
    //
    // Case-folded, because the tokenizer folds case and `"Suelo"` and `"suelo"`
    // are one term to it. The first spelling is the one kept, so the widened
    // retry — which drops terms by position — still drops what a reader would
    // expect.
    //
    // `fts_prefix_query` deliberately does not do this: there the last word is
    // the one somebody is still typing, and folding it into an earlier
    // occurrence would open the wrong term to prefix matching.
    //
    // A word with no letter and no digit in it is not a word to FTS5, whose
    // tokenizer is what decides that, and quoting one made it look like one
    // here: `*` reached the correction stage as an unknown term and was read
    // as whatever one-character word the vocabulary happened to hold, so a
    // query of pure punctuation answered with an unrelated memory and a hint
    // saying `*` had been searched as `0`. Nothing tokenizes, so nothing is
    // asked, and the answer is the empty one it always should have been.
    let mut seen = std::collections::HashSet::new();
    strip_nul(query)
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(quote_fts_term)
        .filter(|term| seen.insert(term.to_lowercase()))
        .collect()
}

/// The query's words that carry a subject, each already quoted.
///
/// The stops in [`crate::stemming::is_stop_word`] are left out of the `any`
/// disjunction and the relaxed stages, because a memory that shares only `de`
/// or `the` with a question is not a partial match to it. The strict
/// conjunction still asks every word as written: dropping the function words
/// there widened a paraphrase's row set enough for bm25 to reorder it, and the
/// ratchet measured the cost. The rule for what a stop word is lives beside
/// [`crate::stemming::is_stop_word`]; this is the one place a search applies
/// it, so the stages that use it cannot disagree about which words a question
/// is.
///
/// Measured on the ratchet store, which holds the four memories the issue names
/// and notes that share only `de`: `fuga de memoria` and `límite de subida` come
/// back first in both modes, `how many requests per minute` and `which email
/// provider` come back first (the default through the prefix and nearest
/// stages, marked partial), and `receta de paella valenciana`, `de la` and `the`
/// return nothing. The questions the corpus cannot answer that get any reply at
/// all fell from 23 of 27 to 9 of 27, and no answerable kind's MRR or hit@1
/// fell.
pub fn content_terms(query: &str) -> Vec<String> {
    fts_terms(query)
        .into_iter()
        .filter(|term| !crate::stemming::is_stop_word(&unquote_fts_term(term)))
        .collect()
}

/// The same words, joined into one query.
///
/// Built from [`fts_terms`] rather than beside it. The two carried the same
/// eight lines of quoting and escaping written out twice, which is how the
/// widened retry and the search it retries would come to disagree about what a
/// term is — and disagreeing quietly, since both would still be valid FTS5 and
/// both would still return rows.
pub fn fts_query(query: &str, any: bool) -> String {
    fts_join(&fts_terms(query), any)
}

/// Terms that are already quoted, joined into the one query a search runs.
///
/// Split out of [`fts_query`] so the stemmed indexes can be asked the same
/// question in their own words: the Snowball index is queried with the terms
/// stemmed, and the conjunction, the disjunction and the cap on the latter have
/// to be the ones the other two indexes were asked with.
pub fn fts_join(terms: &[String], any: bool) -> String {
    // Only the disjunction. A conjunction of two hundred terms matches almost
    // nothing and costs almost nothing to find out, and cutting it would
    // quietly answer a different question from the one somebody quoted.
    if any {
        terms
            .iter()
            .take(MAX_ANY_TERMS)
            .cloned()
            .collect::<Vec<_>>()
            .join(" OR ")
    } else {
        fts_query_of(terms)
    }
}

/// A word as one quoted full-text term, in the shape [`fts_terms`] writes.
///
/// The inverse of [`unquote_fts_term`], and here rather than in the search so
/// that the quoting a corrected term gets is the quoting every other term gets:
/// written twice, the two would drift and a term with a quote in it would stop
/// round-tripping.
pub fn quote_fts_term(word: &str) -> String {
    format!("\"{}\"", word.trim_matches('"').replace('"', "\"\""))
}

/// The word a quoted full-text term was written from.
///
/// [`fts_terms`] wraps every word in quotes and doubles any quote inside it.
/// A correction works on the word, compares it against a vocabulary of words,
/// and rebuilds the query, so it has to be able to see the word again.
pub fn unquote_fts_term(term: &str) -> String {
    term.trim_matches('"').replace("\"\"", "\"")
}

/// Terms that are already quoted, joined into one conjunction.
///
/// [`fts_query`] builds its string from [`fts_terms`]; a corrected query is a
/// term list whose words have changed, so it is joined by the same rule without
/// being split and re-quoted. See [`quote_fts_term`] for why the quoting is not
/// repeated here.
pub fn fts_query_of(terms: &[String]) -> String {
    terms.join(" ")
}

/// The same, with the word somebody is still typing left open at the end.
///
/// For a search that runs as it is typed: `postgr` has to find `postgres`, or
/// every partial word reads as no results and the screen says the store is
/// empty right up until the last letter lands.
///
/// Only the last term is opened. The ones before it are finished words — a
/// space is somebody saying so — and matching them by prefix would quietly
/// widen a search that had already been narrowed.
pub fn fts_prefix_query(query: &str) -> String {
    let mut terms = strip_nul(query)
        .split_whitespace()
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(quote_fts_term)
        // A token that was only quotes escapes to nothing, and quoting that
        // yields `""`, which would open to `"*` rather than a prefix.
        .filter(|term| term.len() > 2)
        .collect::<Vec<_>>();
    if let Some(last) = terms.last_mut() {
        last.push('*');
    }
    terms.join(" ")
}

/// Every word left open at the end, for a fragment anywhere in the question.
///
/// [`fts_prefix_query`] opens only the last word because it runs while somebody
/// is still typing, and a space there is them saying a word is finished. This
/// one is the staged search's retry after the strict conjunction found nothing,
/// where the fragment can be any word: `storyb` for `storybook`, and
/// `append-onl` for `append-only`. The terms are [`content_terms`]'s, so the
/// quoting, the escaping, the one-word-once rule and the stop words are shared
/// with the query this retries rather than written a second time beside it.
pub fn fts_prefix_terms(query: &str) -> String {
    content_terms(query)
        .into_iter()
        .map(|term| format!("{term}*"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// What two prompts have to share to count as the same question asked twice.
///
/// A listing of recent prompts deduplicates so that one question does not spend
/// two of the ten places a session opens with. That was done by comparing the
/// text exactly, and the very first shape its own note names — a slash command
/// — defeats exact comparison: `/loop find bugs` and `find bugs` are one
/// request, typed once to start a loop and again by the loop.
///
/// On a real store that is two of eighty-eight places across every project,
/// and both of them are in the two projects where somebody actually runs a
/// loop: one place in ten there, and because the repeated ones are the long
/// ones, 444 bytes of that section's 1,278.
///
/// So: a leading `/word` or `$word` is dropped, runs of whitespace become one
/// space, and case stops mattering. Nothing else — this decides whether two
/// prompts are *listed* as one, and the prompts themselves are stored and
/// listed elsewhere exactly as they were typed.
pub fn prompt_core(prompt: &str) -> String {
    let trimmed = prompt.trim_start();
    let without_command = trimmed
        .strip_prefix(['/', '$'])
        .and_then(|rest| {
            let name_len =
                rest.find(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_' || c == ':'))?;
            // A bare `/word` with nothing after it is the whole question, not a
            // command in front of one, and stripping it would leave nothing.
            let (name, rest) = rest.split_at(name_len);
            (!name.is_empty() && rest.starts_with(char::is_whitespace)).then_some(rest)
        })
        .unwrap_or(trimmed);
    without_command
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// What the agent harness wraps around a message it wrote itself, and which
/// Claude Code then delivers through the same `UserPromptSubmit` event a typed
/// prompt arrives on.
///
/// The one list: the hook and the listing of recent prompts both read it
/// through [`is_harness_message`], and the tests iterate it. On a
/// real store 7,104 of 15,158 stored prompts began with `<task-notification>`,
/// about 39 MB of the 42 MB of prompt text. `<pasted_content` is deliberately
/// absent: a person pasted that.
pub const HARNESS_MESSAGE_PREFIXES: [&str; 3] = [
    "<task-notification>",
    "<cross-session-message",
    "<agent-message",
];

/// Whether a prompt is a message the harness wrote rather than one a person
/// typed.
///
/// Kept apart from [`prompt_core`], which decides whether two prompts are
/// listed as one; this decides whether a prompt is a prompt at all.
pub fn is_harness_message(prompt: &str) -> bool {
    let trimmed = prompt.trim_start();
    HARNESS_MESSAGE_PREFIXES
        .iter()
        .any(|prefix| trimmed.starts_with(prefix))
}

/// The words of a prompt worth searching on, in the order they were written.
///
/// A prompt is a sentence, not a search, so the caller joins these with OR —
/// joined with AND, a twenty-word question demands all twenty words and finds
/// something for one prompt in seven.
///
/// The caller then keeps only the rarest of them. Which words those are depends
/// on what the store holds, so it cannot be decided here.
pub fn prompt_terms(prompt: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    strip_nul(prompt)
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|term| term.chars().count() >= 3)
        .map(|term| term.to_lowercase())
        .filter(|term| seen.insert(term.clone()))
        .take(MAX_ANY_TERMS)
        .collect()
}

/// Those words as an FTS query matching on any of them.
/// The same query, narrowed to one project inside the index.
///
/// The project is a column of the full-text index and it was only ever asked
/// about afterwards, in SQL, with the rows already read and scored: every term
/// of a prompt was matched against every memory of every project, and the
/// wrong ones were dropped on the way out. Saying it in the `MATCH` lets FTS5
/// intersect the doclists first. On a real store — 3,769 memories across
/// seventeen projects — the prompt hint's query went from 3.9ms to 1.2ms, with
/// **the same rows in the same order for all 588 prompts** it was checked
/// against.
///
/// The order cannot move: `project` is weighted 0.0 in every bm25 call here, so
/// matching it contributes nothing to the score.
///
/// The SQL condition stays. This is a phrase over a tokenised column, so a
/// project named `leteo` also matches one named `leteo cloud`; it narrows what
/// is scored and does not decide what is returned.
///
/// `None` when the name holds nothing the tokenizer would index — an empty
/// phrase is a syntax error, and a query that fails is a hint that never
/// speaks. Such a name matches nothing in the index anyway, so there is
/// nothing to narrow.
pub fn fts_within_project(query: &str, project: &str) -> Option<String> {
    if !project.chars().any(char::is_alphanumeric) {
        return None;
    }
    // A quote inside a quoted string is written twice, the same way
    // `fts_any_of` writes the terms.
    let project = project.replace('"', "\"\"");
    Some(format!("(project : \"{project}\") AND ({query})"))
}

pub fn fts_any_of(terms: &[String]) -> String {
    terms
        .iter()
        .take(MAX_ANY_TERMS)
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ")
}

/// Two words that look like noise in a prompt and are not.
///
/// Both were tried against 277 real prompts with a leak-free label — the
/// memories saved earlier in the same session — and both are worse than
/// leaving the prompt alone. They are written down because each is the obvious
/// next idea after looking at one bad hint, and looking at one bad hint is how
/// somebody arrives here.
///
/// **Stop words.** Dropping the commonest function words of both languages:
/// 11.6% right against 11.9%. bm25 already discounts a word that is in an
/// eighth of the store, and taking it out only shortens the query.
///
/// **The project's own name.** A prompt about `leteo` inside a search already
/// narrowed to `leteo` seems to be matching a word every candidate shares —
/// the same argument that took the `project` column out of the conflict
/// scoring. It measures 14.7% against 31.5% on the held-out half, which is not
/// close. A memory whose body says the project's name is usually one about
/// that project's work rather than a passing mention, so the word carries
/// substance rather than noise, and removing it takes a term out of a query
/// whose floor is computed from what the query returns.
///
/// How many words of a prompt are searched for at all.
///
/// The cut is positional — the first so many, in the order they were typed —
/// and at a dozen it landed in the middle of an ordinary question. "céntrate
/// sobre todo en el core de leteo, ya sabes, mcp, hooks, queries, en fin, el
/// core. Busca fallos y formas de mejorar la precisión. También busca
/// optimizaciones" spends its first twelve on the throat-clearing and loses
/// *precisión*, *optimizaciones* and *eficiencia* — the words that say what it
/// is about.
///
/// It read as harmless because the note here described a pipeline that no
/// longer exists: the store used to keep the rarest few of these, so which
/// dozen arrived hardly mattered. Choosing the rarest was measured and dropped
/// — it ranked better and delivered less — and the truncation stayed behind as
/// a plain chop.
///
/// Measured over 223 distinct real prompts, paired with the memory saved after
/// each one by the same thirty-minute rule the write path attributes with:
///
/// ```text
///   first 12  speaks 54.3%  reaches 18.4%  when it speaks 33.9%
///   first 32  speaks 53.4%  reaches 22.4%  when it speaks 42.0%
///   all       speaks 52.9%  reaches 22.4%  when it speaks 42.4%
/// ```
///
/// *Reaches*, not *is right*, and the distinction matters. The memory each
/// prompt is paired with is the one written just after it, so at the moment the
/// hint would have spoken that memory did not exist: the harness searches
/// today's whole store, and what it measures is whether the words of the
/// question find the note the question turned into. As a comparison between
/// two ways of choosing words it is sound — both see the same store, and this
/// one gained nine questions and lost none — and as a statement of how often a
/// live hint is useful it is optimistic. There is no leak-free label available
/// on this store: topic keys would give one, and only five of them name more
/// than one memory.
///
/// Nine questions gained the right memory and none lost it. Speaking slightly
/// less often is part of the gain: a hint nobody can use costs the reader more
/// than silence.
///
/// Bounded rather than removed, because the words are searched with `OR` and
/// somebody pasting a file into a prompt would otherwise ask for one term per
/// word: 1,800 words cost 19 ms against 0.76 ms at this bound, on a path that
/// runs before the message a person just typed is sent. Thirty-two buys the
/// whole gain — the rows above are the same at 32 and unbounded.
///
/// Stop words are *not* dropped, and that was measured rather than assumed.
/// They are frequent enough to look worth removing — `the` is in 12% of the
/// titles of a real store and `and` in 10% — and bm25 already scores them at
/// almost nothing, so what dropping them buys is time rather than ranking.
/// Over that store's 587 distinct prompts it is real time: 4.08 ms a hint
/// against 3.13. But it also changed which three memories were named for
/// **28.6%** of them, and raised how often the hint speaks at all from 237
/// prompts to 281 — the floor is the median of what the query matched, so
/// asking for fewer words moves the floor as well as the candidates.
///
/// A fifth of a hint's audience getting different memories is not a change to
/// make for 0.9 ms on the strength of a harness that scores a hint against a
/// memory written after it. If a leak-free label ever exists, this is the
/// experiment to redo.
///
/// It bounds every disjunction and not only the hint's, which is why it is no
/// longer named after the prompt. `search`'s last stage documents itself as
/// "the hint's own rule" and then built its terms with the unbounded
/// [`fts_terms`], so a question the strict stages could not answer became one
/// `OR` per word — and `mode: any` did the same from the tool and the command
/// line. Over 200 real prompts of one project on a 4,016-memory store, driven
/// through this crate's own search:
///
/// ```text
///                          total     p90    silent    silent on another
///                                             here      project's prompts
///   unbounded             3,323ms  52.6ms   71/200            91/200
///   bounded at 64         2,353ms  23.4ms   45/200            91/200
///   bounded at 32         1,974ms  17.0ms   40/200            91/200
/// ```
///
/// Faster, and it answers more of the questions it should: with a hundred
/// words `OR`ed together everything matches something and the sample's scores
/// flatten, so nothing clears a floor that is the median of what the query
/// found. The right-hand column is the control — prompts from a project this
/// one cannot answer, where silence is the right answer — and it does not
/// move at all. The bound buys the time and the precision without making the
/// stage any louder where it should say nothing.
const MAX_ANY_TERMS: usize = 32;

/// How many learnings one subagent's turn may leave behind.
///
/// There was no bound. A subagent that ends its turn with a numbered list gets
/// every item of it written as a memory, one row and three full-text triggers
/// each, in a hook the agent kills after ten seconds. Driven against a copy of
/// a real store of 4,121 memories: ten items cost 121 ms, a hundred 261, five
/// hundred 867, and two thousand 4,226 — so somewhere past four and a half
/// thousand the hook is killed part way through, having written some unknown
/// number of them, and nothing anywhere says so. Each insert is its own
/// transaction, so there is nothing to roll back either.
///
/// Eighty, which is what `mem_context` will open with at its deepest. Past that
/// a turn is not leaving learnings behind, it is filing a list, and the next
/// session's whole opening would be one subagent's afternoon. At eighty the
/// capture costs about a fifth of a second of the ten it is allowed.
///
/// The rest are not dropped in silence — see `PassiveCaptureResult::dropped`.
pub const MAX_LEARNINGS: usize = 80;

pub fn sync_id(prefix: &str) -> String {
    let mut bytes = [0_u8; 8];
    rand::rng().fill_bytes(&mut bytes);
    format!("{prefix}-{}", hex::encode(bytes))
}

pub fn optional(value: Option<&str>) -> Option<String> {
    match value.map(str::trim) {
        Some("") | None => None,
        Some(value) => Some(value.to_owned()),
    }
}

/// The directory a memory may record as where it was written, or nothing.
///
/// The same rule a session's directory goes through: only an absolute spelling
/// is kept, because a relative one means a different place on every machine that
/// reads it. Every door that stores a memory's directory — the local write, the
/// replicated one, the import — passes through here, so a value one of them
/// would refuse is not stored by another.
pub fn directory(value: Option<&str>) -> Option<String> {
    let value = value?.trim();
    let recordable = crate::project::recordable_directory(value);
    (!recordable.is_empty()).then(|| recordable.to_owned())
}

pub(crate) fn truncate_bytes(value: &mut String, max_bytes: usize) {
    if value.len() <= max_bytes {
        return;
    }
    let mut boundary = max_bytes;
    while !value.is_char_boundary(boundary) {
        boundary -= 1;
    }
    value.truncate(boundary);
}

pub fn sqlite_datetime_modifier(minutes: i64) -> Cow<'static, str> {
    Cow::Owned(format!("-{} minutes", minutes.max(1)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_timestamp_is_cut_to_the_minute_and_anything_else_is_left_alone() {
        assert_eq!(to_the_minute("2026-08-04 18:20:31"), "2026-08-04 18:20");
        assert_eq!(to_the_minute("2026-08-04T18:20:31Z"), "2026-08-04T18:20");
        assert_eq!(to_the_minute("2026-08-04"), "2026-08-04");
        assert_eq!(to_the_minute("yesterday at noon"), "yesterday at noon");
        // Multibyte text in the digit positions is not a timestamp, and must
        // not be sliced through a character.
        assert_eq!(to_the_minute("20é6-08-04 18:20:31"), "20é6-08-04 18:20:31");
    }

    use super::*;

    #[test]
    fn normalization_matches_upstream_rules() {
        assert_eq!(project("  My--PROJECT__Name  "), "my-project_name");
        assert_eq!(scope("PERSONAL"), "personal");
        assert_eq!(scope("unknown"), "project");
        assert_eq!(
            topic_key(Some(" Architecture/Auth Model ")).as_deref(),
            Some("architecture/auth-model")
        );
    }

    /// The same memory, typed twice, hashes the same.
    ///
    /// `normalized_hash` folds whitespace and case before hashing, and that
    /// folding is the whole of duplicate detection: an agent re-saving a
    /// memory it reflowed, or capitalised differently, is the ordinary case
    /// this catches. A mutation run found the folding untested — remove it and
    /// every test still passed while `duplicate_count` stopped counting.
    #[test]
    fn the_duplicate_hash_ignores_whitespace_and_case_but_not_words() {
        let canonical = normalized_hash("The retry budget is per host");
        for same in [
            "the retry budget is per host",
            "The  retry   budget is per host",
            "The retry budget
is per host",
            "  THE RETRY BUDGET IS PER HOST  ",
        ] {
            assert_eq!(
                normalized_hash(same),
                canonical,
                "{same:?} is the same memory written differently"
            );
        }
        assert_ne!(
            normalized_hash("The retry budget is per request"),
            canonical,
            "a different claim is a different memory"
        );
    }

    #[test]
    fn private_content_is_redacted() {
        assert_eq!(
            strip_private("before <PRIVATE>secret\nvalue</private> after"),
            "before [REDACTED] after"
        );
    }

    /// A character nobody can see never reaches a stored field.
    ///
    /// The set is the zero-width space, the bidi controls, the byte-order
    /// mark, and the tag block. A bidirectional
    /// override is the one that matters most for replay: it makes a line read
    /// in one order to a person and index in another to search, and it survives
    /// every copy of the text.
    #[test]
    fn invisible_and_bidirectional_characters_never_reach_a_stored_field() {
        let hidden = "a\u{200B}b\u{202E}c\u{2066}d\u{FEFF}e\u{E0041}f";
        assert_eq!(strip_private(hidden), "abcdef");
        assert_eq!(title(hidden), "abcdef");

        let (content, _) = stored_content(hidden, 100);
        assert_eq!(content, "abcdef");
        assert_eq!(
            session_summary(Some(hidden), 100).as_deref(),
            Some("abcdef")
        );
        assert_eq!(judgment_text(Some(hidden), 100).as_deref(), Some("abcdef"));
        assert_eq!(prompt_fields(hidden, None, 100).0, "abcdef");
        // The key is built from the visible letters rather than from the
        // separators the invisible ones would otherwise become.
        assert_eq!(topic_key(Some(hidden)).as_deref(), Some("abcdef"));
        assert_eq!(
            suggest_topic_key("discovery", hidden, ""),
            "discovery/abcdef"
        );
    }

    /// A credential never reaches a stored field, tagged or not.
    #[test]
    fn a_known_credential_never_reaches_a_stored_field() {
        for (kind, value) in crate::memory::secrets::samples() {
            let raw = format!("use {value} here");
            let kept = format!("use [REDACTED: {kind}] here");
            assert_eq!(strip_private(&raw), kept);
            assert_eq!(title(&raw), kept);
            assert_eq!(stored_content(&raw, 1000).0, kept);
            assert_eq!(session_summary(Some(&raw), 1000).as_deref(), Some(&*kept));
            assert_eq!(judgment_text(Some(&raw), 1000).as_deref(), Some(&*kept));
            assert_eq!(prompt_fields(&raw, None, 1000).0, kept);
        }
    }

    #[test]
    fn a_credential_split_by_a_character_nobody_sees_is_still_one() {
        let kind = "GitHub token";
        let value = crate::memory::secrets::sample(kind);
        let split = format!("{}\u{200B}{}", &value[..12], &value[12..]);
        assert_eq!(strip_private(&split), format!("[REDACTED: {kind}]"));
        assert_eq!(
            removed([split.as_str(), value.as_str()]),
            Removed {
                invisible: 1,
                credentials: vec![kind],
            }
        );
        let tagged = format!("<private>{value}</private>");
        assert_eq!(removed([tagged.as_str()]), Removed::default());
    }

    /// Joiners and direction marks are part of the text they sit in, and a
    /// write that removed them would change Persian spelling, emoji and
    /// right-to-left punctuation for good (#751).
    #[test]
    fn joiners_and_direction_marks_are_stored_as_written() {
        for kept in [
            "می\u{200C}خواهم",
            "👨\u{200D}💻",
            "שלום\u{200E} 2026\u{200F}",
        ] {
            assert_eq!(strip_private(kept), kept);
            assert_eq!(title(kept), kept);
            assert_eq!(stored_content(kept, 100).0, kept);
            assert_eq!(prompt_fields(kept, None, 100).0, kept);
            assert_eq!(invisible_characters(kept), 0);
        }
    }

    /// The reply is told how many characters went, and only those that would
    /// have been stored.
    #[test]
    fn the_invisible_characters_a_write_would_remove_are_counted() {
        assert_eq!(invisible_characters("plain text"), 0);
        assert_eq!(invisible_characters("a\u{200B}b\u{202E}c"), 2);
        assert_eq!(invisible_characters("a\u{E0041}b"), 1);
        // A private span is redacted whole, so what was inside it is not
        // reported as a character removed from the memory.
        assert_eq!(invisible_characters("a<private>\u{200B}</private>b"), 0);
    }

    #[test]
    fn fts_terms_are_quoted() {
        assert_eq!(fts_query("fix auth bug", false), "\"fix\" \"auth\" \"bug\"");
        assert_eq!(fts_query("fix auth", true), "\"fix\" OR \"auth\"");
    }

    #[test]
    fn synonyms_and_unknown_words_fold_onto_the_documented_types() {
        assert_eq!(kind("Bug"), "bugfix");
        assert_eq!(kind(" fix "), "bugfix");
        assert_eq!(kind("design"), "architecture");
        assert_eq!(kind("learning"), "discovery");
        assert_eq!(kind("CI"), "config");
        assert_eq!(kind("user"), "preference");

        for documented in [
            "bugfix",
            "decision",
            "architecture",
            "discovery",
            "pattern",
            "config",
            "preference",
        ] {
            assert_eq!(kind(documented), documented);
        }

        assert_eq!(kind("session_summary"), "session_summary");

        // A word the vocabulary does not name folds onto `discovery` rather
        // than keeping a name no filter can ask for. A real store held 54 of
        // them across six words — `implementation`, `feature`, `optimization`
        // and three more — and they kept arriving.
        assert_eq!(kind("implementation"), "discovery");
        assert_eq!(kind("feature"), "discovery");
        assert_eq!(kind("optimization"), "discovery");

        // `manual` is the same fold, and the most likely way to reach it: it is
        // the default `mem_save` leaves when the caller named no type.
        assert_eq!(kind("manual"), "discovery");
    }

    #[test]
    fn topic_suggestion_matches_reference_families_and_fallbacks() {
        assert_eq!(
            suggest_topic_key("Architecture", "  Auth Model  ", "ignored"),
            "architecture/auth-model"
        );
        assert_eq!(
            suggest_topic_key(
                "bugfix",
                "",
                "Stop the session store panicking on a blank token"
            ),
            "bug/stop-the-session-store-panicking-on-a-blank"
        );
        assert_eq!(
            suggest_topic_key("manual", "", "Fix regression in auth login flow"),
            "bug/fix-regression-in-auth-login-flow"
        );
        assert_eq!(
            suggest_topic_key("decision", "decision", ""),
            "decision/general"
        );
        // Nothing slug-able is not one shared key: the same text still names the
        // same topic, and different text does not.
        let punctuation = suggest_topic_key("manual", "!!!", "...");
        assert!(
            punctuation.starts_with("topic/") && punctuation != "topic/general",
            "{punctuation}"
        );
        assert_eq!(punctuation, suggest_topic_key("manual", "!!!", "..."));
        assert_ne!(
            punctuation,
            suggest_topic_key("manual", "???", "..."),
            "two titles that slug to nothing are still two titles"
        );
    }

    /// A title in any script gets a key of its own.
    ///
    /// The alphabet was `[a-z0-9]`, so every character of a Chinese, Japanese,
    /// Korean, Arabic, Hebrew, Russian or Greek title became a separator and
    /// every one of those titles arrived as `decision/general`. An emoji-only
    /// title left nothing at all. Two unrelated memories then shared one key,
    /// and a save under the second revised the first: the tool meant to make
    /// upserts safe was the one losing them.
    #[test]
    fn a_title_in_any_script_gets_its_own_key() {
        let titles = [
            "数据库迁移",
            "データベースの移行",
            "데이터베이스 마이그레이션",
            "ترحيل قاعدة البيانات",
            "העברת מסד נתונים",
            "миграция базы данных",
            "μετεγκατάσταση βάσης δεδομένων",
            "🚀🔥🛠️",
        ];
        let keys = titles.map(|title| suggest_topic_key("decision", title, ""));
        let distinct: std::collections::BTreeSet<&String> = keys.iter().collect();
        assert_eq!(distinct.len(), titles.len(), "{keys:?}");
        for (title, key) in titles.iter().zip(&keys) {
            assert_ne!(key, "decision/general", "{keys:?}");
            if title.chars().any(char::is_alphanumeric) {
                let slug = title.split_whitespace().collect::<Vec<_>>().join("-");
                assert!(
                    key.ends_with(&slug),
                    "a title that has a slug keeps it: {title} → {key}"
                );
            } else {
                // Nothing slug-able, so a stable digest stands in.
                assert_eq!(key.len(), "decision/".len() + 12, "{key}");
            }
            assert_eq!(topic_key(Some(key)).as_deref(), Some(key.as_str()));
        }
        // The same title is the same key every time.
        for (title, key) in titles.iter().zip(&keys) {
            assert_eq!(&suggest_topic_key("decision", title, ""), key);
        }
    }

    /// A type the save does not know is not a family of its own.
    ///
    /// `banana` passed through raw and produced `banana/hello-world`, a family
    /// no typed search can ask for, while the memory it described was stored as
    /// `discovery`. The suggester and the store now fold the type the same way,
    /// which is also why `learning` — never a stored kind — is a discovery.
    #[test]
    fn a_type_the_save_does_not_know_is_not_a_family_of_its_own() {
        assert_eq!(
            suggest_topic_key("banana", "hello world", ""),
            "discovery/hello-world"
        );
        assert_eq!(
            suggest_topic_key("learning", "Trusting the clone", ""),
            "discovery/trusting-the-clone"
        );
        assert_eq!(
            suggest_topic_key("convention", "Naming the tables", ""),
            "pattern/naming-the-tables"
        );
    }

    /// Every language Leteo speaks has a heading a subagent can be captured by.
    ///
    /// The skill asks for `## Key Learnings:` in those words and the opening
    /// context tells the agent to write memories in the configured language, so
    /// an agent working in Portuguese ends with `## Aprendizados-chave` — the
    /// instruction followed, not ignored. English and Spanish were recognised,
    /// and Spanish is in the code because it happened.
    ///
    /// A miss is not a worse capture. The skill says what it is: without that
    /// section the subagent finishes, its context is discarded, and what it
    /// found is gone.
    /// A stored title is not cut shorter than any surface would show it.
    ///
    /// The passive capture cut at 60 — below the *median* of a real store'''s
    /// titles — and it was cutting what it had just been handed: a subagent'''s
    /// learning is one sentence and the title is a copy of it. Two in five
    /// arrived with the point taken off, then were shown under a bound that
    /// would have fitted them whole. Measured over 3,049 model-written
    /// one-liners: 40% cut at 60, 25% at 80, 13% at 100, 2% here.
    #[test]
    fn a_title_is_stored_at_the_length_it_is_shown_at() {
        assert_eq!(TITLE_CHARS, 140);
        // The sentence a subagent actually ends with, at the p90 of that store.
        let learning = "El indice de texto completo pierde las ediciones cuando un disparador desaparece, y nada lo comprueba";
        assert!(learning.chars().count() > 60 && learning.chars().count() <= TITLE_CHARS);
        assert_eq!(
            truncate_words(learning, TITLE_CHARS),
            learning,
            "a one-sentence learning has to survive whole"
        );
        assert!(
            truncate_words(learning, 60) != learning,
            "and the old bound is what it did not survive"
        );
        // Past the bound it is still cut, between words, with the marker
        // inside the budget.
        let long = "palabra ".repeat(60);
        let cut = truncate_words(&long, TITLE_CHARS);
        assert!(
            cut.chars().count() <= TITLE_CHARS,
            "{}",
            cut.chars().count()
        );
        assert!(cut.ends_with("..."), "{cut}");
    }

    /// A heading somebody adds later cannot turn a hook into a panic.
    ///
    /// Eight of the nine regexes in this file are constants: a mistyped one
    /// fails the build, which is the right place. This one is built at run time
    /// from a table, behind a `LazyLock` that the `subagent-stop` hook touches
    /// — so a heading with a bracket in it would not be a poor match, it would
    /// be a panic in a process whose whole promise is that it answers.
    ///
    /// The thirteen headings there today are all letters and spaces, so the
    /// current table proves nothing about the next one. This feeds the builder
    /// what a fourteenth language might bring.
    #[test]
    fn no_heading_can_make_the_learning_regex_fail_to_compile() {
        let hostile: &[(&str, &[&str])] = &[
            (
                "xx",
                &["Key (Learnings)", "A [bracketed] one", "back\\slash"],
            ),
            ("yy", &["a+b*c?", "one|two", "^anchored$", "dot.star.*"]),
            ("zz", &["{2,3}", "(?i)inline", "trailing\\", "エラー", ""]),
        ];
        let pattern = heading_pattern_of(hostile);
        let built = Regex::new(&format!(r"(?im)^#{{2,3}}\s+(?:{pattern})s?:?\s*$"));
        assert!(
            built.is_ok(),
            "a heading table made the hook's regex invalid: {built:?}"
        );

        // And the escaping is escaping rather than dropping: a heading with a
        // metacharacter still matches itself and nothing else.
        let regex = built.unwrap();
        assert!(regex.is_match("## Key (Learnings)"));
        assert!(regex.is_match("## a+b*c?"));
        assert!(
            !regex.is_match("## Key Learnings"),
            "the parenthesis has to be a parenthesis, not a group"
        );

        // The real table compiles too, which is what the hook actually loads.
        assert!(
            Regex::new(&format!(
                r"(?im)^#{{2,3}}\s+(?:{})s?:?\s*$",
                learning_heading_pattern()
            ))
            .is_ok()
        );
    }

    #[test]
    fn a_subagent_is_captured_in_every_language_leteo_speaks() {
        let covered: Vec<&str> = LEARNING_HEADINGS.iter().map(|(code, _)| *code).collect();
        for language in crate::settings::Interface::ALL {
            assert!(
                covered.contains(&language.code()),
                "{} has no learning heading, so a subagent working in it is lost",
                language.as_str()
            );
        }
        assert_eq!(covered.len(), crate::settings::Interface::ALL.len());

        // Each spelling, in the shape a subagent actually ends with.
        for (code, headings) in LEARNING_HEADINGS {
            for heading in *headings {
                let text = format!(
                    "algo de trabajo\n\n## {heading}:\n1. Una cosa que merece recordarse y tiene bastantes palabras\n"
                );
                assert_eq!(
                    extract_learnings(&text).len(),
                    1,
                    "{code}: {heading:?} was not read as a learnings section"
                );
            }
        }

        // Accents are the first thing a terminal loses, so both spellings work.
        for heading in [
            "Lliçons Apreses",
            "Llicons Apreses",
            "Leçons Apprises",
            "Lecons Apprises",
        ] {
            let text = format!(
                "## {heading}\n- Una cosa que merece recordarse y tiene bastantes palabras\n"
            );
            assert_eq!(extract_learnings(&text).len(), 1, "{heading:?}");
        }

        assert!(
            extract_learnings("## Notes\n1. Una cosa que merece recordarse y tiene palabras\n")
                .is_empty()
        );
    }

    #[test]
    fn extracts_last_valid_learning_section_in_both_languages() {
        let text = r#"## Key Learnings:
1. This previous learning remains available as a fallback

## Aprendizajes Clave:
- **Usar** `transacciones` evita estados parciales durante escrituras complejas
- corto

## Next Steps
- this is not a learning
"#;
        assert_eq!(
            extract_learnings(text),
            vec!["Usar transacciones evita estados parciales durante escrituras complejas"]
        );

        let fallback = "## Key Learnings:\n1. This prior section has enough words to remain valid\n\n## Key Learnings:\n1. short\n";
        assert_eq!(
            extract_learnings(fallback),
            vec!["This prior section has enough words to remain valid"]
        );
    }

    /// A snippet between two learnings loses neither of them, and is not one.
    ///
    /// The extractor asks two things of the text and a fenced block answers
    /// both wrongly. A section ends at the next line opening with hashes and a
    /// space, which is how a shell comment is written: a subagent that
    /// followed the instruction exactly and put a snippet between its second
    /// and third learning had the section cut at the comment, so three
    /// numbered items came back as one and the hook reported "1 captured" as
    /// though it had worked. That is the same loss as a capture the store
    /// refused, with nothing at all to show for it.
    ///
    /// And the other way round: a numbered line inside a block was read as an
    /// item, so `1. export the variable first` was filed as something the
    /// subagent had learned rather than as the command it is.
    #[test]
    fn a_code_block_neither_ends_a_learning_section_nor_fills_one() {
        let entre_medias = "## Key Learnings:
             1. The index was left without its triggers and nothing said so
             
```sh
# the variable has to be exported first
export A=1
```

             2. The review window could never fire at all
             3. The hook answers empty when the store is busy
";
        assert_eq!(
            extract_learnings(entre_medias).len(),
            3,
            "{:?}",
            extract_learnings(entre_medias)
        );

        // What is inside the block is not a learning, numbered or not.
        let solo_codigo = "## Key Learnings:

```sh
             1. export the variable before anything else happens
             2. rebuild the whole index afterwards to be sure
```
";
        assert_eq!(extract_learnings(solo_codigo), Vec::<String>::new());

        let sin_cerrar = "## Key Learnings:
             1. The index was left without its triggers and nothing said so
             
```sh
2. this line is inside a block nobody closed
";
        assert_eq!(extract_learnings(sin_cerrar).len(), 1);

        // Masking preserves the positions byte for byte, which is what leaves
        // the sections carrying no block at all untouched.
        let con_acentos = "## Aprendizajes clave:
             1. La revisión quedó sin disparadores y nadie dijo nada
             
```rust
let ñ = 1;
```

             2. La ventana de relectura no podía dispararse nunca
";
        assert_eq!(
            extract_learnings(con_acentos),
            vec![
                "La revisión quedó sin disparadores y nadie dijo nada",
                "La ventana de relectura no podía dispararse nunca",
            ]
        );
    }

    /// A session is not titled with a line of code.
    ///
    /// The same mask, for the same reason one level over: a summary opening
    /// with a snippet was titled `cargo test --all --release`, which passes
    /// every test a headline has to pass and says nothing about the session.
    /// The title is weighted 5.0 in the ranking, so it is the field that
    /// decides whether the summary is found again — which is the whole reason
    /// this function exists.
    #[test]
    fn a_headline_is_prose_and_not_a_line_of_code() {
        let abre_con_codigo = "```sh
cargo test --all --release
```

             Arreglada la ventana de revisión que no disparaba nunca.
";
        assert_eq!(
            headline(abre_con_codigo, 120).as_deref(),
            Some("Arreglada la ventana de revisión que no disparaba nunca.")
        );

        let encabezado_y_bloque = "## Resumen

```rust
let indice = reconstruir(&tx)?;
```

             La sesión fue sobre reconstruir los índices de texto completo.
";
        assert_eq!(
            headline(encabezado_y_bloque, 120).as_deref(),
            Some("La sesión fue sobre reconstruir los índices de texto completo.")
        );

        // And a summary that is nothing but code has no headline to give, rather
        // than giving the first command that fits.
        let solo_codigo = "## Resumen

```sh
cargo test --all --release
```
";
        assert_eq!(headline(solo_codigo, 120), None);
    }

    /// The section both skills tell agents to write is one this can read.
    ///
    /// The skill asks subagents to end with a `## Key Learnings:` block, and
    /// the SubagentStop hook keeps what this extracts from it. Those are two
    /// halves of one promise held in two files, and nothing else would notice
    /// them drifting apart: change the header this accepts, or the shape the
    /// skill asks for, and capture goes quietly back to keeping nothing —
    /// which is exactly how it spent 3,530 memories capturing none.
    #[test]
    fn the_skill_asks_subagents_for_a_section_this_can_read() {
        for skill in [
            "plugin/claude-code/skills/memory/SKILL.md",
            "plugin/codex/skills/memory/SKILL.md",
        ] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(skill);
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            let (_, after) = text
                .split_once("## SUBAGENTS")
                .unwrap_or_else(|| panic!("{skill} has to tell subagents what to write"));
            // The first fenced block under that heading is the example, taken
            // verbatim rather than retyped here — a copy would go on passing
            // after the document it is quoting changed.
            let example = after
                .split_once("```")
                .and_then(|(_, rest)| rest.split_once("```"))
                .map(|(block, _)| block)
                .unwrap_or_else(|| panic!("{skill} shows no example block"));

            let learnings = extract_learnings(example);
            assert_eq!(
                learnings.len(),
                1,
                "the example {skill} shows has to be one this extracts from: {example:?} -> {learnings:?}"
            );
        }
    }

    #[test]
    fn every_synonym_folds_onto_a_kind_the_documents_promise() {
        // The fold table turns a word an agent reached for into one the skill
        // teaches. A target outside that list would file the memory under a
        // name the `type` filter is never asked for — the exact harm the table
        // exists to prevent, done by the table itself.
        for word in [
            "bug",
            "fix",
            "hotfix",
            "incident",
            "regression",
            "design",
            "adr",
            "refactor",
            "learning",
            "research",
            "investigation",
            "root_cause",
            "root-cause",
            "passive",
            "convention",
            "guideline",
            "rule",
            "setup",
            "infra",
            "infrastructure",
            "ci",
            "configuration",
            "feedback",
            "user",
            "preferences",
            "skill",
            "workflow",
            "runbook",
            "howto",
            "how-to",
        ] {
            let folded = kind(word);
            assert!(
                crate::memory::rules::KINDS.contains(&folded.as_str()),
                "{word} folds onto {folded}, which no document mentions"
            );
            assert_ne!(
                folded, word,
                "{word} is listed as a synonym and folds nowhere"
            );
        }
    }

    #[test]
    fn a_documented_kind_is_left_exactly_as_it_arrived() {
        // Folding one of these would rename what an agent deliberately chose.
        for documented in crate::memory::rules::KINDS {
            assert_eq!(&kind(documented), documented);
        }
    }
}

#[cfg(test)]
mod headline_tests {
    use super::*;

    /// The shape a session summary actually has, from a real store.
    #[test]
    fn a_summary_is_titled_by_what_the_session_was_for() {
        let body = "## Goal\nAudit all open task-board tasks and correct stale states\n\n## Instructions\nsomething else";
        assert_eq!(
            headline(body, 72).as_deref(),
            Some("Audit all open task-board tasks and correct stale states")
        );
    }

    #[test]
    fn a_heading_names_the_section_and_never_the_session() {
        // `## Goal` is true of all 898 of them, so using it would have left
        // every title identical — which is the whole defect.
        assert_eq!(headline("## Goal\n", 72), None);
        assert_eq!(headline("# Session Summary\n---\n", 72), None);
    }

    #[test]
    fn a_line_too_short_to_be_a_headline_is_passed_over() {
        // A bare date or a leftover bullet. The name it already has is better.
        assert_eq!(headline("## Goal\n2026-08-02\n", 72), None);
        // Long enough by characters and still a label rather than a sentence.
        // This is what a client with no skill to follow writes, and the line
        // under it is the one worth having.
        assert_eq!(
            headline(
                "Session 2026-08-02\nRebuilt the chunk ordering after the change\n",
                72
            )
            .as_deref(),
            Some("Rebuilt the chunk ordering after the change")
        );
        assert_eq!(
            headline(
                "## Goal\nok\nRestore the deterministic ordering of chunks\n",
                72
            )
            .as_deref(),
            Some("Restore the deterministic ordering of chunks")
        );
    }

    #[test]
    fn a_long_line_is_cut_on_a_word_and_says_it_was_cut() {
        let body = "## Goal\nReconstruct the entire replication pipeline from the manifest downwards including every chunk\n";
        let cut = headline(body, 40).expect("there is a headline");
        assert!(cut.ends_with('…'), "{cut}");
        assert!(cut.chars().count() <= 41, "{cut}");
        assert!(!cut.contains("includ"), "cut mid-word: {cut}");
        assert_eq!(cut, "Reconstruct the entire replication…");
    }

    #[test]
    fn markdown_and_bullets_are_stripped_rather_than_titled() {
        assert_eq!(
            headline("## Goal\n- **Rebuild** the `observations_fts` index\n", 72).as_deref(),
            Some("Rebuild the observations_fts index")
        );
    }
}

#[cfg(test)]
mod skill_shape_tests {
    use super::*;

    /// The skill shows the shape; `headline` reads it. Two halves, two files.
    ///
    /// Every summary used to be called `Session summary: <project>`, so 507 of
    /// them shared a name and could not be found by it. The title now comes
    /// from the body — the first line that is neither blank nor a heading —
    /// which works because the skill asks for `## Goal` and then a line saying
    /// what the session was for.
    ///
    /// Change either side and the titles go quietly back to being identical:
    /// nothing fails, nothing warns, and the memories are simply unreachable
    /// again. So the example the skill prints is taken verbatim and run through
    /// the real extractor, the same way the subagent-learnings guard does.
    ///
    /// Deliberately not in `tools/guards.json`. That harness patches one file
    /// per case, and any single-file edit to a skill is caught first by the
    /// test holding the two bundles identical — which would make this look
    /// guarded when the case it exists for, the shape being changed in both,
    /// is the one a one-file mutation cannot express.
    #[test]
    fn the_shape_the_skill_asks_for_is_one_a_title_can_be_taken_from() {
        for skill in [
            "plugin/claude-code/skills/memory/SKILL.md",
            "plugin/codex/skills/memory/SKILL.md",
        ] {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(skill);
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            let (_, after) = text
                .split_once("## SESSION SUMMARY SHAPE")
                .unwrap_or_else(|| panic!("{skill} no longer shows a summary shape"));
            let example = after
                .split_once("```")
                .and_then(|(_, rest)| rest.split_once("```"))
                .map(|(block, _)| block)
                .unwrap_or_else(|| panic!("{skill} shows no example block"));

            let headline = headline(example, 72).unwrap_or_else(|| {
                panic!("no title can be taken from the shape {skill} asks for:\n{example}")
            });
            // The goal line, not the heading above it: `## Goal` is true of
            // every summary ever written, which is the defect this replaced.
            assert!(
                !headline.starts_with('#') && headline.len() >= MIN_HEADLINE_CHARS,
                "{skill}: {headline:?} is a heading, not a headline"
            );
        }
    }
}

/// The pure functions every search and every save runs through.
///
/// Nine of them had no test naming them at all — a sweep of the tree found 91
/// such functions, and this file held the largest cluster that is not a row
/// mapper or a screen. They are two lines each and they decide what a term is,
/// what gets stored and what a hook may look up; the length cap in
/// `truncate_content` had a real defect that shipped, and the word cap in
/// `prompt_terms` cost the prompt hint four points of accuracy.
#[cfg(test)]
mod plumbing {
    use super::*;

    /// A directory is not a project name, and the last segment is the answer.
    ///
    /// On a real store, 44 prompts and sessions were filed under paths — three
    /// distinct ones, and every last segment was a project that store actually
    /// held. Nothing found those rows again: every read narrows by project, so
    /// they sat in a project that existed nowhere else.
    /// An accent keeps its letter instead of breaking the word around it.
    ///
    /// The key alphabet kept `[a-z0-9]` and turned everything else into a
    /// separator, so `decisión` became `decisi-n`: two tokens, neither of them
    /// the word. `topic_key` is weighted 3.0 in the ranking, so a key that
    /// spelled its own subject wrong stopped helping the search it is weighted
    /// for — and this store is written in Spanish.
    #[test]
    fn an_accent_in_a_topic_key_keeps_its_letter() {
        assert_eq!(
            topic_key(Some("Una decisión sobre SQLite")).as_deref(),
            Some("una-decision-sobre-sqlite")
        );
        assert_eq!(
            topic_key(Some("bug/año de compilación")).as_deref(),
            Some("bug/ano-de-compilacion")
        );
        // Every accent this store's two languages use, and the ones a French
        // or Portuguese title would bring.
        assert_eq!(
            topic_key(Some("áéíóú àèìòù äëïöü âêîôû ñç ã")).as_deref(),
            Some("aeiou-aeiou-aeiou-aeiou-nc-a")
        );
        // A dot survives, because a version number is the reason it is
        // allowed: 33 keys on a real store carry one. Everything else that is
        // not a letter, a digit or the family slash is still a separator.
        assert_eq!(
            topic_key(Some("Godot 4.7 — el runner")).as_deref(),
            Some("godot-4.7-el-runner")
        );
        assert_eq!(
            topic_key(Some("Arquitectura / decisión final")).as_deref(),
            Some("arquitectura/decision-final")
        );
    }

    #[test]
    fn a_project_name_that_is_a_directory_is_reduced_to_its_last_segment() {
        assert_eq!(project(r"h:\repo\nas.archive"), "nas.archive");
        assert_eq!(project(r"h:\repo"), "repo");
        assert_eq!(
            project(r"\users\asanabrial\.agents\skills\task-board\"),
            "task-board"
        );
        // Forward slashes too, because a name written anywhere but Windows
        // arrives with those and one store holds both.
        assert_eq!(project("H:/REPO/leteo"), "leteo");

        // And what must not move: a name with no separator in it, including
        // the two that are merely wrong, and the two whose dots look like
        // separators and are not.
        for name in ["asanabrial", "eu", "nas.archive", "example-school.com"] {
            assert_eq!(project(name), name, "{name} is a name, not a path");
        }
    }

    #[test]
    fn a_project_is_narrowed_inside_the_index_and_its_name_is_quoted() {
        assert_eq!(
            fts_within_project("\"pool\" OR \"leak\"", "leteo").as_deref(),
            Some("(project : \"leteo\") AND (\"pool\" OR \"leak\")")
        );
        // A name the tokenizer splits is still one phrase, so it cannot match
        // a project that merely shares a word with it.
        assert_eq!(
            fts_within_project("\"x\"", "nas.archive").as_deref(),
            Some("(project : \"nas.archive\") AND (\"x\")")
        );
        // A quote closes the string it is written inside, so it is written
        // twice — otherwise a project could carry the rest of the query.
        assert_eq!(
            fts_within_project("\"x\"", "say \"hello\"").as_deref(),
            Some("(project : \"say \"\"hello\"\"\") AND (\"x\")")
        );
        // Nothing to index, nothing to narrow: an empty phrase is a syntax
        // error, and a query that fails is a hint that never speaks.
        assert_eq!(fts_within_project("\"x\"", "---"), None);
        assert_eq!(fts_within_project("\"x\"", ""), None);
    }

    #[test]
    fn a_word_asked_for_twice_is_searched_for_once() {
        // `"x" AND "x"` is `"x"`, and FTS5 does the work twice anyway: one word
        // repeated three hundred times measured 72.5 ms against 0.9 ms.
        assert_eq!(fts_terms("suelo suelo suelo"), vec!["\"suelo\""]);
        // Case is folded because the tokenizer folds it, and the first
        // spelling is what stays.
        assert_eq!(fts_terms("Suelo suelo SUELO"), vec!["\"Suelo\""]);
        // Order is the order it was written: the widened retry drops terms by
        // position, so a reordering here would rescue a different question.
        assert_eq!(
            fts_terms("bm25 suelo bm25 conflictos"),
            vec!["\"bm25\"", "\"suelo\"", "\"conflictos\""]
        );
        assert_eq!(fts_terms("uno dos tres").len(), 3);
    }

    /// A question is the words that carry a subject, and nothing else.
    ///
    /// `de` and `the` are not a partial match to anything: they are what the
    /// fallback used to answer with, and what put five rows ahead of the memory
    /// a question was about. The union of the languages is what makes `de`
    /// recognisable here even though the question is too short for detection.
    #[test]
    fn a_question_is_only_the_words_that_carry_a_subject() {
        assert_eq!(
            content_terms("fuga de memoria"),
            vec!["\"fuga\"", "\"memoria\""]
        );
        assert_eq!(
            content_terms("How many requests per minute"),
            vec!["\"requests\"", "\"minute\""],
            "the question words go, and so does `per`, which is a function word in Italian and Catalan"
        );
        assert_eq!(content_terms("which email provider").len(), 2);
        assert_eq!(content_terms("the"), Vec::<String>::new());
        assert_eq!(content_terms("de la"), Vec::<String>::new());
        // The prefix retry is the same question, so a stop word cannot be the
        // fragment it opens.
        assert_eq!(fts_prefix_terms("the storyb"), "\"storyb\"*");
        assert_eq!(fts_prefix_terms("de la"), "");
    }

    #[test]
    fn a_quote_in_a_question_is_escaped_rather_than_ending_the_phrase() {
        // An unescaped quote closes the FTS5 phrase and turns the rest of the
        // question into syntax. Engram had to fix exactly this.
        assert_eq!(fts_terms("say\"this"), vec!["\"say\"\"this\""]);
        // Wrapping quotes are the caller quoting a phrase, not part of a word.
        assert_eq!(fts_terms("\"exacto\""), vec!["\"exacto\""]);
    }

    #[test]
    fn only_the_word_still_being_typed_is_left_open() {
        // The last term is the one somebody has not finished, so `postgr` has
        // to reach `postgres`; the ones before it are finished words and
        // opening them would widen a search that was already narrowed.
        assert_eq!(fts_prefix_query("postgres pool"), "\"postgres\" \"pool\"*");
        assert_eq!(fts_prefix_query("pool"), "\"pool\"*");
        assert_eq!(fts_prefix_query("   "), "");
        // A word with no letter and no digit in it is not a word here either.
        // Left in, the last one opened to `"**"`, which is not a prefix but
        // syntax, and a mixed query would spend a term asking for nothing.
        assert_eq!(fts_prefix_query("*"), "");
        assert_eq!(fts_prefix_query("pool *"), "\"pool\"*");
        // Not deduplicated, unlike `fts_terms`: folding the last word into an
        // earlier one would open the wrong term.
        assert_eq!(
            fts_prefix_query("postgres pool postgres"),
            "\"postgres\" \"pool\" \"postgres\"*"
        );
    }

    #[test]
    fn a_prompt_is_read_to_the_end_of_its_subject() {
        // Twelve words used to be the cut, and it landed in the middle of an
        // ordinary question — measured over 223 real prompts, moving it out to
        // thirty-two gained nine the right memory and lost none.
        let prompt = (0..40)
            .map(|i| format!("palabra{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        // Thirty-two written out, not `MAX_ANY_TERMS` compared against
        // itself: the number is the measurement, and reading it from the
        // constant would agree with whatever the constant became.
        assert_eq!(prompt_terms(&prompt).len(), 32);
        // Words under three letters carry nothing a search can use, repeats
        // spend a place for nothing, and a term is compared in one case.
        assert_eq!(prompt_terms("La memoria de LA MEMORIA"), vec!["memoria"]);
    }

    #[test]
    fn a_truncated_body_leaves_room_for_saying_so() {
        // The marker is part of the budget: appending it afterwards is how the
        // stored text ends up longer than the cap it was cut to.
        let long = "a".repeat(500);
        let (content, hash) = stored_content(&long, 100);
        assert!(
            content.len() <= 100,
            "cut to 100 bytes, and it is {}",
            content.len()
        );
        assert!(content.ends_with("... [truncated]"), "{content}");
        // The hash is of what was stored, not of what was offered — hashing
        // the raw text made a redacted memory look new on every pass.
        assert_eq!(hash, normalized_hash(&content));
        // A body inside the budget is untouched.
        let (short, _) = stored_content("cabe entero", 100);
        assert_eq!(short, "cabe entero");
    }

    /// Every disjunction is bounded, and no conjunction is.
    ///
    /// The bound was the hint's alone, and `search`'s last stage — which
    /// documents itself as running the hint's own rule — reached the same
    /// `OR` through the unbounded [`fts_terms`], as did `mode: any` from the
    /// tool and the command line. A pasted paragraph became one `OR` per word:
    /// over 200 real prompts, 52.6ms at the ninetieth percentile against 17.0,
    /// and it answered *fewer* of them, because with a hundred words `OR`ed
    /// together everything matches something and nothing clears a floor that
    /// is the median of what the query found.
    ///
    /// The conjunction stays unbounded on purpose: two hundred terms joined by
    /// `AND` match almost nothing and cost almost nothing to find out, and
    /// cutting them would answer a different question from the one quoted.
    #[test]
    fn a_disjunction_is_bounded_wherever_it_is_built() {
        let largo = (0..80)
            .map(|index| format!("palabra{index}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            fts_terms(&largo).len(),
            80,
            "todas las palabras son distintas"
        );

        let cualquiera = fts_query(&largo, true);
        assert_eq!(
            cualquiera.matches(" OR ").count(),
            MAX_ANY_TERMS - 1,
            "{cualquiera}"
        );
        // El primero se queda y el que cae del tope no: se corta por la cola,
        // que es el orden en que se escribieron.
        assert!(cualquiera.contains("\"palabra0\""), "{cualquiera}");
        assert!(!cualquiera.contains("\"palabra40\""), "{cualquiera}");

        // La otra puerta a la misma disyunción, la que usa la etapa cercana.
        let sueltas: Vec<String> = (0..80).map(|index| format!("palabra{index}")).collect();
        let cualesquiera = fts_any_of(&sueltas);
        assert_eq!(cualesquiera.matches(" OR ").count(), MAX_ANY_TERMS - 1);
        // Y las mismas que la otra puerta deja: por la cola, no por la cabeza.
        // Contar cuántas quedan no dice cuáles, y quedarse con las últimas
        // treinta y dos de un párrafo pegado es tirar la pregunta y buscar su
        // final.
        assert!(cualesquiera.starts_with("\"palabra0\""), "{cualesquiera}");
        assert!(!cualesquiera.contains("\"palabra40\""), "{cualesquiera}");

        let todas = fts_query(&largo, false);
        assert_eq!(todas.matches('"').count(), 160, "{todas}");
        assert!(todas.contains("\"palabra79\""), "{todas}");
    }

    #[test]
    fn a_nul_byte_does_not_join_or_end_the_string() {
        // SQLite takes a NUL as the end of a text value, so anything after one
        // would be stored and searched as though it had never been written. A
        // space keeps both halves; removing it stored `antesdespués` as one
        // token, which no search for `después` could reach.
        assert_eq!(strip_nul("antes\0después"), "antes después");
        assert_eq!(
            fts_terms("antes\0después"),
            vec!["\"antes\"", "\"después\""]
        );
    }

    #[test]
    fn a_window_of_minutes_is_a_modifier_sqlite_understands() {
        assert_eq!(sqlite_datetime_modifier(30), "-30 minutes");
        // A window of nothing is a minute, and a negative one is too: this
        // builds the `datetime(?, ...)` bound that decides which prompt a
        // memory is attributed to, and `-0 minutes` would attribute only what
        // arrived in the same second while `+5 minutes` would reach into the
        // future for it.
        assert_eq!(sqlite_datetime_modifier(0), "-1 minutes");
        assert_eq!(sqlite_datetime_modifier(-5), "-1 minutes");
    }
}

#[cfg(test)]
mod truncation_tests {
    use super::*;

    /// A shortened line ends on a word, and inside the budget it was given.
    ///
    /// Two copies of this cut wherever the count ran out — `al cerrar el
    /// clie...` — and appended the marker afterwards, so a caller asking for
    /// sixty characters got sixty-three. Over the 2,068 one-line sentences
    /// longer than sixty characters in a real store, 73.7% land inside a word.
    ///
    /// It matters most where the result is stored rather than rendered: the
    /// title `passive_capture` builds is a row, and it is what search weights
    /// five times the body.
    #[test]
    fn a_shortened_line_ends_on_a_word_and_inside_its_budget() {
        let learning = "El pool de conexiones no se devolvia nunca al cerrar el cliente";
        let short = truncate_words(learning, 60);
        assert!(
            short.chars().count() <= 60,
            "the marker comes out of the budget: {short:?} is {} characters",
            short.chars().count()
        );
        assert!(short.ends_with("..."), "{short:?}");
        let words = short.trim_end_matches("...");
        assert!(
            learning
                .split_whitespace()
                .any(|word| word == words.split_whitespace().last().unwrap()),
            "the last word survived whole: {short:?}"
        );
        assert!(!short.contains("clie..."), "cut inside a word: {short:?}");

        // What fits is returned untouched, with its whitespace folded.
        assert_eq!(truncate_words("  two   words  ", 60), "two words");

        // A single word with no boundary to find is cut where the budget ends,
        // because returning nothing would be worse than returning something.
        let unbroken = "a".repeat(80);
        let cut = truncate_words(&unbroken, 20);
        assert_eq!(cut.chars().count(), 20, "{cut:?}");
        assert!(cut.ends_with("..."));

        // And a budget with no room for the marker still returns text.
        assert_eq!(truncate_words("abcdef", 3).chars().count(), 3);
    }
}

#[cfg(test)]
mod topic_key_tests {
    use super::*;

    /// A key handed back is the key, not a title to build another one out of.
    ///
    /// The suggester built `{family}/{whole title}` from whatever it was given,
    /// so feeding it its own answer nested one more level every time:
    /// `search/coste-de-la-etapa-ensanchada` came back
    /// `topic/search/coste-de-la-etapa-ensanchada`, then `topic/topic/…`,
    /// without bound. It did it to a family it recognised too, because the
    /// guard it had strips a family joined by a hyphen and this one arrives
    /// joined by a slash.
    ///
    /// It matters beyond the shape. A topic key is how a memory is revised
    /// rather than written again, and search's exact branch looks one up the
    /// way it was stored: a key that gained a level matches nothing, so the
    /// revision becomes an insert.
    #[test]
    fn suggesting_a_key_from_a_key_gives_back_the_same_key() {
        let key = suggest_topic_key("discovery", "search/coste-de-la-etapa-ensanchada", "body");
        assert_eq!(key, "search/coste-de-la-etapa-ensanchada");
        assert_eq!(
            suggest_topic_key("discovery", &key, "body"),
            key,
            "idempotent"
        );

        // Including one whose family the suggester would have inferred anyway,
        // which is where it used to double the family instead of nesting.
        assert_eq!(
            suggest_topic_key("architecture", "architecture/wizard-split", "body"),
            "architecture/wizard-split"
        );

        // A real title still gets a key built for it, family and all.
        assert_eq!(
            suggest_topic_key("bugfix", "Fixed the connection pool leak", "body"),
            "bug/fixed-the-connection-pool-leak"
        );

        // And a title that merely holds a slash is a title: it is not what the
        // store would have kept, so it falls through and is built from.
        let from_a_path = suggest_topic_key("discovery", "CROSS JOIN in src/store/search.rs", "b");
        assert_ne!(from_a_path, "CROSS JOIN in src/store/search.rs");
        assert!(from_a_path.contains("cross-join-in-"), "{from_a_path}");
    }
}

#[cfg(test)]
mod idempotence_tests {
    use super::*;

    /// Every normaliser gives the same answer when handed its own answer.
    ///
    /// This is the property a normaliser is *for*: text arrives by more than one
    /// route — typed, replicated, restored from an export, read back and written
    /// again — and a rule that changes its mind on the second pass turns one
    /// value into two. `suggest_topic_key` failed exactly this and nested a
    /// level every time it saw its own output.
    ///
    /// The inputs are the shapes that actually reach these: accents, mixed case,
    /// paths, newlines, private markers, the marker a truncation leaves behind.
    #[test]
    fn a_normaliser_handed_its_own_answer_repeats_it() {
        let long = "a".repeat(200);
        let awkward: Vec<&str> = vec![
            "",
            " ",
            "H:/REPO/leteo",
            r"H:\REPO\Leteo\",
            "Leteo",
            "my  project",
            "a--b__c",
            "Architecture/Wizard-Split",
            "título con acentos y ñ",
            "line one\nline two",
            "<private>secret</private> rest",
            "... [truncated]",
            "bug",
            "PROJECT",
            "señal/de-prueba",
            &long,
        ];

        for raw in awkward {
            let once = project(raw);
            assert_eq!(project(&once), once, "project({raw:?})");

            let once = scope(raw);
            assert_eq!(scope(once), once, "scope({raw:?})");

            let once = kind(raw);
            assert_eq!(kind(&once), once, "kind({raw:?})");

            let once = one_line(raw).to_string();
            assert_eq!(one_line(&once), once, "one_line({raw:?})");

            let once = strip_private(raw);
            assert_eq!(strip_private(&once), once, "strip_private({raw:?})");

            let once = prompt_core(raw);
            assert_eq!(prompt_core(&once), once, "prompt_core({raw:?})");

            if let Some(once) = topic_key(Some(raw)) {
                assert_eq!(
                    topic_key(Some(&once)),
                    Some(once.clone()),
                    "topic_key({raw:?})"
                );
            }

            for budget in [16, 40, 400] {
                let once = truncate_content(raw.to_string(), budget);
                assert_eq!(
                    truncate_content(once.clone(), budget),
                    once,
                    "truncate_content({raw:?}, {budget})"
                );
                assert!(once.len() <= budget.max(raw.len()), "{once:?}");

                let once = truncate_words(raw, budget);
                assert_eq!(
                    truncate_words(&once, budget),
                    once,
                    "truncate_words({raw:?}, {budget})"
                );
            }

            let once = suggest_topic_key("discovery", raw, "some body text");
            assert_eq!(
                suggest_topic_key("discovery", &once, "some body text"),
                once,
                "suggest_topic_key({raw:?})"
            );
        }
    }
    /// No cut ever lands inside a character, at any offset, on any path.
    ///
    /// Every bound this crate publishes is a place a slice could split a `ñ` or an
    /// emoji, and in Rust that is a panic rather than a mojibake — in the MCP
    /// server, which is a process an agent is talking to. The store this was
    /// written against is mostly Spanish and the hooks print cats.
    ///
    /// Driven at every offset either side of each bound rather than at the bound,
    /// because the interesting case is not "a multi-byte character somewhere" but
    /// "a multi-byte character starting one byte before the cut". A test that puts
    /// one in the middle of the text proves nothing about the edge.
    #[test]
    fn no_bound_ever_cuts_a_character_in_half() {
        let bounds = [
            crate::mcp::PREVIEW_BYTES,
            crate::memory::normalize::TITLE_CHARS,
            crate::recall::SESSION_LINE_CHARS,
            crate::recall::PROMPT_LINE_CHARS,
        ];
        assert!(bounds.iter().all(|bound| *bound > 100), "{bounds:?}");

        for bound in bounds {
            // Every position rather than the ones beside the bound. Each of
            // these subtracts something of its own before it cuts —
            // `truncate_content` takes the fifteen bytes of its marker out of
            // the budget first — so a sweep around the nominal bound can miss
            // the real cut entirely. It did: the first version of this put the
            // character near `bound` and passed with the boundary walk deleted.
            for at in 0..=bound + 8 {
                let filler = "a".repeat(at);
                // Four bytes, one character: the widest thing a cut can land in.
                let text = format!("{filler}🐈{}", "b".repeat(64));
                let offset = at as i64 - bound as i64;

                let cut = crate::memory::normalize::truncate_content(text.clone(), bound);
                assert!(
                    std::str::from_utf8(cut.as_bytes()).is_ok(),
                    "truncate_content at {bound}{offset:+} produced something that is not text"
                );
                assert!(
                    !cut.contains('\u{fffd}'),
                    "truncate_content at {bound}{offset:+} produced a replacement character"
                );

                let words = crate::memory::normalize::truncate_words(&text, bound);
                assert!(
                    words.chars().count() <= bound,
                    "truncate_words at {bound}{offset:+} kept {} characters",
                    words.chars().count()
                );
                assert!(!words.contains('\u{fffd}'), "{bound}{offset:+}");

                // And the whole write-then-read path, which is where a panic would
                // actually reach somebody: the body is stored, cut for a preview,
                // and rendered into the block a hook prints.
                let one_line = crate::memory::normalize::one_line(&text);
                assert!(!one_line.contains('\u{fffd}'), "{bound}{offset:+}");
            }
        }
    }

    /// A title is bounded by its own number, and says when it cut one.
    ///
    /// It was bounded by the body's — `fields` passed `max_observation_length`
    /// — so no title was ever cut below the fifty thousand bytes a body may
    /// have: `mem_save` with a 60,000-character title answered with 50,319
    /// bytes, and every search that returned the row paid for it. 1024 keeps
    /// every title a real store holds: 195 characters, the longest measured
    /// over 4,013, is 780 bytes in a four-byte script.
    #[test]
    fn a_title_past_its_own_bound_is_cut_and_says_so() {
        let long = "palabra".repeat(10_000);
        let stored = title(&long);
        assert!(stored.len() <= TITLE_MAX_BYTES, "{}", stored.len());
        assert!(stored.ends_with("... [truncated]"), "{stored}");
        assert_eq!(title_cut(&long), Some(long.len()));

        let longest = "記".repeat(195);
        assert_eq!(title_cut(&longest), None);
        assert_eq!(title(&longest), longest);
        // Redaction happens before the bound sees the text: a title that was
        // almost all one private span was not cut, and reporting it as cut
        // would send the caller shortening a name the store kept whole.
        let hidden = format!("<private>{}</private>", "x".repeat(60_000));
        assert_eq!(title_cut(&hidden), None);
    }

    /// A project name at a door that cannot refuse is bounded, not dropped.
    ///
    /// A prompt with a 60 KB project keeps the question and loses the tail of
    /// the name; an adoption does the same for every table, so the memories of
    /// one project stay under one name. A NUL goes with it, because folding
    /// whitespace does not remove one and the opening block prints the name
    /// into a bullet.
    #[test]
    fn a_lossy_door_bounds_a_project_rather_than_dropping_it() {
        assert_eq!(adopted_project("Leteo Project"), "leteo project");
        assert_eq!(adopted_project("a\0b"), "ab");
        assert_eq!(adopted_project("   "), "");
        assert_eq!(
            adopted_project(&"p".repeat(PROJECT_MAX_BYTES + 1)).len(),
            PROJECT_MAX_BYTES
        );
        // The cut lands on a character boundary in any script.
        let wide = "記".repeat(PROJECT_MAX_BYTES);
        assert!(adopted_project(&wide).len() <= PROJECT_MAX_BYTES);
        assert!(!adopted_project(&wide).contains('\u{fffd}'));
    }

    /// Ids and project names are refused rather than cut.
    ///
    /// A cut id names a different session, and a cut project name files the
    /// memory under a folder nobody has. Both are what the refusal says, with
    /// the bound in it, so a caller can tell what to send instead.
    #[test]
    fn an_id_or_a_project_is_refused_rather_than_cut() {
        for blank in ["", "   ", "\t"] {
            assert!(session_id_refusal(blank).is_some(), "{blank:?}");
        }
        assert!(session_id_refusal(&"s".repeat(SESSION_ID_MAX_BYTES)).is_none());
        assert!(session_id_refusal(&"s".repeat(SESSION_ID_MAX_BYTES + 1)).is_some());
        assert!(session_id_refusal("a\0b").is_some());
        assert!(session_id_refusal("a\tb").is_some());

        assert!(project_refusal("Leteo Project").is_none());
        assert!(project_refusal(&"p".repeat(PROJECT_MAX_BYTES)).is_none());
        assert!(project_refusal(&"p".repeat(PROJECT_MAX_BYTES + 1)).is_some());
        assert!(project_refusal("   ").is_some());
        // Newlines and tabs are folded out of a project name by `project`, so
        // what is refused is what folding could not make safe.
        assert!(project_refusal("a\nb").is_none());
        assert!(project_refusal("a\0b").is_some());
        assert!(project_refusal("a\u{7}b").is_some());
    }
}
