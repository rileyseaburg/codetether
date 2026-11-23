# Build the standard-library-only control plane. Override for another trusted
# toolchain image with Rust 1.99+, a C linker, static libc, and readelf.
ARG RUST_BUILDER=registry.quantum-forge.net/rust-builder/github-actions-rust-runner:rust-1.99.0-rustfmt-20261122T205454Z
FROM ${RUST_BUILDER} AS builder
USER root
WORKDIR /build
COPY rust-api/Cargo.toml rust-api/Cargo.lock rust-api/build.rs ./
COPY rust-api/src ./src
COPY rust-api/sql ./sql
COPY rust-api/migrations ./migrations
# Explicit target keeps host build scripts dynamically linked while making the
# shipped executable static. Cargo never downloads application dependencies.
RUN target="$(rustc -vV | sed -n 's/^host: //p')" && \
    RUSTC_WRAPPER='' RUSTC_WORKSPACE_WRAPPER='' RUSTFLAGS='-C target-feature=+crt-static' cargo build \
      --release --locked --offline --target "$target" --bin codetether-api --bin codetether-db-diagnostics && \
    mkdir /out && \
    for binary in codetether-api codetether-db-diagnostics; do \
      cp "target/$target/release/$binary" "/out/$binary" && \
      readelf -l "/out/$binary" > /out/program-headers && \
      ! grep -q INTERP /out/program-headers || exit 1; \
    done

FROM scratch
WORKDIR /app
COPY --from=builder /out/codetether-api /app/codetether-api
COPY --from=builder /out/codetether-db-diagnostics /app/codetether-db-diagnostics
COPY policies/data.json /app/policies/data.json
USER 65532:65532
ENV CODETETHER_POLICY_DATA_FILE=/app/policies/data.json
# A proxy in the same network namespace must expose this listener. Native
# non-loopback/TLS deployment is not yet implemented.
EXPOSE 8000
ENTRYPOINT ["/app/codetether-api"]
CMD ["--listen", "127.0.0.1:8000"]
