#!/usr/bin/env bash
# Builds scia and packs it with its licences: scia-<version>-<host triple>.tar.gz and SHA256SUMS. Publishes nothing.
# Needs what `cargo fetch --locked` brings, GNU tar and jq; the network is never used.
set -euo pipefail

# A crate passes when these alone satisfy its licence expression.
allowed=(MIT Apache-2.0 BSD-3-Clause Unicode-3.0)

# "crate licence" pairs that pass outside the list, so that a crate that changes its licence is refused again.
declare -A exceptions=(
    # By way of lspctl and `directories`. The MPL covers only the crate's own files, which are used unchanged; it asks
    # that whoever gets the binary is told where their source is, and the notices name it.
    ["option-ext MPL-2.0"]=1
)

# A shorter licence file only names the licence (typenum has one of 17 bytes); the real texts have about 1000 or more.
shortest_text=500

fail() {
    echo "release: $*" >&2
    exit 1
}

# Whether the SPDX expression $1 holds with only the allowed licences. `/` is an old spelling of OR.
is_allowed() {
    local expression=$1 formula='' tokens token id value
    expression=${expression// WITH /-WITH-}
    expression=${expression//\// OR }
    expression=${expression//(/ ( }
    expression=${expression//)/ ) }
    read -ra tokens <<<"$expression"
    for token in "${tokens[@]}"; do
        case $token in
        '(' | ')') formula+=$token ;;
        AND) formula+='&&' ;;
        OR) formula+='||' ;;
        *)
            value=0
            for id in "${allowed[@]}"; do
                if [[ $token == "$id" ]]; then value=1; fi
            done
            formula+=" $value "
            ;;
        esac
    done
    ((formula))
}

# The notices of every crate in the TSV file $1: name, version, licence, source, directory.
notices() {
    local name version licence source directory files file size has_text
    echo "scia contains the crates below. Each is listed with its licence, the address of its source, and its own"
    echo "licence and notice files in full."
    while IFS=$'\t' read -r name version licence source directory; do
        if ! is_allowed "$licence" && [[ ! -v exceptions["$name $licence"] ]]; then
            fail "$name $version: the licence $licence is not allowed"
        fi
        printf '\n%s\n%s %s\nlicence: %s\nsource: %s\n' "$(printf '=%.0s' {1..80})" \
            "$name" "$version" "$licence" "$source"
        files=$(cd "$directory" && find . -type f -regextype posix-extended \
            -iregex '.*/[^/]*(licen[cs]e|copying|copyright|notice)[^/]*' -not -iname '*.rs' | sort)
        has_text=false
        while IFS= read -r file; do
            [[ -n $file ]] || continue
            size=$(wc -c <"$directory/$file")
            if [[ ${file,,} =~ licen[cs]e|copying ]] && ((size >= shortest_text)); then has_text=true; fi
            printf '\n--- %s\n\n' "${file#./}"
            cat "$directory/$file"
            echo
        done <<<"$files"
        $has_text || fail "$name $version: no licence text in $directory"
    done <"$1"
}

[[ $# == 1 ]] || fail "usage: scripts/release.sh OUTPUT_DIRECTORY"
mkdir -p "$1"
output=$(cd "$1" && pwd)
cd "$(dirname "${BASH_SOURCE[0]}")/.."
export LC_ALL=C
# The archive is named after the host.
unset CARGO_BUILD_TARGET

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

host=$(rustc -vV | sed -n 's/^host: //p')
cargo metadata --locked --offline --format-version 1 --filter-platform "$host" >"$work/metadata.json"
version=$(jq -r '.resolve.root as $root | .packages[] | select(.id == $root) | .version' "$work/metadata.json")

# The metadata merges in what only the tests need, so cargo tree says which crates are linked. Procedural macros run in
# the compiler and are not.
cargo tree --locked --offline --edges normal,no-proc-macro --target "$host" --prefix none --format '{p}' \
    >"$work/tree.txt"
jq -r --rawfile tree "$work/tree.txt" '
    .resolve.root as $root
    | [.packages[] | {key: "\(.name) v\(.version)", value: .}] | group_by(.key) as $packages
    | ($packages | map({key: .[0].key, value: map(.value)}) | from_entries) as $packages
    | [$tree | split("\n")[] | select(. != "") | split(" ")[:2] | join(" ")] | unique[]
    | ($packages[.] // error("\(.) is not in the metadata"))[]
    | select(.id != $root)
    | [
        .name,
        .version,
        .license // "(none given)",
        (.source // "(none given)"
            | if startswith("registry+https://github.com/rust-lang/crates.io-index") then null
              else ltrimstr("git+") end) // "https://crates.io/crates/\(.name)/\(.version)",
        (.manifest_path | rtrimstr("/Cargo.toml"))
      ]
    | @tsv' "$work/metadata.json" >"$work/crates.tsv"
[[ -s $work/crates.tsv ]] || fail "no crates found"

name=scia-$version-$host
mkdir "$work/$name"
notices "$work/crates.tsv" >"$work/$name/THIRD-PARTY-NOTICES"

# Neither the builder's directories nor flags from their own cargo configuration get into the binary.
remap="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"$'\x1f'"--remap-path-prefix=$PWD=/scia"
remap+=$'\x1f'"--remap-path-prefix=$(rustc --print sysroot)=/rust"
CARGO_ENCODED_RUSTFLAGS=$remap cargo build --release --locked --offline --message-format json-render-diagnostics >"$work/build.json"
binary=$(jq -r 'select(.reason == "compiler-artifact" and .target.name == "scia") | .executable // empty' \
    "$work/build.json")
[[ -x $binary ]] || fail "cargo built no scia binary"

# The standard library is linked in too, and cargo metadata does not know it.
std_notice=$(rustc --print sysroot)/share/doc/rust/COPYRIGHT-library.html
[[ -s $std_notice ]] || fail "the toolchain has no $std_notice"
install -m 644 "$std_notice" "$work/$name/RUST-LIBRARY-NOTICES.html"

install -m 755 "$binary" "$work/$name/scia"
install -m 644 README.md LICENSE-MIT LICENSE-APACHE "$work/$name/"
chmod 755 "$work/$name"
chmod 644 "$work/$name/THIRD-PARTY-NOTICES"

# The same checkout gives the same bytes: nothing of the user, the clock or the directory order gets in.
tar --create --format ustar --sort name --owner 0 --group 0 --numeric-owner \
    --mtime "@$(git log -1 --format=%ct)" --directory "$work" "$name" | gzip -9n >"$work/$name.tar.gz"
(cd "$work" && sha256sum "$name.tar.gz" >SHA256SUMS)
mv "$work/$name.tar.gz" "$work/SHA256SUMS" "$output/"
echo "$output/$name.tar.gz"
