#!/usr/bin/env bash
# publish.sh DIRECTORY — publishes the version of Cargo.toml: a draft on GitHub with the archive in DIRECTORY, then
# crates.io, then the draft becomes public and gets the tag. What is done already is not done again, so a run that broke
# off is started anew. crates.io goes in the middle because it alone cannot be taken back.
set -euo pipefail

fail() {
    echo "publish: $*" >&2
    exit 1
}

output=$(cd "$1" && pwd)
cd "$(dirname "${BASH_SOURCE[0]}")/.."
repository=alfatm/scia

changes=$(git status --porcelain)
[[ -z $changes ]] || fail "the worktree has changes"
git fetch --quiet origin main
head=$(git rev-parse HEAD)
[[ $head == "$(git rev-parse origin/main)" ]] || fail "HEAD is not origin/main; push it first"

metadata=$(cargo metadata --locked --no-deps --format-version 1)
version=$(jq -r '.packages[0].version' <<<"$metadata")
tag=v$version
notes=$(awk -v start="## $version" '
    /^## / { inside = $0 == start || index($0, start " ") == 1; next }
    inside { print }' CHANGELOG.md)
[[ $notes == *[![:space:]]* ]] || fail "CHANGELOG.md has no section \"## $version\""
archive=$output/scia-$version-$(rustc -vV | sed -n 's/^host: //p').tar.gz
[[ -f $archive ]] || fail "no $archive; run just package"
(cd "$output" && sha256sum --check --quiet SHA256SUMS)

# The version on crates.io must be the commit that everything here was tested with.
backend=$(jq -r '.packages[0].dependencies[] | select(.name == "scia-lspctl") | "\(.req) \(.source)"' <<<"$metadata")
backend_version=${backend%% *}
backend_version=${backend_version#=}
backend_commit=${backend##*rev=}
backend_published=$(scripts/published-commit.sh scia-lspctl "$backend_version")
[[ -n $backend_published ]] || fail "scia-lspctl $backend_version is not on crates.io; run just publish in the fork first"
[[ $backend_published == "$backend_commit" ]] ||
    fail "scia-lspctl $backend_version on crates.io is $backend_published, and Cargo.toml pins $backend_commit"

published=$(scripts/published-commit.sh scia "$version")
[[ -z $published || $published == "$head" ]] ||
    fail "$version is on crates.io already, from $published; raise the version"

releases=$(gh release list --repo "$repository" --limit 100 --json tagName,isDraft)
state=$(jq -r --arg tag "$tag" '.[] | select(.tagName == $tag) | if .isDraft then "draft" else "public" end' <<<"$releases")
if [[ $state == public ]]; then
    [[ -n $published ]] || fail "$tag is public on GitHub and not on crates.io; look at it by hand"
    echo "$version is published already"
    exit 0
fi
if [[ -z $state ]]; then
    taken=$(git ls-remote origin "refs/tags/$tag")
    [[ -z $taken ]] || fail "the tag $tag exists without a release"
fi

if [[ -z $published ]]; then
    cargo publish --locked --dry-run
fi
echo "$notes"
echo
read -rp "Publish scia $version ($head) for good? Type the version: " answer
[[ $answer == "$version" ]] || fail "nothing was published"

# A draft of an earlier try may be of another commit.
if [[ $state == draft ]]; then
    gh release delete "$tag" --repo "$repository" --yes
fi
gh release create "$tag" "$archive" "$output/SHA256SUMS" --repo "$repository" --draft --target "$head" \
    --title "scia $version" --notes "$notes"
if [[ -z $published ]]; then
    cargo publish --locked
fi
gh release edit "$tag" --repo "$repository" --draft=false
echo "published scia $version: https://github.com/$repository/releases/tag/$tag"
