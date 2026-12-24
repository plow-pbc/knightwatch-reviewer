# Reviewer image: everything review-one-pr.sh shells out to, plus the
# docker CLI to talk to the dind sidecar. Repo code is COPYed in; target
# repos are cloned at review time into the per-container REPOS_DIR.
FROM node:24.15.0-bookworm

# gh 2.90.0: review-one-pr.sh requests the `closingIssuesReferences` field on
# `gh pr view --json`. Despite an earlier claim that 2.65 added it, 2.65.0
# actually rejects it ("Unknown JSON field") — it lands in a later release. Pin
# a version verified to speak it (install.sh enforces the same floor); a too-old
# gh makes every PR_DATA fetch return empty and aborts the review before posting.
ARG GH_VERSION=2.90.0
ARG JUST_VERSION=1.36.0
ARG DOCKER_CLI_VERSION=27.3.1
# Compose plugin: reviewed repos' `just test` (plow et al.) drive their db stack
# with `docker compose` (api/justfile `_ensure-dbs`). The static docker tarball
# below ships only the client, so without the plugin every compose-based suite
# died at db-setup with "unknown flag: --env-file" → "databases not ready" → a
# guaranteed false "🧪 Tests failed" on every PR. v5.1.x matches the dev host's
# compose line, so the reviewer runs what plow is actually tested against.
# knightwatch-reviewer's OWN suite needs it too: render-compose-smoke.sh accepts
# the generated file with `docker compose config` (client-side, no daemon), so
# this stays required even if no reviewed repo drives compose.
ARG COMPOSE_VERSION=5.1.4
# jq: PINNED to a static 1.7.x binary instead of bookworm's apt 1.6. plow's
# containers/plow-starter/start.sh gates agent startup on a readiness loop —
# `until curl -fsS --max-time 2 …/status | jq -e '.config_written == true'` —
# which depends on jq exiting NON-ZERO when curl produced no output (plowd
# unreachable → empty stdin). jq 1.6 exits 0 on empty input; jq 1.7 exits 4.
# Under 1.6 the gate false-passes on the first failed poll, start.sh skips the
# wait, and test_start_sh.bats's "FATAL exit when plowd /status never reachable"
# fails → a false "🧪 Tests failed" on every plow PR that reaches test-starter-
# shell. plow CI runs jq 1.7 (ubuntu noble); match it so the reviewer runs what
# plow is actually tested against.
ARG JQ_VERSION=1.7.1
ARG CODEX_CLI_VERSION=0.177.3
ARG UV_VERSION=0.13.17
# sha256 of each download above, so a swapped release asset fails the build.
ARG JQ_SHA256=5942c9b0934e510ee61eb3e30273f1b3fe2590df93933a93d7c58b81d19c8ff5
ARG GH_SHA256=7b530eee6a4bc2ad96d6eaa60d54ebd57b5dda4e2491f6aa48a6c679152484b2
ARG JUST_SHA256=bc7c9f377944f8de9cd0418b11d2955adebfa25a488c0b5e3dd2d2c0e9d732da
ARG DOCKER_CLI_SHA256=9b4f6fe406e50f9085ee474c451e2bb5adb119a03591f467922d3b4e2ddf31d3
ARG COMPOSE_SHA256=33b208d7e76639db742fae84b966cc01dacae58ca3fc4dabbc907045aefdf0c4
ARG UV_SHA256=aed32e5d7f83da8d91dc5cd266791282eb2c4d0393ae825d26786d1cf72ac55c

# System deps a reviewed repo's `just test` shells out to. The May-2026
# containerization (#103) + host-reviewer retirement (#119) moved test execution
# off the host into THIS minimal image, dropping the host's *ambient* toolchain;
# each tool a suite needs has to be re-declared here or its absence reads as a
# false "🧪 Tests failed" on every PR. Source of truth for a repo's needs is its
# own CI — keep this in sync with it (don't invent a second dep declaration):
#   - sqlite3: knightwatch-reviewer reviewing ITSELF (its suite uses the bakeoff.db
#     store); without it `just test` exit-127s → "🧪 Tests not run".
#   - ffmpeg: plow's `just test` (the local-dev path the reviewer runs) — dtu/linq
#     audio conversion + test_ffmpeg_real_conversion. plow CI declares exactly this
#     one apt dep (.github/workflows/test.yml). Pairs with the compose plugin (#157)
#     to fully restore what the host had pre-containerization.
#   - bubblewrap: latch-cli's test runner refuses its Rust suites without bwrap on
#     PATH. Its sandbox tests still can't run here (docker's seccomp denies user
#     namespaces), so latch-cli's .knightwatch/test-args leaves them out.
# (No shellcheck: the suite syntax-checks with `bash -n`; the repo's
# `# shellcheck source=` lines are directives for external linting, not runs.)
RUN apt-get update && apt-get install -y --no-install-recommends \
      git ca-certificates curl gnupg coreutils procps openssl python3 python3-venv \
      sqlite3 ffmpeg bubblewrap \
 && curl -fsSL "https://github.com/jqlang/jq/releases/download/jq-${JQ_VERSION}/jq-linux-amd64" -o /usr/local/bin/jq \
 && echo "${JQ_SHA256}  /usr/local/bin/jq" | sha256sum -c - \
 && chmod +x /usr/local/bin/jq \
 && curl -fsSL "https://github.com/cli/cli/releases/download/v${GH_VERSION}/gh_${GH_VERSION}_linux_amd64.deb" -o /tmp/gh.deb \
 && echo "${GH_SHA256}  /tmp/gh.deb" | sha256sum -c - \
 && apt-get install -y /tmp/gh.deb && rm /tmp/gh.deb \
 && curl -fsSL "https://github.com/casey/just/releases/download/${JUST_VERSION}/just-${JUST_VERSION}-x86_64-unknown-linux-musl.tar.gz" -o /tmp/just.tgz \
 && echo "${JUST_SHA256}  /tmp/just.tgz" | sha256sum -c - \
 && tar -xzf /tmp/just.tgz -C /usr/local/bin just && rm /tmp/just.tgz \
 && rm -rf /var/lib/apt/lists/*

# docker CLI (client only — the daemon lives in the dind sidecar) + the compose
# plugin into the system cli-plugins dir, so it resolves for every user incl. the
# `env -i HOME=/home/reviewer-test` test user (default plugin search path).
RUN curl -fsSL "https://download.docker.com/linux/static/stable/x86_64/docker-${DOCKER_CLI_VERSION}.tgz" -o /tmp/d.tgz \
 && echo "${DOCKER_CLI_SHA256}  /tmp/d.tgz" | sha256sum -c - \
 && tar -xzf /tmp/d.tgz -C /usr/local/bin --strip-components=1 docker/docker \
 && rm /tmp/d.tgz \
 && mkdir -p /usr/local/lib/docker/cli-plugins \
 && curl -fsSL "https://github.com/docker/compose/releases/download/v${COMPOSE_VERSION}/docker-compose-linux-x86_64" \
      -o /usr/local/lib/docker/cli-plugins/docker-compose \
 && echo "${COMPOSE_SHA256}  /usr/local/lib/docker/cli-plugins/docker-compose" | sha256sum -c - \
 && chmod +x /usr/local/lib/docker/cli-plugins/docker-compose

# uv (python tool runner used by plow `just test`)
RUN curl -fsSL "https://github.com/astral-sh/uv/releases/download/${UV_VERSION}/uv-x86_64-unknown-linux-gnu.tar.gz" -o /tmp/uv.tgz \
 && echo "${UV_SHA256}  /tmp/uv.tgz" | sha256sum -c - \
 && tar -xzf /tmp/uv.tgz -C /usr/local/bin --strip-components=1 uv-x86_64-unknown-linux-gnu/uv uv-x86_64-unknown-linux-gnu/uvx \
 && rm /tmp/uv.tgz

# Rust toolchain for Rust repos' `just test` (plow-pbc/swarm: cargo fmt --check,
# clippy, test — its CI installs stable + rustfmt + clippy). The standalone
# installer puts plain binaries in /usr/local/bin rather than rustup proxies,
# which would need RUSTUP_HOME, and the test user runs under `env -i`
# (lib/run-dir.sh). The base image's gcc covers crates that build C code.
ARG RUST_VERSION=1.99.1
ARG RUST_SHA256=231fcae47ee950621374725b5fc3b5441d2fbda2955ac45dd7dc816d8876cfe7
RUN curl -fsSL "https://static.rust-lang.org/dist/rust-${RUST_VERSION}-x86_64-unknown-linux-gnu.tar.xz" -o /tmp/rust.tar.xz \
 && echo "${RUST_SHA256}  /tmp/rust.tar.xz" | sha256sum -c - \
 && mkdir /tmp/rust && tar -xJf /tmp/rust.tar.xz -C /tmp/rust --strip-components=1 \
 && /tmp/rust/install.sh --prefix=/usr/local \
      --components=rustc,cargo,rust-std-x86_64-unknown-linux-gnu,rustfmt-preview,clippy-preview \
 && rm -rf /tmp/rust /tmp/rust.tar.xz

# cargo-nextest: latch-cli's `just test` runs its Rust tests with it (same pin as
# its CI); without it the recipe exit-127s → "🧪 Tests not run".
ARG NEXTEST_VERSION=0.9.148
ARG NEXTEST_SHA256=223ba936714cc861a9cdedad5a8eb664dfdd69d6fbdf6cea6aa8184f523290dc
RUN curl -fsSL "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-${NEXTEST_VERSION}/cargo-nextest-${NEXTEST_VERSION}-x86_64-unknown-linux-gnu.tar.gz" -o /tmp/nextest.tgz \
 && echo "${NEXTEST_SHA256}  /tmp/nextest.tgz" | sha256sum -c - \
 && tar -xzf /tmp/nextest.tgz -C /usr/local/bin cargo-nextest \
 && rm /tmp/nextest.tgz

# vulture: invoked by a reviewed repo's .knightwatch/dead-code.sh (the dead-code
# static pre-pass). install.sh installs it on the host; the container was
# missing it, so the pre-pass exit-127'd (`xargs: vulture: No such file`) and the
# dead-code angle ran degraded on every PR. Same 2.16 pin as install.sh; bin into
# /usr/local/bin so it's on the review-loop PATH.
RUN UV_TOOL_BIN_DIR=/usr/local/bin uv tool install 'vulture==2.16'

# kid (keepitdry): the semantic-search CLI behind the prior-art DRY pre-pass.
# review-one-pr.sh shells out to knightwatch-kid/scripts/kid_dry_check.py, which
# runs `kid find` against the host-built index mounted (read-only) at review
# time. Pinned to the merged commit so a rebuild can't change embedding behavior
# outside an explicit bump (matches the GH/JUST/DOCKER/codex pins).
RUN UV_TOOL_BIN_DIR=/usr/local/bin uv tool install \
      'keepitdry @ git+https://github.com/srosro/knightwatch-kid.git@9893db61760da4367c639108d299ab91cc1514b7'

# codex CLI (npm global) — the reviewer agents. Pinned so a rebuild
# can't change reviewer behavior outside the PR diff (matches GH/JUST/DOCKER pins).
RUN npm install -g "@openai/codex@${CODEX_CLI_VERSION}"

# Authenticate HTTPS git clone/fetch via gh's credential helper (root's global
# config). The helper shells out to `gh auth git-credential`, which reads
# GH_TOKEN at runtime — sourced from the root-only config.env by
# tracked-repos.sh — so canonical clones of PRIVATE repos succeed without baking
# a token into the image. `gh pr view` already worked off GH_TOKEN, but git over
# HTTPS does NOT read it on its own (clones failed: "could not read Username").
# The unprivileged reviewer-test user has its own $HOME and no GH_TOKEN, so it
# can't reuse this helper to read private code.
RUN git config --global credential."https://github.com".helper '!gh auth git-credential'

# Separate unprivileged identities for PR-controlled tests and PR-reading Codex.
# The split is load-bearing: neither identity can traverse into the other's
# private home or credentials.
RUN useradd --create-home --uid 10001 reviewer-test \
 && useradd --create-home --uid 10002 codex-reviewer \
 && chmod 700 /home/reviewer-test /home/codex-reviewer

WORKDIR /app
COPY . /app
RUN chmod +x review.sh review-loop.sh lib/*.sh \
 && runuser -u codex-reviewer -- \
      env -i PATH=/usr/local/bin:/usr/bin:/bin \
      HOME=/home/codex-reviewer CODEX_HOME=/home/codex-reviewer/.codex \
      /app/lib/codex-isolation-probe.sh

# State dirs (STATE_DIR / REPOS_DIR / WORKDIRS_DIR / LOCAL_STATE_DIR) and
# DOCKER_HOST are provided at runtime by docker-compose.yml.
ENTRYPOINT ["./review-loop.sh"]
