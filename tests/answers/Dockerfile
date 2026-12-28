# What the answers of scia depend on besides scia, each at one version: `just answers`.
FROM node:24-trixie-slim@sha256:fc3d17e5f2086c620cceb5410af6a7b1e44e6e3079865fbd991101784c896fe6 AS node
WORKDIR /servers
COPY assets/language-servers/*.json ./
RUN npm ci --silent --ignore-scripts

FROM rust:1.100.1-slim-trixie@sha256:ad7ede69a91f2774ba938f9beeb7971568f056854f269b7be7b27cfb4d72062e
RUN apt-get update -q && apt-get install -qy --no-install-recommends git python3 && rm -rf /var/lib/apt/lists
RUN rustup component add rust-analyzer rust-src
COPY --from=node /usr/local/bin/node /usr/local/bin/
COPY --from=node /servers /servers
# Not by the name in PATH, which is rustup's own program.
RUN ln -s "$(rustup which rust-analyzer)" /servers/node_modules/.bin/rust-analyzer
WORKDIR /scia
# All crates now, because the tests have no network. The manifest names an example, so it must be there.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src examples && touch src/lib.rs examples/agents.rs && cargo fetch --locked && chmod -R a+rwX "$CARGO_HOME" && mkdir -m 777 /target
# The build script of the backend asks git for the commit of its sources, which another user owns here.
RUN git config --system safe.directory "*"
# As the user who calls it, so that accepted answers belong to them.
ENV HOME=/tmp CARGO_NET_OFFLINE=true CARGO_TARGET_DIR=/target
CMD ["cargo", "test", "--locked", "--test", "answers", "--", "--include-ignored"]
