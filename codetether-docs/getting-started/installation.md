---
title: Installation
description: Build the Rust API and use the separate Rust agent
---

# Installation

The Python distribution, `a2a-server` and `codetether-worker` console scripts,
and the virtual-environment installers are retired. Previously published PyPI
versions are historical; this repository no longer builds or publishes them.

## API from source

From your checkout of the authoritative Forgejo repository (GitHub is its mirror):

```bash
cargo build --manifest-path rust-api/Cargo.toml --locked --offline --bin codetether-api
./rust-api/target/debug/codetether-api --help
```

The API crate uses the Rust standard library without third-party crates. It
requires an edition-2024 Rust toolchain and a linker. The repository Dockerfile
pins the deployment build toolchain. Normal startup also requires a local
PostgreSQL endpoint, trusted Keycloak keys and policy configuration. Read the
[Rust API setup guide](https://github.com/rileyseaburg/A2A-Server-MCP/blob/main/rust-api/README.md) for the exact settings, identity
bootstrap and currently unfinished migration work.

After configuring those settings, run:

```bash
./rust-api/target/debug/codetether-api --listen 127.0.0.1:8001
```

Startup applies bundled database migrations before listening. The listener is
loopback-only; use the configured proxy for network/TLS access. Liveness is
`/health/live`. `/health/ready` deliberately reports incomplete application
cutover; a running process alone is not evidence of production readiness.

## Web UI

The web application lives in `web/`. Follow its environment and HTTPS certificate
setup, then use `make dev` from the repository root. Open the network URL printed
by the startup command. The API and UI are separate processes.

## Rust agent

`codetether-agent/` is a separate repository/submodule. Its Rust executable is
named `codetether`; it is not the API executable and is not installed with pip.
Follow that repository's build and worker configuration instructions. Configure
its credentials and workspace explicitly before connecting it to the API.

Existing Python virtual environments and installed commands are not removed
automatically. Check which executable your shell resolves before starting a
worker. The retired Python installer must not overwrite the Rust agent command.

## Container

The root Dockerfile builds `codetether-api` into a scratch image without Python.
After obtaining the pinned builder image, build locally with:

```bash
docker build --network=none -t codetether-native-api .
docker run --rm codetether-native-api --help
```

Supply the normal database and identity configuration to run the application.
Its loopback listener is inside the container network namespace: a published
Docker port alone does not expose it. A proxy must share that namespace. See
the Rust guide for mounted key files, local service endpoints and Helm limits.
