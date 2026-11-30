#!/bin/sh
# Does the release gate tell the CI answers apart, and does it name the right
# reason for each refusal?
#
#   sh tools/release-gate/tests/check.sh
#
# `ci-status.sh` used to be a `run:` block in release.yml, where nothing ran it:
# `gh api --paginate --slurp ... --jq '...'` is refused by `gh` ("the --slurp
# option is not supported with --jq"), and under `set -e` that refused every
# tag, including tags on commits CI passed. Here the script runs behind a
# stand-in `gh` that serves one recorded API answer per case, with the real
# `jq`: a stand-in `jq` would assert nothing about the program the runner
# executes.
#
# Every refusal case names its own message, because a check that only read the
# exit status would pass against that broken command too — it exited 1 for every
# tag. The success case is the only one that may exit 0.

set -eu

cd "$(dirname "$0")/../../.."
REPO_DIR="$(pwd -P)"

# `mktemp` on its own line, so that its failure stops the check rather than
# leaving `$T` empty (issue #191).
T="$(mktemp -d)" || { echo "release-gate check could not run: mktemp -d failed" >&2; exit 2; }
T="$(cd "$T" && pwd -P)"
case "$T" in
    /*) [ -d "$T" ] && [ "$T" != "$REPO_DIR" ] ;;
    *) false ;;
esac || { echo "release-gate check could not run: no temporary directory of its own" >&2; exit 2; }
trap 'rm -rf "$T"' EXIT INT TERM

JQ="$(command -v jq)" || { echo "release-gate check cannot run: jq is not on PATH" >&2; exit 2; }
JQ_DIR="$(dirname "$JQ")"

mkdir -p "$T/bin"

# A stand-in gh. It serves the pages in $FAKE_PAGES, or fails the way the API
# does when $FAKE_STATUS names a status. The argument check is what catches the
# refused form coming back: `--slurp` with `--jq` is one call with more
# arguments than the gate makes, and the real `gh` rejects it.
cat > "$T/bin/gh" <<'EOF'
#!/bin/sh
if [ "$#" -ne 4 ]; then
    echo "stand-in gh was called with $# arguments: $*" >&2
    exit 99
fi
if [ "$1" != "api" ] || [ "$2" != "--paginate" ] || [ "$3" != "--slurp" ]; then
    echo "stand-in gh was called as: $*" >&2
    exit 99
fi
if [ "$4" != "repos/$REPO/actions/runs?head_sha=$SHA&per_page=100" ]; then
    echo "stand-in gh was asked for $4" >&2
    exit 99
fi
if [ -n "${FAKE_STATUS:-}" ]; then
    echo "HTTP ${FAKE_STATUS}: the API answered an error" >&2
    exit 1
fi
cat "$FAKE_PAGES"
EOF
chmod +x "$T/bin/gh"

SHA=0123456789abcdef0123456789abcdef01234567
failures=0

fail() {
    echo "FAIL: $1" >&2
    sed 's/^/  output: /' "$T/out" >&2
    failures=$((failures + 1))
}

# Runs the gate against `$T/pages.json`, or against a failing `gh` when
# $FAKE_STATUS names a status, and records its combined output in `$T/out`.
run() {
    : > "$T/out"
    if ( env -i PATH="$T/bin:$JQ_DIR:/usr/bin:/bin" \
            REPO="asanabrial/leteo" SHA="$SHA" GH_TOKEN="stand-in" \
            FAKE_PAGES="$T/pages.json" FAKE_STATUS="${FAKE_STATUS:-}" \
            sh "$REPO_DIR/tools/release-gate/ci-status.sh" \
            > "$T/out" 2>&1 ); then
        return 0
    fi
    return 1
}

# Expects the gate to accept the answer, and to say why.
accepts() {
    if ! run; then
        fail "$1: refused an answer it should have accepted"
        return
    fi
    grep -qF -- "$2" "$T/out" || fail "$1: accepted without naming '$2'"
}

# Expects the gate to refuse the answer, and to name $2.
refuses() {
    if run; then
        fail "$1: accepted an answer it should have refused"
        return
    fi
    grep -qF -- "$2" "$T/out" || fail "$1: refused without naming '$2'"
}

cat > "$T/pages.json" <<'EOF'
[{"total_count": 1, "workflow_runs": [
  {"name": "CI", "status": "completed", "conclusion": "success", "created_at": "2026-11-30T01:00:00Z"}
]}]
EOF
accepts "a completed success" "finished successfully"

cat > "$T/pages.json" <<'EOF'
[{"total_count": 1, "workflow_runs": [
  {"name": "CI", "status": "completed", "conclusion": "failure", "created_at": "2026-11-30T01:00:00Z"}
]}]
EOF
refuses "a completed failure" "completed failure"

cat > "$T/pages.json" <<'EOF'
[{"total_count": 1, "workflow_runs": [
  {"name": "CI", "status": "in_progress", "conclusion": null, "created_at": "2026-11-30T01:00:00Z"}
]}]
EOF
refuses "a run still in progress" "in_progress"

cat > "$T/pages.json" <<'EOF'
[{"total_count": 0, "workflow_runs": []}]
EOF
refuses "no runs at all" "no CI run exists"

# The CI run is on the second page, and the first page holds only another
# workflow: a gate that stopped at the first page answers "none" here.
cat > "$T/pages.json" <<'EOF'
[{"total_count": 2, "workflow_runs": [
  {"name": "Docs", "status": "completed", "conclusion": "success", "created_at": "2026-11-30T02:00:00Z"}
]},
 {"total_count": 2, "workflow_runs": [
  {"name": "CI", "status": "completed", "conclusion": "success", "created_at": "2026-11-30T01:00:00Z"}
]}]
EOF
accepts "a CI run on the second page" "finished successfully"

# Both pages hold a CI run and the newer one failed: the pages are compared,
# not read in order.
cat > "$T/pages.json" <<'EOF'
[{"total_count": 2, "workflow_runs": [
  {"name": "CI", "status": "completed", "conclusion": "success", "created_at": "2026-11-30T01:00:00Z"}
]},
 {"total_count": 2, "workflow_runs": [
  {"name": "CI", "status": "completed", "conclusion": "failure", "created_at": "2026-11-30T02:00:00Z"}
]}]
EOF
refuses "a newer failure on the second page" "completed failure"

# The pipeline's other half: `gh` fails, so the step fails. Under `set -e` that
# is the script's own exit; the check is that no success was reported either.
FAKE_STATUS=502
if run; then
    fail "a failing gh: the gate accepted an answer the API never gave"
fi
if grep -qF -- "finished successfully" "$T/out"; then
    fail "a failing gh: the gate reported success"
fi
FAKE_STATUS=

if [ "$failures" -ne 0 ]; then
    echo "release-gate check: $failures failed" >&2
    exit 1
fi
echo "release-gate check: ci-status.sh reads every page, accepts only a finished success, and names each refusal"
