---
title: Agent Worker
description: Execute CodeTether tasks using the Rust worker
---

# Agent Worker

The worker is the Rust `codetether` executable from the separate
`codetether-agent/` repository. It registers with the API, receives task work,
and runs it in configured workspaces. The Python polling worker and its
installer are removed.

## Development

From a configured repository checkout:

```bash
make worker
```

The worker needs API credentials, an authorized workspace, and model/provider
configuration. Registration is not permission to execute arbitrary tasks.
Configure these according to the agent repository and native API documentation.

## Linux service

Use a built Rust binary with the retained deployment helper:

```bash
sudo ./legacy/agent_worker/install-codetether-worker.sh \
  --binary /absolute/path/to/codetether \
  --server https://your-api.example \
  --codebases /absolute/path/to/project
```

Review `/etc/codetether-worker/env` and supply credentials before starting:

```bash
sudo systemctl start codetether-worker
sudo journalctl -u codetether-worker -f
```

The installer also supports `--from-cargo`, using the adjacent agent repository.
It disables an enabled legacy `a2a-agent-worker` service but leaves its files
for deliberate migration. Python `config.json` fields and caches are not
imported automatically. Do not reinstall the retired Python package.

See [Distributed Workers](distributed-workers.md) for the execution boundary
and the [Rust API reference](https://github.com/rileyseaburg/A2A-Server-MCP/blob/main/rust-api/README.md)
for identity, ownership, claim and session contracts.
