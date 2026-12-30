FROM docker.io/lukemathwalker/cargo-chef:0.1.78-rust-bookworm@sha256:14ac293f096e29d01296479bb2f81ec1fb0d6ff166dc2be399cf79cc79ec4906 AS chef
WORKDIR /app

FROM chef AS planner
COPY Cargo.toml Cargo.lock ./
# Keep the local Dex host available in the published Maestro binary. Its
# dex-loop dependency belongs to mono's separate Rust workspace; narrow that
# workspace to its local dependency closure while retaining its shared versions
# and lint configuration.
COPY vendor/dex-loop ./vendor/dex-loop
COPY vendor/managed-inference-contract ./vendor/managed-inference-contract
COPY vendor/sqlite-compat ./vendor/sqlite-compat
COPY vendor/workspace-hack-stub ./vendor/workspace-hack-stub
COPY vendor/rquickjs-core-0.15.0 ./vendor/rquickjs-core-0.15.0
COPY vendor/zip-9.0.5 ./vendor/zip-9.0.5
COPY vendor/zstd-0.13.3 ./vendor/zstd-0.13.3
COPY vendor/zstd-safe-7.2.4 ./vendor/zstd-safe-7.2.4
COPY vendor/zstd-sys-2.0.16+zstd.1.5.7 ./vendor/zstd-sys-2.0.16+zstd.1.5.7
COPY vendor/tokio-websockets-0.10.1 ./vendor/tokio-websockets-0.10.1
COPY vendor/aws-smithy-schema-0.2.0 ./vendor/aws-smithy-schema-0.2.0
COPY vendor/aws-smithy-xml-0.62.0 ./vendor/aws-smithy-xml-0.62.0
COPY packages/execpolicy-rs ./packages/execpolicy-rs
COPY packages/codemode-rs ./packages/codemode-rs
COPY packages/context-rs ./packages/context-rs
COPY packages/tui-rs ./packages/tui-rs
COPY packages/dex-host-rs ./packages/dex-host-rs
COPY packages/local-host-rs ./packages/local-host-rs
COPY packages/tui-kit-rs ./packages/tui-kit-rs
COPY packages/cli-commands-rs ./packages/cli-commands-rs
COPY packages/hosted-runner-rs ./packages/hosted-runner-rs
COPY packages/a2a-cli-rs ./packages/a2a-cli-rs
COPY packages/sandbox-rs ./packages/sandbox-rs
COPY packages/workspace-rs ./packages/workspace-rs
COPY packages/codex-rs ./packages/codex-rs
COPY packages/swarm-rs ./packages/swarm-rs
COPY packages/ui-rs ./packages/ui-rs
COPY packages/interaction-rs ./packages/interaction-rs
COPY packages/presentation-rs ./packages/presentation-rs
COPY packages/ui-preview-rs ./packages/ui-preview-rs
COPY packages/scenario-rs ./packages/scenario-rs
COPY packages/runtime-gateway-rs ./packages/runtime-gateway-rs
COPY packages/maestro-rs ./packages/maestro-rs
COPY packages/runtime-rs ./packages/runtime-rs
COPY packages/runtime-contracts-rs ./packages/runtime-contracts-rs
COPY packages/coding-acceptance-rs ./packages/coding-acceptance-rs
COPY packages/ambient-agent-rs ./packages/ambient-agent-rs
COPY packages/ai-rs ./packages/ai-rs
COPY packages/a2a-ledger-rs ./packages/a2a-ledger-rs
COPY packages/session-history-rs ./packages/session-history-rs
COPY packages/session-rs ./packages/session-rs
# dex-loop remains actual source outside Maestro's recipe. Keep its shared
# code-mode library actual too, rather than replacing that API with a dummy.
# The native build restores the original full workspace manifest after cook.
RUN sed -i '/^    "packages\/codemode-rs",$/d' Cargo.toml \
    && sed -i 's|"vendor"|"vendor", "packages/codemode-rs"|' Cargo.toml
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS native
# Release compilation otherwise follows the CPU count and exhausts small CI
# runners, so one job is the default for dependency cooking and the final
# binary. A builder that knows its host passes --build-arg CARGO_BUILD_JOBS;
# the job count is also the token pool rustc draws thin-LTO threads from.
ARG CARGO_BUILD_JOBS=1
ENV CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS}
COPY --from=planner /app/recipe.json recipe.json
COPY vendor/dex-loop ./vendor/dex-loop
COPY vendor/managed-inference-contract ./vendor/managed-inference-contract
COPY vendor/sqlite-compat ./vendor/sqlite-compat
COPY vendor/workspace-hack-stub ./vendor/workspace-hack-stub
# External dex-loop imports the actual shared library during dependency cooking.
COPY packages/codemode-rs ./packages/codemode-rs
COPY vendor/rquickjs-core-0.15.0 ./vendor/rquickjs-core-0.15.0
COPY vendor/zip-9.0.5 ./vendor/zip-9.0.5
COPY vendor/zstd-0.13.3 ./vendor/zstd-0.13.3
COPY vendor/zstd-safe-7.2.4 ./vendor/zstd-safe-7.2.4
COPY vendor/zstd-sys-2.0.16+zstd.1.5.7 ./vendor/zstd-sys-2.0.16+zstd.1.5.7
COPY vendor/tokio-websockets-0.10.1 ./vendor/tokio-websockets-0.10.1
COPY vendor/aws-smithy-schema-0.2.0 ./vendor/aws-smithy-schema-0.2.0
COPY vendor/aws-smithy-xml-0.62.0 ./vendor/aws-smithy-xml-0.62.0
# Publishing sets none of these, so the workspace's release profile applies.
# A pull request's build, which ships nothing, turns the optimizer off
# (PR_CARGO_ARGS in scripts/ci/pr-image-builds.py). They come before the
# dependency cook so that it and the final build compile the same profile.
ARG CARGO_PROFILE_RELEASE_OPT_LEVEL
ARG CARGO_PROFILE_RELEASE_LTO
ARG CARGO_PROFILE_RELEASE_CODEGEN_UNITS
RUN cargo chef cook --release --locked -p maestro --recipe-path recipe.json
COPY Cargo.toml Cargo.lock ./
COPY packages/execpolicy-rs ./packages/execpolicy-rs
COPY packages/codemode-rs ./packages/codemode-rs
COPY packages/context-rs ./packages/context-rs
COPY packages/tui-rs ./packages/tui-rs
COPY packages/dex-host-rs ./packages/dex-host-rs
COPY packages/local-host-rs ./packages/local-host-rs
COPY packages/tui-kit-rs ./packages/tui-kit-rs
COPY packages/cli-commands-rs ./packages/cli-commands-rs
COPY packages/hosted-runner-rs ./packages/hosted-runner-rs
COPY packages/a2a-cli-rs ./packages/a2a-cli-rs
COPY packages/sandbox-rs ./packages/sandbox-rs
COPY packages/workspace-rs ./packages/workspace-rs
COPY packages/codex-rs ./packages/codex-rs
COPY packages/swarm-rs ./packages/swarm-rs
COPY packages/ui-rs ./packages/ui-rs
COPY packages/interaction-rs ./packages/interaction-rs
COPY packages/presentation-rs ./packages/presentation-rs
COPY packages/ui-preview-rs ./packages/ui-preview-rs
COPY packages/scenario-rs ./packages/scenario-rs
COPY packages/runtime-gateway-rs ./packages/runtime-gateway-rs
COPY packages/maestro-rs ./packages/maestro-rs
COPY packages/runtime-rs ./packages/runtime-rs
COPY packages/runtime-contracts-rs ./packages/runtime-contracts-rs
COPY packages/coding-acceptance-rs ./packages/coding-acceptance-rs
COPY packages/ambient-agent-rs ./packages/ambient-agent-rs
COPY packages/ai-rs ./packages/ai-rs
COPY packages/a2a-ledger-rs ./packages/a2a-ledger-rs
COPY packages/session-history-rs ./packages/session-history-rs
COPY packages/session-rs ./packages/session-rs
COPY proto ./proto
COPY config/vendor-corrections.json ./config/vendor-corrections.json
COPY scripts/install.sh ./scripts/install.sh
COPY test/fixtures/codex/coding-tools-doctor-v1.json ./test/fixtures/codex/coding-tools-doctor-v1.json
RUN cargo build --release --locked -p maestro

FROM debian:bookworm-slim
# Seed CA trust from the bookworm build image before switching apt to HTTPS.
COPY --from=native /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
RUN sed -i 's|http://deb.debian.org|https://deb.debian.org|g' /etc/apt/sources.list.d/debian.sources \
    && apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates git \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /app
COPY --from=native /app/target/release/maestro /usr/local/bin/maestro
COPY skills ./skills
# The image binds to every interface, so the runtime gateway requires API-key
# auth. Supply a key at run time, for example:
#   docker run -p 3000:3000 -e MAESTRO_WEB_API_KEY="$(openssl rand -hex 32)" ghcr.io/dx-corp/code
# Do not add MAESTRO_WEB_REQUIRE_KEY=0 here: it is only honored for loopback
# binds and the server refuses to start when it is combined with 0.0.0.0.
ENV MAESTRO_CONTROL_HOST=0.0.0.0 PORT=3000
EXPOSE 3000
ENTRYPOINT ["maestro"]
CMD ["serve"]

