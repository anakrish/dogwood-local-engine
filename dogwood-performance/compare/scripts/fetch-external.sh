#!/usr/bin/env bash
# Clones (or updates) the external engines the comparison crate builds against and checks out
# each at its pinned commit, detached. Idempotent: rerunning only fetches what is missing.
#
# The folder names are the sibling layout TL;DR's manifest expects (its Cargo.toml depends on
# `../regorus-optional-vstd`), so TL;DR builds unmodified from the clone.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
external="${DOGWOOD_EXTERNAL_DIR:-$here/../../.external}"

# name | url | commit (the only place the pinned refs are declared)
pins=(
  "junco-policy-main|https://github.com/junco-org/junco-policy|36ca7bba8771cf0287cb7672768646c60dae25ac"
  "junco-alt-take1|https://github.com/anakrish/tldr|aff2a8cb728d27f624b3087543a8d6e6d499a63b"
  "regorus-optional-vstd|https://github.com/anakrish/regorus|a952f1ddd0a24a7729867cd2bcbc927a4873c833"
)

mkdir -p "$external"
for pin in "${pins[@]}"; do
  IFS='|' read -r name url commit <<<"$pin"
  dir="$external/$name"
  if [[ ! -d "$dir/.git" ]]; then
    git init -q "$dir"
    git -C "$dir" remote add origin "$url"
  fi
  if ! git -C "$dir" cat-file -e "$commit^{commit}" 2>/dev/null; then
    git -C "$dir" fetch -q --depth 1 origin "$commit"
  fi
  git -C "$dir" -c advice.detachedHead=false checkout -q --detach "$commit"
  actual="$(git -C "$dir" rev-parse HEAD)"
  if [[ "$actual" != "$commit" ]]; then
    echo "error: $name is at $actual, expected $commit" >&2
    exit 1
  fi
  if [[ -n "$(git -C "$dir" status --porcelain --untracked-files=no)" ]]; then
    echo "error: $name has local modifications" >&2
    exit 1
  fi
  echo "$name $commit"
done
