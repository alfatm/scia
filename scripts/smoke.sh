#!/usr/bin/env bash
# smoke.sh DIRECTORY IMAGE… — takes the archive in DIRECTORY through a small job in each image: it finds, renames and
# applies in a copy of the test project. The images hold nothing for it; the toolchain with rust-analyzer is the one here,
# because scia comes without a language server.
set -euo pipefail

output=$(cd "$1" && pwd)
shift
cd "$(dirname "${BASH_SOURCE[0]}")/.."
(cd "$output" && sha256sum --check --quiet SHA256SUMS)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/scia" "$work/project" "$work/config"
tar --extract --gzip --strip-components 1 --directory "$work/scia" --file "$output"/scia-*.tar.gz
cp -R tests/fixtures/rust-service/. "$work/project"
cat >"$work/config/config.toml" <<'TOML'
version = 1
default_server = "rust"
routes = [{ server = "rust", language_id = "rust", extensions = [".rs"] }]
[servers.rust]
executable = "/toolchain/bin/rust-analyzer"
TOML

job=$(
    cat <<'JOB'
set -euo pipefail
export HOME=/root PATH=/scia:/toolchain/bin:/usr/bin:/bin CARGO_NET_OFFLINE=true
if command -v lspctl; then exit 1; fi
mkdir -p "$HOME/.config/lspctl"
cp /config/config.toml "$HOME/.config/lspctl/"
cp -R /project "$HOME/project"
cd "$HOME/project"
workspace=(--workspace .)
scia version >/dev/null
scia doctor --start "${workspace[@]}" >/dev/null
scia refs UserService/create --count --format compact "${workspace[@]}"
answer=$(scia rename UserService/create enrol "${workspace[@]}")
preview=$(grep --only-matching --max-count 1 '"previewId":"[^"]*' <<<"$answer")
scia apply "${preview##*\"}" "${workspace[@]}" >/dev/null
grep --quiet 'service.enrol(name)' src/api.rs
grep --quiet 'users.enrol(' tests/service.rs
cargo check --quiet --tests
scia backend session stop "${workspace[@]}" >/dev/null
JOB
)
for image in "$@"; do
    echo "smoke: $image"
    docker run --rm --network none \
        --volume "$work/scia:/scia:ro" --volume "$work/project:/project:ro" --volume "$work/config:/config:ro" \
        --volume "$(rustc --print sysroot):/toolchain:ro" \
        "$image" bash -c "$job"
done
