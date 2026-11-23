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

test('development cache isolation leaves production output unchanged', () => {
    const configPath = require.resolve('../web/next.config.js');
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

test('startup cleanup terminates its API job when the UI fails', () => {
    const makefile = fs.readFileSync('makefile', 'utf8');
    const cleanup = makefile.match(/\ttrap 'kill .* EXIT;/)[0].trim().replaceAll('$$', '$');
    const wait = makefile.match(/\twait \$\$UI_PID; STATUS=\$\$\?; exit \$\$STATUS/)[0].trim().replaceAll('$$', '$');
    const result = spawnSync('bash', ['-c', `${cleanup}\nsleep 60 &\necho $!\n(exit 7) &\nUI_PID=$!\n${wait}`], { encoding: 'utf8', timeout: 3000 });
    assert.equal(result.status, 7);
    const pid = Number(result.stdout.trim());
    assert.throws(() => process.kill(pid, 0), { code: 'ESRCH' });
});

test('Next allows only the selected LAN development host', () => {
    const script = 'console.log(JSON.stringify(require("./web/next.config.js").allowedDevOrigins))';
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
    const configPath = require.resolve('../web/next.config.js');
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
