#!/usr/bin/env bash
# Exercise native signed intake, duplicate arbitration and immutable receipts.
# Uses an isolated PostgreSQL container; never writes to the application DB.
set -euo pipefail
repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
exec cargo test --manifest-path "$repo_root/rust-api/Cargo.toml" --locked --offline \
  --test postgres_wire forgejo_issue_intake_is_authorized_immutable_and_deduplicated \
  -- --ignored --nocapture
