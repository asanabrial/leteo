#!/usr/bin/env python3
"""What a transcript fallback would answer, and what it would cost (issue #736).

The experiment is the whole deliverable: it indexes a copy of this machine's
Claude Code transcripts into a scratch SQLite FTS5 table, asks the corpus's
questions of the 0.6.1 binary, and queries the transcripts only for the
questions the binary abstained on or answered with a caveat. Nothing here ships.

Two numbers decide it, and they are reported apart because they pull in opposite
directions: how many questions memory could not answer that a transcript excerpt
now answers, and how many questions nothing can answer that the fallback now
answers anyway. A token or recall gain never pays for the second one.

Isolation. The real store and the transcript tree are copied into one temporary
directory with SQLite's backup API and `copytree`, and every process runs with
HOME and its data directory pointed inside that directory. The copies are
removed after the result is printed. `--keep-work` leaves them for inspection and
says where they are.

    python3 tools/memory-bench/transcript_fallback.py \\
        --leteo-bin /path/to/leteo-0.6.1 --sample-projects 12

`--corpus comparison` (the default) is the held-out set `compare.py` publishes;
`--corpus ratchet` is the tuning set, whose store is written with the Spanish
language setting `ratchet.py` uses.

Transcripts are not credentials-redacted. Issue #735 measured pattern-based
credential detection over this store as too false-positive-heavy to ship, so no
credential redaction exists in the product for a fallback to reuse. What a
fallback can carry is `normalize::strip_private()`: `<private>` spans and the
invisible/bidirectional ranges. That is applied here, and the limits are in the
result.
"""

import argparse
import json
import os
import pathlib
import re
import shutil
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time
from collections import Counter

HERE = pathlib.Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

import search_config  # noqa: E402
from session_cost import make_counter  # noqa: E402

TRANSCRIPTS = pathlib.Path(os.path.expanduser("~/.claude/projects"))
REAL_STORE = pathlib.Path(os.path.expanduser("~/.leteo/leteo.db"))
EXCERPT_BYTES = 400
TOP_EXCERPTS = 3
# The column `text` in the virtual table, and the window `snippet()` returns.
SNIPPET_TOKENS = 64
SNIPPET_COLUMN = 4
# Rows per insert before a commit. A transcript can hold tens of thousands of
# messages and one executemany per row is the difference between a minute and an
# hour; the tail is flushed by the same statement.
BATCH_ROWS = 500
# The binary's stderr is quoted into the report as the reason its version could
# not be read; a crash can print a stack, and the report carries a reason, not
# the log.
VERSION_ERROR_BYTES = 200
# A question pasted into a search can carry hundreds of words. The cap is well
# above every question in the corpus (the longest is 20 words) and exists only
# so a paragraph cannot make one FTS5 query expensive.
MAX_TERMS = 32

# --- the product's privacy normalisation ------------------------------------

# Mirrors `invisible()` in src/memory/normalize.rs, which cannot be called from
# Python. The test reads the ranges back out of that function and fails when
# the two disagree, so this stays a mirror and not a second rule.
INVISIBLE_RANGES = (
    (0x200B, 0x200F),
    (0x202A, 0x202E),
    (0x2066, 0x2069),
    (0xFEFF, 0xFEFF),
    (0xE0000, 0xE007F),
)

PRIVATE_SPAN = re.compile(r"(?is)<private>.*?</private>")


def invisible(character):
    code = ord(character)
    return any(low <= code <= high for low, high in INVISIBLE_RANGES)


def sanitise(text):
    """What `normalize::strip_private()` would leave, without its length cut."""
    redacted = PRIVATE_SPAN.sub("[REDACTED]", text)
    return "".join(ch for ch in redacted.replace("\0", " ") if not invisible(ch)).strip()


# --- transcripts ------------------------------------------------------------


def message_text(record):
    """The text of one transcript line, or `None` when it is not a message.

    Only `user` and `assistant` records carry prose. `tool_use`, `tool_result`,
    `thinking` and image blocks are skipped: tool traffic is the bulk of a
    transcript and most of it is machine output nobody asked about, which is the
    material that would let a keyword fallback match everything and answer
    nothing. Thinking blocks are skipped for the same reason the product does
    not replay them to the user.
    """
    if record.get("type") not in ("user", "assistant"):
        return None
    message = record.get("message")
    if not isinstance(message, dict):
        return None
    content = message.get("content")
    if isinstance(content, str):
        text = content
    elif isinstance(content, list):
        parts = [
            block.get("text", "")
            for block in content
            if isinstance(block, dict) and block.get("type") == "text" and isinstance(block.get("text"), str)
        ]
        text = "\n".join(parts)
    else:
        return None
    text = sanitise(text)
    return text or None


def project_matches(directory, project):
    """Whether `directory` is the project: one whole segment of a path.

    A transcript record carries the working directory it was written in, and
    `alpha-api` is a segment of `/Users/x/repo/alpha-api` while `alpha-api-v2` is
    a different project. Claude Code's own project directory names join the
    segments with `-`, so they cannot be split back apart; only the recorded
    working directory can be, and the index keeps both.
    """
    if directory == project:
        return True
    return project in re.split(r"[/\\]+", directory)


def fts_terms(query):
    """The query's words, deduplicated, in the order they were written.

    `\\w` keeps the tokenizer's own notion of a word: unicode61 splits on
    punctuation but keeps letters, digits and underscore, so `es_mig` stays one
    term here as it does there. Punctuation-only input has no terms, and that is
    an empty answer rather than a query FTS5 would refuse.
    """
    seen, terms = set(), []
    for word in re.findall(r"\w+", query, re.UNICODE):
        folded = word.casefold()
        if folded in seen:
            continue
        seen.add(folded)
        terms.append(word)
        if len(terms) == MAX_TERMS:
            break
    return terms


def fts_query(query):
    """An FTS5 MATCH expression, each word quoted so none can be syntax.

    The terms are joined with OR rather than the implicit AND. This is the
    fallback's best case: a person's question is a sentence, and requiring every
    content word to occur in one message returns nothing for almost all of them,
    which would report a recall of zero that came from the query shape and not
    from the transcripts.
    """
    terms = fts_terms(query)
    if not terms:
        return None
    return " OR ".join('"' + term.replace('"', '""') + '"' for term in terms)


def cap_bytes(text, limit=EXCERPT_BYTES):
    raw = text.encode("utf-8")
    if len(raw) <= limit:
        return text
    return raw[: limit - 3].decode("utf-8", "ignore").rstrip() + "…"


def weak(result_count, caveat_verdict):
    """Memory abstained or came back weak: nothing, or it could not say its rows are sound.

    `caveat_verdict` is `True` when the hint says the rows are not to be relied
    on, `False` when the reply carries no such hint, and `None` when the reply
    could not be read at all. `None` counts as weak: an unreadable reply is not
    evidence that memory had a good answer, and the fallback should be consulted
    rather than the question silently dropped from the weak set.
    """
    return result_count == 0 or caveat_verdict is not False


# --- index ------------------------------------------------------------------


def build_index(root, database, only=None):
    """Index every transcript under `root`, or only the named project dirs, into FTS5."""
    con = sqlite3.connect(database)
    con.execute(
        "CREATE VIRTUAL TABLE transcript USING fts5("
        "session UNINDEXED, project UNINDEXED, cwd UNINDEXED, ts UNINDEXED, text, tokenize = 'unicode61')"
    )
    stats = dict(
        transcripts=0, transcripts_with_messages=0, sessions=set(), messages=0,
        text_bytes=0, cwds=set(), skipped_lines=0,
    )
    batch = []
    insert = "INSERT INTO transcript(session, project, cwd, ts, text) VALUES (?,?,?,?,?)"

    def flush():
        con.executemany(insert, batch)
        con.commit()
        batch.clear()

    for path in sorted(root.rglob("*.jsonl")):
        project = path.relative_to(root).parts[0]
        if only is not None and project not in only:
            continue
        stats["transcripts"] += 1
        fallback_session = path.stem
        wrote = False
        with path.open(encoding="utf-8", errors="replace") as handle:
            for line in handle:
                try:
                    record = json.loads(line)
                except ValueError:
                    # A session still being written ends in a partial line, and
                    # a line that is not a JSON object is not a message. Both are
                    # counted: a large number would mean the index is smaller
                    # than the source tree and the size figures say why.
                    stats["skipped_lines"] += 1
                    continue
                if not isinstance(record, dict):
                    stats["skipped_lines"] += 1
                    continue
                text = message_text(record)
                if text is None:
                    continue
                session = record.get("sessionId") or record.get("session_id") or fallback_session
                cwd = record.get("cwd") if isinstance(record.get("cwd"), str) else ""
                batch.append((session, project, cwd, record.get("timestamp") or "", text))
                stats["sessions"].add(session)
                if cwd:
                    stats["cwds"].add(cwd)
                stats["messages"] += 1
                stats["text_bytes"] += len(text.encode("utf-8"))
                wrote = True
                if len(batch) >= BATCH_ROWS:
                    flush()
        if wrote:
            stats["transcripts_with_messages"] += 1
    if batch:
        flush()
    # Merges the b-tree segments the batch inserts left behind, so the size
    # reported is the one the index settles at rather than the peak of a load.
    con.execute("INSERT INTO transcript(transcript) VALUES('optimize')")
    con.commit()
    stats["sessions"] = len(stats["sessions"])
    stats["cwds"] = sorted(stats["cwds"])
    stats["projects"] = con.execute("SELECT count(DISTINCT project) FROM transcript").fetchone()[0]
    return con, stats


def search_transcripts(con, query, cwds=None, limit=TOP_EXCERPTS):
    """The best `limit` messages for `query`, optionally inside the given working directories."""
    match = fts_query(query)
    if match is None:
        return []
    if cwds is not None and not cwds:
        return []
    sql = (
        "SELECT session, project, ts, bm25(transcript),"
        f" snippet(transcript, {SNIPPET_COLUMN}, '', '', ' … ', {SNIPPET_TOKENS})"
        " FROM transcript WHERE transcript MATCH ?"
    )
    params = [match]
    if cwds is not None:
        sql += " AND cwd IN (" + ",".join("?" * len(cwds)) + ")"
        params.extend(cwds)
    sql += " ORDER BY bm25(transcript) LIMIT ?"
    params.append(limit)
    return [
        dict(session=session, project=project, timestamp=ts, score=round(score, 4), excerpt=cap_bytes(text))
        for session, project, ts, score, text in con.execute(sql, params)
    ]


def fallback_reply(hits):
    """The reply shape whose tokens are counted: three excerpts and their metadata."""
    return json.dumps(
        {
            "results": [
                {
                    "session": hit["session"],
                    "project": hit["project"],
                    "timestamp": hit["timestamp"],
                    "score": hit["score"],
                    "excerpt": hit["excerpt"],
                }
                for hit in hits
            ]
        },
        ensure_ascii=False,
    )


# --- the corpus's identifying phrases ---------------------------------------


def identifying_phrases(members):
    """Per memory, the phrases that would let a transcript excerpt be called right.

    `strict` is the memory's key, which is the corpus author's own identifier:
    `zustand`, `pgpool`, `es_mig`. `rare` is up to three words the memory is the
    only one to carry, title words first. Rare words are reported separately
    because a transcript that happens to contain `singleflight` is not evidence
    that it answers the question about the catalog stampede, and counting one as
    an answer would inflate recall — the direction the no-answer half exists to
    check.
    """
    tokens = {}
    for member in members:
        words = [w.casefold() for w in re.findall(r"\w+", f"{member['title']} {member['content']}")]
        tokens[member["key"]] = set(w for w in words if len(w) >= 5)
    frequency = {}
    for words in tokens.values():
        for word in words:
            frequency[word] = frequency.get(word, 0) + 1
    out = {}
    for member in members:
        title_words = [w.casefold() for w in re.findall(r"\w+", member["title"])]
        rare = [w for w in title_words if len(w) >= 5 and frequency.get(w) == 1]
        rare += [w for w in sorted(tokens[member["key"]]) if frequency.get(w) == 1 and w not in rare]
        out[member["key"]] = dict(
            strict=(member["key"].replace("_", " ").replace("-", " ").casefold(),),
            rare=tuple(dict.fromkeys(rare[:3])),
        )
    return out


def phrase_hit(hits, phrases):
    """The first identifying phrase any excerpt carries as whole words, or `None`.

    The boundary matters for the short keys: `csp` occurs inside `csproj`, and a
    substring test would count a build file as an answer about security headers.
    """
    for hit in hits:
        folded = " ".join(hit["excerpt"].casefold().split())
        for phrase in phrases:
            if phrase and re.search(rf"(?<!\w){re.escape(phrase)}(?!\w)", folded):
                return phrase
    return None


# --- baseline ---------------------------------------------------------------


def copy_store(source, destination):
    """Copy a store with the backup API, opening the source read-only."""
    source = pathlib.Path(source)
    if not source.is_file():
        raise CannotRun(f"no Leteo store at {source}")
    try:
        reader = sqlite3.connect(f"file:{source}?mode=ro", uri=True)
        writer = sqlite3.connect(destination)
        with writer:
            reader.backup(writer)
        writer.close()
        reader.close()
    except sqlite3.Error as error:
        raise CannotRun(f"could not copy {source} read-only: {error}") from error


def measure_baseline(binary, state, corpus_name):
    """The 0.6.1 questions, exactly as `ratchet.py` asks them of a fresh store.

    `corpus_name` picks the question set: `comparison` is the held-out corpus
    `compare.py` publishes, and `ratchet` is the tuning corpus. The ratchet's
    store is written with the language setting its half-Spanish corpus needs;
    the comparison store runs under the shipped default, as `compare.py` does.
    """
    os.environ["BENCH_STATE"] = str(state)
    os.environ["LETEO_BIN"] = str(binary)
    import importlib
    import quality
    import mcpclient as mc

    bench_corpus = importlib.import_module("comparison_corpus" if corpus_name == "comparison" else "corpus")
    home = state / "lhome"
    home.mkdir(parents=True, exist_ok=True)
    if corpus_name == "ratchet":
        (home / "settings.json").write_text(json.dumps({"language": "Spanish"}))
    members = bench_corpus.corpus()
    wanted = bench_corpus.queries()
    asked = bench_corpus.no_answer()
    servers = {project: mc.MCP("leteo", project) for project in mc.PROJECTS}
    rows, no_answer_rows = [], []
    try:
        ids = mc.save_corpus(servers, members)
        for question in wanted:
            args = {"query": question["q"], "limit": quality.PUBLISHED_LIMIT}
            if question.get("mode"):
                args["match_mode"] = question["mode"]
            reply, _, _ = mc.call_json(servers[question["project"]], "mem_search", args)
            found = [row["id"] for row in reply.get("results") or []]
            rows.append(dict(kind=question["kind"], q=question["q"], project=question["project"],
                             target=question["target"], results=len(found),
                             rank=mc.rank(found, ids[question["target"]]),
                             caveat=search_config.caveat(reply, "leteo")))
        for question in asked:
            reply, _, _ = mc.call_json(
                servers[question["project"]], "mem_search", {"query": question["q"], "limit": quality.PUBLISHED_LIMIT}
            )
            no_answer_rows.append(dict(kind="no_answer", q=question["q"], project=question["project"],
                                       results=len(reply.get("results") or []),
                                       caveat=search_config.caveat(reply, "leteo")))
    finally:
        for server in servers.values():
            server.close()
    database, env = mc.leteo_store()
    return dict(rows=rows, no_answer=no_answer_rows, members=members, ids=ids, projects=list(mc.PROJECTS),
                corpus=corpus_name, search=search_config.read(binary, database, env=env))


# --- the experiment ---------------------------------------------------------


class CannotRun(Exception):
    pass


def directory_bytes(root):
    total = 0
    for path in pathlib.Path(root).rglob("*"):
        if path.is_file():
            total += path.stat().st_size
    return total


def read_version(binary):
    """The binary's version and, when it cannot be read, the reason it could not.

    A failed read must not come back as an empty string: the report is attributed
    to 0.6.1 or to nothing, and `verdict()` names the difference.
    """
    try:
        result = subprocess.run([str(binary), "--version"], capture_output=True, text=True)
    except OSError as error:
        return None, str(error)[:VERSION_ERROR_BYTES]
    if result.returncode == 0 and result.stdout.strip():
        return result.stdout.strip(), None
    return None, (result.stderr.strip() or f"exit {result.returncode}")[:VERSION_ERROR_BYTES]


def unreadable_caveats(rows):
    """How many replies carried a caveat the script could not read."""
    return sum(1 for row in rows if row["caveat"] is None)


def domain_state(corpus_projects, cwds, text_bytes, no_answer_answered, weak_no_answer):
    """What matched, what that leaves measurable, and the note that says both.

    `recall_transfers` stays false on every branch. The question sets were
    written for a fictional company, so a working directory whose name happens to
    match a corpus project does not make them that project's labelled questions.
    The scoped half can still be measured there, and `structurally_zero` records
    only that it was not.
    """
    matched = [
        cwd for cwd in cwds if any(project_matches(cwd, project) for project in corpus_projects)
    ]
    if matched:
        scope = (
            f"{len(matched)} working director{'y' if len(matched) == 1 else 'ies'} match a corpus "
            "project, so the scoped half was measured; it still cannot stand in for a labelled "
            "question set of that project's own questions."
        )
    else:
        projects = ", ".join(corpus_projects)
        scope = (
            f"None of the corpus's projects ({projects}) matches a working directory in the indexed "
            "transcripts, so the scoped half is zero by construction."
        )
    note = (
        scope
        + f" The unscoped half searches {text_bytes:,} bytes of indexed prose for questions about a "
        "fictional company, so its recall says nothing about a deployment whose store and transcripts "
        "share projects; the no-answer count is inflated the same way, because a real transcript may "
        "legitimately discuss vacation or expenses. What does transfer is the cost (index bytes, tokens "
        "per reply) and the keyword fallback's behaviour on a question it cannot answer: it returned a "
        f"row for {no_answer_answered} of {weak_no_answer} weak unanswerable questions. Knowing whether a "
        "real deployment recalls differently needs a labelled question set of that project's own "
        "questions, with the answers known to be present in its transcripts and absent from its memory, "
        "run through this same script."
    )
    return dict(
        corpus_projects=list(corpus_projects),
        scoped_matched_projects=matched,
        structurally_zero=not matched,
        recall_transfers=False,
        note=note,
    )


def run(binary, transcripts, store, sample_projects, keep_work, corpus_name):
    started = time.time()
    work = pathlib.Path(tempfile.mkdtemp(prefix="leteo-transcript-fallback-"))
    try:
        source_store = work / "leteo-source.db"
        copy_store(store, source_store)

        transcript_copy = work / "transcripts"
        shutil.copytree(transcripts, transcript_copy, symlinks=True)
        available = sorted(
            (path for path in transcript_copy.iterdir() if path.is_dir()),
            # The name breaks ties: two runs with --sample-projects must index
            # the same directories, and directory sizes are not unique.
            key=lambda path: (-directory_bytes(path), path.name),
        )
        if sample_projects:
            chosen = available[:sample_projects]
        else:
            chosen = available
        if not chosen:
            raise CannotRun(f"no project directories under {transcripts}")

        index_path = work / "transcripts.db"
        con, index_stats = build_index(transcript_copy, index_path, only={path.name for path in chosen})

        baseline = measure_baseline(binary, work / "bench", corpus_name)
        weak_queries = [row for row in baseline["rows"] if weak(row["results"], row["caveat"])]
        weak_no_answer = [row for row in baseline["no_answer"] if weak(row["results"], row["caveat"])]
        phrases = identifying_phrases(baseline["members"])

        count, unit = make_counter()
        fallback = {}
        for mode in ("scoped", "unscoped"):
            correct = loose = answered = newly = rows_returned = 0
            empty_answerable = empty_no_answer = 0
            tokens, scoped_matched_queries, matches = [], 0, []

            def directories_for(project):
                if mode == "unscoped":
                    return None
                return [cwd for cwd in index_stats["cwds"] if project_matches(cwd, project)]

            for row in weak_queries:
                directories = directories_for(row["project"])
                if mode == "scoped" and directories:
                    scoped_matched_queries += 1
                hits = search_transcripts(con, row["q"], directories)
                rows_returned += len(hits)
                if not hits:
                    empty_answerable += 1
                    continue
                tokens.append(count(fallback_reply(hits)))
                if row["rank"] is None:
                    strict_hit = phrase_hit(hits, phrases[row["target"]]["strict"])
                    if strict_hit:
                        correct += 1
                        matches.append(dict(kind=row["kind"], target=row["target"], phrase=strict_hit))
                    if phrase_hit(hits, phrases[row["target"]]["rare"]):
                        loose += 1
            for row in weak_no_answer:
                hits = search_transcripts(con, row["q"], directories_for(row["project"]))
                if not hits:
                    # An empty reply to a question nothing can answer is the
                    # desired outcome, so it is counted apart from a miss.
                    empty_no_answer += 1
                    continue
                answered += 1
                if row["results"] == 0:
                    newly += 1
                tokens.append(count(fallback_reply(hits)))
            fallback[mode] = dict(
                newly_correct=correct, rare_word_correct=loose, no_answer_answered_any_row=answered,
                no_answer_newly_answered=newly, weak_queries=len(weak_queries),
                candidates=sum(1 for row in weak_queries if row["rank"] is None),
                scoped_matched_queries=scoped_matched_queries, rows_returned=rows_returned,
                empty_answerable=empty_answerable, empty_no_answer=empty_no_answer,
                reply_tokens_mean=round(statistics.mean(tokens), 1) if tokens else 0,
                reply_tokens_max=max(tokens) if tokens else 0, replies=tokens, correct_matches=matches,
            )
        index_size = index_path.stat().st_size
        source_size = source_store.stat().st_size
        con.close()
        # The acceptance is a measurement against 0.6.1, so a binary whose
        # version cannot be read is reported as unattributed rather than given an
        # empty version that reads like a successful identification.
        version_text, version_error = read_version(binary)
        report = dict(
            binary=dict(
                path=str(binary),
                version=version_text,
                version_error=version_error,
            ),
            corpus=baseline["corpus"],
            search=baseline["search"],
            baseline=dict(
                queries=len(baseline["rows"]), no_answer=len(baseline["no_answer"]),
                weak_queries=len(weak_queries), weak_no_answer=len(weak_no_answer),
                weak_already_correct=sum(1 for row in weak_queries if row["rank"] is not None),
                empty_queries=sum(1 for row in baseline["rows"] if row["results"] == 0),
                answered_no_answer=sum(1 for row in baseline["no_answer"] if row["results"]),
                confident_no_answer=sum(
                    1 for row in baseline["no_answer"] if row["results"] and row["caveat"] is False
                ),
                missing_kinds=dict(sorted(Counter(row["kind"] for row in weak_queries if row["rank"] is None).items())),
                missing_queries=sum(1 for row in weak_queries if row["rank"] is None),
                query_kinds=sorted({row["kind"] for row in baseline["rows"]}),
                caveat_unreadable_queries=unreadable_caveats(baseline["rows"]),
                caveat_unreadable_no_answer=unreadable_caveats(baseline["no_answer"]),
            ),
            fallback=fallback,
            tokens=dict(unit=unit, excerpts_per_reply=TOP_EXCERPTS, excerpt_bytes=EXCERPT_BYTES),
            method=dict(
                query="all words, deduplicated, joined with OR (the fallback's best case); the product's query builder is not used",
                threshold="none: any BM25 row counts as returned, so the no-answer figures are the fallback's most generous",
                indexed="user and assistant `text` blocks only; tool_use, tool_result, thinking and image blocks are not",
                privacy="<private> spans and the invisible/bidirectional ranges are stripped; credential redaction does not "
                        "exist in the product (#735 measured pattern detection as too false-positive-heavy to ship)",
                excerpts=f"snippet() of {SNIPPET_TOKENS} tokens, then capped at {EXCERPT_BYTES} bytes",
            ),
            index=dict(
                db_bytes=index_size, text_bytes=index_stats["text_bytes"],
                transcripts_scanned=index_stats["transcripts"],
                transcripts_with_messages=index_stats["transcripts_with_messages"],
                sessions=index_stats["sessions"], messages=index_stats["messages"],
                project_dirs=index_stats["projects"], cwds=len(index_stats["cwds"]),
                skipped_lines=index_stats["skipped_lines"],
                leteo_store_bytes=source_size, leteo_store_wal_pending=os.path.exists(str(store) + "-wal"),
                transcripts_source_bytes=directory_bytes(transcripts),
            ),
            sampling=dict(
                projects_indexed=len(chosen), projects_available=len(available),
                sampled=len(chosen) < len(available), bytes_indexed=sum(directory_bytes(path) for path in chosen),
            ),
            elapsed_seconds=round(time.time() - started, 1),
        )
        report["domain"] = domain_state(
            baseline["projects"],
            index_stats["cwds"],
            index_stats["text_bytes"],
            fallback["unscoped"]["no_answer_answered_any_row"],
            len(weak_no_answer),
        )
        report["verdict"] = verdict(report)
        print_table(report)
        print("\nJSON:")
        print(json.dumps(report, indent=2, ensure_ascii=False))
        return report
    finally:
        if keep_work:
            print(f"\nwork tree kept at {work}", file=sys.stderr)
        else:
            shutil.rmtree(work, ignore_errors=True)


def verdict(report):
    """The call the numbers support, with the reason, derived and not narrated."""
    reasons = []
    unscoped = report["fallback"]["unscoped"]
    new_correct = unscoped["newly_correct"]
    new_answered = unscoped["no_answer_newly_answered"]
    index = report["index"]
    cost = (
        f"{index['db_bytes']:,} bytes of index for {index['text_bytes']:,} text bytes; "
        f"{unscoped['reply_tokens_mean']} {report['tokens']['unit']} per fallback reply on average"
    )
    if new_answered > 0:
        call = "drop"
        reasons.append(
            f"the fallback gains {new_correct} correct answer(s) and answers {new_answered} unanswerable "
            f"question(s) that memory had left empty; the rule that a recall gain never costs precision makes "
            f"that a loss, and it returned rows for {unscoped['no_answer_answered_any_row']} of the weak ones"
        )
    elif new_correct == 0:
        call = "drop (uninformative)"
        reasons.append(
            "no correct answer is gained and no unanswerable question is answered, so the fallback buys nothing "
            "at index cost"
        )
    else:
        call = "build candidate"
        reasons.append(f"{new_correct} correct answer(s) gained and no unanswerable question answered")
    if report["domain"]["structurally_zero"]:
        reasons.append(
            "the scoped half is structurally zero on this machine: the corpus projects have no transcript directory"
        )
    if new_correct == 0 and not report["domain"]["structurally_zero"]:
        reasons.append(
            "the zero is measured with an unscoped OR search over every indexed message, which is the fallback's best case"
        )
    if not report["domain"]["recall_transfers"]:
        reasons.append(
            "the recall half is not transferable: the question set and the transcripts are from different projects, "
            "so this measures cost and keyword-matching precision, not how much a same-project deployment would recall"
        )
    if report["binary"].get("version") is None:
        reasons.append(
            "the binary's version could not be read "
            f"({report['binary'].get('version_error')}), so this run is not attributable to 0.6.1"
        )
    reasons.append(cost)
    return dict(call=call, reasons=reasons)


def print_table(report):
    base, fallback, index = report["baseline"], report["fallback"], report["index"]
    version = report["binary"]["version"] or f"unreadable version ({report['binary']['version_error']})"
    print(f"binary: {version}  ({report['binary']['path']})")
    print(f"search measured: {search_config.describe(report['search'])}")
    print(
        f"corpus ({report['corpus']}): {base['queries']} queries, {base['no_answer']} no-answer questions; "
        f"weak set {base['weak_queries']} queries + {base['weak_no_answer']} no-answer; "
        f"{fallback['unscoped']['candidates']} of the weak queries had no target in memory's reply"
    )
    print(
        f"baseline: {base['empty_queries']} empty queries, "
        f"{base['answered_no_answer']}/{base['no_answer']} no-answer answered "
        f"({base['confident_no_answer']} with no caveat); "
        f"{base['missing_queries']} weak queries had no target at all {base['missing_kinds']}; "
        f"{base['caveat_unreadable_queries'] + base['caveat_unreadable_no_answer']} replies with an unreadable caveat"
    )
    print(f"\n{'':28}{'scoped':>10}{'unscoped':>10}")
    for label, key in (
        ("newly correct", "newly_correct"),
        ("rare-word hit (loose)", "rare_word_correct"),
        ("no-answer answered", "no_answer_answered_any_row"),
        ("no-answer newly answered", "no_answer_newly_answered"),
        ("fallback rows returned", "rows_returned"),
        ("empty, answerable", "empty_answerable"),
        ("empty, unanswerable", "empty_no_answer"),
        ("reply tokens, mean", "reply_tokens_mean"),
        ("reply tokens, max", "reply_tokens_max"),
    ):
        print(f"{label:28}{fallback['scoped'][key]:>10}{fallback['unscoped'][key]:>10}")
    print(f"\ntokens: {report['tokens']['unit']}; reply shape = "
          f"{report['tokens']['excerpts_per_reply']} excerpts, {report['tokens']['excerpt_bytes']} bytes each")
    print(
        f"index: {index['db_bytes']:,} bytes for {index['text_bytes']:,} text bytes; "
        f"{index['transcripts_with_messages']}/{index['transcripts_scanned']} transcripts, "
        f"{index['sessions']} sessions, {index['messages']:,} messages, {index['project_dirs']} projects, "
        f"{index['skipped_lines']} unreadable lines skipped"
    )
    print(
        f"Leteo store copy: {index['leteo_store_bytes']:,} bytes"
        + (" (a -wal file was pending, so the backup may differ from the files on disk)" if index["leteo_store_wal_pending"] else "")
    )
    print(
        f"transcripts indexed: {report['sampling']['projects_indexed']}/{report['sampling']['projects_available']} project dirs"
        + (" (sampled)" if report["sampling"]["sampled"] else " (all)")
        + f"; source tree {index['transcripts_source_bytes']:,} bytes"
    )
    print(f"domain: working directories matching a corpus project = {len(report['domain']['scoped_matched_projects'])}")
    print(f"verdict: {report['verdict']['call']}")
    for reason in report["verdict"]["reasons"]:
        print(f"  - {reason}")


def parser():
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    p.add_argument("--leteo-bin", default=os.environ.get("LETEO_BIN", "leteo"))
    p.add_argument("--transcripts", default=str(TRANSCRIPTS), help="Claude Code projects directory")
    p.add_argument("--store", default=str(REAL_STORE), help="a Leteo store; copied, never opened for writing")
    p.add_argument("--sample-projects", type=int, default=0,
                   help="index the N largest transcript project directories instead of all; the result says so")
    p.add_argument("--corpus", choices=("comparison", "ratchet"), default="comparison",
                   help="the question set: the held-out comparison corpus (56 queries, 16 no-answer) "
                        "or the ratchet tuning corpus (125 queries, 27 no-answer)")
    p.add_argument("--keep-work", action="store_true", help="leave the temporary copies for inspection")
    return p


def main(argv=None):
    args = parser().parse_args(argv)
    binary = pathlib.Path(args.leteo_bin).resolve() if os.sep in args.leteo_bin else pathlib.Path(args.leteo_bin)
    try:
        run(binary, pathlib.Path(args.transcripts), pathlib.Path(args.store),
            args.sample_projects, args.keep_work, args.corpus)
    except (CannotRun, search_config.CannotRead, OSError, RuntimeError, KeyError, ValueError, sqlite3.Error) as error:
        print(f"transcript_fallback could not run: {type(error).__name__}: {error}")
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
