<p align="center">
  <img width="1024" alt="Leteo — living memory for AI agents. Light. Local. Yours."
       src="assets/branding/leteo-banner.png" />
</p>

<p align="center">
  <a href="#install">Install</a> &bull;
  <a href="#what-it-feels-like">How it works</a> &bull;
  <a href="#does-it-pay-for-itself">Measurements</a> &bull;
  <a href="#what-you-type">Commands</a> &bull;
  <a href="#languages">Languages</a>
</p>

<p align="center">
  <a href="https://github.com/asanabrial/leteo/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/asanabrial/leteo/actions/workflows/ci.yml/badge.svg" /></a>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/License-MIT-blue.svg" /></a>
  <a href="https://www.rust-lang.org"><img alt="Rust 1.97+" src="https://img.shields.io/badge/rust-1.97%2B-orange.svg" /></a>
  <a href="#mcp"><img alt="MCP: 27 tools" src="https://img.shields.io/badge/MCP-27%20tools-purple.svg" /></a>
  <a href="#install"><img alt="Linux, macOS, Windows" src="https://img.shields.io/badge/platforms-Linux%20%7C%20macOS%20%7C%20Windows-lightgrey.svg" /></a>
</p>

---

# Leteo — persistent memory for AI coding agents

Your coding agent forgets everything when the session ends, and most of it when
the context is compacted. Leteo is the memory it keeps: decisions, bug fixes,
conventions and the discoveries that were expensive to make, stored in a local
SQLite database and handed back when they are relevant.

One binary, no server, no API key. Nothing leaves your machine unless you turn
on cloud replication for a project you name.

**Works with:** Claude Code · ZCode · Codex · Cursor · Gemini CLI · OpenCode · Windsurf ·
VS Code Copilot · Kilo Code · Qwen · Kiro · Antigravity · Pi · DeepSeek Harness ·
Command Code

## Install

**1. Install the binary.** If the script says its directory is not on your `PATH`,
run the line it prints.

```bash
# Linux and macOS
curl -fsSL https://raw.githubusercontent.com/asanabrial/leteo/main/scripts/install.sh | sh
```

```powershell
# Windows
irm https://raw.githubusercontent.com/asanabrial/leteo/main/scripts/install.ps1 | iex
```

Or with a package manager:

| | |
| --- | --- |
| Homebrew | `brew tap asanabrial/leteo && brew install leteo` |
| Scoop | `scoop bucket add leteo https://github.com/asanabrial/scoop-leteo`, then `scoop install leteo` |
| winget | `winget install asanabrial.leteo` |
| Cargo | `cargo install leteo`, which needs Rust |

**2. Connect your agent.** Open Leteo and choose it in the Setup screen:

```bash
leteo tui
```

Or do it in one line. Claude Code, Codex and ZCode also take `--hooks`, which is
what makes saving and recalling automatic:

```bash
leteo setup claude-code --hooks
leteo setup cursor
```

**3. Restart the agent, and check it:**

```bash
leteo doctor
```

That is all. npm, plugins, building from source and what each route leaves where
are in [More ways to install](#more-ways-to-install). To take it out again, see
[Uninstall](#uninstall).

## What it feels like

You never prompt it to remember. That is the whole idea. Your agent opens each
session already holding what the project knows, and saves as it goes while you
work — a bug fixed, a convention agreed, something non-obvious learned. Those
notes are written for its future self rather than for you, so they stay out of
the conversation.

![A terminal: a new session asks what this project knows and gets back three memories an agent saved on its own — a connection pool that runs out at 20 workers, money kept as integer cents, Stripe retrying webhooks three times — then searches them mid-task](assets/leteo-loop.gif)

The rest is a SQLite file you own. `leteo tui` opens it, `leteo export` takes it
with you, and `leteo delete` means it.

![The Leteo dashboard in a terminal: eleven memories across two projects, narrowed to one by typing "connection pool", then opened to show the whole memory](assets/leteo-tui.gif)

## How it fits together

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/architecture-dark.svg" />
    <img width="880" alt="Leteo on one machine. A coding agent reaches the leteo binary two ways: lifecycle events go to its hooks, and tool calls go to its MCP server. You reach it from a terminal through the command line and the terminal interface. All three use the same store and search, which reads and writes one SQLite file, leteo.db, and uses an embedding model on this machine when words fall short. A cloud server is off unless you enable it, and receives only the projects you enrol." src="assets/architecture-light.svg" />
  </picture>
</p>

A search starts strict and loosens one step at a time, so a weak match never
pushes down a strong one. The reply says which kind of match each row is.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/search-dark.svg" />
    <img width="880" alt="How a search is answered. mem_search first asks for every word, exact and stemmed. If that finds rows they are the result page: three previews, then titles. If it is empty, the next step runs: part of a word, then a corrected typo, then all the words but one, then the memories closest by words above a relevance floor. Meaning comes last and is merged with those, and its rows are marked semantic." src="assets/search-light.svg" />
  </picture>
</p>

## Does it pay for itself?

The same agent was asked the same four questions, three times each, with each
engine's own tools and the same memories. Each was a short conversation with one
question:

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/tokens-dark.svg" />
    <img width="880" alt="Right answers and tokens, 48 runs of one agent, each a short conversation with one of four questions, three runs each: two only the memory answers, one of them hard to find, one the code answers too, and one nothing answers, where saying so is right. Leteo: 12 of 12 right, 74,827 tokens a question on average, 74,827 tokens per right answer. server-memory: 10 of 12 right, 195,370 tokens a question on average, 234,444 tokens per right answer. Engram: 9 of 12 right, 137,228 tokens a question on average, 182,971 tokens per right answer. no memory: 6 of 12 right, 136,915 tokens a question on average, 273,831 tokens per right answer. Average tokens by question. only in memory, hard: Leteo 149,433 (3 of 3 right), server-memory 550,103 (1 of 3 right), Engram 345,763 (0 of 3 right), no memory 240,105 (0 of 3 right); cheapest that was always right, Leteo. only in memory: Leteo 48,599 (3 of 3 right), server-memory 20,083 (3 of 3 right), Engram 60,760 (3 of 3 right), no memory 205,168 (0 of 3 right); cheapest that was always right, server-memory. also in the code: Leteo 45,383 (3 of 3 right), server-memory 126,958 (3 of 3 right), Engram 59,862 (3 of 3 right), no memory 69,989 (3 of 3 right); cheapest that was always right, Leteo. no answer exists: Leteo 55,894 (3 of 3 right), server-memory 84,335 (3 of 3 right), Engram 82,529 (3 of 3 right), no memory 32,400 (3 of 3 right); cheapest that was always right, no memory. Without the hard question every engine is right 9 of 9: 49,959 tokens an answer for Leteo, 77,125 for server-memory, 67,717 for Engram. Long conversations were not measured. An earlier round of six engines on Leteo 0.5.0, not drawn, had three engines spend less than Leteo." src="assets/tokens.svg" />
  </picture>
</p>

**Leteo was right every time and spent the least on average**: 74,827 tokens a
question, against 136,915 with no memory, 137,228 with Engram and 195,370 with
server-memory.

It is not the cheapest everywhere, and how much it wins by rests on one question:

- **When the first search already finds it, server-memory is cheaper.** It sends
  whole memories, and Leteo sends previews and then the one the agent opens. The
  same habit made server-memory the most expensive on average.
- **When nobody knows the answer, no memory is cheaper.** Looking in a memory is
  one more place to look.
- **The hard question makes most of the gap.** Without it every engine was right
  every time, and Leteo spent 49,959 tokens an answer, Engram 67,717 and
  server-memory 77,125.
- **An earlier round went the other way.** In November, on 0.5.0 and through a
  shell command instead of their own tools, five other engines were as right as
  Leteo and three of them were cheaper.

**Real conversations are longer, and their total was not measured.** What can be
said is how each engine takes the searches agents really made: of 70 recorded
ones, repeated on the same memories, Leteo returned something for 70, Engram for
12 and server-memory for 2. Those words were written for Leteo, so this favours
it. [The
conditions](docs/does-memory-save-tokens.md#seventy-real-searches-on-the-three-engines).

So do not install it to save tokens. Install it because it has the answer that
never reached the code. Every run, what Leteo costs before the first prompt and
where these numbers are weak are in
[*does memory save tokens?*](docs/does-memory-save-tokens.md).

How often each engine finds the right memory first is
[a separate measurement](docs/comparison.md): 0.98 for Leteo, 0.93 for the next
engine and 0.64 for Engram, over synthetic memories.

## More ways to install

The [three steps above](#install) are enough for most machines. This is the rest:
each route in full, and what it leaves where.

Homebrew covers macOS and Linux, on both architectures; Scoop and winget are for
Windows. winget takes each release as a pull request that its maintainers
review, so a new version can reach it a day or two after the others.

```sh
# Anywhere with Node, if that is what you already have
npm install -g @asanabrial/leteo
```

That puts `leteo` on your `PATH` for the command line, and is the one
route that cannot configure an agent: `leteo setup` refuses from a binary npm
is holding, because the path it would write down is one npm deletes. Configure
the agent with [the `npx` line](#without-installing-anything) instead, or
install by any other route.

No route but Cargo and npm needs anything installed first — not Rust, not SQLite, not a
runtime: the archives are prebuilt binaries with SQLite compiled in, and each
script checks its download against the published `SHA256SUMS` before installing
anything. From the scripts the binary lands in `~/.local/bin`, or
`%LOCALAPPDATA%\leteo\bin` on Windows — Homebrew, Scoop and winget put it where
they put everything else. `LETEO_INSTALL_DIR` moves that, `LETEO_VERSION` takes a
tag other than the latest release, and `LETEO_BASE_URL` downloads from
somewhere other than GitHub releases. Those three belong to the scripts rather
than to the binary, which is why they are not in the
[Environment](#environment) table.

Releases carry five builds — x86-64 Linux, Windows and macOS, and arm64 Linux
and macOS. The two Linux ones link glibc and ask for nothing newer than glibc
2.34, so they run on Debian 12, Ubuntu 22.04, RHEL 9 and anything later; a musl
system such as Alpine is not one of them, and neither Linux build starts there.
That floor is pinned in the release workflow rather than inherited from whichever
image GitHub calls latest: v0.1.0 inherited it, and wanted a glibc newer than Debian stable's. The
Windows build asks for Windows 10 or later and nothing installed first: its C
runtime is linked into the binary, so not even the Visual C++ Redistributable.
On anything else, build from source, which is the one route that needs Rust:

```bash
cargo install leteo
```

That builds the released version from [crates.io](https://crates.io/crates/leteo).
`cargo binstall leteo` fetches the same release binary instead of compiling it,
which is the faster half of that sentence. To build whatever is on `main`
instead, including work that has not been released yet, ask for the repository:
`cargo install --git https://github.com/asanabrial/leteo`.

### Building your own checkout

To install what is in your working copy, run the script for your system from any
directory:

```bash
# Linux and macOS
scripts/build-install.sh
```

```powershell
# Windows
scripts\build-install.ps1
```

It needs `rustup` and `cargo`, installs Rust 1.97.0 if that toolchain is missing,
builds in release mode with `--locked`, and installs into Cargo's own root —
`CARGO_INSTALL_ROOT`, then `CARGO_HOME`, then `~/.cargo` — never into the
directory the release installers use, so a source build does not overwrite a
release install. It then installs the model from `assets/model/` in the checkout
(an unreleased build has no release tag to download it from), runs `setup` again
for each agent that already has Leteo configured, and finishes with `doctor`. `setup` here writes only the
MCP entry, which is what has to follow the binary to its new path, and it
resets that entry's `--tools` and `--project` to the defaults, so an entry you
edited by hand needs the edit again. Add
`--instructions` or `--hooks` to an agent yourself where you want them. An agent
that does not have Leteo yet is left alone; add one with `leteo setup <agent>`.
Set `LETEO_SETUP_AGENTS` to a space-separated list of agent names to set up
exactly those, or to the word `none`, alone, to set up no agent; empty or blank
means unset. Any step that fails stops the script
with a non-zero exit and names the command that failed. To try it without
touching your own store or agent files, point `HOME`, `CARGO_INSTALL_ROOT` and
`LETEO_DATA_DIR` at a temporary directory.

### The search model

Search by meaning, for a question that shares no word with the memory it wants,
reads a 13 MB model that lives in a file beside the binary and not inside it. The
release archives, the install scripts, the npm wrapper and the Docker images carry
it. Every other install -- `cargo install`, a build from source, a package that left
it out -- fetches it once, from the files committed at the tag of its own version:

```bash
leteo model install                      # downloads the model of this version, checks it
leteo model install --from ./model       # from a copy, with no network
```

`leteo setup` does the same when it finds none. Until a verified model is there,
search works by words only, as it always did, and `leteo doctor` says which of
three things is true: found and verified (and where), not installed, or there
and not the model this build accepts. The model is only ever loaded after every
file has been checked against hashes the binary was built with.

### Without installing anything

Most MCP documentation assumes `npx`, so there is a wrapper on npm that fetches
the release binary for your platform, checks it against the same published
`SHA256SUMS`, and hands it every argument:

```json
{
  "mcpServers": {
    "leteo": {
      "command": "npx",
      "args": ["-y", "@asanabrial/leteo", "mcp"]
    }
  }
}
```

`bunx @asanabrial/leteo mcp` works the same way — it is the same package from
the same registry, and the wrapper depends on nothing but what both runtimes
already have. `npm install -g` above is that same package installed once
instead of fetched per run.

The npm version *is* the release tag, so pinning one in npm pins the binary it
fetches — a guard holds the two numbers together, because published one behind
it would quietly serve the previous release to everybody arriving this way. It
is a way in rather than the way to run it: a binary on your `PATH` starts
without a download and is what `leteo setup` writes into your agent.

### As a plugin

Claude Code takes Leteo as a plugin, which registers the same MCP entry and the
same five lifecycle hooks `leteo setup` writes, through Claude Code's own plugin
machinery:

```text
/plugin marketplace add asanabrial/leteo
/plugin install leteo@leteo
```

The plugin carries configuration, not the binary. Install `leteo` by one of the
routes above first: the MCP entry and every hook the plugin registers run
`leteo` from `PATH`, so without it they are five commands that are not there.
What the plugin replaces is the setup step, and removing it takes those entries
away again.

Pick one of the two, not both. Registered twice, every lifecycle event runs
twice — which stored each prompt twice, 23 identical pairs on the machine where
it was found, before anybody noticed anything was wrong. `leteo setup --hooks`
now looks for an installed bundle and refuses rather than adding a second
registration, naming the file it found.

Codex has the same bundle under [`plugin/codex`](plugin/codex). `leteo setup
codex --hooks` writes the same five hooks into Codex's own configuration, so there
too it is one or the other. Without `--hooks`, Codex has the tools and nothing
telling it when to reach for them.

ZCode has one under [`plugin/zcode`](plugin/zcode), from the same marketplace.
Adding a marketplace is a desktop action, not a command: **Settings → Plugins →
Create → Add marketplace**, pointing at `asanabrial/leteo`. Then install
`leteo-zcode` from the list.

Its CLI does not add marketplaces — `zcode plugins` lists and enables what is
already installed, and nothing more. Checked against `zcode 0.16.5`:

```text
$ zcode plugins --help
  plugins    List and enable installed plugins (`plugins list`)
```

It registers three hooks rather than five, because that client fires neither
`SubagentStop` nor `SessionEnd`. It is also the route that does not depend on
somebody else's switch: ZCode runs configuration-file hooks only while
`hooks.enabled` is true in `~/.zcode/cli/config.json`, which starts off, and
enabling the plugin is what enables the plugin's hooks.

Pi takes Leteo as a package. `leteo setup pi` writes
[`plugin/pi`](plugin/pi) under Pi's agent directory (`PI_CODING_AGENT_DIR`, or
`~/.pi/agent`), where it is listed in `settings.json`, and takes out the `leteo`
entry an earlier setup left in `mcp.json`. The package opens and closes the
session, keeps your prompts and the Key Learnings of what tools return, saves
the compaction summary, appends the memory protocol to the system prompt, and
registers `leteo mcp` as an MCP server itself, with its tools loaded on demand
from Pi 1.2.0 on and declared on every request below it.
An entry in `mcp.json` would override that registration by name, which is why
setup no longer writes one. The package is also on npm, for `pi install
npm:@asanabrial/leteo-pi`; take one route or the other, not both.

## Uninstall

```powershell
leteo uninstall
leteo uninstall --yes
leteo uninstall --yes --keep-data
```

The first reports what would go and changes nothing. The second carries it out:
Leteo leaves every agent it configured, and then the machine, search model included. On Windows it also
registers itself in Installed apps, so it can be removed from there instead.

`--keep-data` is for the one thing that cannot be fetched again. With it, the
data directory is left where it is — the store, `settings.json`, and any
migration copy beside them — and only the agents and the binary go. Without it,
the store and its `-wal`/`-shm` files are removed.

Neither form removes a file Leteo did not create. A copy you made by hand — the
`leteo.db.bak-before-migrate` the upgrade notes used to ask for — is yours and
stays, whatever it is named, and so does a `leteo.db.pre-schema-N` copy a
migration left. `leteo uninstall` with no `--yes` lists exactly what would go
and what would stay before anything is touched.

To leave one agent and stay in the rest:

```powershell
leteo setup claude-code --uninstall
```

That takes out the MCP entry, the lifecycle hooks and the protocol block, and
nothing else — other servers, other tools' hooks and your own notes stay where
they are.

## MCP

A 27-tool MCP server over standard input/output, run directly or written into a
client by `leteo setup`:

```powershell
leteo mcp
```

Run like that it offers all of them. Seven of the twenty-seven change, count or
list the whole store or its settings, and `leteo setup` leaves those out: what it
writes into an agent is `--tools=agent`, the twenty an agent reaches for while it
works.
`--tools` picks a profile or a single tool, and `--project` fixes the project
for the process.

Alongside it there is a JSON command line, an interactive terminal UI, and
setup support for fifteen MCP clients — the list at the top of this page.

Its name in the [MCP Registry](https://registry.modelcontextprotocol.io) is
`mcp-name: io.github.asanabrial/leteo`, which is what [`server.json`](server.json)
publishes. The line is written out rather than hidden in a comment because that
is what the registry reads to believe this repository owns the crate, and
crates.io strips HTML comments when it renders this file.

## HTTP

For a script or a plugin that already speaks HTTP, `leteo serve` opens the same
tools on the loopback — no MCP client, and no process per call:

```powershell
leteo serve
```

`GET /tools` names the endpoints, `GET /health` says it is up, and
`POST /tools/<name>` takes that tool's arguments as its JSON body — the same
name and the same arguments the MCP tool takes, so there is one vocabulary to
learn.

A call the tool refused answers `400` with the same `error.code` MCP returns,
except `store_busy` and `store_unavailable`, which are the server's condition
and not the request's and answer `503`: `store_busy` is worth repeating,
`store_unavailable` is not until the server is restarted. A request that does
not arrive in full within ten seconds is answered `408` and closed, and a
client that does not read its response within ten seconds is dropped. At most
128 connections are served at once; the next is answered `503` and closed.

```powershell
curl -s http://127.0.0.1:7437/tools/mem_save -d '{"title":"A decision","content":"what and why","type":"decision"}'
```

Four of the tools exist so another application can show and change what the
terminal UI does, and they sit in the `admin` profile with the other tools that
reach the whole store:

| Tool | What it does |
| --- | --- |
| `settings_get` | every key of `settings.json` with its value, whether it is `set` or the `default`, and the values it allows |
| `settings_set` | one `key` and `value`, checked as the Setup screen checks it; refused with `400` and nothing written if it is not one the key takes |
| `mem_recent` | memories newest first, as `leteo recent`; optional `project`, `type`, `limit` (at most twenty) and `cursor`, which is the previous page's `next_cursor` |
| `mem_projects` | every project with its memory, session and prompt counts and last activity, as `leteo projects list` |

`settings_set` changes the one value and leaves every other byte of the file
where it was, then reads the file back, so a hand-edited file keeps its layout
and its unknown keys. `null` puts a key back to its default. Changing `language`
is not retroactive — memories already saved keep the language they were written
in — so the call without `"confirm": true` answers how many that is
(`memories_in_other_language`) and writes nothing; with it, the change is
written. No authentication is added: the server is the loopback unless you bind
elsewhere, and whatever calls it holds its own login.

```powershell
curl -s http://127.0.0.1:7437/tools/settings_set -d '{"key":"language","value":"español","confirm":true}'
```

It is the same store and the same rules as the MCP and CLI paths, because it is
the same handler: a save over HTTP is indexed, normalised and queued for
replication exactly as one from an agent. It binds the loopback by default;
`--bind 0.0.0.0:7437` exposes it to the network and the log says so, because the
store holds everything the agent has remembered.

## What you type

Rarely anything: the saving and the recalling happen without you. This is the
store from the outside, for the times you want to look yourself. Every command
that answers prints JSON — `tui` is the exception, being a screen rather than an
answer — and the default database is `~/.leteo/leteo.db`.

**Reading it.** `search` is the one you will actually use, and `--all-projects`
widens it past the project you are standing in. `recent` is the last few in time
order; `context` is the block an agent is handed when a session opens, so it
shows what yours are starting with; `timeline` reads what was saved either side
of one memory; `stats` counts what is there. `tui` is all of it on one screen.

```powershell
leteo search "connection pool" --project leteo
leteo search "connection pool" --all-projects
leteo recent --project leteo --limit 20
leteo context leteo --scope project
leteo timeline 42 --before 5 --after 5
leteo stats
leteo tui
```

**Writing by hand.** Seldom needed, since the agent saves as it works — but a
memory you want in your own words, the session boundaries an agent would
otherwise draw for you, and `consolidate`, which folds several memories into one
and records what it replaced rather than deleting it:

```powershell
leteo save "SQLite architecture" "One writer, many readers" --project leteo --type architecture
leteo consolidate 12 13 --title "SQLite architecture" --content "One writer, many readers" --type architecture
leteo session-start session-1 --project leteo --directory .
leteo session-end session-1
```

**Setting an agent up.** On its own it walks through it; naming an agent does
that one. `--hooks` adds the lifecycle hooks that make memory automatic, and
`--dry-run` reports every file it would touch without writing one:

```powershell
leteo setup
leteo setup claude-code --hooks
leteo setup opencode --dry-run
```

**Keeping it well.** `doctor` runs every check and says which one failed and
why; `--repair` carries out the repairs that are safe to make on their own —
restoring missing full-text triggers, rebuilding the indexes, recomputing
stale hashes, folding the memory types an older adoption left unfolded, and
replaying any captures a busy hook kept beside the store. It prints its report
even when the store will not open — a malformed file, a read-only one, a path
with no store — and names which of those it found; no read creates a store, so a
mistyped `--data-dir` says there is none instead of answering `[]` against one
it just made. Beside
`--check <code>`, `--repair` carries out only the repairs that check names, and
it reports what it stored or dropped and why it could not make a vector. Run
inside a repository, `doctor --citations` also lists the memories of that
project that cite a commit or a backticked path which no longer resolves; it
runs `git`, so it is opt-in, and it only reports. An agent that opens one
memory is told there and then which files it cites have since been deleted or
moved, when git's history of this repository says so.
`export` and `import` move a store between machines, and `obsidian-export`
writes it into a vault as Markdown:

```powershell
leteo doctor
leteo doctor --repair
leteo doctor --citations
leteo export --project leteo --output leteo-export.json
leteo import leteo-export.json
leteo obsidian-export --vault C:\Vaults\Notes --project leteo
```

**Projects.** A project is worked out from the directory, so the same work can
end up filed under two names. `consolidate` folds a group of them into one name,
`prune` drops the ones holding no memories at all. The name that survives is the
one holding the memories, whichever side `--project` names; and two projects that
each hold memories in a folder of their own are two projects, so they are
reported and not folded:

```powershell
leteo projects list
leteo projects consolidate --project leteo --apply
leteo projects prune --apply
```

**Conflicts.** When a new memory looks like it contradicts an older one the two
are paired and the agent settles the pair. These read the same pairs from
outside: `list` and `show` for what is there, `scan` to look for pairs nobody
has recorded yet, `stats` to count them by verdict:

```powershell
leteo conflicts list --project leteo --status pending
leteo conflicts show 7
leteo conflicts scan --project leteo --apply
leteo conflicts stats --project leteo
```

**Deleting.** Without `--hard` a memory is marked deleted and stops coming back
in answers; with it, the row is gone and its relations are cut. A project takes
the same flag — but its prompts go either way, because a prompt has no tombstone
to be restored from, so a soft project delete removes them for good and the reply
says so. A session takes none, and while it still holds memories deleting
it is refused outright and says how many; an empty one takes its prompts with it
and names them in the reply — a session goes when it is empty, not by taking its
memories with it:

```powershell
leteo delete observation 42 --hard
leteo delete session session-1
leteo delete project leteo --hard
```

`projects consolidate`, `projects prune` and `conflicts scan` change nothing
until `--apply`: without it each one reports exactly what it would do.

## Languages

Three settings, because they answer three different questions.

**`interface`** is Leteo's own screens: the panels, the menus, the help. Thirteen
languages — English, español, português, français, Deutsch, italiano, română,
català, galego, euskara, Nederlands, polski, svenska — deliberately the same
thirteen offered for memories, from the same table. Left unset it follows the
machine's locale, so a Spanish computer gets a Spanish dashboard without being
asked. Romanian was translated by a machine rather than written by somebody who
speaks it, and the menu that offers it says so; the other twelve were not.

**`voice_language`** is what Sardi speaks, and it is separate because those
lines are written *into your agent's conversation* rather than onto Leteo's
screens. Working in English on a Spanish machine is an ordinary thing to do.
Left unset it follows `interface`. It is the same thirteen languages.

**`language`** is what memories are written in. It is handed to a model rather
than parsed, so it is free text and not limited to the thirteen above: `español`,
`Spanish`, `português do Brasil` and `日本語` all work. Left unset, each memory
is written in the language of the conversation that produced it.

A memory keeps the language it was written under, so changing this affects only
what is written from then on: the memories already saved are not converted, and a
search over them still stems them the old way. Setup warns you with the count
before the change is confirmed, and `leteo doctor` reports the split — how many
memories are in each language — without calling it a fault.

## Settings

Those three and three more are kept in `settings.json`, in the data directory —
`~/.leteo/settings.json` unless you moved it. The Setup screen writes the file,
and it is also meant to be opened by hand: a value it cannot read costs that one
setting rather than the whole file. Nothing says so at the time, though, because
a hook must not fail while you are mid-edit — `leteo doctor` is what names a
setting being read past.

| Key | Values | Unset means |
| --- | --- | --- |
| `interface` | one of the thirteen above | follow the machine's locale |
| `voice_language` | one of the thirteen above | follow `interface` |
| `language` | free text | the language of each conversation |
| `voice` | `all`, `reminders`, `quiet` | `reminders` |
| `context_size` | `slim`, `full`, `deep` | `full` |
| `semantic_search` | `true`, `false` | `true` |

The two languages are written as the language's own name — `español`, not `es` —
and read back forgivingly, because this is a file people type into: the English
name, the ISO code and the spelling without the accent all work.

`voice` is how much of its own work Sardi says out loud — everything, the
reminders alone, or nothing. It is `reminders` unless you say otherwise: a report
line on every prompt is noise nobody asked for, and the reminders are the lines
that do the work, so `all` is what brings the reports back. There are two: to
save, when a project has been quiet, and in Claude Code to start again, when a
conversation has passed 200,000 tokens, or when you come back to one past
100,000 after 70 minutes, which is when its cache is gone. `quiet` silences those
lines but not the review checkpoint every ten stored prompts: the checkpoint is
protocol for the model, like the pending-handover directive, not speech for the
person. `context_size` is how
many memories a session opens with: twenty, thirty or eighty, for a small context
window or for a store that
matters more than the budget. `semantic_search` is whether a search the words
cannot answer goes on to look by meaning, in all thirteen languages, with a model
that ships beside the binary and never touches a network when you search; results
found that way are marked `semantic`. Turn it off if the memory it holds while it
runs is too much, or if you
want only answers that contain your words.

Two of the six are flags as well, because changing them should not mean
reconfiguring an agent. Either one on its own is a whole command:

```powershell
leteo setup --language "español"
leteo setup --context slim
```

All six can also be read and changed through the [HTTP](#http) API with
`settings_get` and `settings_set`.

## What is never stored

Text inside `<private>…</private>` is replaced with `[REDACTED]` before it
reaches the disk. So is a credential whose own prefix gives it away: Slack,
Discord and Teams webhooks; tokens and keys from GitHub, GitLab, AWS, Google,
Slack, Anthropic, OpenAI, Stripe, npm, PyPI, Hugging Face, SendGrid, Linear,
Figma, Telegram, DigitalOcean and Docker; private keys; and signed JWTs. The
memory keeps its other words and says what was there, as in
`[REDACTED: Slack webhook]`.

A password with no such shape is not recognised, `password=…` and
`user:password@host` included, so wrap those in `<private>`. And this acts on
what is being written. For what an earlier version stored, `leteo doctor` says how
many texts hold a credential and in which memories, and `leteo doctor --repair`
redacts them everywhere in the store, its history and deleted memories included.
It cannot reach your backups, your exports or a synchronised copy, so revoke the
credential as well.

## Cloud

Optional, off by default, and per project. Your machine is the client; the cloud
never connects back.

**Turning it on** takes two answers: where the server is, and which projects go
to it. `config set` writes the first into the data directory — into a file with
restricted permissions, because it holds a token — and `enroll` names a project.
Nothing replicates until both are done, and the commands below say so rather
than starting quietly:

```powershell
leteo cloud config set --server https://memory.example.com --token YOUR-TOKEN
leteo cloud enroll --project leteo
leteo cloud config show
```

`config show` reads the configuration back with the token replaced by a presence
flag, so it is safe to paste.

Enrolment is the scope in both directions: a pull asks the server for the
enrolled projects only, and a row that arrives for another one is refused
rather than written. A token granted `*` still reads every project it can, but
a machine only keeps the ones it enrolled.

**Once it is on**, `health` asks the server whether it is there and answering.
`status` contacts nothing at all: it reports this machine's own view — what is
enrolled, how many changes are waiting and since when, and whether the last
attempt failed and with what. `sync` runs one cycle now, and `leteo serve` keeps
running them in the background — beside the HTTP API — until interrupted:

```powershell
leteo cloud health
leteo cloud status
leteo cloud sync
leteo serve
```

Not to be confused with `leteo cloud serve`, which is the other end — the server
itself, which you only run if you are hosting one.

## Coming From Engram

Leteo is an independent Rust product derived from the workflow and MIT-licensed
implementation of Gentleman Programming's Engram. It is not affiliated with or
endorsed by that project, and promises no drop-in CLI compatibility.

A measured comparison — the same synthetic corpus saved into each engine through
its own write path, the same queries asked of its own search — is in
[`docs/comparison.md`](docs/comparison.md).

It reads an Engram database directly, so moving across is a copy. The first
reports what it would adopt and writes nothing; the second carries it out, and
refuses a second time rather than importing everything twice:

```powershell
leteo import --from-engram --dry-run
leteo import --from-engram
```

It defaults to `~/.engram/engram.db`; pass `--source` for another path. The copy
folds in the write-ahead log, so a running Engram's most recent memories come
across and its own file is never written to.

The second command writes into the target in one transaction. A store that
already holds memories — sessions, prompts or observations — is refused rather
than replaced, and the refusal names what is there; nothing is ever deleted. If
the copy fails half way, the target is left exactly as it was, and running the
command again is all that is needed to retry it.

## Build

Leteo requires Rust 1.97 or newer.

```powershell
cargo fmt --all
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

CI runs the tests. The formatting and the lints are on you before you commit,
which is why they are listed here and in [`AGENTS.md`](AGENTS.md) rather than
only in a workflow.

The cloud tests need a real PostgreSQL and are skipped without one. Point
`TEST_DATABASE_URL` at a throwaway database and run `cargo test -- --ignored`;
they create and drop their own schema, and are not written to share one.

Contributors — human or agent — should read [`AGENTS.md`](AGENTS.md) first.

## Documentation

Longer write-ups of individual measurements live in [`docs/`](docs/). The first
is [*there was nothing worth tuning*](docs/nothing-worth-tuning.md): the third
search stage answers questions belonging to another project 90.2% of the time,
which is *more* often than it answers its own, and four rules swept across their
whole range say that is not a threshold anybody can fix.

The second is [*does memory save tokens?*](docs/does-memory-save-tokens.md),
which asks the question this project was launched with and answers it against
itself: on questions the repository already answers the saving is inside the
noise, on questions it cannot answer the agent without memory spends more and
never gets an answer — in August it answered something else, confidently, and in
November it said it could not find it — and six of eleven sampled memories
from the opening block turn out to be recoverable from the repository anyway —
code, specs, tests and the git history together.

The third is [*Leteo against other memory engines, measured*](docs/comparison.md):
the same synthetic corpus saved into Engram, basic-memory, server-memory, mem0
and claude-mem as well as Leteo, the same queries asked of each engine's own
search, and the numbers one run produced — generated from the harness so they
cannot drift, with each engine's measured version beside it.

## Environment

**None of these has to be set.** This is an inventory of every variable the
binary reads — a test fails the build when the binary honours one this table
leaves out — and not a list of things to configure. `leteo setup` writes what an
installation needs into each agent's own configuration file, and the choices you
make in the interface are kept in [`settings.json`](#settings). Neither of them
sets a variable in your environment.

Most are a command-line flag as well, and the flag wins: the variable is read
only when the command line does not answer the same question.

| Variable | Flag | Purpose |
| --- | --- | --- |
| `LETEO_DATA_DIR` | `--data-dir` | Local data directory; defaults to `~/.leteo` |
| `LETEO_DATABASE` | `--database` | Explicit local SQLite path |
| `LETEO_TOOLS` | `mcp --tools` | `agent`, `admin`, `all`, or single tool names. Every tool when nothing names any |
| `LETEO_MODEL_DIR` | — | A directory holding the semantic search model, looked in before anywhere else |
| `LETEO_MODEL_URL` | `model install --url` | Where `leteo model install` and `leteo setup` fetch the model from, instead of the files committed at this version's tag: a directory holding the three files under their own names |
| `LETEO_PROJECT` | `mcp --project` | Project the MCP server trusts for the whole process; without it, the working directory decides |
| `LETEO_AGENT_CLI` | `conflicts scan --semantic` | Agent CLI that judges conflict candidates: `claude` or `opencode` |
| `LETEO_SYSTEM_LANGUAGE` | — | Language this machine works in, when `LANG` does not say. Read once, to offer it in `leteo setup` |

Two are worth a sentence more, because they are where the flag winning bites:

- `LETEO_TOOLS` is already answered for every agent Leteo sets up: the MCP entry
  it writes runs `leteo mcp --tools=agent`. Exporting the variable afterwards
  changes nothing for that agent — edit the profile in its configuration file,
  or run the setup again.
- `LETEO_DATA_DIR` is the one with a real reason to be exported. The MCP server
  is started by the agent rather than by you, so a database somewhere other than
  `~/.leteo` has to reach it either through that agent's environment or as a
  `--data-dir` in the command its configuration runs.

### Cloud, on your machine

`leteo cloud config set` persists the server and the token in the data directory
and is how this is configured. These two are read only where that file leaves
the field empty, so a setup that predates it keeps working unchanged.

| Variable | Purpose |
| --- | --- |
| `LETEO_CLOUD_SERVER` | Cloud base URL for `cloud health`, `cloud sync` and the client config |
| `LETEO_CLOUD_TOKEN` | Sync bearer token, at least 32 bytes |

`leteo cloud serve` reads `LETEO_CLOUD_TOKEN` too, as its own legacy static
token — on a machine that is both client and server, one name means two things.

### Cloud, on the server

These belong to whoever runs `leteo cloud serve`, and they are set where that
service is defined — see
[`docker/docker-compose.yml`](docker/docker-compose.yml). There is no wizard for
them on purpose: they are deployment secrets rather than preferences, and none
of this applies to a normal installation.

| Variable | Purpose |
| --- | --- |
| `LETEO_DATABASE_URL` | PostgreSQL URL for cloud serve |
| `LETEO_DASHBOARD_SECRET` | Dashboard signing secret, at least 32 bytes |
| `LETEO_CLOUD_TOKEN_PEPPER` | Managed-token HMAC pepper, at least 32 bytes |
| `LETEO_CLOUD_ADMIN` | Optional legacy admin bearer token, at least 32 bytes |
| `LETEO_CLOUD_ALLOWED_PROJECTS` | Required allowlist for legacy cloud tokens |
| `LETEO_CLOUD_HOST` | Cloud bind host; defaults to `127.0.0.1` |
| `LETEO_CLOUD_PORT` | Cloud port; defaults to `8080` |
| `LETEO_CLOUD_MAX_POOL` | PostgreSQL connection-pool limit |
| `LETEO_CLOUD_MAX_PUSH_BYTES` | Maximum cloud push body size |

**Limits on a request.** A request has 25 seconds from arrival to its response,
time spent waiting for a slot included, and at most 64 run at once; the rest
wait for a slot. A request past the deadline, and one that fails because the
database is busy or unreachable (the pool's five-second acquire timeout, a
server out of connections, a connection that cannot be made), is answered `503`
with `Retry-After: 5`, and the sync client retries it on its backoff. Any other
database error is a `500`. Neither limit is configurable.

**Browsing what the server holds.** Sign in at `/dashboard/login` with an admin
token and `/dashboard` links to a read-only browse: the projects, each
project's sessions and memories, and a search over memory titles, content and
topic keys. It is server-rendered, edits nothing, and shows the current state of
the log, so a deleted memory does not appear. Being an admin lets you sign in
but is not a pass to every project: the browse shows only the projects your
token holds a grant on (all of them for a `*` grant), and asking for any other
project by name is refused with 403. Lists are cut at 200 projects, 100
sessions, 100 memories or 50 search matches, and the page says when it was cut.
Administering users, grants and tokens is not part of it.

## License And Attribution

Leteo is distributed under the MIT License. See [LICENSE](LICENSE) and
[NOTICE](NOTICE) for upstream attribution and the exact reference revision.
Tagged binary archives also include a generated `THIRD_PARTY_LICENSES.html`
covering their Rust dependencies.
