#!/usr/bin/env bash
# Build the harvester image first, then verify its native supervisor in isolation.
set -euo pipefail
image=${1:?Usage: test-native-supervisor-container.sh IMAGE}
docker run --rm -i --user 1000:1000 --network none --read-only --cap-drop ALL \
  --tmpfs /work:rw,exec,size=128m,uid=1000,gid=1000,mode=0700 \
  --entrypoint /bin/sh "$image" -s <<'CONTAINER'
set -eu
export HOME=/work PATH=/usr/local/bin:/usr/bin:/bin
cat > /work/api.cjs <<'JS'
const http = require('node:http');
const fs = require('node:fs');
http.createServer((req, res) => {
  if (req.url !== '/v1/agent/tasks/smoke-task' || req.headers.authorization !== 'Bearer smoke-token') {
    res.writeHead(403); res.end('{}'); return;
  }
  res.setHeader('Content-Type', 'application/json');
  res.end(JSON.stringify({id: 'smoke-task', status: fs.existsSync('/work/worker.pid') ? 'completed' : 'running'}));
}).listen(18765, '127.0.0.1', () => fs.writeFileSync('/work/api.ready', 'ready'));
JS
node /work/api.cjs &
api_pid=$!
trap 'kill "$api_pid" 2>/dev/null || true' EXIT
for attempt in $(seq 1 100); do
  if [ -f /work/api.ready ]; then break; fi
  sleep .05
done
test -f /work/api.ready
cat > /work/worker <<'WORKER'
#!/bin/sh
printf '%s\n' "$$" > /work/worker.pid
printf 'private-worker-output\n'
trap 'exit 0' TERM INT
for attempt in $(seq 1 20); do sleep 1; done
WORKER
chmod 700 /work/worker
export JOB_TASK_ID=smoke-task JOB_WORKER_NAME=smoke-worker
export CODETETHER_SERVER=http://127.0.0.1:18765 CODETETHER_TOKEN=smoke-token
export JOB_DEADLINE_SECONDS=15 JOB_READ_ONLY=true
export JOB_WORKER_EXECUTABLE=/work/worker JOB_WORKING_DIRECTORY=/work
export JOB_RESULT_PATH=/work/result.json JOB_PRIVATE_LOG_PATH=/work/worker.log
if /usr/local/bin/codetether-job-supervisor > /work/output.json; then :; else cat /work/output.json; exit 1; fi
node - <<'JS'
const assert = require('node:assert/strict');
const fs = require('node:fs');
const text = fs.readFileSync('/work/output.json', 'utf8');
const result = JSON.parse(text);
assert.equal(result.diagnostic, 'task_completed');
assert.equal(result.cleanup_eligible, false);
assert.deepEqual(result, JSON.parse(fs.readFileSync('/work/result.json', 'utf8')));
assert.equal(fs.statSync('/work/result.json').mode & 0o777, 0o600);
assert.equal(fs.statSync('/work/worker.log').mode & 0o777, 0o600);
assert(!text.includes('smoke-token'));
assert(!text.includes('private-worker-output'));
const pid = fs.readFileSync('/work/worker.pid', 'utf8').trim();
assert(!fs.existsSync('/proc/' + pid));
console.log('Native supervisor image passed: task completion, worker reaping, private logs and result.');
JS
CONTAINER
