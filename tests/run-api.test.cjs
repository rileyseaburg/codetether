const { test } = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const path = require('node:path');

test('foreground launcher serves Rust liveness and exits on SIGTERM', { timeout: 60000 }, async () => {
    const child = spawn(path.resolve('scripts/run-api'), ['--probe-only', '--listen', '127.0.0.1:0'], {
        cwd: '/', stdio: ['ignore', 'pipe', 'pipe'],
    });
    const closed = once(child, 'close');
    try {
        const address = await new Promise((resolve, reject) => {
            let output = '';
            child.once('error', reject);
            child.once('close', () => reject(new Error('API exited before binding')));
            child.stderr.on('data', chunk => {
                output += chunk;
                const match = /Rust API listening on (http:\/\/127\.0\.0\.1:\d+);/.exec(output);
                if (match) resolve(match[1]);
            });
        });
        const response = await fetch(address + '/health/live');
        assert.equal(response.status, 200);
        child.kill('SIGTERM');
        const [code, signal] = await closed;
        assert.equal(code, null);
        assert.equal(signal, 'SIGTERM');
        await assert.rejects(fetch(address + '/health/live'));
    } finally {
        child.kill('SIGKILL');
        await closed;
    }
});
