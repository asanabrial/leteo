# Review checkpoints: what they cost the model and whether they changed what the agent saved

The review checkpoint asks the agent, every ten stored non-harness prompts, to
look back over the session and save what is missing or correct what is wrong.
It adds text to `additionalContext` on the prompt hook, so its price is paid in
context tokens and its value depends on the agent acting on it. This page
records both measurements: the context cost with
`tools/memory-bench/session_cost.py`, and how often a real headless agent saved
after a checkpoint in a synthetic 20-prompt session.

## Context cost

Measured on 2026-12-17 against two builds of Leteo 0.7.0: the branch with review
checkpoints and the base commit `6db3a3e` without them. Each ran over a copy of
the same fixture store produced by `session_cost.py --build-fixture` (91
memories, comparison corpus), a 20-prompt session, and the harness's fixed mix
of one `mem_context`, six `mem_search` and three `mem_save` calls.

Conditions that affect the numbers:

- `tiktoken` was not installed, so the unit is **~tokens (bytes/4)**, with the
  exact bytes it counts. These figures must not be set beside a tiktoken run.
- Search was semantic with the local model at `~/.leteo/model`, but the fixture
  copy had vectors for 5 of 96 reachable memories, so both runs were made with
  `--allow-non-default` and the harness printed that configuration. Both arms
  had the same configuration.
- The branch also added the `procedure` kind and the **About you** opening
  section; the table shows the whole branch against the base, not the
  checkpoint in isolation. `tools/list` changed by -5 tokens because some schema
  prose was shortened while `procedure` was added.

```
                                         branch    base 6db3a3e   delta
session start                             1,097      1,097          0
per-prompt hook, whole session              536        292       +244
  prompts where the hook spoke            10/20       8/20        +2
post-compaction                             511        511          0
mem_context                               1,313      1,313          0
mem_save (median)                            77         77          0
mem_search (mean)                         168.6      168.6          0
tools/list (input schemas)                5,327      5,332         -5
server instructions                         510        510          0
session total, upfront                   13,212     12,973       +239
session total, deferred                   7,375      7,131       +244
```

The whole per-prompt increase is the two checkpoints that fired at prompts 10
and 20: 485 bytes (122 ~tokens) each, or **244 ~tokens per 20 prompts** when no
save happens in either window. When a save lands inside a window the checkpoint
is skipped, so that window pays nothing extra. On this session the checkpoint
was 1.8% of the upfront total and 3.4% of the deferred total.

## Agent compliance

The compliance run used headless Claude Code 2.1.350 with the plugin bundle
from each build, an isolated temporary store and project, one stream-json
session per arm, model `claude-haiku-5-5`, and `--dangerously-skip-permissions`
only to let the MCP tools run unattended in the temporary directory. Every
prompt turn, hook output and the store were recorded after each turn. Cost below
is the agent's own reported USD for the run; the small differences between
arms there are conversation noise, not a measurement of the checkpoint.

### Workload A — questions and three small fixes

Twenty prompts over a small `app.py`: nine questions about existing functions,
then fixes to `divide` and `average` and a new `clamp(value, low, high)`
function, followed by summary questions.

```
                          checkpoints   saves   duplicates   conflict pairs   agent USD
branch                         2          0         0              0             0.20
base 6db3a3e                   0          0         0              0             0.20
```

Both checkpoints fired at the expected tenth and twentieth prompts, and the
agent changed the code as asked, but it called no `mem_save` after either
checkpoint (0 of 2). The baseline saved nothing either. Duplicates were counted
as extra live rows beyond the first occurrence (`SUM(duplicate_count - 1)`);
there were no `memory_relations` rows in either arm.

### Workload B — explicit decisions and preferences

Twenty prompts stating conventions and preferences (tabs vs spaces, errors as
`None`, constant naming, `pathlib`) plus a few code requests.

```
                          checkpoints   saves   duplicates   conflict pairs   agent USD
branch                         0          5         0              0             0.34
base 6db3a3e                   0          5         0              0             0.47
```

Here the agent saved inside the first window, so the skip-if-saved rule kept
both checkpoints out of the conversation, exactly as intended. The two arms
produced the same five saved preferences and no extra duplicates or relation
rows; the contradictory tabs/spaces statements did not become a pending
conflict pair in this small run.

## Result

**The checkpoint costs 122 ~tokens (485 bytes) each time it fires, and in this
harness its measured compliance was 0 of 2 checkpoints followed by a save.** It
did change one thing that can be measured without a model: in a session where
the agent already saved, the checkpoint stayed silent, and the saving behavior
was the same as the base build.

This is one Claude Haiku session per arm, on a small synthetic project, and the
answers are noisy; it agrees with the earlier 0-of-872 prompted-capture result,
so it is evidence that the checkpoint alone is not enough to make an agent save
rather than proof that no agent will ever act on it. Real sessions that want to
decide whether to keep or retune the checkpoint should measure saves in the
turn after a checkpoint, duplicates and conflict pairs over a longer run, and
the `--verbose` checkpoint count the hook already reports. The feature remains
behind the acceptance criteria of issue #747 while that measurement accumulates.
