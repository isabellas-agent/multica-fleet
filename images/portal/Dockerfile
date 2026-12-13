# multica-fleet portal. Build from the repository root:
#   docker build -f images/portal/Dockerfile .
# Templates and static files (htmx, xterm.js) are compiled into the binary.
FROM docker.io/library/rust:1-trixie AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY charts/multica-fleet/crds ./charts/multica-fleet/crds
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/src/target \
  cargo build --release --locked -p portal && install -D -m 0755 target/release/portal /out/portal

FROM gcr.io/distroless/cc-debian13:nonroot
COPY --from=build /out/portal /usr/local/bin/portal
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/portal"]
LABEL org.opencontainers.image.title="multica-fleet-portal" \
      org.opencontainers.image.licenses="MIT"
