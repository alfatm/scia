set positional-arguments

[private]
default:
    @just --list

lint:
    cargo deny --log-level error check --hide-inclusion-graph advisories bans sources
    cargo fmt --check
    cargo sort -c
    cargo machete
    git ls-files -z '*.sh' | xargs -0 shellcheck
    cargo clippy --locked --all-targets -- -D warnings

fix:
    cargo clippy --fix --allow-dirty --allow-staged --all-targets
    cargo fmt
    cargo sort
    cargo machete --fix

test *args:
    cargo test --locked "$@"

# with the TypeScript and Svelte servers, which it installs under target/; needs npm
test-languages:
    mkdir -p target/language-servers
    cp tests/fixtures/language-servers/*.json target/language-servers/
    npm ci --silent --ignore-scripts --prefix target/language-servers
    cargo test --locked --test languages -- --ignored

# the oldest Rust that the manifest promises
msrv:
    cargo +$(sed -n 's/^rust-version = "\(.*\)"/\1/p' Cargo.toml) check --locked --target-dir target/msrv

# the archive for GitHub, into dist/, with the commit it is of
package:
    rm -rf dist
    cargo fetch --locked
    scripts/release.sh dist
    git describe --always --dirty --abbrev=40 --exclude '*' > dist/COMMIT

# the packed binary alone, on a clean Ubuntu and a clean Arch; needs docker
smoke: package
    scripts/smoke.sh dist ubuntu:24.04 archlinux:latest

# everything that `publish` wants to pass; publishes nothing
verify: lint msrv test test-languages smoke

# to GitHub and crates.io, after `verify` and a question; goes on where a broken off one stopped
publish: verify
    scripts/publish.sh dist
