# One build for every Rust service; each image holds only what it runs.
# Empty stand-ins for our own code, one for each program and crate, so that the dependencies can be
# compiled in a layer that a change to the code does not undo.
FROM rust:1-slim-trixie AS stubs
COPY Cargo.toml Cargo.lock /in/
COPY src/bin /in/src/bin
COPY crates /in/crates
RUN mkdir -p /stubs/src/bin && cp /in/Cargo.toml /in/Cargo.lock /stubs/ \
 && for f in /in/src/bin/*.rs; do echo 'fn main() {}' > "/stubs/src/bin/${f##*/}"; done \
 && for d in /in/crates/*/; do c=/stubs/crates/$(basename "$d"); mkdir -p "$c/src" \
      && cp "$d/Cargo.toml" "$c/" && touch "$c/src/lib.rs"; done

FROM rust:1-slim-trixie AS build
ARG FEATURES=""
ENV CARGO_TARGET_DIR=/target
WORKDIR /src
COPY --from=stubs /stubs ./
RUN cargo build --release --locked -p yournotes --bins --features "$FEATURES"
COPY src src
COPY crates crates
COPY config config
COPY migrations migrations
# COPY keeps each file's own time, which can be older than the stand-ins' build: touch them, or
# cargo would keep the stand-ins.
RUN find src crates -name '*.rs' -exec touch {} + \
 && cargo build --release --locked -p yournotes --bins --features "$FEATURES" \
 && mkdir /out && find /target/release -maxdepth 1 -type f -executable -exec cp {} /out/ \; \
 && rm -rf /target

FROM debian:trixie-slim AS base
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY config/yournotes.toml /etc/yournotes.toml
ENV YN_CONFIG=/etc/yournotes.toml
USER 10001:10001

FROM base AS service
COPY --from=build /out/ /usr/local/bin/

FROM debian:trixie-slim AS pdfium
ARG TARGETARCH
COPY scripts/fetch-pdfium /usr/local/bin/
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
 && PDFIUM_ARCH=$([ "$TARGETARCH" = arm64 ] && echo arm64 || echo x64) fetch-pdfium /pdfium

# The fetcher, which faces the internet, holds no other service's program either.
FROM base AS fetcher
COPY --from=build /out/fetcher /usr/local/bin/
CMD ["fetcher"]

# The parser image holds no other service's program.
FROM base AS parser
COPY --from=pdfium /pdfium/lib/libpdfium.so /usr/local/lib/
COPY --from=build /out/parser /usr/local/bin/
CMD ["parser"]
