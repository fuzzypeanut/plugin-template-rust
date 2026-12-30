# Backend workload image: a static musl binary in an empty (scratch) image.
# Builds natively for the runner's architecture; CI builds linux/amd64 and linux/arm64.
FROM rust@sha256:391b75c3f92c9be38199a8c5b93a4e05394f1b33e288aac99f327706f918a578 AS build
RUN apt-get update && apt-get install -y --no-install-recommends musl-tools=1.2.5-3.1~deb13u1 \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_BUILD_JOBS=4
# cargo-auditable embeds the dependency list in the binary (a .dep-v0 section), so Trivy scans the Rust crates
# of the scratch image. Build stage only.
RUN cargo install --locked cargo-auditable@0.7.8
WORKDIR /src/backend
# Build dependencies first so source edits reuse the cached layer.
COPY backend/Cargo.toml backend/Cargo.lock ./
RUN mkdir src && printf 'fn main() {}\n' >src/main.rs && \
    target="$(uname -m)-unknown-linux-musl" && rustup target add "$target" && \
    CC=musl-gcc cargo auditable build --target "$target" --locked --release
COPY backend/src src
COPY backend/migrations migrations
RUN target="$(uname -m)-unknown-linux-musl" && touch src/main.rs && \
    CC=musl-gcc cargo auditable build --target "$target" --locked --release && \
    install -m 0555 "target/$target/release/fp-plugin-api" /fp-plugin-api

# Unit tests: `docker build --target test .` reuses the cached dependency layers above.
FROM build AS test
RUN target="$(uname -m)-unknown-linux-musl" && CC=musl-gcc cargo test --target "$target" --locked --release

FROM scratch AS runtime
COPY --from=build /fp-plugin-api /usr/local/bin/fp-plugin-api
COPY LICENSE THIRD_PARTY_LICENSES.md THIRD-PARTY-NOTICES.txt /usr/share/licenses/plugin/
USER 999:999
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/fp-plugin-api"]
