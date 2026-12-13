# multica-fleet controller. Build from the repository root:
#   docker build -f images/controller/Dockerfile .
FROM docker.io/library/rust:1-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY charts/multica-fleet/crds ./charts/multica-fleet/crds
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
  cargo build --release --locked -p controller && install -D -m 0755 target/release/controller /out/controller

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /out/controller /usr/local/bin/controller
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/controller"]
LABEL org.opencontainers.image.title="multica-fleet-controller" \
      org.opencontainers.image.licenses="MIT"
