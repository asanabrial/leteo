#!/usr/bin/env python3
"""How much of what a session later searched for the session-opening block
already named, and what the alternatives would cost.

The block is the markdown `leteo hook session-start` writes, and the signal is
the top-ranked `mem_search` result for each real prompt of a sampled session,
against a copy of the store cut back to that prompt's time. The four candidates
are the shipped block, the newest ten titles, pinned titles plus the previous
session's, and the titles a session's first prompt would have chosen.

    python3 tools/memory-bench/opening_coverage.py --store ~/.leteo/leteo.db \\
        --bin target/release/leteo --sample 300 --seed 519 --json run.json

The store is copied with SQLite's backup API under `mode=ro`, and every hook and
search runs with HOME and its data directory inside that temporary directory;
`~/.leteo` is never opened. The cut is `session_cost.cut_store_to`, the replay's
own: it removes observations and relations that did not exist yet, newest first
over one working copy, but not sessions, prompts or a session's summary column.
The memory list is cut correctly, which is what coverage scores; section sizes
are reported separately so the difference is visible rather than folded in.

The per-prompt rows keep their prompt-time choices for the original report. A
paired session view additionally freezes every alternative at the session's
first prompt, charges each opening once per session, and compares later-prompt
targets against the observed opening and the alternatives on the same rows,
reporting retained, lost, gained and missed counts by project.
"""

import argparse
import json
import os
import pathlib
import random
import re
import sqlite3
import statistics
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import search_config  # noqa: E402
import session_cost as sc  # noqa: E402

BLOCK_START = "## Memory from Previous Sessions"
ALSO_START = "### Also remembered — fetch with mem_get_observation"
VERDICT_START = "## Waiting on a verdict"
ENTRY = re.compile(r"^- #(\d+) \[", re.M)
SESSION_SUMMARY = "session_summary"
# The block's own bound on a title, read from `src/memory/normalize.rs`. A
# second copy is the defect rule 3 names; the test that pins it reads the Rust
# constant rather than trusting this one, so drift fails instead of measuring a
# rendering the block never prints.
TITLE_CHARS = 140
# `mem_search` publishes a maximum of twenty rows (`src/mcp/params.rs`); thirty
# cannot be requested, so the first-prompt alternative is measured at the
# largest page the tool can answer.
FIRST_PROMPT_LIMIT = 20
SESSION_CHOICES = (
    ("thirty", "v1"),
    ("ten", "v2"),
    ("pinned_last_session", "v3"),
    ("first_prompt", "v4"),
)
RECENCY = (10, 20, 30, 50, 80)
# `created_at` is a canonical `YYYY-MM-DD HH:MM:SS` string and every query here
# compares it lexically, so these sort after any real value. They are sentinels,
# not dates: `NO_MEMORY` after every year, `AFTER_EVERYTHING` after every
# timestamp.
NO_MEMORY = "9999"
AFTER_EVERYTHING = "9999-12-31 23:59:59"


# --- rendering, shared with the Rust block ----------------------------------

def truncate_words(value, max_chars=TITLE_CHARS):
    """`normalize::truncate_words`: fold whitespace, then cut on a word.

    Read off the block rather than approximated, because the byte figures are
    the second half of the comparison and a different cut is a different size.
    """
    folded = " ".join(value.split())
    if len(folded) <= max_chars:
        return folded
    marker = "..."
    if max_chars <= len(marker):
        return folded[:max_chars]
    head = folded[: max_chars - len(marker)]
    cut = head
    last = None
    for index, char in enumerate(head):
        if char.isspace():
            last = index
    if last is not None and head[:last].strip():
        cut = head[:last]
    return cut.rstrip(" ,;:-") + marker


def render_entries(entries):
    """The `- #id [kind] title` lines the Also-remembered section prints."""
    if not entries:
        return ""
    return "".join(
        f"- #{entry['id']} [{entry['kind']}] {truncate_words(entry['title'])}\n"
        for entry in entries
    )


def _section(text, heading):
    """One section, from its heading to the next heading or the end."""
    at = text.find(heading)
    if at < 0:
        return ""
    rest = text[at + len(heading):]
    ends = [found for found in (rest.find("\n### "), rest.find("\n## ")) if found >= 0]
    return text[at:at + len(heading) + (min(ends) if ends else len(rest))]


def also_ids(text):
    """The ids the Also-remembered section names, and no others."""
    return [int(found) for found in ENTRY.findall(_section(text, ALSO_START))]


def split_block(text):
    """The directive, the block, its Also-remembered section and the verdict.

    Returned apart because the issue measures them apart: the titles are the
    largest section and the directive and the verdicts are the ones a change to
    the titles does not touch. A section that is absent is the empty string, and
    an empty project is a block with no marker rather than a parse failure.
    """
    at = text.find(BLOCK_START)
    directive = text[:at].rstrip() if at >= 0 else ""
    body = text[at:] if at >= 0 else ""
    verdict_at = body.find(VERDICT_START)
    verdict = body[verdict_at:] if verdict_at >= 0 else ""
    block = body[:verdict_at] if verdict_at >= 0 else body
    return {
        "directive": directive,
        "block": block,
        "also": _section(block, ALSO_START),
        "verdict": verdict,
    }


def bytes_of(text):
    return len(text.encode("utf-8"))


def _default_model():
    """The checkout's model, so a rerun measures the shipped search."""
    found = HERE.parents[1] / "assets" / "model"
    return str(found) if found.is_dir() else None


# --- what the copy held at a prompt's time ----------------------------------

def superseded_by(observation, when):
    """Whether a live supersedes relation hid this memory at `when`.

    A verdict recorded today did not hide a memory at a prompt from last month,
    and the cut removes a relation whose `updated_at` is at or after the prompt.
    """
    return any(
        relation["relation_created"] < when
        and relation["relation_updated"] < when
        and relation["source_created"] < when
        and (relation["source_deleted"] is None or relation["source_deleted"] >= when)
        for relation in observation["superseded"]
    )


def live(observation, when):
    """A memory the block's memory list could name at `when`.

    Deleted, session summaries and a memory superseded by a live one are out;
    scope is not narrowed, because the session-start hook passes `None`.
    """
    return (
        observation["deleted_at"] is None
        and observation["created_at"] < when
        and observation["kind"] != SESSION_SUMMARY
        and not superseded_by(observation, when)
    )


def _recent(observations, project, when, limit, want_pinned):
    rows = [
        observation
        for observation in observations
        if observation["project"] == project
        and observation["pinned"] == want_pinned
        and live(observation, when)
    ]
    rows.sort(key=lambda observation: (observation["created_at"], observation["id"]), reverse=True)
    return rows[:limit]


def newest(observations, project, when, limit):
    return _recent(observations, project, when, limit, False)


def pinned(observations, project, when, limit):
    return _recent(observations, project, when, limit, True)


def session_first_memory(observations):
    """The earliest live memory each (session, project) wrote.

    Built once: asking it by scanning the store per session per prompt compares
    sessions x observations x prompts.
    """
    first = {}
    for observation in observations:
        if observation["deleted_at"] is not None:
            continue
        key = (observation["session_id"], observation["project"])
        if key not in first or observation["created_at"] < first[key]:
            first[key] = observation["created_at"]
    return first


def previous_session(sessions, prompt, first_memory):
    """The last session before this one that had written a memory by then.

    A row that started and saved nothing is skipped, as `recent_sessions` skips
    it; `None` on the sample's earliest session, where pinned titles stand alone.
    """
    own = sessions.get(prompt["session_id"])
    if own is None:
        return None
    candidates = [
        session
        for session in sessions.values()
        if session["project"] == prompt["project"]
        and session["id"] != prompt["session_id"]
        and session["started_at"] < own["started_at"]
    ]
    for session in sorted(candidates, key=lambda item: (item["started_at"], item["id"]), reverse=True):
        if first_memory.get((session["id"], prompt["project"]), NO_MEMORY) < prompt["created_at"]:
            return session["id"]
    return None


def previous_memories(observations, sessions, prompt, first_memory):
    session = previous_session(sessions, prompt, first_memory)
    if session is None:
        return []
    rows = [
        observation
        for observation in observations
        if observation["session_id"] == session
        and observation["project"] == prompt["project"]
        and live(observation, prompt["created_at"])
    ]
    rows.sort(key=lambda observation: (observation["created_at"], observation["id"]), reverse=True)
    return rows


def last_session_variant(observations, sessions, prompt, first_memory, pinned_limit=30):
    # The block caps pinned titles at the same count as the recent ones, and 30
    # is `ContextSize::Full.memories()`, the default this comparison is against.
    chosen = pinned(observations, prompt["project"], prompt["created_at"], pinned_limit)
    seen = {observation["id"] for observation in chosen}
    chosen.extend(
        observation
        for observation in previous_memories(observations, sessions, prompt, first_memory)
        if observation["id"] not in seen
    )
    return chosen


# --- the sample -------------------------------------------------------------

def read_rows(database):
    """Prompts, sessions and observations as rows the measurement can filter.

    Read once before the first cut, superseded relations included, because the
    cut removes them and a filter asked later would answer about another store.
    """
    connection = sqlite3.connect(f"file:{database}?mode=ro", uri=True)
    connection.row_factory = sqlite3.Row
    prompts = [
        dict(row, project=row["project"] or "")
        for row in connection.execute(
            "SELECT id, session_id, project, content, created_at FROM prompts ORDER BY id"
        )
    ]
    sessions = {
        row["id"]: dict(row)
        for row in connection.execute("SELECT id, project, started_at FROM sessions")
    }
    superseded = {}
    for row in connection.execute(
        "SELECT r.target_id, r.created_at AS relation_created, "
        "       r.updated_at AS relation_updated, s.created_at AS source_created, "
        "       s.deleted_at AS source_deleted "
        "FROM memory_relations r JOIN observations s ON s.sync_id = r.source_id "
        "WHERE r.judgment_status = 'judged' AND r.relation = 'supersedes'"
    ):
        superseded.setdefault(row["target_id"], []).append(dict(row))
    observations = []
    for row in connection.execute(
        "SELECT id, sync_id, session_id, project, type, title, created_at, deleted_at, pinned "
        "FROM observations"
    ):
        observation = dict(row, project=row["project"] or "", kind=row["type"],
                           pinned=bool(row["pinned"]), superseded=superseded.get(row["sync_id"], []))
        del observation["type"]
        observations.append(observation)
    connection.close()
    return prompts, sessions, observations


def largest_projects(observations, limit):
    counts = {}
    for observation in observations:
        if observation["deleted_at"] is None and observation["kind"] != SESSION_SUMMARY:
            counts[observation["project"]] = counts.get(observation["project"], 0) + 1
    ordered = sorted(counts.items(), key=lambda item: (-item[1], item[0]))
    return [project for project, _ in ordered[:limit]]


def eligible_sessions(prompts, observations):
    """Sessions whose project had a memory written before its first prompt.

    Project-wide, not session-wide: the block is scoped to a project, so the
    question a sampled prompt must have an answer to is whether that project
    held anything by then, not whether this session had already saved.
    """
    first = {}
    for prompt in prompts:
        current = first.get(prompt["session_id"])
        if current is None or (prompt["created_at"], prompt["id"]) < (
            current["created_at"],
            current["id"],
        ):
            first[prompt["session_id"]] = prompt
    earliest = {}
    for observation in observations:
        if observation["deleted_at"] is not None:
            continue
        key = observation["project"]
        if key not in earliest or observation["created_at"] < earliest[key]:
            earliest[key] = observation["created_at"]
    return {
        session
        for session, prompt in first.items()
        if earliest.get(prompt["project"], NO_MEMORY) < prompt["created_at"]
    }


def sample_prompts(prompts, observations, sample, seed, projects, per_session):
    """A deterministic sample of sessions, spread over the largest projects.

    Sessions are shuffled per project and taken round-robin, so one project
    cannot fill the sample. Each contributes its first prompt (the first-prompt
    alternative needs it) plus up to `per_session - 1` others.
    """
    chosen_projects = largest_projects(observations, projects)
    eligible = eligible_sessions(prompts, observations)
    by_project = {}
    for project in chosen_projects:
        found = sorted(
            {
                prompt["session_id"]
                for prompt in prompts
                if prompt["project"] == project and prompt["session_id"] in eligible
            }
        )
        random.Random(f"{seed}:{project}").shuffle(found)
        by_project[project] = found
    grouped = {}
    for prompt in prompts:
        grouped.setdefault(prompt["session_id"], []).append(prompt)
    positions = {project: 0 for project in chosen_projects}
    selected = []
    rng = random.Random(f"{seed}:prompts")
    while len(selected) < sample:
        progressed = False
        for project in chosen_projects:
            if len(selected) >= sample:
                break
            sessions = by_project[project]
            if positions[project] >= len(sessions):
                continue
            session = sessions[positions[project]]
            positions[project] += 1
            progressed = True
            rows = sorted(grouped[session], key=lambda prompt: (prompt["created_at"], prompt["id"]))
            head, rest = rows[0], rows[1:]
            rng.shuffle(rest)
            picked = [head] + rest[: max(0, per_session - 1)]
            picked.sort(key=lambda prompt: (prompt["created_at"], prompt["id"]))
            picked = picked[: sample - len(selected)]
            for prompt in picked:
                prompt = dict(prompt)
                prompt["is_first"] = prompt["id"] == head["id"]
                selected.append(prompt)
        if not progressed:
            break
    return {
        "seed": seed,
        "requested": sample,
        "projects": chosen_projects,
        "prompts": selected,
        "sessions": len({prompt["session_id"] for prompt in selected}),
    }


# --- measurement ------------------------------------------------------------

def measure(sample, sessions, observations, block_of, target_of):
    """One row per sampled prompt; the callables own the time cut and the store.

    The first-prompt choices are searched at that prompt's own cut and attached
    afterwards: it is the session's oldest prompt and is walked last.
    """
    first_choices = {}
    first_unknown = set()
    first_memory = session_first_memory(observations)
    by_id = {observation["id"]: observation for observation in observations}
    rows = []
    for prompt in sorted(
        sample["prompts"], key=lambda item: (item["created_at"], item["id"]), reverse=True
    ):
        text = block_of(prompt)
        found = target_of(prompt, 1)
        results = found["results"]
        if prompt["is_first"]:
            search = target_of(prompt, FIRST_PROMPT_LIMIT)
            if search["error"] is None:
                first_choices[prompt["session_id"]] = search["results"]
            else:
                # A session whose first search failed has no first-prompt
                # choice. Its later prompts are unknown for this alternative,
                # never a measured miss.
                first_unknown.add(prompt["session_id"])
        row = {
            "prompt_id": prompt["id"],
            "session_id": prompt["session_id"],
            "project": prompt["project"],
            "created_at": prompt["created_at"],
            "is_first": prompt["is_first"],
            "target": results[0]["id"] if results else None,
            "results": len(results),
            "search_error": found["error"],
            "v1": also_ids(text),
            "v1_whole": bytes_of(text),
        }
        row["v1_titles_bytes"] = bytes_of(
            render_entries([by_id[oid] for oid in row["v1"] if oid in by_id])
        )
        parts = split_block(text)
        row["directive_bytes"] = bytes_of(parts["directive"])
        row["also_bytes"] = bytes_of(parts["also"])
        row["verdict_bytes"] = bytes_of(parts["verdict"])
        last = last_session_variant(observations, sessions, prompt, first_memory)
        row["v3"] = [observation["id"] for observation in last]
        row["v3_bytes"] = bytes_of(render_entries(last))
        row["v3_has_last"] = previous_session(sessions, prompt, first_memory) is not None
        row["recency"] = {}
        for count in RECENCY:
            picked = newest(observations, prompt["project"], prompt["created_at"], count)
            row["recency"][str(count)] = {
                "ids": [observation["id"] for observation in picked],
                "bytes": bytes_of(render_entries(picked)),
            }
        # One definition of the newest ten: the same recency row the curve
        # prints, not a second selection that can drift from it.
        row["v2"] = list(row["recency"]["10"]["ids"])
        row["v2_bytes"] = row["recency"]["10"]["bytes"]
        rows.append(row)
    for row in rows:
        row["v4_unknown"] = row["session_id"] in first_unknown
        choices = first_choices.get(row["session_id"], [])
        row["v4"] = [result["id"] for result in choices]
        row["v4_bytes"] = bytes_of(
            render_entries(
                [
                    {
                        "id": result["id"],
                        "kind": result.get("kind") or result.get("type", ""),
                        "title": result["title"],
                    }
                    for result in choices
                ]
            )
        )
    # Freeze each session's choices at its first prompt's cut. The per-prompt
    # fields above stay prompt-time for the old report; these frozen copies are
    # what a session actually received, so a later memory cannot enter them.
    first_rows = {}
    for row in sorted(rows, key=lambda row: (row["created_at"], row["prompt_id"])):
        first_rows.setdefault((row["project"], row["session_id"]), row)
    for row in rows:
        first = first_rows.get((row["project"], row["session_id"]))
        if first is not None:
            row["frozen"] = {name: list(first[field]) for name, field in SESSION_CHOICES}
    return rows


def check_invariants(rows):
    """The newest ten is one computation, and a report refuses to disagree.

    `v2` is derived from `recency["10"]` above; this catches an edit that puts a
    second selection back. The table is the evidence a size decision rests on,
    so a run whose ten-titles row and ten-titles curve disagree prints nothing.
    """
    for row in rows:
        if row["v2"] != row["recency"]["10"]["ids"]:
            raise SystemExit(
                f"the newest ten disagree at prompt {row.get('prompt_id')}: "
                f"{len(row['v2'])} ids versus {len(row['recency']['10']['ids'])}"
            )
        if row["v2_bytes"] != row["recency"]["10"]["bytes"]:
            raise SystemExit(f"the newest ten disagree on bytes at prompt {row.get('prompt_id')}")
        if row["v4_unknown"] and (row["v4"] or row["v4_bytes"]):
            raise SystemExit(f"an unmeasured first prompt carries a claim at prompt {row.get('prompt_id')}")


def _session_groups(rows):
    """The rows of each session, earliest prompt first and sessions sorted."""
    groups = {}
    for index, row in enumerate(rows):
        key = (row.get("project", ""), row.get("session_id"))
        groups.setdefault(key, []).append((index, row))
    ordered = []
    for members in groups.values():
        members.sort(key=lambda pair: (
            pair[1].get("created_at", "") if isinstance(pair[1].get("created_at"), str) else "",
            pair[1].get("prompt_id") if isinstance(pair[1].get("prompt_id"), int) else pair[0],
            pair[0],
        ))
        ordered.append([row for _, row in members])
    ordered.sort(key=lambda group: (str(group[0].get("project", "")), str(group[0].get("session_id", ""))))
    return ordered


def _mean_or_none(values):
    values = list(values)
    return round(statistics.mean(values), 1) if values else None


def session_view(rows):
    """Paired per-session view: choices frozen at the first prompt, paid once.

    Coverage uses later prompts only (the first prompt's own search target is a
    self-match for the first-prompt choice).  Empties, search errors and
    sessions whose first search failed are counted separately; unknown rows are
    excluded from the first-prompt denominator, never counted as misses.
    """
    groups = _session_groups(rows)
    later = scored = empty = errors = 0
    first_known = first_unknown = 0
    known_sessions = unknown_sessions = 0
    single_prompt = 0
    hits = {name: 0 for name, _ in SESSION_CHOICES}
    denominators = {name: 0 for name, _ in SESSION_CHOICES}
    pairs = {
        name: {"rows": 0, "retained": 0, "lost": 0, "gained": 0, "missed": 0}
        for name, _ in SESSION_CHOICES
    }
    session_bytes = {
        "thirty_whole": [], "thirty_titles": [], "thirty_also": [],
        "thirty_verdict": [], "thirty_directive": [],
        "ten": [], "pinned_last_session": [], "first_prompt": [],
    }
    for group in groups:
        anchor, rest = group[0], group[1:]
        if not rest:
            single_prompt += 1
        session_bytes["thirty_whole"].append(anchor.get("v1_whole", 0))
        session_bytes["thirty_titles"].append(anchor.get("v1_titles_bytes", 0))
        session_bytes["thirty_also"].append(anchor.get("also_bytes", 0))
        session_bytes["thirty_verdict"].append(anchor.get("verdict_bytes", 0))
        session_bytes["thirty_directive"].append(anchor.get("directive_bytes", 0))
        session_bytes["ten"].append(anchor.get("v2_bytes", 0))
        session_bytes["pinned_last_session"].append(anchor.get("v3_bytes", 0))
        if anchor.get("v4_unknown", False):
            unknown_sessions += 1
        else:
            known_sessions += 1
            session_bytes["first_prompt"].append(anchor.get("v4_bytes", 0))
        anchor_choices = {
            name: list(anchor[field]) for name, field in SESSION_CHOICES
        }
        later += len(rest)
        for row in rest:
            target = row.get("target")
            if row.get("search_error") is not None:
                errors += 1
                continue
            if target is None:
                empty += 1
                continue
            scored += 1
            unknown = bool(row.get("v4_unknown", False))
            if unknown:
                first_unknown += 1
            else:
                first_known += 1
            stored = row.get("frozen")
            choices = stored if isinstance(stored, dict) and all(
                name in stored for name, _ in SESSION_CHOICES
            ) else anchor_choices
            for name in ("thirty", "ten", "pinned_last_session"):
                denominators[name] += 1
                if target in choices[name]:
                    hits[name] += 1
            if not unknown:
                denominators["first_prompt"] += 1
                if target in choices["first_prompt"]:
                    hits["first_prompt"] += 1
            base = target in choices["thirty"]
            for name in ("thirty", "ten", "pinned_last_session", "first_prompt"):
                if name == "first_prompt" and unknown:
                    continue
                candidate = target in choices[name]
                pair = pairs[name]
                pair["rows"] += 1
                if base and candidate:
                    pair["retained"] += 1
                elif base:
                    pair["lost"] += 1
                elif candidate:
                    pair["gained"] += 1
                else:
                    pair["missed"] += 1
    coverage = {
        name: hits[name] / denominators[name] if denominators[name] else None
        for name, _ in SESSION_CHOICES
    }
    costs = {
        name: _mean_or_none(values) if name == "first_prompt" else mean(values)
        for name, values in session_bytes.items()
    }
    return {
        "sessions": len(groups),
        "single_prompt_sessions": single_prompt,
        "later": later,
        "scored": scored,
        "empty": empty,
        "errors": errors,
        "first_prompt_known": first_known,
        "first_prompt_unknown": first_unknown,
        "first_prompt_known_sessions": known_sessions,
        "first_prompt_unknown_sessions": unknown_sessions,
        "targets": hits,
        "denominators": denominators,
        "coverage": coverage,
        "pairs": pairs,
        "bytes": costs,
    }


def summarise(rows):
    """Coverage and bytes over the prompts that produced a target."""
    scored = [row for row in rows if row["target"] is not None and row["search_error"] is None]
    # A session whose first search failed never produced a first-prompt choice.
    # Its rows are not misses and are not in this alternative's denominator.
    known = [row for row in scored if not row["v4_unknown"]]
    first_measured = [row for row in rows if not row["v4_unknown"]]
    summary = {
        "prompts": len(rows),
        "scored": len(scored),
        "empty": sum(1 for row in rows if row["target"] is None and row["search_error"] is None),
        "errors": sum(1 for row in rows if row["search_error"] is not None),
        "first_prompt_known": len(known),
        "first_prompt_unknown": sum(1 for row in scored if row["v4_unknown"]),
        "targets": {
            "thirty": sum(row["target"] in row["v1"] for row in scored),
            "ten": sum(row["target"] in row["v2"] for row in scored),
            "pinned_last_session": sum(row["target"] in row["v3"] for row in scored),
            "first_prompt": sum(row["target"] in row["v4"] for row in known),
        },
        "bytes": {
            "thirty_whole": mean(row["v1_whole"] for row in rows),
            "thirty_titles": mean(row["v1_titles_bytes"] for row in rows),
            "thirty_also": mean(row["also_bytes"] for row in rows),
            "thirty_verdict": mean(row["verdict_bytes"] for row in rows),
            "thirty_directive": mean(row["directive_bytes"] for row in rows),
            "ten": mean(row["v2_bytes"] for row in rows),
            "pinned_last_session": mean(row["v3_bytes"] for row in rows),
            "first_prompt": mean(row["v4_bytes"] for row in first_measured),
        },
        "first_prompts": sum(row["is_first"] for row in scored),
        "last_session": sum(row.get("v3_has_last", False) for row in rows),
        "recency": {
            str(count): {
                "hits": sum(row["target"] in row["recency"][str(count)]["ids"] for row in scored),
                "bytes": mean(row["recency"][str(count)]["bytes"] for row in rows),
            }
            for count in RECENCY
        },
    }
    summary["coverage"] = {}
    for name, hits in summary["targets"].items():
        denominator = len(known) if name == "first_prompt" else len(scored)
        summary["coverage"][name] = hits / denominator if denominator else None
    nonfirst = [row for row in scored if not row["is_first"]]
    nonfirst_known = [row for row in nonfirst if not row["v4_unknown"]]
    summary["nonfirst"] = {
        "scored": len(nonfirst),
        "first_prompt_known": len(nonfirst_known),
        "first_prompt_unknown": sum(1 for row in nonfirst if row["v4_unknown"]),
        "thirty": sum(row["target"] in row["v1"] for row in nonfirst),
        "ten": sum(row["target"] in row["v2"] for row in nonfirst),
        "pinned_last_session": sum(row["target"] in row["v3"] for row in nonfirst),
        "first_prompt": sum(row["target"] in row["v4"] for row in nonfirst_known),
    }
    summary["session_view"] = session_view(rows)
    return summary


def mean(values):
    values = list(values)
    return round(statistics.mean(values), 1) if values else 0.0


def per_project(rows):
    groups = {}
    for row in rows:
        groups.setdefault(row["project"], []).append(row)
    return {project: summarise(rows) for project, rows in sorted(groups.items())}


# --- the real surfaces ------------------------------------------------------

def current_blocks(engine, projects):
    """The block each project opens with today, before any cut."""
    out = {}
    for project in projects:
        engine.cwd = engine.cwd.parent / project
        engine.cwd.mkdir(parents=True, exist_ok=True)
        stdout, _, rc, _ = engine.hook("start", sc.uuid.uuid4().hex, source="startup")
        if rc != 0:
            sys.exit(f"session-start hook exited {rc} for {project}")
        text = sc.visible_hook_text(stdout)
        parts = split_block(text)
        out[project] = {
            "whole": bytes_of(text),
            "block": bytes_of(parts["block"]),
            "also": bytes_of(parts["also"]),
            "verdict": bytes_of(parts["verdict"]),
            "directive": bytes_of(parts["directive"]),
            "titles": also_ids(text),
        }
    return out


def search_call(engine):
    """One MCP server over the working copy, and a `mem_search` for one prompt."""
    client = sc.Mcp(engine.mcp_cmd(), engine.cwd, engine.env)
    client.request(
        "initialize",
        {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "opening-coverage", "version": "0"},
        },
    )
    client.notify("notifications/initialized")

    def search(prompt, limit):
        arguments = {"query": prompt["content"], "project": prompt["project"], "limit": limit}
        try:
            text, _ = sc.call_parts(
                client.request("tools/call", {"name": "mem_search", "arguments": arguments}),
                "mem_search",
            )
        except sc.ReplyFailed as error:
            return {"results": [], "error": str(error)[:200]}
        try:
            payload = json.loads(text)
        except ValueError as error:
            return {"results": [], "error": f"not JSON: {error}"}
        return {"results": payload.get("results") or [], "error": None}

    return client, search


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--store", required=True, help="a Leteo database; copied, never opened for writing")
    parser.add_argument("--bin", default=os.environ.get("LETEO_BIN", "leteo"))
    parser.add_argument("--sample", type=int, default=300, help="prompts to score (default 300)")
    parser.add_argument("--seed", type=int, default=519, help="the sample's seed (default 519)")
    parser.add_argument("--projects", type=int, default=3, help="largest projects to sample (default 3)")
    parser.add_argument("--per-session", type=int, default=6, help="prompts taken per session (default 6)")
    parser.add_argument("--model-dir", default=os.environ.get("LETEO_MODEL_DIR") or _default_model())
    parser.add_argument("--workdir", help="where the throwaway copy goes")
    parser.add_argument("--json", help="write the result as JSON")
    args = parser.parse_args(argv)
    for name in ("bin", "model_dir"):
        value = getattr(args, name)
        if value and os.sep in value:
            setattr(args, name, str(pathlib.Path(value).resolve()))

    with tempfile.TemporaryDirectory(prefix="oc-", dir=args.workdir) as work:
        work = pathlib.Path(work)
        engine = sc.Engine(
            "leteo", args.bin, args.store, work, "opening-coverage", model_dir=args.model_dir
        )
        # Before the first cut: a doctor asked after it sees a store missing
        # most of its rows.
        search_settings = search_config.read(args.bin, engine.db, env=engine.env)
        prompts, sessions, observations = read_rows(engine.db)
        picked = sample_prompts(
            prompts, observations, args.sample, args.seed, args.projects, args.per_session
        )
        try:
            block_now = current_blocks(engine, picked["projects"])
        finally:
            engine.refuse_failed_measurement()
        for project, numbers in block_now.items():
            newest_ids = {
                observation["id"]
                for observation in newest(observations, project, AFTER_EVERYTHING, 30)
            }
            numbers["overlap30"] = len(set(numbers["titles"]) & newest_ids)
        client, search = search_call(engine)

        def cut(prompt):
            sc.cut_store_to(engine.db, prompt["created_at"])

        def block_of(prompt):
            cut(prompt)
            engine.cwd = engine.cwd.parent / prompt["project"]
            engine.cwd.mkdir(parents=True, exist_ok=True)
            stdout, _, rc, _ = engine.hook(
                "start", f"oc-{prompt['id']}", source="startup"
            )
            if rc != 0:
                engine.refuse_failed_measurement()
            return sc.visible_hook_text(stdout)

        rows = measure(picked, sessions, observations, block_of, search)
        check_invariants(rows)
        client.close()
        engine.refuse_failed_measurement()

    report = {
        "store": str(pathlib.Path(args.store).expanduser()),
        "seed": picked["seed"],
        "requested": picked["requested"],
        "projects": picked["projects"],
        "sessions": picked["sessions"],
        "prompts": len(rows),
        "per_session": args.per_session,
        "first_prompt_limit": FIRST_PROMPT_LIMIT,
        "search": search_settings,
        "current": block_now,
        "overall": summarise(rows),
        "by_project": per_project(rows),
        "rows": rows,
    }
    print_report(report)
    if args.json:
        pathlib.Path(args.json).write_text(json.dumps(report, indent=2, ensure_ascii=False))
    return report


def print_report(report):
    overall = report["overall"]
    search = report["search"]
    print(
        f"\nOpening block coverage — {report['prompts']} prompts from "
        f"{report['sessions']} sessions, {report['projects']}, seed {report['seed']}."
    )
    print(f"Search: {search_config.describe(search)}")
    print(
        "Target: the top-ranked mem_search result for each prompt, against the store "
        "cut to that prompt's time. Empty searches are not hits and are excluded below; "
        "the reply carries no scores, so a tie at the top cannot be observed."
    )
    print("\nCurrent block, before any cut (bytes):")
    print(f"  {'project':<24}{'whole':>8}{'block':>8}{'also':>8}{'verdict':>9}"
          f"{'directive':>11}{'titles':>8}{'of 30':>7}")
    for project, numbers in report["current"].items():
        print(
            f"  {project:<24}{numbers['whole']:>8,}{numbers['block']:>8,}{numbers['also']:>8,}"
            f"{numbers['verdict']:>9,}{numbers['directive']:>11,}{len(numbers['titles']):>8}"
            f"{numbers['overlap30']:>7}"
        )
    print("\nCoverage and bytes per prompt:")
    header = (
        f"  {'':<24}{'scored':>7}{'empty':>6}{'fp_unk':>7}{'30':>7}{'10':>7}{'pin+last':>10}"
        f"{'1st prompt':>11}{'B30blk':>8}{'B30ttl':>8}{'B10':>8}{'Bpin':>8}{'B1st':>8}"
    )
    print(header)
    for label, summary in [("overall", overall), *report["by_project"].items()]:
        print(
            f"  {label:<24}{summary['scored']:>7}{summary['empty']:>6}"
            f"{summary['first_prompt_unknown']:>7}"
            f"{percent(summary['coverage']['thirty']):>7}{percent(summary['coverage']['ten']):>7}"
            f"{percent(summary['coverage']['pinned_last_session']):>10}"
            f"{percent(summary['coverage']['first_prompt']):>11}"
            f"{summary['bytes']['thirty_whole']:>8,.0f}{summary['bytes']['thirty_titles']:>8,.0f}"
            f"{summary['bytes']['ten']:>8,.0f}"
            f"{summary['bytes']['pinned_last_session']:>8,.0f}{summary['bytes']['first_prompt']:>8,.0f}"
        )
    print(
        "\nB30blk is the whole session-start block; B30ttl, B10, Bpin and B1st are the "
        "title lines, in the block's own `- #id [kind] title` shape, so the byte deltas "
        "compare like with like. fp_unk is the rows whose session's first-prompt search "
        "failed: they are excluded from the 1st-prompt coverage and byte mean, not counted "
        "as misses."
    )
    print(
        f"Empty searches: {overall['empty']}; failed searches: {overall['errors']} "
        f"(a query over the published 8,192-byte cap is neither a hit nor an empty result)."
    )
    print(
        f"Prompt-time fragment means: block {overall['bytes']['thirty_whole']:,.0f}, "
        f"Also remembered {overall['bytes']['thirty_also']:,.0f}, "
        f"verdict {overall['bytes']['thirty_verdict']:,.0f}, "
        f"directive {overall['bytes']['thirty_directive']:,.0f}."
    )
    nonfirst = overall["nonfirst"]
    print(
        f"First-prompt prompts among the scored: {overall['first_prompts']}; excluding them "
        f"({nonfirst['scored']} prompts, {nonfirst['first_prompt_unknown']} unknown for the first prompt), "
        f"coverage is {percent(nonfirst['thirty'] / nonfirst['scored'] if nonfirst['scored'] else None)}"
        f" (thirty), {percent(nonfirst['ten'] / nonfirst['scored'] if nonfirst['scored'] else None)} (ten), "
        f"{percent(nonfirst['pinned_last_session'] / nonfirst['scored'] if nonfirst['scored'] else None)} (pin+last), "
        f"{percent(nonfirst['first_prompt'] / nonfirst['first_prompt_known'] if nonfirst['first_prompt_known'] else None)} (first prompt). "
        f"A prompt with a previous session that had memories: {overall['last_session']}/{overall['prompts']}."
    )
    print("\nRecency alone, by number of newest titles:")
    print(f"  {'titles':>7}{'coverage':>10}{'bytes':>10}")
    for count, numbers in overall["recency"].items():
        print(f"  {count:>7}{percent(numbers['hits'] / overall['scored'] if overall['scored'] else None):>10}"
              f"{numbers['bytes']:>10,.0f}")
    print(
        "\nSession-paired view — choices frozen at each session's first prompt and charged once per session.\n"
        "First prompt excluded from coverage; empty and errored searches have no target and are excluded "
        "from denominators; unknown first searches are excluded from the 1st-prompt denominator, never "
        "counted as misses. — means a zero denominator."
    )
    print(f"  {'':<24}{'sess':>5}{'later':>6}{'scored':>7}{'empty':>6}{'err':>5}{'unk':>5}{'known':>6}"
          f"{'30':>7}{'10':>7}{'pin+lst':>8}{'1st':>7}")
    cohorts = [("overall", overall), *report["by_project"].items()]
    for label, summary in cohorts:
        sv = summary["session_view"]
        print(f"  {label:<24}{sv['sessions']:>5}{sv['later']:>6}{sv['scored']:>7}"
              f"{sv['empty']:>6}{sv['errors']:>5}{sv['first_prompt_unknown']:>5}"
              f"{sv['first_prompt_known']:>6}"
              f"{percent(sv['coverage']['thirty']):>7}{percent(sv['coverage']['ten']):>7}"
              f"{percent(sv['coverage']['pinned_last_session']):>8}"
              f"{percent(sv['coverage']['first_prompt']):>7}")
    print("\n  Paired counts against the observed opening on those same eligible rows:")
    print(f"  {'':<24}{'choice':<18}{'rows':>6}{'retained':>9}{'lost':>6}{'gained':>7}{'missed':>7}")
    display = {"thirty": "observed opening", "ten": "newest ten",
               "pinned_last_session": "pinned+last", "first_prompt": "first prompt"}
    for label, summary in cohorts:
        sv = summary["session_view"]
        for name, _ in SESSION_CHOICES:
            pair = sv["pairs"][name]
            print(f"  {label:<24}{display[name]:<18}{pair['rows']:>6}{pair['retained']:>9}"
                  f"{pair['lost']:>6}{pair['gained']:>7}{pair['missed']:>7}")
    print("\n  Title bytes per session, charged once (whole block separate from titles):")
    print(f"  {'':<24}{'sess':>5}{'B30blk':>8}{'B30ttl':>8}{'B10':>7}{'Bpin':>7}{'B1st':>7}{'unk_sess':>9}")
    for label, summary in cohorts:
        sv = summary["session_view"]
        b = sv["bytes"]
        first = "—" if b["first_prompt"] is None else f"{b['first_prompt']:,.0f}"
        print(f"  {label:<24}{sv['sessions']:>5}{b['thirty_whole']:>8,.0f}{b['thirty_titles']:>8,.0f}"
              f"{b['ten']:>7,.0f}{b['pinned_last_session']:>7,.0f}{first:>7}"
              f"{sv['first_prompt_unknown_sessions']:>9}")
    print(
        "\nThe cut removes observations and relations only, so the sessions, prompts and "
        "verdict sections of the prompt-time block may carry later rows; the memory list "
        "is cut correctly."
    )


def percent(value):
    return "—" if value is None else f"{100 * value:.1f}%"


if __name__ == "__main__":
    main()
