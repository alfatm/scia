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
    cp tests/fixtures/language-servers/*.json target/language-servers/
    npm ci --silent --ignore-scripts --prefix target/language-servers
    cargo test --locked --test languages -- --ignored
