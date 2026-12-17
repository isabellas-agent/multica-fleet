# multica-fleet controller. Build from the repository root:
#   docker build -f images/controller/Dockerfile .
# Dependencies are compiled in their own layer (cargo-chef), keyed on Cargo.toml/Cargo.lock only: CI
# keeps layers (GHA cache) but not `--mount=type=cache` directories, so a code change rebuilds only
# our crates.
FROM docker.io/library/rust:1-trixie AS chef
RUN cargo install cargo-chef --locked
WORKDIR /src

FROM chef AS plan
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
RUN cargo chef prepare --recipe-path recipe.json

FROM chef AS build
COPY --from=plan /src/recipe.json recipe.json
RUN cargo chef cook --release --locked -p controller --recipe-path recipe.json
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY charts/multica-fleet/crds ./charts/multica-fleet/crds
RUN cargo build --release --locked -p controller && install -D -m 0755 target/release/controller /out/controller

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /out/controller /usr/local/bin/controller
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/controller"]
LABEL org.opencontainers.image.title="multica-fleet-controller" \
      org.opencontainers.image.licenses="MIT"
