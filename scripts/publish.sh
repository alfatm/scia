#!/usr/bin/env bash
# publish.sh DIRECTORY — publishes the version of Cargo.toml as a release on GitHub, with the archive in DIRECTORY. The
# release is a draft until all of it is there, and gets its tag only then, so a run that broke off is started anew.
set -euo pipefail

fail() {
    echo "publish: $*" >&2
    exit 1
}

output=$(cd "$1" && pwd)
cd "$(dirname "${BASH_SOURCE[0]}")/.."
repository=alfatm/scia

head=$(git rev-parse HEAD)
require_head() {
    local changes now
    changes=$(git status --porcelain)
    [[ -z $changes ]] || fail "the worktree has changes"
    now=$(git rev-parse HEAD)
    [[ $now == "$head" ]] || fail "HEAD moved from $head to $now"
}
require_head
git fetch --quiet origin main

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
packed=$(<"$output/COMMIT")
[[ $packed == "$head" ]] || fail "$archive is of $packed; run just package"

[[ $head == "$(git rev-parse origin/main)" ]] || fail "HEAD is not origin/main; push it first"

releases=$(gh release list --repo "$repository" --limit 100 --json tagName,isDraft)
state=$(jq -r --arg tag "$tag" '.[] | select(.tagName == $tag) | if .isDraft then "draft" else "public" end' <<<"$releases")
taken=$(git ls-remote origin "refs/tags/$tag" | cut -f 1)
[[ $state != public ]] || fail "$tag is public already, from $taken; raise the version"
[[ -z $taken ]] || fail "the tag $tag exists without a public release"

echo "$notes"
echo
read -rp "Publish scia $version ($head)? Type the version: " answer
[[ $answer == "$version" ]] || fail "nothing was published"
require_head

# A draft of an earlier try may be of another commit.
if [[ $state == draft ]]; then
    gh release delete "$tag" --repo "$repository" --yes
fi
gh release create "$tag" "$archive" "$output/SHA256SUMS" --repo "$repository" --draft --target "$head" \
    --title "scia $version" --notes "$notes"
gh release edit "$tag" --repo "$repository" --draft=false
echo "published scia $version: https://github.com/$repository/releases/tag/$tag"
