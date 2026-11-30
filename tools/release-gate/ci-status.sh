#!/bin/sh
# Does the tagged commit carry a CI run that finished successfully?
#
# `.github/workflows/release.yml` runs this before any other job on a tag, so it
# is the only thing between a tag and a release. It lives here rather than in
# that workflow's `run:` block because nothing exercised it there, and the query
# it used to hold was refused by `gh` (`--slurp` together with `--jq`): under
# `set -e` that refused every tag, including tags on commits CI passed, and the
# suite stayed green. `tests/check.sh` beside this file runs it against fixed API
# answers.
#
# The caller sets REPO ("owner/name"), SHA and GH_TOKEN; a missing one is an
# error under `set -u` rather than an empty URL.
#
# No `pipefail`: the runner's `sh` is dash, which has none, so the failure of
# `gh` is caught by reading its output into `pages` before `jq` sees it. A
# failing `gh` ends the script at `set -e` instead of handing `jq` an empty
# string, which is the same guarantee the pipeline needed.
set -eu

# Every page, not the first: a commit can carry more runs than one page holds,
# and reading only the first would answer "none" for a commit whose CI run sits
# on page two. `--slurp` collects the pages into one array so the newest CI run
# is chosen across all of them, and the filter is written once.
pages=$(gh api --paginate --slurp \
    "repos/$REPO/actions/runs?head_sha=$SHA&per_page=100")
latest=$(printf '%s\n' "$pages" | jq -r '[.[] | .workflow_runs[] | select(.name == "CI")]
                 | sort_by(.created_at)
                 | last
                 | if . == null then "none" else "\(.status) \(.conclusion)" end')

case "$latest" in
  "completed success")
    echo "the newest CI run for $SHA finished successfully"
    ;;
  none)
    echo "::error::no CI run exists for $SHA. A tag may only name a commit CI has run on: push it to a branch and wait for the run before tagging."
    exit 1
    ;;
  *)
    echo "::error::the newest CI run for $SHA is not a finished success: $latest. A tag on a commit without a green CI run does not publish."
    exit 1
    ;;
esac
