# Komodo Core and Periphery for containers/komodo, built entirely from this
# repository's source. Nothing comes from ghcr.io/moghtech: upstream's
# single-arch and multi-arch Dockerfiles pull prebuilt binaries and UI from
# there, so this file compiles everything itself instead.
#
#   docker build -f .forgejo/Dockerfile --target core      -t komodo-core .
#   docker build -f .forgejo/Dockerfile --target periphery -t komodo-periphery .
#
# Both targets share one Rust build, so building the second one is quick
# (the builder stage is cached). Pass the same KOMODO_VERSION to both: Core
# flags any Periphery whose version string differs from its own.
#
# The runtime stages follow upstream's bin/core/aio.Dockerfile and
# bin/periphery/aio.Dockerfile, and reuse their scripts (debian-deps.sh,
# starship.toml, entrypoint.sh) and the default Core config straight from the
# source tree, so upstream changes to those flow in. When an upstream sync
# changes the aio Dockerfiles themselves (ENV, ports, new files), mirror the
# change here.
#
# amd64 only: compiling the Rust workspace under QEMU for arm64 is too slow.

ARG KOMODO_VERSION=0.0.0-dev

## Rust binaries: core, periphery and km (the CLI, bundled in the Core image).
FROM rust:1.100.0-trixie@sha256:e84068000361bf3d4a5ba2b7647f62893528b1eb9f847d7a23b493f5ce8ea254 AS builder
WORKDIR /builder

COPY Cargo.toml Cargo.lock ./
COPY ./lib ./lib
COPY ./client/core/rs ./client/core/rs
COPY ./client/periphery ./client/periphery
COPY ./bin/core ./bin/core
COPY ./bin/periphery ./bin/periphery
COPY ./bin/cli ./bin/cli
COPY ./xtask ./xtask

# The source carries version 0.0.0; stamp the build's version into the
# workspace package version, which core, periphery and km all inherit.
# (Upstream does this with cargo-edit's `cargo set-version`.)
ARG KOMODO_VERSION
RUN sed -i '/^\[workspace\.package\]/,/^\[/ s/^version = .*/version = "'"$KOMODO_VERSION"'"/' Cargo.toml && \
  grep -q '^version = "'"$KOMODO_VERSION"'"' Cargo.toml

# The cargo registry and target dir are cache mounts, kept by the runner's
# Docker daemon between builds, so a rebuild only recompiles what changed.
# Binaries are copied out of the cache mount and stripped (as `cargo strip`
# does upstream).
RUN --mount=type=cache,id=komodo-cargo-registry,target=/usr/local/cargo/registry \
  --mount=type=cache,id=komodo-cargo-git,target=/usr/local/cargo/git \
  --mount=type=cache,id=komodo-target,target=/builder/target,sharing=locked \
  cargo build --release -p komodo_core -p komodo_periphery -p komodo_cli && \
  mkdir /out && \
  cp target/release/core target/release/periphery target/release/km /out/ && \
  strip /out/core /out/periphery /out/km

## Static UI, bundled in the Core image.
FROM node:22.23-alpine@sha256:1314fb30ec37592d5845e5a160d522c0e680972aa534549940b8d73bde88481a AS ui-builder
WORKDIR /builder
COPY ./ui ./ui
COPY ./client/core/ts ./client
RUN cd client && yarn && yarn build && yarn link
RUN cd ui && yarn link komodo_client && yarn && yarn build

## Komodo Core
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS core

COPY ./bin/core/starship.toml /starship.toml
COPY ./bin/core/debian-deps.sh .
RUN sh ./debian-deps.sh && rm ./debian-deps.sh

WORKDIR /app

COPY ./config/core.config.toml /config/.default.config.toml
COPY --from=ui-builder /builder/ui/dist /app/ui
COPY --from=builder /out/core /usr/local/bin/core
COPY --from=builder /out/km /usr/local/bin/km
COPY --from=denoland/deno:bin@sha256:b507583d3c68ba69f3ed2ce5969ae5b8b70f43421c781279c7aea06435263543 /deno /usr/local/bin/deno

# Set $DENO_DIR and preload external Deno deps
ENV DENO_DIR=/action-cache/deno
RUN mkdir /action-cache && \
  cd /action-cache && \
  deno install jsr:@std/yaml jsr:@std/toml

COPY ./bin/entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh

EXPOSE 9120

ENV KOMODO_CLI_CONFIG_PATHS="/config"
# This ensures any `komodo.cli.*` takes precedence over the Core `/config/*config.*`
ENV KOMODO_CLI_CONFIG_KEYWORDS="*config.*,*komodo.cli*.*"

ENTRYPOINT [ "entrypoint.sh" ]
CMD [ "core" ]

# Label to prevent Komodo from stopping with StopAllContainers
LABEL komodo.skip="true"
LABEL org.opencontainers.image.title="komodo-core"
LABEL org.opencontainers.image.description="Komodo Core"
LABEL org.opencontainers.image.licenses="GPL-3.0"

## Komodo Periphery
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS periphery

COPY ./bin/periphery/starship.toml /starship.toml
COPY ./bin/periphery/debian-deps.sh .
RUN sh ./debian-deps.sh && rm ./debian-deps.sh

COPY --from=builder /out/periphery /usr/local/bin/periphery

COPY ./bin/entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh

EXPOSE 8120

# Can mount config file to /config/*config*.toml and it will be picked up.
ENV PERIPHERY_CONFIG_PATHS="/config"
# Change the default in container to /config/keys to match Core
ENV PERIPHERY_PRIVATE_KEY="file:/config/keys/periphery.key"

ENTRYPOINT [ "entrypoint.sh" ]
CMD [ "periphery" ]

# Label to prevent Komodo from stopping with StopAllContainers
LABEL komodo.skip="true"
LABEL org.opencontainers.image.title="komodo-periphery"
LABEL org.opencontainers.image.description="Komodo Periphery"
LABEL org.opencontainers.image.licenses="GPL-3.0"
