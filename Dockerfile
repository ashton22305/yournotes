# One build for every Rust service; each image holds only what it runs.
FROM rust:1-slim-trixie AS build
ARG FEATURES=""
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src src
COPY config config
COPY migrations migrations
RUN CARGO_TARGET_DIR=/target cargo build --release --locked --bins --features "$FEATURES" \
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
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
 && arch=$([ "$TARGETARCH" = arm64 ] && echo arm64 || echo x64) \
 && curl -fsSL -o /tmp/p.tgz "https://github.com/bblanchon/pdfium-binaries/releases/download/chromium/8179/pdfium-linux-$arch.tgz" \
 && mkdir /pdfium && tar -xzf /tmp/p.tgz -C /pdfium

# The parser image holds no other service's program.
FROM base AS parser
COPY --from=pdfium /pdfium/lib/libpdfium.so /usr/local/lib/
COPY --from=build /out/parser /usr/local/bin/
CMD ["parser"]
