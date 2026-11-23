const { test } = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { supervise } = require('../scripts/dev-rust.cjs');

const alive = 'setInterval(() => {}, 1000);';
const ready = 'process.stderr.write("Rust API listening on http://127.0.0.1:41234; full-system readiness remains unavailable\\n");';
function run(api, ui, options = {}) {
    const children = [];
    const launched = [];
    const done = supervise(process.execPath, ['-e', api], process.execPath, ['-e', ui], {
        timeout: 3000, log: () => {}, ...options,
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
                timeout: 3000, log: () => {},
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
            '--codebases', '.', '--auto-approve', 'safe', '--name', 'test worker']);
        assert.equal(children.length, 3);
        assert.equal(children[0].signalCode, 'SIGTERM');
        assert.equal(children[failing === 'worker' ? 2 : 1].signalCode, 'SIGTERM');
    });
}
