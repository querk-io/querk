#!/usr/bin/env bash
# Runs inside the GitHub Action. Everything arrives as environment variables.
set -euo pipefail

command -v psql >/dev/null || { echo "::error::psql isn't on this runner. Add: sudo apt-get install -y postgresql-client"; exit 2; }

args=(--max-ratio "$IN_RATIO" --markdown "$RUNNER_TEMP/querk.md")
[ "$IN_ANALYZE" = true ] && args+=(--analyze)
[ "$IN_STRICT" = true ] && args+=(--strict)
[ -n "${QUERK_API_KEY:-}" ] && args+=(--push)
paths=()
while IFS= read -r p; do [ -n "$p" ] && paths+=("$p"); done <<<"$IN_PATHS"

code=0
"$QUERK_BIN" check "${args[@]}" -- "${paths[@]}" || code=$?

if [ -f "$RUNNER_TEMP/querk.md" ]; then
  cat "$RUNNER_TEMP/querk.md" >>"$GITHUB_STEP_SUMMARY"
  pr=$(jq -r '.pull_request.number // empty' "$GITHUB_EVENT_PATH")
  if [ "$IN_COMMENT" = true ] && [ -n "$pr" ]; then
    api="repos/$GITHUB_REPOSITORY/issues"
    old=$(gh api --paginate "$api/$pr/comments" \
      --jq '.[] | select(.user.type == "Bot" and (.body | startswith("<!-- querk-check -->"))) | .id' 2>/dev/null | head -n1 || true)
    if [ -n "$old" ]; then
      gh api -X PATCH "$api/comments/$old" -F "body=@$RUNNER_TEMP/querk.md" >/dev/null || echo "::warning::Couldn't update the pull request comment."
    else
      gh api -X POST "$api/$pr/comments" -F "body=@$RUNNER_TEMP/querk.md" >/dev/null ||
        echo "::warning::Couldn't comment. Add 'permissions: pull-requests: write' to the job. Pull requests from forks can't comment."
    fi
  fi
fi
exit "$code"
