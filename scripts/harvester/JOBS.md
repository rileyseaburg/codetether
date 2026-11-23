# Finite Forgejo task Jobs

Enable `taskJobs.enabled` and `HARVESTER_JOB_REPOS` for opted-in repositories.
`create_and_dispatch_task` assigns a deterministic Job/worker name before queue
publication. Only a worker with the `task-job` capability and exact target name
can claim that task. The API controller retries admission, never task execution.

Each task is a Kubernetes `batch/v1 Job` with one container worker slot,
`restartPolicy: Never`, `backoffLimit: 0`, and an active deadline. The supervisor
polls only its task, stops its own process group on terminal state, and exits.
Job failure without a worker outcome is projected as a failed task, never success.

Cleanup, review, and coding each have a bounded, rotating reconciliation window.
Old retained work cannot monopolize the scan. A stale PR head or closed PR is a
terminal admission error, not an endlessly queued task. Transient capacity and
HTTP failures still defer without replaying a worker.

## Storage and handoff

There is no shared workspace PVC in a new Job. Workspace and home/build caches
use bounded `emptyDir` volumes with ephemeral-storage requests/limits. Known
full nodes can be excluded with `HARVESTER_JOB_EXCLUDED_NODES`; a disk-free
preflight prevents cloning into an already exhausted filesystem.

Concurrency is `HARVESTER_JOB_MAX_ACTIVE` globally for coding Jobs, and
`HARVESTER_JOB_MAX_ACTIVE_READONLY` for read-only review chunks. They are
separate pools (label `codetether.io/job-class`) so a queue of multi-GiB clones
cannot starve the PR review check. Each coding Job requests
6Gi ephemeral storage (a measured spotlessbinco clone is ~4.5Gi; the emptyDir
ceiling is 10Gi) so the scheduler, not a one-per-node rule, keeps Jobs from
overcommitting a node. Anti-affinity is only a spreading preference.

Preparation runs the existing clone task. Later coding/recovery tasks reconstruct
their workspace from the authenticated Git remote in an init container. PR tasks
must match their pinned head. No old pod filesystem is reset, copied or removed.
Legacy author-session preservation requires an explicit handoff and is rejected
rather than silently losing unpushed state.

## Repository hooks are mandatory

Harvesters may not commit or push without the repository's own hooks. This is
enforced at three independent layers, and each one fails closed:

1. **Bootstrap** (`codetether-job-bootstrap`) merges the default branch
   (`JOB_BASE_BRANCH`) into the work branch before the agent starts, then
   installs every declared hook: `pre-commit install --install-hooks` for
   `.pre-commit-config.yaml` (its `default_install_hook_types`, e.g.
   pre-commit and post-commit) and the repository's pre-push installer for
   `.githooks/pre-push`. A declared hook that cannot be installed fails the Job
   with `workspace_hooks_unavailable`. A merge conflict is aborted and left for
   the agent; the branch is never rewritten.
2. **Worker finalize** (`a2a/worker/git_hook_gate.rs`) refuses the automatic
   commit and push unless every declared hook is installed and executable in the
   active hooks directory (honouring `core.hooksPath`).
3. **Shell guard** (`tool/shell_git_hooks.rs`) blocks `--no-verify`,
   `git commit -n`, `core.hooksPath` overrides and hook-skip environment
   (`SKIP=`, `HUSKY=0`, `GIT_CONFIG_KEY_*`) in agent shell commands.

The hooks then run with their normal effect. A hook that refuses a push (for
example a cache gate awaiting receipts) blocks that push; it is not bypassed.
The worker image must carry the hook tooling (`pre-commit`, `gitleaks`); see
`codetether-agent/Dockerfile.worker-tools`.

Successful read-only/clone Jobs receive a TTL after termination evidence is saved
in task metadata; because they never hold user work, cancelled or failed
read-only Jobs are released the same way (their evidence is kept on the task).
Coding Jobs additionally require a clean local audit, no stash
or unpushed branches, and confirmation of the audited head on the remote branch.
The supervisor records every local branch head. The controller verifies those
commits against live remote refs, including ancestry after a branch advances.
The local `unpushed` flag alone is not remote proof: `--single-branch` clones
can push topic branches without adding their remote-tracking refs. Genuine
unpublished work is still retained.

If Kubernetes has already removed a finished Pod, its Job record holds no
workspace and can be reclaimed. Its last saved audit is preserved instead of
being overwritten by an empty observation. Retained coding Jobs cannot consume
the separately bounded read-only review pool.

A committed `.gitmodules` file is ordinary content; only an initialised
submodule store (`.git/modules`), shallow, grafted or alternate-object layouts
make the audit refuse to judge the workspace.
On ordinary task failure, unknown/dirty work is retained in a terminated pod for
recovery. `emptyDir` is not disaster-recovery storage: node loss or eviction may
remove it. Pushed Git commits and control-plane results are the durable handoff;
do not mistake a retained pod for a durable backup.
Retained Job count is capped: capacity exhaustion defers new admission instead of
allowing unlimited disk growth. Do not manually remove retained pods before
recovering their work. Their private startup log is `/work/worker.log`.

## Operations

```sh
kubectl -n a2a-system get jobs -l codetether.io/task-job=true
kubectl -n a2a-system get pods -l codetether.io/task-job=true
```

Keep legacy StatefulSet replicas only while their existing tasks drain, with
`OnDelete` strategy to prevent surprise restarts. Scale them to zero through
Argo after drain; retain their old PVCs for independent recovery/audit.
Never put credentials in command arguments or diagnostic output. Job CLI help
is wrapped to suppress environment-backed credential values.
## Native CLI help wrapper

The ConfigMap's `/runner/codetether` launcher executes
`/usr/local/bin/codetether-safe-help`. This Rust binary forwards arguments and
replaces itself with the real `/usr/local/bin/codetether` process. For `--help`
or `-h` anywhere in the arguments, it removes environment names containing
TOKEN, SECRET, PASSWORD, or API_KEY (case-insensitive). Ordinary invocations
retain their environment. This preserves the earlier Python wrapper's policy
without requiring Python for help forwarding.

Rebuild `docker/Dockerfile.harvester-forgejo-cli` and select that resulting
image before deploying this launcher: older worker images lack the native
helper. The Dockerfile builds it with the standard library and checks static
linking. Job supervision still uses Python and remains migration work.

The native bootstrap is also included in this image. The Job controller invokes
`/usr/local/bin/codetether-job-bootstrap` directly; no bootstrap source is
mounted through the ConfigMap. Git clone and hook timeouts are bounded to
1–3,600 seconds. Existing workspace directories or symlinks are refused; failed
clones are retained for diagnosis. Results are written atomically with mode
0600, and raw Git/hook output is never printed. `JOB_WORKSPACE_ROOT` and
`JOB_BOOTSTRAP_RESULT_PATH` may override the default workspace root and result
file for isolated testing. The bootstrap does not pass `--no-verify` to merges.

Workspace auditing also uses the native image executable:
`/usr/local/bin/codetether-job-audit WORKSPACE TIMEOUT_MS`. The supervisor passes
its remaining deadline and rechecks termination/deadline after the audit. The
binary emits JSON metadata and fixed error codes, using exit 0 for a completed
audit (which may still find the workspace ineligible) and exit 1 for an unknown
or failed audit. No remote access or deletion occurs. A missing executable
leaves cleanup ineligible, so rebuild/select the harvester image together with
the updated supervisor ConfigMap.

The image also contains `/usr/local/bin/codetether-job-supervisor`, integrating
the native lifecycle for configured HTTP backends and explicit HTTPS gateways. It sets up blocked
termination signals automatically, launches one targeted worker, polls the API,
shuts down the worker group, audits coding workspaces, and publishes private
JSON metadata. Optional absolute `JOB_WORKER_EXECUTABLE`,
`JOB_WORKING_DIRECTORY`, and `JOB_WORKSPACE_ROOT` support isolated runs.
The Job template selects this executable; the Python supervisor and its
ConfigMap copy have been removed. Rebuild/select the harvester image before
deploying the template. `taskJobs.serverUrl` defaults to
`http://a2a-server:8000`. HTTP service names resolve under a bounded startup
wait. For HTTPS, provision a local TLS-verifying gateway and set
`taskJobs.apiGateway` (the `JOB_API_GATEWAY` environment variable) to its
loopback socket, for example `127.0.0.1:8443`. This does not provision a gateway
or alter the worker binary’s server URL. HTTPS without a gateway fails before
worker startup; neither transport follows redirects or falls back to plaintext.

After building the image, run
`scripts/harvester/test-native-supervisor-container.sh IMAGE` to check local API
completion, process cleanup, and private output as UID 1000, with a read-only
root filesystem and external networking disabled. This also exercises small
process-group IDs that differ from typical host test processes.
