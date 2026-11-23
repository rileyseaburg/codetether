# Native worker task streaming

The Rust API owns `GET /v1/worker/tasks/stream`. The Python SSE server and its
in-memory routing registry have been removed. Run the API and register native
workers using the [worker setup guide](agent-worker.md).

## Identity and routing

Workers present signed SPIFFE JWT-SVIDs. The API resolves the workload's tenant
and active worker registration from PostgreSQL. Worker IDs and agent names in
headers or query parameters are consistency assertions, never authentication.
Workspace advertisements do not grant access to tasks.

The stream sends a `connected` event followed by eligible `task_available`
events. Notifications are advisory: the worker must acquire a durable lease
before executing. Tenant ownership, targeting, capabilities and current lease
state are checked at claim time.

Persistent workers advertise `persistent`, `persistent-workspace`,
`persistent_workspace` or `harvester` in their durable registration. Their
streams discover queued tasks on connection and every 15 seconds. This also
finds eligible tasks written by remaining Python producers; those producers
no longer broadcast through a separate Python registry. Knative workers use
their dedicated dispatch path instead of this discovery loop.

Streams close when their credential deadline is reached or their registration
is revoked or changed. Clients must reconnect with a current credential and
reconcile against durable state. Discovery events can repeat and do not grant
execution authority or promise exactly-once delivery.

## Current endpoints

| Purpose | Endpoint |
| --- | --- |
| Worker task stream | `GET /v1/worker/tasks/stream` |
| Worker registration | `POST /v1/agent/workers/register` |
| Durable workspace registration | `POST /v1/agent/workspaces` |
| Dashboard worker listing | `GET /v1/agent/workers` |
| Dashboard worker detail | `GET /v1/agent/workers/{worker_id}` |

The legacy `/v1/worker/connected`, `/v1/worker/connected/{worker_id}` and
`PUT /v1/worker/codebases` routes are retired. Use the native endpoints above;
their response shapes and authorization requirements are not legacy aliases.

See [the worker execution contract](../../docs/rust-worker-execution.md) for
claim, heartbeat, completion, error handling and executable integration tests.
Live deployment verification with the separate worker binary remains required.
