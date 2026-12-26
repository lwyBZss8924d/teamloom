#!/usr/bin/env bash
# Run the trusted checkout's scanner against the current repository, without checking out old code.
set -euo pipefail
if [[ $# -lt 1 || $# -gt 2 ]]; then
    echo 'Usage: scripts/check-release-range.sh <published-base> [<candidate>]' >&2
    exit 2
fi
if [[ ${TEAMLOOM_HYGIENE_DENYLIST_FILE:-} != /* ]]; then
    echo 'Release scan requires an absolute external TEAMLOOM_HYGIENE_DENYLIST_FILE' >&2
    exit 2
fi
export GIT_NO_LAZY_FETCH=1 GIT_NO_REPLACE_OBJECTS=1 GIT_TERMINAL_PROMPT=0
TEAMLOOM_RELEASE_REPO=$(git rev-parse --show-toplevel)
if [[ $(git rev-parse --is-shallow-repository) != false ]]; then
    echo 'Release scan requires complete local history' >&2
    exit 2
fi
base=$(git rev-parse --verify --end-of-options "$1^{commit}" 2>/dev/null) || exit 2
head=$(git rev-parse --verify --end-of-options "${2:-HEAD}^{commit}" 2>/dev/null) || exit 2
if [[ "$base" == "$head" ]] || ! git merge-base --is-ancestor "$base" "$head"; then
    echo 'The published base must be a strict ancestor of the candidate' >&2
    exit 2
fi
export TEAMLOOM_RELEASE_REPO TEAMLOOM_RELEASE_RANGE="$base..$head"
cd "$(dirname "$0")/.."
# A successful cargo invocation that selected zero tests must never pass this gate.
RUST_BACKTRACE=0 cargo test --quiet --locked -p teamloom-core --test hygiene_zero_leak \
    -- --ignored --exact release_range --nocapture 2>&1 |
    awk -v range="$TEAMLOOM_RELEASE_RANGE" '
        index($0, "Verified " range ": ") == 1 { print; verified = 1 }
        /^(hygiene failure:|non-public author or committer|credential filename in|unsupported Git entry in)/ { print }
        END { if (!verified) { print "Release scan failed or incomplete." > "/dev/stderr"; exit 1 } }
    '
