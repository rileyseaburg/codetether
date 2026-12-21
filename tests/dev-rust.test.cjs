const { test } = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { supervise, probeApi, workerRelay, spireCredentials } = require('../scripts/dev-rust.cjs');

test('SPIRE selects only the bound identity, refreshes before expiry and fails closed', async () => {
    let now = 1000;
    const env = { SPIFFE_EXPECTED_ID: 'spiffe://test/worker', SPIFFE_AUDIENCE: 'local',
        SPIRE_AGENT_BIN: 'agent', SPIRE_AGENT_SOCKET: '/socket', CODETETHER_WORKER_ID: 'worker', SPIFFE_BUNDLE_FILE: '/bundle' };
    const fetch = async () => ({ stdout: JSON.stringify({ svids: [
        { spiffe_id: 'other', svid: 'wrong' },
        { spiffe_id: env.SPIFFE_EXPECTED_ID, svid: 'test.' + Buffer.from(JSON.stringify({ exp: now + 300 })).toString('base64url') + '.test' },
    ] }) });
    const credentials = spireCredentials(env, fetch, () => now);
    const first = await credentials();
    now += 30;
    assert.equal(await credentials(), first);
    now += 240;
    assert.notEqual(await credentials(), first);
    await assert.rejects(spireCredentials({ ...env, SPIFFE_EXPECTED_ID: 'unbound' }, fetch)());
})

test('only the worker can reach the loopback relay and the API receives the current credential', async () => {
    const http = require('node:http');
    const received = [];
    const api = http.createServer((req, res) => {
        received.push([req.url, req.headers.authorization]);
        res.end('ok');
    });
    await new Promise(resolve => api.listen(0, '127.0.0.1', resolve));
    const signal = new AbortController();
    try {
        const relay = await workerRelay('http://127.0.0.1:' + api.address().port, async () => 'fixture', signal.signal);
        const url = relay.origin + '/v1/worker/tasks/stream?worker_id=test';
        assert.equal((await fetch(url)).status, 401);
        const response = await fetch(url, { headers: { Authorization: 'Bearer ' + relay.token } });
        assert.equal(await response.text(), 'ok');
        assert.deepEqual(received, [['/v1/worker/tasks/stream?worker_id=test', 'Bearer fixture']]);
    } finally {
        signal.abort();
        api.close();
    }
})

const alive = 'setInterval(() => {}, 1000);';
const ready = 'process.stderr.write("Rust API listening on http://127.0.0.1:41234; full-system readiness remains unavailable\\n");';
function run(api, ui, options = {}) {
    const children = [];
    const launched = [];
    const done = supervise(process.execPath, ['-e', api], process.execPath, ['-e', ui], {
        timeout: 3000, log: () => {}, probe: async () => true, ...options,
        spawn(command, args, opts) {
            launched.push(opts);
            const child = spawn(command, args, opts);
            children.push(child);
            return child;
        },
    });
    return { done, children, launched };
}

test('starts UI with the actual bound API URL and stops API when UI fails', async () => {
    const { done, children, launched } = run(ready + alive, 'process.exit(7)');
    assert.equal(await done, 7);
    assert.equal(launched.length, 2);
    assert.equal(launched[1].env.CODETETHER_DEV_API_URL, 'http://127.0.0.1:41234');
    assert.equal(children[0].signalCode, 'SIGTERM');
});
test('does not start UI when API startup fails', async () => {
    const { done, launched } = run('process.exit(9)', alive);
    assert.equal(await done, 9);
    assert.equal(launched.length, 1);
});
test('stops UI if API exits after binding', async () => {
    const { done, children } = run(ready + 'setTimeout(() => process.exit(8), 200);', alive);
    assert.equal(await done, 8);
    assert.equal(children[1].signalCode, 'SIGTERM');
});
test('startup timeout terminates API without launching UI', async () => {
    const { done, children, launched } = run(alive, alive, { timeout: 100 });
    assert.equal(await done, 1);
    assert.equal(launched.length, 1);
    assert.equal(children[0].signalCode, 'SIGTERM');
});

for (const failing of ['worker', 'ui']) {
    test(`${failing} failure stops every child in combined startup`, async () => {
        const children = [];
        let workerArgs;
        const result = await supervise(process.execPath, ['-e', ready + alive],
            process.execPath, ['-e', failing === 'ui' ? 'setTimeout(() => process.exit(7), 200);' : alive], {
                worker: { command: 'test-worker', name: 'test worker' },
                timeout: 3000, log: () => {}, probe: async () => true,
                spawn(command, args, options) {
                    if (command === 'test-worker') {
                        workerArgs = args;
                        command = process.execPath;
                        args = ['-e', failing === 'worker' ? 'setTimeout(() => process.exit(8), 200);' : alive];
                    }
                    const child = spawn(command, args, options);
                    children.push(child);
                    return child;
                },
            });
        assert.equal(result, failing === 'worker' ? 8 : 7);
        assert.deepEqual(workerArgs, ['worker', '--server', 'http://127.0.0.1:41234',
            '--codebases', '.', '--auto-approve', 'safe', '--name', 'test worker',
            '--hostname', '127.0.0.1', '--port', '18889']);
        assert.equal(children.length, 3);
        assert.equal(children[0].signalCode, 'SIGTERM');
        assert.equal(children[failing === 'worker' ? 2 : 1].signalCode, 'SIGTERM');
    });
}

test('SPIRE startup confines the relay capability to the worker and closes it on shutdown', async () => {
    const launches = [];
    const result = await supervise(process.execPath, ['-e', ready + alive],
        process.execPath, ['-e', 'process.exit(0)'], {
            worker: { command: 'test-worker', name: 'coder', credentials: async () => 'fixture-svid' },
            env: { CODETETHER_WORKER_ID: 'registered' },
            timeout: 3000, log: () => {}, probe: async () => true,
            spawn(command, args, options) {
                launches.push({ args, env: options.env });
                return command === 'test-worker' ? spawn(process.execPath, ['-e', alive], options)
                    : spawn(command, args, options);
            },
        });
    assert.equal(result, 0);
    const [api, worker, ui] = launches;
    assert.equal(api.env.CODETETHER_TOKEN, undefined);
    assert.equal(ui.env.CODETETHER_TOKEN, undefined);
    assert.equal(ui.env.CODETETHER_DEV_API_URL, 'http://127.0.0.1:41234');
    assert.equal(worker.env.CODETETHER_WORKER_ID, 'registered');
    assert.match(worker.env.CODETETHER_TOKEN, /^[a-f0-9]{64}$/);
    assert.ok(!worker.args.join(' ').includes(worker.env.CODETETHER_TOKEN));
    assert.ok(!JSON.stringify(launches).includes('fixture-svid'));
    assert.notEqual(worker.args[2], ui.env.CODETETHER_DEV_API_URL);
    await assert.rejects(fetch(worker.args[2]));
});

test('waits through failed liveness probes before launching the UI', async () => {
    let attempts = 0;
    const { done, launched } = run(ready + alive, 'process.exit(0)', {
        probe: async origin => {
            assert.equal(origin, 'http://127.0.0.1:41234');
            assert.equal(launched.length, 1);
            return ++attempts === 3;
        },
    });
    assert.equal(await done, 0);
    assert.equal(attempts, 3);
    assert.equal(launched.length, 2);
});

test('bound but unresponsive API times out without launching UI or worker', async () => {
    const { done, launched } = run(ready + alive, alive, {
        timeout: 200, probe: async () => false,
        worker: { command: 'must-not-launch', name: 'test' },
    });
    assert.equal(await done, 1);
    assert.equal(launched.length, 1);
});

test('API exit cancels a pending liveness probe and cannot launch UI afterward', async () => {
    let cancelled = false;
    const { done, launched } = run(ready + 'setTimeout(() => process.exit(6), 100);', alive, {
        probe: (_origin, { signal }) => new Promise(resolve => {
            signal.addEventListener('abort', () => { cancelled = true; resolve(true); }, { once: true });
        }),
    });
    assert.equal(await done, 6);
    assert.equal(cancelled, true);
    assert.equal(launched.length, 1);
});

test('real liveness probe requires a bounded alive response and never follows redirects', async () => {
    const http = require('node:http');
    let mode = 'alive';
    const paths = [];
    const server = http.createServer((request, response) => {
        paths.push(request.url);
        if (mode === 'alive') response.end('{"status":"alive"}');
        else if (mode === 'redirect') { response.writeHead(302, { Location: '/health/ready' }); response.end(); }
        else if (mode === 'oversize') response.end('x'.repeat(5000));
        else if (mode === 'invalid') response.end('{"status":"not_ready"}');
        // The timeout mode deliberately leaves the response open.
    });
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
    const origin = `http://127.0.0.1:${server.address().port}`;
    try {
        assert.equal(await probeApi(origin), true);
        for (mode of ['redirect', 'oversize', 'invalid', 'timeout']) {
            assert.equal(await probeApi(origin, { timeout: 50 }), false, mode);
        }
        assert.deepEqual(paths, Array(5).fill('/health/live'));
        for (const bad of ['https://127.0.0.1:80', 'http://example.com:80', origin + '/other', origin + '?x=1']) {
            assert.equal(await probeApi(bad), false);
        }
    } finally {
        server.closeAllConnections();
        await new Promise(resolve => server.close(resolve));
    }
});
