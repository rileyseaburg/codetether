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
