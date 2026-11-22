#!/bin/sh
# Reproducible native API checks. Does not install tools or contact app databases.
set -eu

usage() {
    printf '%s\n' \
        'Usage: rust-api/check.sh [check|postgres]' \
        '  check     Dependency guard, Clippy, and the regular Rust test suite (default).' \
        '  postgres  Dependency guard and isolated PostgreSQL integration tests.' \
        'Required: cargo/rustc; check also needs redis-server, opa, helm.' \
        'postgres also needs Docker, opa and a local postgres:16-alpine image.'
}
case "${1:-check}" in
    -h|--help) usage; exit 0 ;;
    check|postgres) mode=${1:-check} ;;
    *) usage >&2; exit 2 ;;
esac
if [ "$#" -gt 1 ]; then usage >&2; exit 2; fi
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cd "$root"
require() {
    if ! command -v "$1" >/dev/null 2>&1; then
        printf 'Missing required tool: %s\n' "$1" >&2
        exit 1
    fi
}
require cargo
require rustc
# Include normal, build and dev dependencies. No registry/network access.
tree=$(cargo tree --manifest-path Cargo.toml --locked --offline --edges normal,build,dev --prefix none)
if [ "$(printf '%s\n' "$tree" | wc -l)" -ne 1 ]; then
    printf '%s\n' 'Third-party Rust dependencies are not permitted:' "$tree" >&2
    exit 1
fi
case "$mode" in
    check)
        require redis-server
        require opa
        require helm
        cargo clippy --manifest-path Cargo.toml --locked --offline --all-targets -- -D warnings
        cargo test --manifest-path Cargo.toml --locked --offline
        ;;
    postgres)
        require docker
        require opa
        docker image inspect postgres:16-alpine >/dev/null
        # Fixtures use private temporary Unix sockets, isolated containers and
        # --pull=never. No DATABASE_URL or shared development database is used.
        cargo test --manifest-path Cargo.toml --locked --offline \
            --test postgres_wire --test postgres_schema -- --ignored --test-threads=1
        ;;
esac
