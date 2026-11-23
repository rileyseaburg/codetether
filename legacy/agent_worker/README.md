# Rust worker deployment helpers

The Python worker, its JSON configuration examples, installer and systemd unit
have been removed. This directory retains the Rust systemd installer for
existing deployment scripts. The worker implementation lives in the separate
`codetether-agent/` repository.

From the repository root, install a built Rust binary explicitly:

```bash
sudo ./legacy/agent_worker/install-codetether-worker.sh \
  --binary /absolute/path/to/codetether \
  --server https://your-api.example \
  --codebases /absolute/path/to/project
```

Alternatively, `--from-cargo` builds from the repository's `codetether-agent/`
checkout. The installer and systemd unit contain no Python runtime dependency.
The installer uses `/etc/codetether-worker/env` for configuration and installs
`codetether-worker.service`. Configure credentials there before starting it:

```bash
sudo systemctl start codetether-worker
sudo journalctl -u codetether-worker -f
```

Installing checks for and disables an enabled legacy `a2a-agent-worker` service.
It leaves `/opt/a2a-worker` and old configuration on disk; this repository change
does not stop any running service or delete installed data. Old Python JSON
configuration and session caches are not imported automatically. Translate the
server, workspace and credential settings explicitly to the Rust worker.

For foreground development, use `make worker`. The removed `worker-legacy`
target is not an alias and no longer accepts an override to run Python.
