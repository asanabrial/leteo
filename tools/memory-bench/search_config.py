"""The search a benchmark run measured under, and which hints are caveats.

Two things every instrument here has to agree about, and used to answer on its
own:

**What was measured.** The shipped default has the semantic stage on, and a run
with it off is a different measurement of a different search. `compare.py`
published a figure the README quotes without saying which one it was, and the
token tables named a mode only in the paragraph above them. The configuration
is read from the binary itself — `leteo doctor` reports it as fields — rather
than derived here, because a second copy of the model's lookup order and the
settings' defaults would drift from the ones the search actually uses.

**Which hint is a caveat.** A reply to a question the store cannot answer tells
the agent not to rely on it in one of two ways, and only one of them is a
caveat: "these matched some of your words" is, "more matched than were returned"
is not. Counting any `hint` as a caveat made a full page read as a cautioned
one and flattered the no-answer figure. The wording is read from
`src/mcp/output.rs`, the constants the binary itself writes with, so a sentence
rewritten there is classified the way the binary rewrites it. Engram's replies
carry no such field at all, and answering `False` for them turned every one of
its answers into a confident one; [`caveat`] answers `None` for an engine that
has no field to say it with.
"""

import json
import re
import subprocess
import sys
from functools import lru_cache
from pathlib import Path

# The constants the binary's hints are built from. This is a path and not a
# copy: reading the file at run time is what keeps the classification true when
# a sentence is reworded, and the harness's own tests fail when one of the names
# below stops being found there.
ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "src" / "mcp" / "output.rs"

# The shipped defaults, as the search's own vocabulary names them: the semantic
# stage on, and the memory language following each memory's words rather than a
# setting. A run that differs is a different search and has to say so.
SHIPPED = {"semantic_search": True, "language_detected": True}

# The hints that are the opposite of a caveat: they say there is more of an
# answer, or that the store's own ceiling ended the page, and neither weakens
# what was returned. Every other hint is a caveat, which is the safe default: a
# sentence added later warns until somebody says it does not.
COMPLETENESS = ("MORE_MATCHED_HINT", "clamped_hint")

# The constants that are caveats, named so the tests can hold the classification
# to them. `corrected_terms_hint` is a function, and its format string is read
# the same way.
CAVEATS = ("NO_MATCH_HINT", "PARTIAL_MATCH_HINT", "SEMANTIC_MATCH_HINT", "corrected_terms_hint")


class CannotRead(Exception):
    """The configuration could not be read, and the message says which step."""


def _string_at(source, quote):
    """The Rust string literal starting at `quote`, unescaped and joined."""
    out, i = [], quote + 1
    while i < len(source):
        char = source[i]
        if char == "\\":
            following = source[i + 1]
            if following == "\n":
                i += 2
                while i < len(source) and source[i] in " \t":
                    i += 1
                continue
            out.append({"n": "\n", "t": "\t"}.get(following, following))
            i += 2
            continue
        if char == '"':
            return "".join(out), i + 1
        out.append(char)
        i += 1
    raise CannotRead(f"a string literal in {SOURCE} is never closed")


def literal(name, source=None):
    """The string literal `name` is built from.

    The declaration is what is found, not a mention: the doc comments name
    these constants too, and the first `"` after a mention is in the prose
    around it. A `const` holds its sentence directly; a function such as
    `clamped_hint` builds one with `format!`, and the literal it starts with is
    what a reply begins with. `corrected_terms_hint` formats a substitution list
    before its sentence, so for a function the search starts at the `format!`.
    """
    text = SOURCE.read_text() if source is None else source
    declared = re.search(rf"(?:const|fn)\s+{re.escape(name)}\b", text)
    if not declared:
        raise CannotRead(f"{SOURCE} declares no `{name}`")
    start = declared.end()
    if declared.group(0).startswith("fn"):
        built = text.find("format!(", start)
        if built < 0:
            raise CannotRead(f"`{name}` in {SOURCE} builds no `format!` string")
        start = built
    quote = text.find('"', start)
    if quote < 0:
        raise CannotRead(f"`{name}` in {SOURCE} has no string literal after it")
    return _string_at(text, quote)[0]


def _prefix(name):
    """What a hint built from `name` starts with, whitespace folded."""
    value = literal(name)
    # A format string stops being a prefix at its first placeholder.
    position = value.find("{")
    return " ".join((value[:position] if position >= 0 else value).split())


@lru_cache(maxsize=1)
def completeness():
    """The prefixes of the hints that are not caveats.

    Cached because every counted reply asks, and the file does not change under
    a run; a test that rewrites it calls `completeness.cache_clear()`.
    """
    return tuple(_prefix(name) for name in COMPLETENESS)


def read(binary, database, env=None):
    """The `search` object `leteo doctor` reports for this store and binary.

    The environment is the one the run searched with, not this process's: the
    model is looked for relative to `HOME` and `LETEO_MODEL_DIR`, and asking
    with either missing would report a configuration nothing was measured under.
    """
    command = [str(binary), "--database", str(database), "doctor"]
    try:
        run = subprocess.run(command, capture_output=True, text=True, env=env)
    except OSError as error:
        raise CannotRead(f"could not start `{binary}`: {error}") from error
    if run.returncode:
        first = (run.stderr or run.stdout or "").strip().splitlines()
        raise CannotRead(f"`{' '.join(command)}` exited {run.returncode}: {first[0] if first else 'no output'}")
    try:
        report = json.loads(run.stdout)
    except ValueError as error:
        raise CannotRead(f"`{' '.join(command)}` printed no JSON report: {error}") from error
    search = report.get("search")
    if not isinstance(search, dict):
        raise CannotRead(
            f"`{' '.join(command)}` carries no `search` object, so this binary cannot say what it searched under"
        )
    return search


def mode(search):
    """Which search ran, in the words the tables use."""
    if not search.get("semantic_search"):
        return "lexical (semantic_search off)"
    if not search.get("model"):
        return "lexical (no model installed)"
    return "semantic"


def language(search):
    """The memory language, and whether it is a setting or each memory's own."""
    where = "detected per memory" if search.get("language_detected") else "set"
    return f"{search.get('language') or 'unknown'} ({where})"


def model(search):
    """Where the verified model was found, relative to the repository when it
    is inside it: a published page should say where the model was, not which
    checkout of the machine measuring it had."""
    found = search.get("model")
    if not found:
        return "none: search is by words only"
    try:
        return str(Path(found).relative_to(ROOT))
    except ValueError:
        return found


def vectors(search):
    coverage = search.get("vectors")
    if not coverage:
        return "not counted"
    return f"{coverage['covered']} of {coverage['total']} memories the stage can reach"


def rows(search):
    """The four rows the deterministic block and the token tables carry.

    The LLM block carries none of them: that tier measures engines searched by
    their own code and loads no Leteo store, so there is no Leteo search to
    describe, and `compare.llm_block` says so in the block.
    """
    return {
        "search mode": mode(search),
        "memory language": language(search),
        "semantic model": model(search),
        "vectors": vectors(search),
    }


def deviations(search):
    """How this search differs from the shipped defaults, one sentence each."""
    out = []
    if bool(search.get("semantic_search")) != SHIPPED["semantic_search"]:
        out.append("the semantic stage is turned off by the semantic_search setting")
    if bool(search.get("language_detected")) != SHIPPED["language_detected"]:
        out.append(f"the memory language is set to {search.get('language')} instead of following each memory's words")
    if search.get("semantic_search") and not search.get("model"):
        out.append("the semantic stage is on but no verified model was found, so search is by words only")
    # The vector coverage is recorded and never refused on. It is not a
    # setting: the backfill embeds a store in the background after it is
    # written, so the same run reads a different number depending on how far
    # that has got, and a gate on it accepts one run and refuses the next for
    # the same input. The block carries the count instead, which is what a
    # reader needs to judge the search for themselves.
    return out


def require_shipped(search, allow, tool):
    """Stop before measuring if the search is not the shipped one.

    `allow` is the flag that says the difference was meant: a ratchet that
    measures Spanish on purpose is measuring something real, and a comparison
    that published it as the default would not be.
    """
    found = deviations(search)
    if not found or allow:
        return
    sys.exit(
        f"{tool}: this is not the shipped search configuration, and a number measured under it is not "
        "comparable with one measured under the default:\n  "
        + "\n  ".join(found)
        + "\nPass --allow-non-default to measure it anyway, and say which search the result belongs to."
    )


def describe(search):
    """One line, for the stderr of an instrument that is already printing."""
    return "; ".join(f"{key}: {value}" for key, value in rows(search).items())


def caveat(reply, engine):
    """Whether this reply says its rows are not to be relied on.

    `None` for an engine whose replies carry no `hint` field: it has no way to
    say either, and reporting `False` there counted every one of its answers as
    confident.
    """
    if engine != "leteo":
        return None
    hint = reply.get("hint")
    if not hint:
        return False
    said = " ".join(str(hint).split())
    return not any(said.startswith(prefix) for prefix in completeness())
