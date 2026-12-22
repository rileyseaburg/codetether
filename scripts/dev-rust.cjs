#!/usr/bin/env node
// Supervise the native API and UI. No Python or package dependencies.
const { spawn } = require('node:child_process');
const path = require('node:path');
const http = require('node:http');
const files = require('node:fs/promises');
const root = path.resolve(__dirname, '..');

// Only the explicitly trusted Workload API can supply a development JWT bundle.
// Keep the operator's pinned file intact, including for other running APIs.
async function withSpireBundle(env, checker, start, run, clock) {
    const dir = await files.mkdtemp(path.join(require('node:os').tmpdir(), 'codetether-spire-'));
    const api = { ...env, SPIFFE_BUNDLE_FILE: path.join(dir, 'bundle.json') };
    try {
        const credentials = spireCredentials(api, run, clock, checker);
        try {
            await credentials();
        } catch {
            throw new Error('Unable to verify the SPIRE JWT bundle and worker identity before API startup.');
        }
        return await start(api, credentials);
    } finally {
        await files.rm(dir, { recursive: true, force: true });
    }
}

async function rotateBundle(env, entries, token, checker, run) {
    const domain = 'spiffe://' + env.SPIFFE_TRUST_DOMAIN;
    const matches = entries.filter(entry => Object.hasOwn(entry.bundles || {}, domain));
    if (matches.length !== 1 || !env.SPIFFE_EXPECTED_ID.startsWith(domain + '/'))
        throw new Error('Missing or ambiguous SPIRE trust domain');
    const encoded = matches[0].bundles[domain];
    const { keys } = JSON.parse(Buffer.from(encoded, 'base64').toString('utf8'));
    // SPIRE's JWT-only endpoint omits use. Never reinterpret a key with another purpose.
    for (const key of keys) {
        if (key.use === undefined) key.use = 'jwt-svid';
        if (key.use !== 'jwt-svid') throw new Error('Unexpected SPIRE key purpose');
    }
    const next = env.SPIFFE_BUNDLE_FILE + '.next';
    await files.writeFile(next, JSON.stringify({ keys }), { mode: 0o600 });
    const { SPIFFE_TRUST_DOMAIN, SPIFFE_EXPECTED_ID, SPIFFE_AUDIENCE, SPIFFE_BUNDLE_VALID_UNTIL, SPIFFE_ISSUER } = env;
    await run(checker, [], { timeout: 8000, env: { SPIFFE_TRUST_DOMAIN, SPIFFE_EXPECTED_ID,
        SPIFFE_AUDIENCE, SPIFFE_BUNDLE_VALID_UNTIL, SPIFFE_ISSUER, SPIFFE_BUNDLE_FILE: next, SVID: token } });
    await files.rename(next, env.SPIFFE_BUNDLE_FILE);
}

// The worker CLI accepts a single bearer at startup. Keep short-lived JWT-SVIDs
// in the supervisor and refresh on demand without interrupting running tasks.
function spireCredentials(env, run = require('node:util').promisify(require('node:child_process').execFile),
    clock = () => Date.now() / 1000, checker) {
    for (const key of ['SPIRE_AGENT_BIN', 'SPIRE_AGENT_SOCKET', 'SPIFFE_EXPECTED_ID',
        'SPIFFE_AUDIENCE', 'CODETETHER_WORKER_ID', 'SPIFFE_BUNDLE_FILE']) {
        if (!env[key]) throw new Error('Missing development worker setting: ' + key);
    }
    let current, expires = 0, pending;
    async function refresh() {
        const { stdout } = await run(env.SPIRE_AGENT_BIN, ['api', 'fetch', 'jwt',
            '-socketPath', env.SPIRE_AGENT_SOCKET, '-audience', env.SPIFFE_AUDIENCE,
            '-spiffeID', env.SPIFFE_EXPECTED_ID, '-output', 'json'],
            { timeout: 8000, encoding: 'utf8', env: { PATH: env.PATH } });
        const entries = [JSON.parse(stdout)].flat();
        const token = entries.flatMap(entry => entry.svids || [])
            .find(s => s.spiffe_id === env.SPIFFE_EXPECTED_ID)?.svid;
        if (!token) throw new Error('No matching workload identity');
        // The API verifies the signature, audience and binding. exp only controls caching.
        const { exp } = JSON.parse(Buffer.from(token.split('.')[1], 'base64url').toString());
        if (!Number.isSafeInteger(exp) || exp <= clock()) throw new Error('Expired workload identity');
        if (checker) await rotateBundle(env, entries, token, checker, run);
        current = token;
        expires = exp;
        return token;
    }
    return async () => {
        if (expires > clock() + 60) return current;
        pending ??= refresh().finally(() => { pending = undefined; });
        return pending;
    };
}

async function workerRelay(origin, credentials, signal, log = () => {}) {
    const api = new URL(origin);
    if (api.protocol !== 'http:' || api.hostname !== '127.0.0.1' || !api.port)
        throw new Error('Worker requires a loopback development API.');
    await credentials();
    const token = require('node:crypto').randomBytes(32).toString('hex');
    const server = http.createServer(async (req, res) => {
        if (req.headers.authorization !== 'Bearer ' + token || !req.url.startsWith('/v1/')) {
            res.writeHead(401).end();
            return;
        }
        try {
            const bearer = await credentials();
            if (res.destroyed || signal.aborted) return;
            const headers = { ...req.headers, host: api.host, connection: 'close', authorization: 'Bearer ' + bearer };
            delete headers.cookie;
            const upstream = http.request({ hostname: api.hostname, port: api.port, path: req.url,
                method: req.method, headers, agent: false }, reply => {
                const status = reply.statusCode;
                if (req.url.startsWith('/v1/worker/tasks/stream?') || req.url === '/v1/agent/workers/register')
                    log('Worker ' + req.url.split('?')[0] + ' returned HTTP ' + status + '\n');
                res.writeHead(status, reply.headers);
                reply.on('error', () => res.destroy());
                reply.pipe(res);
            });
            upstream.on('error', () => res.headersSent ? res.destroy() : res.writeHead(502).end());
            res.on('close', () => upstream.destroy());
            req.pipe(upstream);
        } catch {
            log('Unable to authenticate the development worker through SPIRE.\n');
            res.writeHead(503).end();
        }
    });
    await new Promise((resolve, reject) => {
        server.once('error', reject);
        server.listen(0, '127.0.0.1', resolve);
    });
    const relay = { origin: 'http://127.0.0.1:' + server.address().port, token };
    const close = () => { server.close(); server.closeAllConnections(); };
    if (signal.aborted) close();
    else signal.addEventListener('abort', close, { once: true });
    return relay;
}

// A bound socket is not proof that the native application's HTTP loop is serving.
function probeApi(origin, { signal, timeout = 1000 } = {}) {
    let url;
    try { url = new URL(origin); } catch { return Promise.resolve(false); }
    if (url.protocol !== 'http:' || url.hostname !== '127.0.0.1' || !url.port ||
        url.username || url.password || url.pathname !== '/' || url.search || url.hash) {
        return Promise.resolve(false);
    }
    return new Promise(resolve => {
        let settled = false, timer;
        const finish = value => {
            if (settled) return;
            settled = true;
            clearTimeout(timer);
            resolve(value);
        };
        const request = http.get(new URL('/health/live', url), { signal }, response => {
            if (response.statusCode !== 200) {
                response.destroy(); finish(false); return;
            }
            let body = '';
            response.setEncoding('utf8');
            response.on('data', chunk => {
                body += chunk;
                if (body.length > 4096) { response.destroy(); finish(false); }
            });
            response.on('error', () => finish(false));
            response.on('end', () => {
                try { finish(JSON.parse(body).status === 'alive'); }
                catch { finish(false); }
            });
        });
        request.on('error', () => finish(false));
        timer = setTimeout(() => { request.destroy(); finish(false); }, timeout);
    });
}

function supervise(apiCommand, apiArgs, uiCommand, uiArgs, options = {}) {
    const launch = options.spawn || spawn;
    const log = options.log || (chunk => process.stderr.write(chunk));
    const env = options.env || process.env;
    return new Promise(resolve => {
        let api, ui, stopping = false, checking = false, buffer = '', timer, killTimer;
        const startup = new AbortController();
        const children = new Set();
        const signals = new Map();
        function finish(code) {
            if (stopping) return;
            stopping = true;
            startup.abort();
            clearTimeout(timer);
            for (const [signal, handler] of signals) process.removeListener(signal, handler);
            for (const child of children) child.kill('SIGTERM');
            if (!children.size) return resolve(code);
            killTimer = setTimeout(() => {
                for (const child of children) child.kill('SIGKILL');
            }, 5000);
            const check = () => {
                if (!children.size) { clearTimeout(killTimer); resolve(code); }
            };
            for (const child of children) child.once('close', check);
        }
        function start(command, args, childEnv, stdio) {
            const child = launch(command, args, { cwd: root, env: childEnv, stdio });
            children.add(child);
            child.once('error', error => { log(`${error.message}\n`); finish(1); });
            child.once('close', code => {
                children.delete(child);
                if (!stopping) finish(child === ui ? (code ?? 1) : (code || 1));
            });
            return child;
        }
        for (const [signal, code] of [['SIGINT', 130], ['SIGTERM', 143]]) {
            const handler = () => finish(code);
            signals.set(signal, handler);
            process.on(signal, handler);
        }
        timer = setTimeout(() => {
            log('Rust API startup timed out.\n');
            finish(1);
        }, options.timeout || 120000);
        async function startDependents(origin) {
            const probe = options.probe || probeApi;
            while (!stopping) {
                if (await probe(origin, { signal: startup.signal })) break;
                if (stopping) return;
                await new Promise(resolve => {
                    const done = () => { clearTimeout(retry); startup.signal.removeEventListener('abort', done); resolve(); };
                    const retry = setTimeout(done, 100);
                    startup.signal.addEventListener('abort', done, { once: true });
                    if (startup.signal.aborted) done();
                });
            }
            if (stopping) return;
            clearTimeout(timer);
            log(`API serving at ${origin}; starting UI.\n`);
            if (options.worker) {
                const relay = options.worker.credentials
                    ? await workerRelay(origin, options.worker.credentials, startup.signal, log)
                    : null;
                if (stopping) return;
                log('Starting development worker ' + options.worker.name + (relay ? ' with SPIRE authentication' : '') + '.\n');
                start(options.worker.command, [
                    'worker', '--server', relay?.origin || origin, '--codebases', '.',
                    '--auto-approve', 'safe', '--name', options.worker.name,
                    '--hostname', '127.0.0.1',
                    '--port', env.WORKER_PORT || env.CODETETHER_WORKER_PORT || '18889',
                ], relay ? { ...env, CODETETHER_TOKEN: relay.token } : env, 'inherit');
            }
            ui = start(uiCommand, uiArgs, {
                ...env,
                API_URL: origin,
                A2A_SERVER_URL: origin,
                A2A_AGENT_URL: origin,
                CODETETHER_DEV_API_URL: origin,
            }, 'inherit');
        }
        api = start(apiCommand, apiArgs, env, ['ignore', 'inherit', 'pipe']);
        api.stderr.on('data', chunk => {
            log(chunk);
            if (stopping || ui || checking) return;
            buffer += chunk.toString();
            let end;
            while ((end = buffer.indexOf('\n')) >= 0) {
                const line = buffer.slice(0, end);
                buffer = buffer.slice(end + 1);
                const match = /^Rust API listening on (http:\/\/127\.0\.0\.1:(\d+));/.exec(line);
                if (!match) continue;
                if (Number(match[2]) < 1 || Number(match[2]) > 65535) return finish(1);
                checking = true;
                startDependents(match[1]).catch(() => {
                    log(options.worker?.credentials ? 'Development worker startup failed. Check SPIRE socket, audience and expected identity.\n' : 'API liveness check failed.\n');
                    finish(1);
                });
                break;
            }
            if (buffer.length > 16384) { log('Invalid API startup output.\n'); finish(1); }
        });
    });
}

async function main() {
    const args = process.argv.slice(2);
    const withWorker = args.includes('--with-worker');
    const portArgs = args.filter(arg => arg !== '--with-worker');
    if (portArgs.length > 1 || (portArgs[0] && !/^\d+$/.test(portArgs[0]))) {
        throw new Error('Usage: node scripts/dev-rust.cjs [UI_PORT] [--with-worker]');
    }
    let worker;
    const managedBundle = withWorker && process.env.CODETETHER_DEV_SPIRE_BUNDLE === '1';
    if (withWorker) {
        const fs = require('node:fs');
        const candidates = [
            ...(process.env.CODETETHER_RUST_BIN ? [path.resolve(root, process.env.CODETETHER_RUST_BIN)] : []),
            path.resolve(root, 'codetether-agent/target/debug/codetether'),
            ...(process.env.PATH || '').split(path.delimiter).filter(Boolean).map(dir => path.join(dir, 'codetether')),
        ];
        const command = candidates.find(candidate => {
            try { fs.accessSync(candidate, fs.constants.X_OK); return true; }
            catch { return false; }
        });
        if (!command) {
            throw new Error('Set CODETETHER_RUST_BIN to an executable CodeTether worker binary.');
        }
        worker = { command, name: process.env.WORKER_NAME || 'local-worker' };
        if (!managedBundle && (process.env.SPIRE_AGENT_SOCKET || process.env.SPIRE_AGENT_BIN)) {
            worker.credentials = spireCredentials(process.env);
        }
    }
    // Validate configuration before spending time compiling or opening the UI.
    for (const name of ['KEYCLOAK_ISSUER', 'KEYCLOAK_REALM', 'KEYCLOAK_AUDIENCE',
        'CODETETHER_JWKS_FILE', 'CODETETHER_JWKS_VALID_UNTIL']) {
        if (!process.env[name]) throw new Error(`Set ${name} in the root .env or shell before make dev. See rust-api/README.md.`);
    }
    if (!(process.env.DATABASE_URL || process.env.A2A_DATABASE_URL)) {
        throw new Error('Set DATABASE_URL or A2A_DATABASE_URL to a local PostgreSQL database.');
    }
    const target = path.resolve(root, process.env.CARGO_TARGET_DIR || 'rust-api/target');
    const status = await new Promise(resolve => {
        const build = spawn('cargo', ['build', '--manifest-path', 'rust-api/Cargo.toml', '--locked', '--offline',
            '--target-dir', target, '--bin', 'codetether-api', ...(managedBundle ? ['--bin', 'codetether-svid-check'] : [])],
            { cwd: root, stdio: 'inherit' });
        build.once('error', () => resolve(1));
        build.once('close', code => resolve(code ?? 1));
    });
    if (status) return status;
    const env = { ...process.env, CODETETHER_POLICY_DATA_FILE: process.env.CODETETHER_POLICY_DATA_FILE || path.join(root, 'policies/data.json') };
    const start = (api, credentials) => supervise(path.join(target, 'debug/codetether-api'), ['--listen', '127.0.0.1:0'],
        process.execPath, [path.join(root, 'scripts/dev-web.cjs'), portArgs[0] || '3004'],
        { worker: credentials ? { ...worker, credentials } : worker, env: api });
    return managedBundle ? withSpireBundle(env, path.join(target, 'debug/codetether-svid-check'), start) : start(env);
}
module.exports = { supervise, probeApi, spireCredentials, workerRelay, withSpireBundle };
if (require.main === module) main().then(code => { process.exitCode = code; })
    .catch(error => { console.error(error.message); process.exitCode = 1; });
