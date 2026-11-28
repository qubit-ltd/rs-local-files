#!/usr/bin/env bash
set -euo pipefail

project_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd -P)

worker_package="$project_root/worker/package.json"
if [[ -f "$worker_package" ]] && grep -Eq '"build:test-worker"[[:space:]]*:' "$worker_package"; then
    command -v node >/dev/null || { echo "error: Node.js is required to build the test worker" >&2; exit 1; }
    command -v corepack >/dev/null || { echo "error: Corepack is required to build the test worker" >&2; exit 1; }
    (
        cd "$project_root/worker"
        corepack pnpm install --frozen-lockfile --ignore-scripts
        corepack pnpm run build:test-worker
    )
fi

# rs-infra-ci's built-in `verify` task also runs the package suite. Route the
# reusable hosted workflow's supported verify selector through the project
# source-verification adapter instead.
if [[ $# -eq 1 && "$1" == "--only=verify" ]]; then
    exec "$project_root/.infra/project-ci-check.local.sh"
fi

exec "$project_root/.infra/bootstrap.sh" .infra/bin/ci-check.sh "$@"
