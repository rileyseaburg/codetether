const { test } = require('node:test');
const assert = require('node:assert/strict');
const net = require('node:net');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { spawnSync } = require('node:child_process');
const { availablePort } = require('../scripts/dev-network.cjs');

test('port selection skips a real wildcard listener', async () => {
    const server = net.createServer();
    await new Promise(resolve => server.listen(0, '::', resolve));
    try {
        const occupied = server.address().port;
        assert.notEqual(await availablePort(occupied), occupied);
    } finally { await new Promise(resolve => server.close(resolve)); }
});

test('port selection skips an IPv4-only listener', async () => {
    const server = net.createServer();
    await new Promise(resolve => server.listen(0, '0.0.0.0', resolve));
    try {
        assert.notEqual(await availablePort(server.address().port), server.address().port);
    } finally { await new Promise(resolve => server.close(resolve)); }
});

test('UI banner waits for readiness and never reports success on launch failure', () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'codetether-ui-launch-'));
    const command = path.join(dir, 'npm');
    const env = { ...process.env, PATH: `${dir}:${process.env.PATH}`, DEV_HOST: '192.168.50.101', CODETETHER_DEV_API_URL: 'http://localhost:8102' };
    try {
        fs.writeFileSync(command, '#!/bin/sh\necho "Ready in 1s"\necho "$AUTH_URL"\necho "$CODETETHER_DEV_DIST_DIR"\necho "$NEXT_PUBLIC_API_URL"\necho "$API_URL"\n', { mode: 0o700 });
        const result = spawnSync(process.execPath, ['scripts/dev-web.cjs', '24001'], { env, encoding: 'utf8' });
        assert.equal(result.status, 0, result.stderr);
        assert.match(result.stdout, /\/api\/dev-backend/);
        assert.match(result.stdout, /http:\/\/localhost:8102/);
        assert.match(result.stdout, /\.next\/instances\/24\d{3}/);
        assert.match(result.stdout, /UI ready — open on your network: https:\/\/192\.168\.50\.101:24\d{3}/);
        assert(result.stdout.indexOf('UI ready') > result.stdout.indexOf('Ready in 1s'));
        fs.writeFileSync(command, '#!/bin/sh\necho "EADDRINUSE" >&2\nexit 0\n', { mode: 0o700 });
        const failed = spawnSync(process.execPath, ['scripts/dev-web.cjs', '24001'], { env, encoding: 'utf8' });
        assert.equal(failed.status, 1);
        assert.doesNotMatch(failed.stdout, /UI ready/);
        assert.match(failed.stderr, /UI failed to start/);
    } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});

test('UI launches from ui/web with every backend pointed at the API make dev selected', () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'codetether-ui-launch-'));
    const command = path.join(dir, 'npm');
    const keys = ['API_URL', 'A2A_SERVER_URL', 'A2A_AGENT_URL', 'A2A_API_BACKEND', 'COGNITION_API_BACKEND',
        'NEXT_PUBLIC_API_URL', 'AUTH_URL', 'CODETETHER_DEV_ORIGIN', 'CODETETHER_DEV_DIST_DIR'];
    const base = { PATH: `${dir}:${process.env.PATH}`, DEV_HOST: '192.168.50.101' };
    const launch = extra => {
        const result = spawnSync(process.execPath, ['scripts/dev-web.cjs', '24002'], {
            env: { ...base, ...extra }, encoding: 'utf8',
        });
        assert.equal(result.status, 0, result.stderr);
        const values = {};
        for (const line of result.stdout.split('\n')) {
            const separator = line.indexOf('=');
            if (separator > 0) values[line.slice(0, separator)] = line.slice(separator + 1);
        }
        return values;
    };
    try {
        fs.writeFileSync(command, '#!/bin/sh\necho "Ready in 1s"\necho "pwd=$PWD"\necho "args=$*"\n'
            + keys.map(key => `echo "${key}=\$${key}"`).join('\n') + '\n', { mode: 0o700 });
        const selected = launch({ CODETETHER_DEV_API_URL: 'http://127.0.0.1:46767' });
        assert.equal(selected.pwd, path.resolve(__dirname, '../ui/web'));
        const port = /--port (\d+)$/.exec(selected.args)[1];
        assert.equal(selected.args, `run dev -- --hostname 0.0.0.0 --port ${port}`);
        for (const key of ['API_URL', 'A2A_SERVER_URL', 'A2A_AGENT_URL', 'A2A_API_BACKEND', 'COGNITION_API_BACKEND']) {
            assert.equal(selected[key], 'http://127.0.0.1:46767', key);
        }
        assert.equal(selected.NEXT_PUBLIC_API_URL, '/api/dev-backend');
        assert.equal(selected.CODETETHER_DEV_DIST_DIR, `.next/instances/${port}`);
        for (const key of ['AUTH_URL', 'CODETETHER_DEV_ORIGIN']) {
            assert.equal(selected[key], `https://192.168.50.101:${port}`, key);
        }
        const plain = launch({});
        for (const key of keys.filter(key => !['AUTH_URL', 'CODETETHER_DEV_ORIGIN', 'CODETETHER_DEV_DIST_DIR'].includes(key))) {
            assert.equal(plain[key], '', key);
        }
        assert.equal(plain.AUTH_URL, `https://192.168.50.101:${port}`);
    } finally { fs.rmSync(dir, { recursive: true, force: true }); }
});

test('make dev targets start the UI on port 3004 by default', () => {
    const env = { ...process.env };
    for (const name of ['WEB_PORT', 'MARKETING_PORT']) delete env[name];
    for (const [target, command] of [['dev-web', 'node scripts/dev-web.cjs 3004'],
        ['dev-no-worker', 'node scripts/dev-rust.cjs 3004'], ['run-all', 'node scripts/dev-rust.cjs 3004 --with-worker']]) {
        const result = spawnSync('make', ['-n', target], { cwd: path.resolve(__dirname, '..'), env, encoding: 'utf8' });
        assert.equal(result.status, 0, result.stderr);
        assert.ok(result.stdout.includes(command), `${target}: ${result.stdout}`);
    }
});

test('development cache isolation leaves production output unchanged', () => {
    const configPath = require.resolve('../ui/web/next.config.js');
    const oldMode = process.env.NODE_ENV;
    const oldDir = process.env.CODETETHER_DEV_DIST_DIR;
    try {
        process.env.CODETETHER_DEV_DIST_DIR = '.next/instances/3004';
        process.env.NODE_ENV = 'development';
        delete require.cache[configPath];
        assert.equal(require(configPath).distDir, '.next/instances/3004');
        process.env.NODE_ENV = 'production';
        delete require.cache[configPath];
        assert.equal(require(configPath).distDir, '.next');
    } finally {
        if (oldMode === undefined) delete process.env.NODE_ENV; else process.env.NODE_ENV = oldMode;
        if (oldDir === undefined) delete process.env.CODETETHER_DEV_DIST_DIR; else process.env.CODETETHER_DEV_DIST_DIR = oldDir;
        delete require.cache[configPath];
    }
});

test('Next allows only the selected LAN development host', () => {
    const script = 'console.log(JSON.stringify(require("./ui/web/next.config.js").allowedDevOrigins))';
    for (const [mode, expected] of [['development', ['192.168.50.101']], ['production', []]]) {
        const result = spawnSync(process.execPath, ['-e', script], {
            env: { ...process.env, NODE_ENV: mode, CODETETHER_DEV_ORIGIN: 'https://192.168.50.101:3104' },
            encoding: 'utf8',
        });
        assert.equal(result.status, 0, result.stderr);
        assert.deepEqual(JSON.parse(result.stdout), expected);
    }
});

test('development proxy follows the API port and is absent in production', async () => {
    const configPath = require.resolve('../ui/web/next.config.js');
    const original = process.env;
    try {
        process.env = { ...original, NODE_ENV: 'development', CODETETHER_DEV_API_URL: 'http://localhost:8002' };
        delete require.cache[configPath];
        const rules = await require(configPath).rewrites();
        assert.deepEqual(rules.find(rule => rule.source === '/api/dev-backend/:path*'), {
            source: '/api/dev-backend/:path*', destination: 'http://localhost:8002/:path*',
        });
        process.env.NODE_ENV = 'production';
        delete require.cache[configPath];
        const prodRules = await require(configPath).rewrites();
        assert(!prodRules.some(rule => rule.source === '/api/dev-backend/:path*'));
    } finally { process.env = original; delete require.cache[configPath]; }
});
