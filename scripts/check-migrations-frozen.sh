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

if [[ -z $previous ]]; then
  current=${TAG:-}
  # Check hub release tags (`v*`, `hub-v*`) first; `-` sorts before its release (semver).
  while read -r tag; do
    [[ $tag =~ ^(v|hub-v)[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || continue
    [[ $tag == "$current" ]] && break
    previous=$tag
  done < <(git -c versionsort.suffix=- tag --list 'v*' 'hub-v*' --sort=v:refname)

  # Fall back to post-freeze `client-v*` tags (tags that already carry this freeze gate).
  if [[ -z $previous ]]; then
    while read -r tag; do
      [[ $tag =~ ^client-v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || continue
      [[ $tag == "$current" ]] && break
      git cat-file -e "$tag:scripts/check-migrations-frozen.sh" 2>/dev/null || continue
      previous=$tag
    done < <(git -c versionsort.suffix=- tag --list 'client-v*' --sort=v:refname)
  fi
fi

if [[ -z $previous ]]; then
  echo "No earlier frozen v* / hub-v* / client-v* tag: nothing to hold $DIR/v*.sql to yet."
  exit 0
fi

echo "Holding $DIR/v*.sql at $(git rev-parse --short "$commit") to $previous."
broken=0
checked=0
while read -r _mode _type blob path; do
  [[ $path =~ ^hub/src/db/v[0-9]+\.sql$ ]] || continue
  checked=$((checked + 1))
  now=$(git rev-parse -q --verify "$commit:$path" || true)
  if [[ -z $now ]]; then
    echo "::error file=$path::$path is in $previous and gone or renamed here. Put it back and add a new migration (v<N+1>.sql) instead."
    broken=1
  elif [[ $now != "$blob" ]]; then
    echo "::error file=$path::$path changed since $previous. Put it back and add a new migration (v<N+1>.sql) instead."
    broken=1
  fi
done < <(git ls-tree -r "$previous" -- "$DIR/")

if [[ $broken != 0 ]]; then
  echo "A migration that went out in a tag stays frozen: add a new versioned migration file instead."
  exit 1
fi
echo "Every migration in $previous ($checked file(s)) is unchanged at $(git rev-parse --short "$commit")."
