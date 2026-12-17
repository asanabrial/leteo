#!/usr/bin/env python3
"""What an engine puts in the model's context over a session, and whether the
per-prompt hint speaks when it should.

Two modes, one file, because both run the shipped hooks against a copy of a
store and read what the model would read:

  Session model (default). For each engine: the session-start hook, the
  per-prompt hook over a list of prompts, the post-compaction hook, and the
  replies of mem_context, mem_save and mem_search, plus the `tools/list` input
  schemas and the server instructions. Totals are for one 20-prompt session in
  two shapes -- "upfront", where every schema is paid on every session, and
  "deferred", where the client loads schemas on demand and they cost nothing
  until used.

  Labels (--labels TSV). Replays the per-prompt hook once per hand-labelled
  prompt, in a fresh session each time, and scores it: silent on a prompt that
  needs nothing, naming a memory the labeller marked as the right one on a
  prompt that has one, the precision of every line named, and the tokens and
  bytes the hint cost.

  Paired report (--compare BEFORE.json AFTER.json). Compares two labelled
  replay JSON results by prompt ID and reports gains and losses separately,
  with counts and cost differences only -- never prompts or memory content.

  Preview follow-up (--preview-followup). A separate synthetic fixture that
  prices three previews, one preview, titles only and repeated previews omitted,
  including one real mem_get_observation when a page lacks the target's evidence
  phrase. It is not part of the session totals.

Nothing here touches the store it is given. Every store is copied into a
temporary directory with SQLite's backup API first and every engine runs with
HOME, its data directory and its Claude config pointing inside that directory.
The user's own stores are never opened for writing, and a run cannot find them
by accident because the variables that name them are removed from the
environment before the isolated ones are set.

    python3 tools/memory-bench/session_cost.py \\
        --leteo-bin target/release/leteo --leteo-store copy-of-store.db \\
        --engram-bin $(command -v engram) --engram-store engram-copy.db \\
        --engram-plugin-root path/to/engram/plugin/claude-code \\
        --project my-project

Use a Python that has `tiktoken` for token counts. Without it the figures are
bytes divided by four and say so in the output, which is a different unit and
must not be set beside a tiktoken run.
"""

import argparse
import copy
import hashlib
import importlib
import json
import math
import os
import pathlib
import re
import socket
import sqlite3
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request
import uuid

import search_config

HERE = pathlib.Path(__file__).resolve().parent
DATA = HERE / "session_cost_data"

# One 20-prompt session's tool calls, the same for both engines.
MIX = {"mem_context": 1, "mem_search": 6, "mem_save": 3}
# Engram's save nudge fires at most once per 15 minutes once the session is five
# minutes old; a 20-prompt session is assumed to see it once.
ENGRAM_NUDGES = 1

# Variables that can name a store or an endpoint. Removed from the inherited
# environment before the isolated ones are set, so a developer who exports one
# for daily use does not point a run at their own memory.
SCRUBBED = (
    "ENGRAM_DATA_DIR", "ENGRAM_PORT", "ENGRAM_URL", "ENGRAM_SOCKET", "ENGRAM_PROJECT",
    "ENGRAM_CLOUD_TOKEN", "ENGRAM_CLOUD_SERVER", "ENGRAM_CLOUD_AUTOSYNC",
    "LETEO_DATA_DIR", "LETEO_DATABASE", "LETEO_MODEL_DIR", "LETEO_TRACE_RECALL",
    "CLAUDE_CONFIG_DIR", "CLAUDE_PLUGIN_ROOT",
)


# --- counting ---------------------------------------------------------------

def make_counter():
    """(count, unit). tiktoken's cl100k_base when installed, else bytes/4."""
    try:
        import tiktoken
        enc = tiktoken.get_encoding("cl100k_base")
        return (lambda text: len(enc.encode(text or ""))), "tokens (tiktoken cl100k_base)"
    except Exception:
        return (lambda text: math.ceil(len((text or "").encode()) / 4)), "~tokens (bytes/4, tiktoken not available)"


# --- what the model reads ---------------------------------------------------

def visible_hook_text(stdout):
    """What Claude Code puts in the model's context from a hook's stdout.

    JSON output contributes hookSpecificOutput.additionalContext only
    (systemMessage is rendered to the user, not the model); plain-text stdout
    from SessionStart / UserPromptSubmit is added verbatim.
    """
    s = stdout.strip()
    if not s:
        return ""
    try:
        obj = json.loads(s)
    except ValueError:
        return stdout
    if not isinstance(obj, dict):
        return stdout
    return (obj.get("hookSpecificOutput") or {}).get("additionalContext") or ""


class ReplyFailed(RuntimeError):
    """A tool call answered with an error, so there is no measurement to take.

    Counted as a reply, a refused `mem_save` reads as a save that cost almost
    nothing, and an error body reads as the size of an answer. Both flatter the
    engine that produced them.
    """


def call_parts(resp, tool):
    """What a tools/call result carries: (text, structured content).

    Two forms, counted apart: a client hands the model the text blocks, and a
    server that also sends `structuredContent` has that read too — as JSON. A
    change that moved a duplicate out of the text and into the structure used to
    read as no change at all, or, when only the text was counted, as a saving of
    everything it moved.
    """
    res = resp.get("result") or {}
    if res.get("isError"):
        said = "".join(c.get("text", "") for c in res.get("content", []) if c.get("type") == "text")
        raise ReplyFailed(f"{tool} answered with an error: {said.strip()[:200] or 'no message'}")
    parts = [c.get("text", "") for c in res.get("content", []) if c.get("type") == "text"]
    if not parts and "error" in resp:
        raise ReplyFailed(f"{tool} answered with a JSON-RPC error: {json.dumps(resp['error'])[:200]}")
    structured = res.get("structuredContent")
    return "\n".join(parts), ("" if structured is None else json.dumps(structured, ensure_ascii=False))


def model_visible_tool(tool):
    """A tool as the model sees it in its tool list.

    `outputSchema` is left out: a client sends the model a tool's name,
    description and input schema, and a reply's structured content is not
    described to it by the output schema. Counting it overstated Leteo's fixed
    cost by several times, because the output schemas are most of the bytes in
    `tools/list`.
    """
    return {"name": tool["name"], "description": tool.get("description", ""),
            "inputSchema": tool.get("inputSchema", {})}


def p90(xs):
    s = sorted(xs)
    return s[math.ceil(0.9 * len(s)) - 1]


def read_lines(path):
    return [l for l in pathlib.Path(path).read_text().splitlines() if l.strip()]


# --- isolation --------------------------------------------------------------

def copy_store(src, dst):
    """Copy `src` to `dst` with the backup API. `src` is opened read-only.

    A plain file copy of a store in WAL mode loses whatever is still in the
    -wal file, and copying it while another process writes can tear it. The
    backup API reads one consistent snapshot, and `mode=ro` means this tool
    could not write the original even by mistake.
    """
    src = pathlib.Path(src).expanduser().resolve()
    if not src.is_file():
        sys.exit(f"store not found: {src}")
    try:
        ro = sqlite3.connect(f"file:{src}?mode=ro", uri=True)
        out = sqlite3.connect(dst)
        with out:
            ro.backup(out)
        out.close()
        ro.close()
    except sqlite3.Error as e:
        sys.exit(f"could not copy {src} read-only: {e}. A WAL store whose -shm file is missing "
                 "cannot be opened read-only; copy it with `sqlite3 FILE \".backup COPY\"` first.")


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def base_env(home, extra_path=()):
    env = {k: v for k, v in os.environ.items() if k not in SCRUBBED}
    env["HOME"] = str(home)
    env["PATH"] = os.pathsep.join([*map(str, extra_path), env.get("PATH", "")])
    return env


class Engine:
    """One engine over its own throwaway copy of a store."""

    def __init__(self, name, binary, store, work, project, plugin_root=None, model_dir=None, settings=None):
        self.name = name
        self.bin = str(pathlib.Path(binary).resolve()) if os.sep in str(binary) else str(binary)
        self.project = project
        self.home = work / f"home-{name}"
        self.data = self.home / f".{name}"
        self.data.mkdir(parents=True)
        (self.home / ".claude").mkdir()
        # A directory named for the project, because both engines detect the
        # project from the working directory.
        # Short on purpose: the working directory is echoed in some replies
        # (Engram's search results, Leteo's save acknowledgement), so its length
        # is part of what is counted. A system temp directory under macOS is
        # three times as long as a developer's checkout path.
        self.cwd = work / name[0] / project
        self.cwd.mkdir(parents=True)
        self.plugin_root = pathlib.Path(plugin_root).resolve() if plugin_root else None
        self.server = None
        self.failures = []
        bindir = pathlib.Path(self.bin).parent if os.sep in self.bin else None
        env = base_env(self.home, [bindir] if bindir else [])
        env["CLAUDE_CONFIG_DIR"] = str(self.home / ".claude")
        if name == "leteo":
            self.db = self.data / "leteo.db"
            env["LETEO_DATA_DIR"] = str(self.data)
            env["LETEO_DATABASE"] = str(self.db)
            if model_dir:
                env["LETEO_MODEL_DIR"] = str(pathlib.Path(model_dir).resolve())
            if settings:
                (self.data / "settings.json").write_text(settings)
        else:
            self.db = self.data / "engram.db"
            self.port = free_port()
            env["ENGRAM_DATA_DIR"] = str(self.data)
            env["ENGRAM_PORT"] = str(self.port)
            env["ENGRAM_NO_UPDATE_CHECK"] = "1"
            if self.plugin_root:
                env["CLAUDE_PLUGIN_ROOT"] = str(self.plugin_root)
        self.env = env
        copy_store(store, self.db)

    def start(self):
        if self.name != "engram":
            return
        # Engram's hooks are shell scripts that talk to a running server.
        self.server = subprocess.Popen([self.bin, "serve", str(self.port)], env=self.env, cwd=self.cwd,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        url = f"http://127.0.0.1:{self.port}/health"
        for _ in range(100):
            try:
                urllib.request.urlopen(url, timeout=1).read()
                return
            except Exception:
                time.sleep(0.1)
        sys.exit("engram serve did not come up on its private port")

    def stop(self):
        if self.server:
            self.server.terminate()
            self.server.wait()

    def hook_cmd(self, kind):
        if self.name == "leteo":
            sub = {"start": "session-start", "compact": "post-compaction", "prompt": "user-prompt-submit"}[kind]
            return [self.bin, "hook", sub]
        if not self.plugin_root:
            sys.exit("--engram-plugin-root is required to run Engram's hooks (the scripts live in its plugin, not its binary)")
        script = {"start": "session-start.sh", "compact": "post-compaction.sh", "prompt": "user-prompt-submit.sh"}[kind]
        return ["bash", str(self.plugin_root / "scripts" / script)]

    def hook(self, kind, session_id, **extra):
        body = {"session_id": session_id, "transcript_path": str(self.data / "transcript.jsonl"),
                "cwd": str(self.cwd), "hook_event_name": "UserPromptSubmit" if kind == "prompt" else "SessionStart"}
        body.update(extra)
        t0 = time.perf_counter()
        try:
            r = subprocess.run(self.hook_cmd(kind), input=json.dumps(body), capture_output=True, text=True,
                               cwd=self.cwd, env=self.env, timeout=120)
            out, err, rc = r.stdout, r.stderr, r.returncode
        except subprocess.TimeoutExpired:
            out, err, rc = "", "timed out after 120 s", -1
        if rc != 0:
            # Empty stdout from a crashed hook reads as "said nothing", which is
            # a measurement of a quiet hook, not of a broken one. Recorded here,
            # where every call passes, so no mode can forget to look.
            first = next((l for l in err.splitlines() if l.strip()), "no stderr")
            what = f"{kind} hook" + (f" on prompt {extra['prompt']!r}" if "prompt" in extra else "")
            self.failures.append(f"{self.name}: {what} exited {rc}: {first}")
        return out, err, rc, (time.perf_counter() - t0) * 1000

    def refuse_failed_measurement(self):
        """Exit non-zero, naming each failed hook, if any hook did not exit cleanly."""
        if self.failures:
            sys.exit("measurement failed, no result printed:\n  " + "\n  ".join(self.failures))

    def mcp_cmd(self):
        return [self.bin, "mcp", "--tools=agent"]


class Mcp:
    def __init__(self, cmd, cwd, env):
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                  text=True, cwd=cwd, env=env, bufsize=1)
        self.next_id = 1

    def request(self, method, params=None):
        rid = self.next_id
        self.next_id += 1
        msg = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            msg["params"] = params
        self.p.stdin.write(json.dumps(msg) + "\n")
        self.p.stdin.flush()
        while True:
            line = self.p.stdout.readline()
            if not line:
                raise RuntimeError("MCP server closed its output")
            obj = json.loads(line)
            if obj.get("id") == rid:
                return obj

    def notify(self, method):
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": method}) + "\n")
        self.p.stdin.flush()

    def close(self):
        self.p.stdin.close()
        try:
            self.p.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.p.kill()


# --- session model ----------------------------------------------------------

def hooks_measure(eng, prompts, count, raw):
    res = {}
    sid = str(uuid.uuid4())
    so, se, rc, _ = eng.hook("start", sid, source="startup", model="claude-opus-5-5")
    vis = visible_hook_text(so)
    raw["session_start"] = vis
    res["session_start"] = count(vis)
    res["session_start_rc"] = rc

    per, ms, rows = [], [], []
    for p in prompts:
        so, se, rc, t = eng.hook("prompt", sid, prompt=p, permission_mode="default")
        vis = visible_hook_text(so)
        per.append(count(vis))
        ms.append(t)
        rows.append({"prompt": p, "rc": rc, "tokens": count(vis), "visible": vis})
    raw["prompts"] = rows
    res["prompts"] = per
    res["prompt_ms_median"] = round(statistics.median(ms)) if ms else 0

    so, se, rc, _ = eng.hook("compact", sid, source="compact", model="claude-opus-5-5")
    vis = visible_hook_text(so)
    raw["post_compaction"] = vis
    res["post_compaction"] = count(vis)
    res["session_id"] = sid

    if eng.name == "engram":
        res["nudge"] = engram_nudge(eng, sid, count, raw)
    return res


def engram_nudge(eng, sid, count, raw):
    """Trigger Engram's debounced save nudge once and count it.

    The nudge needs a session more than five minutes old, so the measured
    session is backdated by ten minutes in the throwaway copy and one more
    prompt is submitted.
    """
    c = sqlite3.connect(eng.db)
    c.execute("update sessions set started_at=datetime('now','-10 minutes') where id=?", (sid,))
    c.commit()
    c.close()
    so, _, _, _ = eng.hook("prompt", sid, prompt="ok, keep going", permission_mode="default")
    vis = visible_hook_text(so)
    raw["nudge"] = vis
    return count(vis)


def mcp_measure(eng, queries, saves, count, raw):
    m = Mcp(eng.mcp_cmd(), eng.cwd, eng.env)
    init = m.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                    "clientInfo": {"name": "claude-code", "version": "2.1.0"}})
    m.notify("notifications/initialized")
    instructions = (init.get("result") or {}).get("instructions") or ""
    tools = m.request("tools/list", {})["result"]["tools"]
    per_tool = {t["name"]: count(json.dumps(model_visible_tool(t), ensure_ascii=False)) for t in tools}
    # Reported so the correction is checkable: these bytes are in `tools/list`
    # and the model is not sent them.
    output_schema = sum(count(json.dumps(t["outputSchema"], ensure_ascii=False)) for t in tools if "outputSchema" in t)
    res = {"instructions": count(instructions), "tool_count": len(tools),
           "schema": sum(per_tool.values()), "output_schema_not_visible": output_schema,
           "per_tool": per_tool}

    def parts(tool, arguments):
        try:
            text, structured = call_parts(m.request("tools/call", {"name": tool, "arguments": arguments}), tool)
        except ReplyFailed as failure:
            # Recorded where every call passes, and refused below the loop, so a
            # failed reply cannot be printed as a cheap one.
            eng.failures.append(f"{eng.name}: {failure}")
            return "", ""
        return text, structured

    txt, structured = parts("mem_context", {})
    raw["mem_context"] = txt
    res["mem_context"] = count(txt)
    res["mem_context_structured"] = count(structured)

    search, search_structured = [], []
    raw["mem_search"] = []
    for q in queries:
        txt, structured = parts("mem_search", {"query": q})
        search.append(count(txt))
        search_structured.append(count(structured))
        raw["mem_search"].append({"query": q, "tokens": count(txt), "structured_tokens": count(structured),
                                  "text": txt})
    res["mem_search"] = search
    res["mem_search_structured"] = search_structured

    out, out_structured = [], []
    raw["mem_save"] = []
    for s in saves:
        args = dict(s, project=eng.project)
        txt, structured = parts("mem_save", args)
        out.append(count(txt))
        out_structured.append(count(structured))
        raw["mem_save"].append({"title": s["title"], "tokens": count(txt), "structured_tokens": count(structured),
                                "text": txt})
    res["mem_save"] = out
    res["mem_save_structured"] = out_structured
    m.close()
    eng.refuse_failed_measurement()
    return res


def session_row(r, engram):
    """One engine's table row and its session totals from the raw measurement."""
    h, m = r["hooks"], r["mcp"]
    prompts = h["prompts"]
    ups = sum(prompts) + (ENGRAM_NUDGES * h.get("nudge", 0) if engram else 0)
    search_mean = statistics.mean(m["mem_search"])
    save_med = statistics.median(m["mem_save"])
    # The structured form is what the model reads beside the text, so it is in
    # the totals; it is also reported on its own, because a change that moves
    # bytes from one form to the other is not a saving and a single number
    # cannot say so.
    search_structured = statistics.mean(m.get("mem_search_structured") or [0])
    save_structured = statistics.median(m.get("mem_save_structured") or [0])
    context_structured = m.get("mem_context_structured", 0)
    fixed = m["schema"] + m["instructions"]
    mix = MIX["mem_context"] * (m["mem_context"] + context_structured) \
        + MIX["mem_search"] * (search_mean + search_structured) \
        + MIX["mem_save"] * (save_med + save_structured)
    deferred = h["session_start"] + ups + h["post_compaction"] + mix
    return {
        "session_start": h["session_start"],
        "prompt_hook_session": ups,
        "prompt_hook_injected": sum(1 for x in prompts if x),
        "prompt_hook_prompts": len(prompts),
        "prompt_hook_nudge": h.get("nudge", 0) if engram else 0,
        "post_compaction": h["post_compaction"],
        "mem_context": m["mem_context"],
        "mem_save_median": save_med,
        "mem_search_mean": round(search_mean, 1),
        "mem_search_p90": p90(m["mem_search"]),
        "mem_context_structured": context_structured,
        "mem_save_structured_median": save_structured,
        "mem_search_structured_mean": round(search_structured, 1),
        "tools": m["tool_count"],
        "schema": m["schema"],
        "output_schema_not_visible": m["output_schema_not_visible"],
        "instructions": m["instructions"],
        "fixed": fixed,
        "mix": round(mix, 1),
        "total_upfront": round(deferred + fixed),
        "total_deferred": round(deferred),
    }


ROWS = (
    ("session start", "session_start"),
    ("per-prompt hook, whole session", "prompt_hook_session"),
    ("post-compaction", "post_compaction"),
    ("mem_context", "mem_context"),
    ("mem_save (median)", "mem_save_median"),
    ("mem_search (mean)", "mem_search_mean"),
    ("mem_context, structured", "mem_context_structured"),
    ("mem_save structured (median)", "mem_save_structured_median"),
    ("mem_search structured (mean)", "mem_search_structured_mean"),
    ("tools/list (input schemas)", "schema"),
    ("server instructions", "instructions"),
    ("session total, upfront", "total_upfront"),
    ("session total, deferred", "total_deferred"),
)


def print_session_table(rows, unit, search=None):
    names = list(rows)
    print(f"\nUnit: {unit}. Mix per session: {MIX['mem_context']} mem_context, "
          f"{MIX['mem_search']} mem_search, {MIX['mem_save']} mem_save.\n")
    if search is not None:
        print(f"Search measured: {search_config.describe(search)}\n")
    print("A tool reply is counted twice when it carries both forms: the text blocks the model reads, and the "
          "structured content beside them, which a client hands over as JSON. The totals include both and the "
          "three rows below the text ones are that half on its own.\n")
    print(f"{'':34}" + "".join(f"{n:>12}" for n in names) + (f"{'delta':>9}" if len(names) == 2 else ""))
    for label, key in ROWS:
        vals = [rows[n][key] for n in names]
        line = f"{label:34}" + "".join(f"{v:>12,.1f}" if key.endswith("_mean") else f"{v:>12,.0f}" for v in vals)
        if len(names) == 2 and vals[1]:
            line += f"{100 * (vals[0] / vals[1] - 1):>+8.1f}%"
        print(line)
    for n in names:
        r = rows[n]
        print(f"{n}: {r['tools']} tools; per-prompt hook spoke on {r['prompt_hook_injected']}/{r['prompt_hook_prompts']} prompts"
              + (f" (+{r['prompt_hook_nudge']} for one save nudge)" if r["prompt_hook_nudge"] else "")
              + f"; outputSchema, not model-visible: {r['output_schema_not_visible']:,}")
    if len(names) == 2:
        print(f"delta is {names[0]} against {names[1]}.")


def run_session(args, count, unit, work):
    prompts = read_lines(args.prompts)
    queries = read_lines(args.queries)
    saves = json.loads(pathlib.Path(args.saves).read_text())
    engines = []
    if args.leteo_store:
        engines.append(Engine("leteo", args.leteo_bin, args.leteo_store, work, args.project,
                              model_dir=args.model_dir, settings=args.leteo_settings))
    if args.engram_store:
        engines.append(Engine("engram", args.engram_bin, args.engram_store, work, args.project,
                              plugin_root=args.engram_plugin_root))
    if not engines:
        sys.exit("give at least one of --leteo-store and --engram-store")
    rows, versions = {}, {}
    raws = {}
    for eng in engines:
        versions[eng.name] = subprocess.run([eng.bin, "version" if eng.name == "engram" else "--version"],
                                            capture_output=True, text=True, env=eng.env).stdout.strip()
        raw = raws[eng.name] = {}
        eng.start()
        try:
            hooks = hooks_measure(eng, prompts, count, raw)
            eng.refuse_failed_measurement()
            r = {"hooks": hooks,
                 "mcp": mcp_measure(eng, queries, saves, count, raw)}
        finally:
            eng.stop()
        rows[eng.name] = session_row(r, eng.name == "engram")
        rows[eng.name]["prompt_tokens"] = r["hooks"]["prompts"]
        rows[eng.name]["prompt_ms_median"] = r["hooks"]["prompt_ms_median"]
        rows[eng.name]["per_tool"] = r["mcp"]["per_tool"]
    # Read after measuring, so a run that failed to measure says that rather
    # than something about its configuration, and before printing, so a search
    # that is not the shipped one is refused instead of published.
    search = None
    for eng in engines:
        if eng.name != "leteo":
            continue
        try:
            search = search_config.read(eng.bin, eng.db, env=eng.env)
        except search_config.CannotRead as error:
            sys.exit(f"session_cost: {error}")
        search_config.require_shipped(search, args.allow_non_default, "session_cost.py")
    print_session_table(rows, unit, search)
    print("versions: " + "; ".join(f"{k}: {v}" for k, v in versions.items()))
    if args.json:
        pathlib.Path(args.json).write_text(json.dumps(
            {"unit": unit, "search": search, "versions": versions, "mix": MIX, "rows": rows},
            indent=2, ensure_ascii=False))
    if args.raw_dir:
        d = pathlib.Path(args.raw_dir)
        d.mkdir(parents=True, exist_ok=True)
        for name, raw in raws.items():
            (d / f"{name}.json").write_text(json.dumps(raw, indent=2, ensure_ascii=False))
    return rows


# --- labels -----------------------------------------------------------------

def unescape(s):
    return s.replace("\\n", "\n").replace("\\t", "\t").replace("\\\\", "\\")


def read_labels(path):
    """Items from a TSV: id, created_at, project, source, prompt, label, best_memory_ids, ...

    Only the first seven columns are read, so a file with the analysis columns a
    labelling pass adds is accepted as it is. `source` `real` means the store is
    cut back to how it stood at `created_at` before the prompt; any other value
    replays against the store as it is.
    """
    lines = pathlib.Path(path).read_text(encoding="utf-8").splitlines()
    out = []
    for line in lines[1:]:
        if not line.strip():
            continue
        c = line.split("\t")
        if len(c) < 7:
            sys.exit(f"{path}: a row has {len(c)} columns, expected at least 7: {line[:60]!r}")
        if c[5] not in ("neutral", "related"):
            sys.exit(f"{path}: label must be neutral or related, got {c[5]!r}")
        out.append({"id": c[0], "created_at": c[1], "project": c[2], "source": c[3], "prompt": unescape(c[4]),
                    "label": c[5], "best": [int(x) for x in c[6].split(",") if x.strip()]})
    return out


def cut_store_to(db, t):
    """Delete from the working copy everything that did not exist at time `t`."""
    c = sqlite3.connect(db)
    c.execute("PRAGMA foreign_keys=OFF")
    c.execute("DELETE FROM observations WHERE created_at >= ?", (t,))
    c.execute("UPDATE observations SET deleted_at=NULL WHERE deleted_at IS NOT NULL AND deleted_at >= ?", (t,))
    c.execute("DELETE FROM memory_relations WHERE created_at >= ? OR updated_at >= ?", (t, t))
    c.commit()
    c.close()


NAMED = re.compile(r"^- #(\d+) ", re.M)

INPUT_FIELDS = ("id", "created_at", "project", "source", "prompt", "label", "best")


def input_digest(item):
    """A stable digest of the labelled-case fields that produced a replay item."""
    original = {key: item.get(key) for key in INPUT_FIELDS}
    payload = json.dumps(original, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(payload.encode("utf-8")).hexdigest()


def replay(eng, items, count):
    """Run the prompt hook once per item, a fresh session each time.

    Time-cut items are walked newest first over the one working copy, because
    cutting only removes: going forward in time would need the rows back.
    """
    timecut = sorted((i for i in items if i["source"] == "real"), key=lambda i: (i["created_at"], i["id"]), reverse=True)
    static = [i for i in items if i["source"] != "real"]
    res = []
    for it in static + timecut:
        if it["source"] == "real":
            cut_store_to(eng.db, it["created_at"])
        eng.cwd = eng.cwd.parent / it["project"]
        eng.cwd.mkdir(parents=True, exist_ok=True)
        so, se, rc, ms = eng.hook("prompt", str(uuid.uuid4()), prompt=it["prompt"], permission_mode="default")
        vis = visible_hook_text(so)
        res.append({**{k: it[k] for k in ("id", "label", "best", "source")},
                    "input_digest": input_digest(it), "rc": rc,
                    "injected": [int(x) for x in NAMED.findall(vis)], "tokens": count(vis),
                    "bytes": len(vis.encode("utf-8")), "ms": ms, "visible": vis})
    return res


def score(res):
    neutral = [r for r in res if r["label"] == "neutral"]
    related = [r for r in res if r["label"] == "related"]
    ms = sorted(r["ms"] for r in res)
    named = sum(len(set(r["injected"])) for r in res)
    named_right = sum(len(set(r["injected"]) & set(r["best"])) for r in res)
    return {
        "neutral": len(neutral),
        "neutral_silent": sum(not r["injected"] for r in neutral),
        "neutral_spoke": sum(bool(r["injected"]) for r in neutral),
        "related": len(related),
        "related_named": sum(bool(set(r["injected"]) & set(r["best"])) for r in related),
        "related_spoke_wrong": sum(bool(r["injected"]) and not set(r["injected"]) & set(r["best"]) for r in related),
        "named": named,
        "named_right": named_right,
        # `None` rather than zero when nothing was named: a silent run and one
        # that named only the wrong memories are different results, and 0.0 says
        # the second about the first. JSON keeps the distinction; the text says
        # which one it is.
        "precision": round(named_right / named, 3) if named else None,
        "tokens_neutral": sum(r["tokens"] for r in neutral),
        "tokens_total": sum(r["tokens"] for r in res),
        "bytes_neutral": sum(r["bytes"] for r in neutral),
        "bytes_total": sum(r["bytes"] for r in res),
        "hook_failures": sum(r["rc"] != 0 for r in res),
        "ms_median": round(statistics.median(ms)) if ms else 0,
        "ms_p90": round(ms[min(len(ms) - 1, int(0.9 * len(ms)))]) if ms else 0,
    }


def run_labels(args, count, unit, work):
    if not args.leteo_store:
        sys.exit("--labels needs --leteo-store: the hint under evaluation is Leteo's")
    items = read_labels(args.labels)
    if args.only:
        items = [i for i in items if (i["source"] == "real") == (args.only == "real")]
    eng = Engine("leteo", args.leteo_bin, args.leteo_store, work, args.project,
                 model_dir=args.model_dir, settings=args.leteo_settings)
    res = replay(eng, items, count)
    eng.refuse_failed_measurement()
    s = score(res)
    print(f"\nUnit: {unit}. {len(items)} labelled prompts, store copy of {args.leteo_store}\n")
    print(f"silent on neutral prompts : {s['neutral_silent']}/{s['neutral']}"
          f" (spoke on {s['neutral_spoke']})")
    print(f"named a right memory      : {s['related_named']}/{s['related']} related prompts"
          f" ({s['related_spoke_wrong']} spoke and named a wrong one)")
    if s["named"]:
        print(f"precision                 : {s['precision']} ({s['named_right']} of {s['named']} named)"
              f"; {s['named'] - s['named_right']} were not a labelled memory")
    else:
        print("precision                 : nothing named")
    print(f"tokens                    : {s['tokens_total']} total, {s['tokens_neutral']} on neutral prompts")
    print(f"bytes                     : {s['bytes_total']} total, {s['bytes_neutral']} on neutral prompts")
    print(f"hook latency              : median {s['ms_median']} ms, p90 {s['ms_p90']} ms"
          f"; non-zero exits: {s['hook_failures']}")
    if args.json:
        pathlib.Path(args.json).write_text(json.dumps({"unit": unit, "score": s, "items": res}, indent=2, ensure_ascii=False))
    return s


# --- paired labelled replays ------------------------------------------------

class ReplayError(ValueError):
    """A replay result that cannot be compared safely."""


_OUTCOME_RANK = {
    ("neutral", "silent"): 0, ("neutral", "spoke"): 1,
    ("related", "correct"): 0, ("related", "silent"): 1, ("related", "wrong"): 2,
}
_ITEM_FIELDS = ("id", "label", "best", "source", "rc", "injected", "tokens", "bytes")


def _checked_cases(report, side):
    if not isinstance(report, dict):
        raise ReplayError(f"{side} replay is not a JSON object")
    for field in ("unit", "score", "items"):
        if field not in report:
            raise ReplayError(f"{side} replay is incomplete: missing {field}")
    if not isinstance(report["unit"], str) or not report["unit"]:
        raise ReplayError(f"{side} replay has no unit")
    if not isinstance(report["score"], dict) or "hook_failures" not in report["score"]:
        raise ReplayError(f"{side} replay score is incomplete")
    if report["score"]["hook_failures"] != 0:
        raise ReplayError(f"{side} replay recorded {report['score']['hook_failures']} failed hook runs")
    if not isinstance(report["items"], list) or not report["items"]:
        raise ReplayError(f"{side} replay has no cases")
    cases = {}
    for item in report["items"]:
        if not isinstance(item, dict):
            raise ReplayError(f"{side} replay has a non-object case")
        case_id = item.get("id")
        for field in _ITEM_FIELDS:
            if field not in item:
                label = f"case {case_id!r} " if isinstance(case_id, str) and case_id else "a case "
                raise ReplayError(f"{side} replay is incomplete: {label}is missing {field}")
        if not isinstance(case_id, str) or not case_id:
            raise ReplayError(f"{side} replay has a case without a string id")
        if case_id in cases:
            raise ReplayError(f"{side} replay has duplicate case id {case_id!r}")
        digest = item.get("input_digest")
        if not isinstance(digest, str) or not digest:
            raise ReplayError(f"{side} replay case {case_id!r} lacks an input_digest; run a new --labels replay")
        if item["label"] not in ("neutral", "related"):
            raise ReplayError(f"{side} replay case {case_id!r} has unknown label {item['label']!r}")
        if not isinstance(item["source"], str):
            raise ReplayError(f"{side} replay case {case_id!r} has an invalid source")
        for field in ("best", "injected"):
            if not isinstance(item[field], list) or not all(
                    isinstance(x, int) and not isinstance(x, bool) for x in item[field]):
                raise ReplayError(f"{side} replay case {case_id!r} has an invalid {field}")
        for field in ("tokens", "bytes"):
            if not isinstance(item[field], int) or isinstance(item[field], bool) or item[field] < 0:
                raise ReplayError(f"{side} replay case {case_id!r} has an invalid {field}")
        if not isinstance(item["rc"], int) or isinstance(item["rc"], bool):
            raise ReplayError(f"{side} replay case {case_id!r} has an invalid rc")
        if item["rc"] != 0:
            raise ReplayError(f"{side} replay case {case_id!r} exited {item['rc']}; failed hook runs cannot be compared")
        cases[case_id] = item
    return cases


def case_outcome(item):
    """What a replay case did: silent/spoke on neutral; correct/wrong/silent on related."""
    injected = set(item["injected"])
    if item["label"] == "neutral":
        return "spoke" if injected else "silent"
    if not injected:
        return "silent"
    return "correct" if injected & set(item["best"]) else "wrong"


def _outcome_counts(cases):
    counts = {"neutral_silent": 0, "neutral_spoke": 0,
              "related_correct": 0, "related_wrong": 0, "related_silent": 0}
    for item in cases.values():
        counts[f"{item['label']}_{case_outcome(item)}"] += 1
    return counts


def _replay_costs(cases):
    neutral = [item for item in cases.values() if item["label"] == "neutral"]
    return {
        "tokens_total": sum(item["tokens"] for item in cases.values()),
        "tokens_neutral": sum(item["tokens"] for item in neutral),
        "bytes_total": sum(item["bytes"] for item in cases.values()),
        "bytes_neutral": sum(item["bytes"] for item in neutral),
    }


def compare_replays(before, after):
    """Compare two labelled replay results by case ID, refusing non-identical inputs."""
    left = _checked_cases(before, "before")
    right = _checked_cases(after, "after")
    if before["unit"] != after["unit"]:
        raise ReplayError(f"replays have incompatible units: {before['unit']!r} and {after['unit']!r}")
    if set(left) != set(right):
        missing = sorted(set(left) - set(right))
        extra = sorted(set(right) - set(left))
        detail = []
        if missing:
            detail.append("missing " + ", ".join(repr(case_id) for case_id in missing))
        if extra:
            detail.append("extra " + ", ".join(repr(case_id) for case_id in extra))
        raise ReplayError("replays have different case sets: " + "; ".join(detail))
    gains, losses = [], []
    for case_id in sorted(left):
        old, new = left[case_id], right[case_id]
        for field, name in (("label", "label"), ("best", "expected ids"), ("source", "source")):
            if old[field] != new[field]:
                raise ReplayError(f"case {case_id!r} changed its {name}")
        if old["input_digest"] != new["input_digest"]:
            raise ReplayError(f"case {case_id!r} changed its input fields at the same id; run both replays on the same labels")
        old_outcome, new_outcome = case_outcome(old), case_outcome(new)
        if old_outcome == new_outcome:
            continue
        change = {"id": case_id, "label": old["label"], "from": old_outcome, "to": new_outcome}
        if _OUTCOME_RANK[(old["label"], new_outcome)] < _OUTCOME_RANK[(old["label"], old_outcome)]:
            gains.append(change)
        else:
            losses.append(change)
    old_costs, new_costs = _replay_costs(left), _replay_costs(right)
    return {
        "unit": before["unit"],
        "cases": len(left),
        "counts": {"before": _outcome_counts(left), "after": _outcome_counts(right)},
        "gains": gains,
        "losses": losses,
        "unchanged": len(left) - len(gains) - len(losses),
        "cost": {key: {"before": old_costs[key], "after": new_costs[key],
                       "delta": new_costs[key] - old_costs[key]} for key in old_costs},
    }


def print_paired_report(report):
    print(f"\nPaired labelled replays: {report['cases']} identical cases, unit: {report['unit']}\n")
    for side in ("before", "after"):
        counts = report["counts"][side]
        print(f"{side:6} neutral: {counts['neutral_silent']} silent, {counts['neutral_spoke']} spoke; "
              f"related: {counts['related_correct']} correct, {counts['related_wrong']} wrong, "
              f"{counts['related_silent']} silent")
    if not report["gains"] and not report["losses"]:
        print("no changed cases")
    else:
        print(f"gains: {len(report['gains'])}")
        for change in report["gains"]:
            print(f"  {change['id']}  {change['label']}: {change['from']} -> {change['to']}")
        print(f"losses: {len(report['losses'])}")
        for change in report["losses"]:
            print(f"  {change['id']}  {change['label']}: {change['from']} -> {change['to']}")
    print(f"unchanged: {report['unchanged']}")
    print("cost differences:")
    for key in ("tokens_total", "tokens_neutral", "bytes_total", "bytes_neutral"):
        cost = report["cost"][key]
        print(f"  {key}: {cost['before']} -> {cost['after']} ({cost['delta']:+d})")


def run_compare(args):
    reports = []
    for side, path in zip(("before", "after"), args.compare):
        try:
            reports.append(json.loads(pathlib.Path(path).read_text(encoding="utf-8")))
        except (OSError, UnicodeDecodeError) as error:
            sys.exit(f"session_cost: cannot read {side} replay {path}: {error}")
        except json.JSONDecodeError as error:
            sys.exit(f"session_cost: {side} replay {path} is not valid JSON: {error}")
    try:
        report = compare_replays(*reports)
    except ReplayError as error:
        sys.exit(f"session_cost: {error}")
    print_paired_report(report)
    if args.json:
        pathlib.Path(args.json).write_text(json.dumps(report, indent=2, ensure_ascii=False))
    return report


# --- fixture ----------------------------------------------------------------

def build_fixture(args, work):
    """Write `--fixture-corpus`'s corpus to an empty Leteo store through mem_save.

    Memory ids are assigned in write order, so the labels for the chosen corpus
    can name them: `labels.example.tsv` with the comparison corpus, and
    `labels.hint.tsv` with the hint one. A test holds each file's titles to the
    ids this produces. Timestamps are then stamped to fixed values, one hour
    apart, so the time-cut rows of the example labels cut the store at a known
    place.
    """
    sys.path.insert(0, str(HERE))
    corpus = importlib.import_module(f"{args.fixture_corpus}_corpus").corpus()
    eng = Engine("leteo", args.leteo_bin, args.build_fixture_seed or empty_store(work, args.leteo_bin), work, corpus[0]["project"])
    servers = {}
    for mem in corpus:
        project = mem["project"]
        if project not in servers:
            # Project detection is by working directory, and a project the store
            # does not hold yet is refused from anywhere else.
            cwd = work / "f" / project
            cwd.mkdir(parents=True, exist_ok=True)
            m = servers[project] = Mcp(eng.mcp_cmd(), cwd, eng.env)
            m.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                     "clientInfo": {"name": "fixture", "version": "0"}})
            m.notify("notifications/initialized")
        call = {"title": mem["title"], "content": mem["content"], "type": mem["type"], "project": project}
        if mem.get("topic"):
            call["topic_key"] = mem["topic"]
        # `call_parts` raises on an error reply, which is the check the old
        # sniff for "error" in the first 200 characters was approximating.
        try:
            call_parts(servers[project].request("tools/call", {"name": "mem_save", "arguments": call}), "mem_save")
        except ReplyFailed as error:
            sys.exit(f"mem_save refused {mem['key']}: {error}")
    for m in servers.values():
        m.close()
    c = sqlite3.connect(eng.db)
    rows = c.execute("select id, title from observations order by id").fetchall()
    if [t for _, t in rows] != [m["title"] for m in corpus]:
        sys.exit("the store does not hold the corpus in write order; ids would not match the labels")
    for (i, _) in rows:
        stamp = f"2026-01-{1 + i // 24:02d} {i % 24:02d}:00:00"
        c.execute("update observations set created_at=?, updated_at=? where id=?", (stamp, stamp, i))
    c.commit()
    c.close()
    dst = pathlib.Path(args.build_fixture).resolve()
    copy_store(eng.db, dst)
    print(f"wrote {len(rows)} memories to {dst}")


def empty_store(work, binary):
    """An empty store, made by letting the binary create one."""
    seed = work / "seed.db"
    home = work / "seed-home"
    home.mkdir()
    env = base_env(home)
    env["LETEO_DATA_DIR"] = str(home)
    env["LETEO_DATABASE"] = str(seed)
    r = subprocess.run([binary, "hook", "session-start"], input="{}", capture_output=True, text=True, env=env, cwd=work)
    if not seed.exists():
        sys.exit(f"could not create an empty store with {binary}: {r.stderr.strip()[:200]}")
    return seed


# --- preview follow-up fixture ----------------------------------------------

PREVIEW_FIXTURE_PROJECT = "preview-fixture"
PREVIEW_ARMS = ("three", "one", "titles", "omit-repeated")
PREVIEW_FIXTURE_MEMORIES = (
    {"key": "row-one", "title": "Preview fixture row one",
     "content": "previewfixture previewphraseone " + "rowone filler " * 60},
    {"key": "row-two", "title": "Preview fixture row two",
     "content": "previewfixture previewphrasetwo " + "rowtwo filler " * 60},
    {"key": "row-three", "title": "Preview fixture row three",
     "content": "previewfixture " + "padding " * 60 + "latephrasethree " + "rowthree filler " * 24},
    {"key": "row-four", "title": "Preview fixture row four",
     "content": "previewfixture previewphrasefour " + "rowfour filler " * 60},
    {"key": "row-five", "title": "Preview fixture row five",
     "content": "previewfixture previewphrasefive " + "rowfive filler " * 60},
    {"key": "unrelated", "title": "Unrelated fixture memory",
     "content": "otherfixture previewphrasesix " + "unrelated filler " * 60},
)
# Every query returns the same ranked page of the five preview fixture memories,
# so the labels cover a page hit, a second row hidden by one preview, evidence
# past the 400-byte preview, evidence outside all three previews, a missing
# target and a repeated target within one simulated session.
PREVIEW_FIXTURE_LABELS = (
    {"id": "row-one", "query": "previewfixture", "target": "row-one", "evidence": "previewphraseone"},
    {"id": "row-two", "query": "previewfixture", "target": "row-two", "evidence": "previewphrasetwo"},
    {"id": "row-three-late", "query": "previewfixture", "target": "row-three", "evidence": "latephrasethree"},
    {"id": "row-four", "query": "previewfixture", "target": "row-four", "evidence": "previewphrasefour"},
    {"id": "row-five", "query": "previewfixture", "target": "row-five", "evidence": "previewphrasefive"},
    {"id": "missing", "query": "previewfixture", "target": "unrelated", "evidence": "previewphrasesix"},
    {"id": "repeated-row-one", "query": "previewfixture", "target": "row-one",
     "evidence": "previewphraseone"},
)


def preview_reply_parts(payload):
    """Serialize a page the way the server's text and structured content arrive.

    The live runner checks these bytes against `call_parts` on every real reply,
    so a serializer change fails closed instead of being counted as a saving.
    """
    return (
        json.dumps(payload, separators=(",", ":"), ensure_ascii=False),
        json.dumps(payload, ensure_ascii=False),
    )


def preview_key(payload, row):
    """What makes an earlier preview reusable: id, project, revision, caveats and text."""
    return (
        row.get("id"),
        row.get("project", payload.get("project")),
        row.get("revision_count", 1),
        json.dumps(row.get("caveats", []), sort_keys=True, ensure_ascii=False),
        row.get("content", ""),
    )


def strip_preview(row):
    row.pop("content", None)
    row.pop("content_truncated", None)


def arm_page(payload, arm, seen):
    """Turn a real search page into one arm, holding ranking and metadata fixed.

    `seen` is this simulated session's already-shown preview keys, used only by
    `omit-repeated`: a preview is omitted only when the same session already
    showed an identical one for an unchanged id, project, revision and caveats.
    """
    page = copy.deepcopy(payload)
    rows = page.get("results", [])
    if arm == "three":
        return page
    if arm == "titles":
        for row in rows:
            strip_preview(row)
        return page
    if arm == "one":
        for index, row in enumerate(rows):
            if index:
                strip_preview(row)
        return page
    if arm == "omit-repeated":
        for row in rows:
            if not row.get("content"):
                continue
            key = preview_key(page, row)
            if key in seen:
                strip_preview(row)
            else:
                seen.add(key)
        return page
    raise ValueError(f"unknown preview arm: {arm!r}")


def reply_has_evidence(text, structured, evidence):
    return evidence in text or evidence in structured


def run_preview_arm(arm, labels, search, fetch, count):
    """Replay labelled targets under one arm against real or stub MCP replies.

    `search(query)` returns the actual `(text, structured)` reply pair, and
    `fetch(id)` returns the actual pair for `mem_get_observation`. Each target
    requires its literal evidence phrase. A page without the phrase pays one
    fetch when the target id is present; evidence missing after that fetch is a
    miss, never a saving.
    """
    seen = set()
    rows = []
    for label in labels:
        raw_text, raw_structured = search(label["query"])
        payload = json.loads(raw_structured)
        page = arm_page(payload, arm, seen)
        if page == payload:
            text, structured = raw_text, raw_structured
        else:
            text, structured = preview_reply_parts(page)
        page_text, page_structured = count(text), count(structured)
        ids = [row.get("id") for row in page.get("results", [])]
        fetched = False
        fetch_text = fetch_structured = 0
        if reply_has_evidence(text, structured, label["evidence"]):
            outcome = "page"
        elif label["target"] in ids:
            fetched = True
            ftext, fstructured = fetch(label["target"])
            fetch_text, fetch_structured = count(ftext), count(fstructured)
            outcome = "fetch" if reply_has_evidence(ftext, fstructured, label["evidence"]) else "fetch-miss"
        else:
            outcome = "missing"
        rows.append({
            "id": label["id"],
            "outcome": outcome,
            "fetched": fetched,
            "page_text_cost": page_text,
            "page_structured_cost": page_structured,
            "fetch_text_cost": fetch_text,
            "fetch_structured_cost": fetch_structured,
            "text_cost": page_text + fetch_text,
            "structured_cost": page_structured + fetch_structured,
        })
    return rows


def cost_per_evidence_hit(total, hits):
    return total / hits if hits else None


def summarize_preview_arm(arm, rows):
    hits = sum(row["outcome"] in ("page", "fetch") for row in rows)
    page_hits = sum(row["outcome"] == "page" for row in rows)
    fetch_hits = sum(row["outcome"] == "fetch" for row in rows)
    page_text_cost = sum(row["page_text_cost"] for row in rows)
    page_structured_cost = sum(row["page_structured_cost"] for row in rows)
    text_cost = sum(row["text_cost"] for row in rows)
    structured_cost = sum(row["structured_cost"] for row in rows)
    total_cost = text_cost + structured_cost
    return {
        "arm": arm,
        "targets": len(rows),
        "hits": hits,
        "page_hits": page_hits,
        "fetch_hits": fetch_hits,
        "misses": len(rows) - hits,
        "extra_calls": sum(row["fetched"] for row in rows),
        "page_text_cost": page_text_cost,
        "page_structured_cost": page_structured_cost,
        "page_total_cost": page_text_cost + page_structured_cost,
        "text_cost": text_cost,
        "structured_cost": structured_cost,
        "total_cost": total_cost,
        "text_cost_per_hit": cost_per_evidence_hit(text_cost, hits),
        "structured_cost_per_hit": cost_per_evidence_hit(structured_cost, hits),
        "total_cost_per_hit": cost_per_evidence_hit(total_cost, hits),
    }


def break_even_fetch_cost(base, arm, field):
    """Mean cost per extra fetch at which `arm` matches `base`; None with no extra calls."""
    extra = arm["extra_calls"] - base["extra_calls"]
    if extra <= 0:
        return None
    return (base[f"page_{field}_cost"] - arm[f"page_{field}_cost"]) / extra


def preview_report(labels, search, fetch, count, unit, arms=PREVIEW_ARMS):
    rows = {}
    for arm in arms:
        rows[arm] = summarize_preview_arm(arm, run_preview_arm(arm, labels, search, fetch, count))
    base = rows.get("three")
    if base:
        for arm in rows.values():
            if arm["arm"] == "three":
                continue
            for field in ("text", "structured", "total"):
                arm[f"break_even_fetch_{field}"] = break_even_fetch_cost(base, arm, field)
    return {"unit": unit, "targets": len(labels), "arms": rows}


def format_cost_per_hit(value):
    return "unavailable (no evidence hits)" if value is None else f"{value:,.1f}"


def print_preview_report(report):
    unit = report["unit"]
    estimate = " (estimate)" if unit.startswith("~") else ""
    print(f"\nSynthetic preview follow-up fixture: {report['targets']} labelled targets, unit: {unit}{estimate}\n")
    print("Each arm replays a real search page with ranking and metadata fixed. A page without the literal "
          "evidence phrase pays one real mem_get_observation when the target id is present; evidence absent "
          "after that fetch is a miss. Text and structured reply forms are counted separately, including "
          "fetches. A replay policy models fetches; it cannot establish how an agent behaves.\n")
    for arm in report["arms"].values():
        hits = arm["hits"]
        print(f"{arm['arm']:13} hits {hits}/{arm['targets']} "
              f"(page {arm['page_hits']}, fetch {arm['fetch_hits']}), misses {arm['misses']}, "
              f"extra calls {arm['extra_calls']}")
        print(f"              text {arm['text_cost']:,}/{hits} = "
              f"{format_cost_per_hit(arm['text_cost_per_hit'])}; structured {arm['structured_cost']:,}/{hits} = "
              f"{format_cost_per_hit(arm['structured_cost_per_hit'])}; total {arm['total_cost']:,}/{hits} = "
              f"{format_cost_per_hit(arm['total_cost_per_hit'])}{estimate}")
        if "break_even_fetch_total" in arm:
            if arm["break_even_fetch_total"] is None:
                print("              break-even mean fetch cost vs three: not applicable (no extra fetches)")
            else:
                print(f"              break-even mean fetch cost vs three: text {arm['break_even_fetch_text']:,.1f}, "
                      f"structured {arm['break_even_fetch_structured']:,.1f}, total "
                      f"{arm['break_even_fetch_total']:,.1f}{estimate}")


def preview_wire_parts(eng, tool, resp):
    """Real reply parts, refused if the server no longer matches the arm serializer."""
    try:
        text, structured = call_parts(resp, tool)
        if preview_reply_parts(json.loads(structured)) != (text, structured):
            eng.failures.append(
                f"leteo: {tool} reply forms differed from the preview fixture serializer")
            return None
    except (ReplyFailed, ValueError) as failure:
        eng.failures.append(f"leteo: {failure}")
        return None
    return text, structured


def save_preview_fixture(mcp, project):
    ids = {}
    for mem in PREVIEW_FIXTURE_MEMORIES:
        arguments = {"title": mem["title"], "content": mem["content"], "type": "discovery", "project": project}
        _, structured = call_parts(
            mcp.request("tools/call", {"name": "mem_save", "arguments": arguments}), "mem_save")
        ids[mem["key"]] = json.loads(structured)["observation"]["id"]
    return ids


def run_preview_followup(args, count, unit, work):
    project = PREVIEW_FIXTURE_PROJECT
    eng = Engine("leteo", args.leteo_bin, empty_store(work, args.leteo_bin), work, project)
    version = subprocess.run([eng.bin, "--version"], capture_output=True, text=True,
                             env=eng.env).stdout.strip()
    mcp = Mcp(eng.mcp_cmd(), eng.cwd, eng.env)
    try:
        mcp.request("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                   "clientInfo": {"name": "preview-fixture", "version": "0"}})
        mcp.notify("notifications/initialized")
        try:
            ids = save_preview_fixture(mcp, project)
        except ReplyFailed as failure:
            sys.exit(f"preview fixture could not write its memories: {failure}")
        labels = [dict(label, target=ids[label["target"]]) for label in PREVIEW_FIXTURE_LABELS]

        def search(query):
            parts = preview_wire_parts(eng, "mem_search", mcp.request(
                "tools/call", {"name": "mem_search", "arguments": {"query": query, "limit": 10}}))
            return parts if parts is not None else ("", "{}")

        def fetch(ident):
            parts = preview_wire_parts(eng, "mem_get_observation", mcp.request(
                "tools/call", {"name": "mem_get_observation", "arguments": {"id": ident}}))
            return parts if parts is not None else ("", "")

        report = preview_report(labels, search, fetch, count, unit)
    finally:
        mcp.close()
    eng.refuse_failed_measurement()
    report["version"] = version
    print_preview_report(report)
    print(f"\nleteo version: {version}")
    if args.json:
        pathlib.Path(args.json).write_text(json.dumps(report, indent=2, ensure_ascii=False))
    return report


# --- command line -----------------------------------------------------------

def parser():
    p = argparse.ArgumentParser(description=__doc__.split("\n\n")[0],
                                formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--leteo-bin", default=os.environ.get("LETEO_BIN", "leteo"))
    p.add_argument("--leteo-store", help="a Leteo database; copied, never opened for writing")
    p.add_argument("--engram-bin", default=os.environ.get("ENGRAM_BIN", "engram"))
    p.add_argument("--engram-store", help="an Engram database; copied, never opened for writing")
    p.add_argument("--engram-plugin-root", default=os.environ.get("ENGRAM_PLUGIN_ROOT"),
                   help="Engram's plugin/claude-code directory, which holds the hook scripts")
    p.add_argument("--project", default="alpha-api", help="the project the working directory names")
    p.add_argument("--prompts", default=str(DATA / "prompts.txt"), help="one prompt per line")
    p.add_argument("--queries", default=str(DATA / "queries.txt"), help="one mem_search query per line")
    p.add_argument("--saves", default=str(DATA / "saves.json"), help="JSON list of mem_save arguments")
    p.add_argument("--model-dir", help="LETEO_MODEL_DIR for the run; without one the search is by words only, "
                                        "which is not the shipped search, so the run refuses it unless "
                                        "--allow-non-default says the difference was meant")
    p.add_argument("--allow-non-default", action="store_true",
                   help="measure a search that is not the shipped one: the semantic stage off, a memory language "
                        "set, a missing model, or vectors missing. The printed block and the JSON name it either way")
    p.add_argument("--leteo-settings", help="contents of the isolated settings.json, as a JSON string")
    p.add_argument("--labels", help="a labels TSV: replay the prompt hook over it instead of the session model")
    p.add_argument("--only", choices=("real", "synthetic"),
                   help="with --labels, replay only rows of that source: a labelling pass over a real store and one over "
                        "an imported copy are separate stores, and each wants its own run")
    p.add_argument("--workdir", help="where the throwaway copies and working directories go; a short path keeps the "
                                     "working-directory path that some replies echo close to a real checkout's")
    p.add_argument("--json", help="write the result as JSON")
    p.add_argument("--raw-dir", help="write each engine's captured model-visible text here")
    p.add_argument("--build-fixture", metavar="OUT.db",
                   help="write the synthetic fixture store to OUT.db with --leteo-bin and exit")
    p.add_argument("--fixture-corpus", choices=("comparison", "hint"), default="comparison",
                   help="which corpus --build-fixture writes: the held-out comparison one (labels.example.tsv) "
                        "or the bilingual store the hint is labelled against (labels.hint.tsv)")
    p.add_argument("--preview-followup", action="store_true",
                   help="run the separate synthetic preview follow-up fixture and paired report against --leteo-bin")
    p.add_argument("--compare", nargs=2, metavar=("BEFORE", "AFTER"),
                   help="compare two --labels replay JSON results by case ID and report gains and losses")
    p.add_argument("--build-fixture-seed", help=argparse.SUPPRESS)
    return p


def main(argv=None):
    args = parser().parse_args(argv)
    # Engines run from a directory under the temporary one, so a relative path
    # to a binary would stop resolving the moment it is spawned.
    for name in ("leteo_bin", "engram_bin"):
        value = getattr(args, name)
        if os.sep in value:
            setattr(args, name, str(pathlib.Path(value).resolve()))
    if args.compare:
        return run_compare(args)
    count, unit = make_counter()
    with tempfile.TemporaryDirectory(prefix="sc-", dir=args.workdir) as w:
        work = pathlib.Path(w)
        if args.build_fixture:
            return build_fixture(args, work)
        if args.preview_followup:
            return run_preview_followup(args, count, unit, work)
        if args.labels:
            return run_labels(args, count, unit, work)
        return run_session(args, count, unit, work)


if __name__ == "__main__":
    main()
