#!/usr/bin/env bash
# A SQL migration (`hub/src/db/v<N>.sql`) that shipped in a release tag may not be renamed,
# removed, or edited: a Hub that ran it holds every later build to that schema version.
# Adapted from Eta's check-migrations-frozen.sh for UnTread's `hub/src/db/v*.sql`.
#
#   scripts/check-migrations-frozen.sh [<previous tag>] [<commit>]
#
# Compares `hub/src/db/v*.sql` at <commit> (default HEAD) against <previous tag>: by default
# the latest release tag (`v*`, `hub-v*`, or a post-freeze `client-v*` tag that carries this
# gate) below $TAG (if set). Every `v<N>.sql` present in that tag must still exist at <commit>
# with the exact same git blob hash. Needs tags fetched (`fetch-tags: true` in CI).
set -euo pipefail

DIR="hub/src/db"
commit=${2:-HEAD}
previous=${1:-}

if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  echo "::error::check-migrations-frozen: not inside a git repository" >&2
  exit 2
fi
if ! commit_sha=$(git rev-parse --verify "${commit}^{commit}" 2>/dev/null); then
  echo "::error::check-migrations-frozen: invalid target commit '$commit'" >&2
  exit 2
fi

if [[ -z $previous ]]; then
  current=${TAG:-}
  # Check hub release tags (`v*`, `hub-v*`) first; `-` sorts before its release (semver).
  hub_tags=$(git -c versionsort.suffix=- tag --list 'v*' 'hub-v*' --sort=v:refname)
  while IFS= read -r tag; do
    [[ -z $tag ]] && continue
    [[ $tag =~ ^(v|hub-v)[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || continue
    [[ $tag == "$current" ]] && break
    previous=$tag
  done <<< "$hub_tags"

  # Fall back to post-freeze `client-v*` tags (tags that already carry this freeze gate).
  if [[ -z $previous ]]; then
    client_tags=$(git -c versionsort.suffix=- tag --list 'client-v*' --sort=v:refname)
    while IFS= read -r tag; do
      [[ -z $tag ]] && continue
      [[ $tag =~ ^client-v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || continue
      [[ $tag == "$current" ]] && break
      git cat-file -e "$tag:scripts/check-migrations-frozen.sh" 2>/dev/null || continue
      previous=$tag
    done <<< "$client_tags"
  fi
fi

# Always verify migrations exist at $commit so a broken path or empty checkout cannot pass vacuously.
current_tree=$(git ls-tree -r "$commit_sha" -- "$DIR/")
current_count=0
while read -r _mode _type _blob path; do
  [[ $path =~ ^hub/src/db/v[0-9]+\.sql$ ]] || continue
  current_count=$((current_count + 1))
done <<< "$current_tree"
if [[ $current_count -eq 0 ]]; then
  echo "::error::check-migrations-frozen: found 0 migration files under $DIR/ at $(git rev-parse --short "$commit_sha")" >&2
  exit 1
fi

if [[ -z $previous ]]; then
  is_shallow=$(git rev-parse --is-shallow-repository 2>/dev/null || echo "false")
  tag_count=$(git tag --list | wc -l | tr -d '[:space:]')
  if [[ $is_shallow == "true" && $tag_count -eq 0 ]]; then
    echo "::warning::check-migrations-frozen: shallow clone with 0 tags fetched (ensure fetch-tags: true in CI); verified $current_count migration(s) exist at $(git rev-parse --short "$commit_sha")."
  else
    echo "::warning::check-migrations-frozen: no earlier frozen v* / hub-v* / post-freeze client-v* tag found yet ($tag_count tag(s) present); verified $current_count migration(s) exist at $(git rev-parse --short "$commit_sha")."
  fi
  exit 0
fi

if ! git rev-parse --verify "${previous}^{tree}" >/dev/null 2>&1; then
  echo "::error::check-migrations-frozen: invalid baseline ref '$previous'" >&2
  exit 2
fi

echo "Holding $DIR/v*.sql at $(git rev-parse --short "$commit_sha") to $previous."
broken=0
checked=0
prev_tree=$(git ls-tree -r "$previous" -- "$DIR/")
while read -r _mode _type blob path; do
  [[ $path =~ ^hub/src/db/v[0-9]+\.sql$ ]] || continue
  checked=$((checked + 1))
  now=$(git rev-parse -q --verify "$commit_sha:$path" || true)
  if [[ -z $now ]]; then
    echo "::error file=$path::$path is in $previous and gone or renamed here. Put it back and add a new migration (v<N+1>.sql) instead."
    broken=1
  elif [[ $now != "$blob" ]]; then
    echo "::error file=$path::$path changed since $previous. Put it back and add a new migration (v<N+1>.sql) instead."
    broken=1
  fi
done <<< "$prev_tree"

if [[ $checked -eq 0 ]]; then
  echo "::error::check-migrations-frozen: baseline $previous matched 0 migration files under $DIR/" >&2
  exit 1
fi
if [[ $broken != 0 ]]; then
  echo "A migration that went out in a tag stays frozen: add a new versioned migration file instead."
  exit 1
fi
echo "Every migration in $previous ($checked file(s)) is unchanged at $(git rev-parse --short "$commit_sha")."
