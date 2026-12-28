set positional-arguments

[private]
default:
    @just --list

lint:
    cargo deny --log-level error check --hide-inclusion-graph advisories bans sources
    cargo fmt --check
    cargo sort -c
    cargo machete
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
    cp assets/language-servers/*.json target/language-servers/
    npm ci --silent --ignore-scripts --prefix target/language-servers
    cargo test --locked --test languages -- --ignored

# scia for Windows and macOS, under target/; needs cargo-xwin, cargo-zigbuild and zig 0.15, and the Rust targets
build-others:
    cargo xwin build --release --locked --target x86_64-pc-windows-msvc
    cargo zigbuild --release --locked --target aarch64-apple-darwin
    cargo zigbuild --release --locked --target x86_64-apple-darwin

# an agent on four tasks, with text search and with scia, in at most ten minutes; needs Claude Code or OpenCode
bench-agents *args:
    cargo build --release --locked
    cargo run --quiet --release --locked --example agents -- "$@"

# the answers in tests/snapshots, in a container without a network; `just answers accept` writes them anew
answers mode="check":
    mkdir -p tests/snapshots target/answers
    docker run --rm --network none --user "$(id -u):$(id -g)" \
        --volume "$PWD:/scia:ro" --volume "$PWD/tests/snapshots:/scia/tests/snapshots" --volume "$PWD/target/answers:/target" \
        --env INSTA_UPDATE={{ if mode == "accept" { "always" } else { "no" } }} "$(docker build --quiet --file tests/answers/Dockerfile .)"
