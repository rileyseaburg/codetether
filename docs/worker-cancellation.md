# Worker cancellation

This extends CodeTether's existing authenticated worker API. It does not replace
A2A CancelTask or change A2A task states. The [current A2A specification](https://a2a-protocol.org/latest/specification/)
describes cancellation as an attempt and canceled as a terminal state. The API
therefore distinguishes a cancellation request from confirmed termination.

## Discovery

`GET /v1/worker/runs` includes `cancellation_request` for the authenticated
worker's current run generation. Successful extended heartbeat responses include
the same field. It is null when no matching unacknowledged request exists:

```json
{
  "cancellation_request": {
    "id": "cancellation-request-uuid",
    "requested_at": "2026-11-24T12:00:00Z",
    "resume_attempt": 0
  }
}
```

Run discovery works after lease expiry. A failed heartbeat is not an instruction
to stop and is not evidence of termination. Unacknowledged cancellation requests
block claim/resume; they do not mark the execution terminal.

## Acknowledgment

After stopping the indicated execution and its child processes, draining output,
and preventing further effects from that execution, the worker submits:

```http
POST /v1/worker/tasks/cancellation-ack
Authorization: Bearer <workload credential>
Content-Type: application/json

{"task_id":"task-uuid","run_id":"run-uuid","cancellation_id":"cancellation-request-uuid"}
```

The server checks active worker registration, tenant, task ownership, run lease
owner, the exact request ID, and the recorded resume attempt. No other queued,
running or input-waiting run may exist for the task. This acknowledgment may
succeed after the lease or execution deadline has expired; ordinary completion
still requires a live lease. The request, run, and task are settled atomically,
then completion publication and loop feedback run after commit.

A successful response is 200 with the existing run-completion receipt. A stale,
already settled, or mismatched request returns 409; another worker receives 403.
Unknown commit outcomes return 503. Reconcile through authenticated run/task
reads before retrying; do not restart execution to recover an acknowledgment.
A repeated acknowledgment does not publish completion again. Publication or
loop-feedback failures are indicated by response headers after a successful
commit, as on existing completion paths.

## Rollout status

The native server implements discovery and acknowledgment. The separate Rust
agent still needs to consume `cancellation_request`, stop its execution, and
send the acknowledgment. Do not treat heartbeat rejection or an old worker's
continued connection as successful cancellation.
