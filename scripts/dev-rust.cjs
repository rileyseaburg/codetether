#!/usr/bin/env node
// Supervise the native API and UI. No Python or package dependencies.
const { spawn } = require('node:child_process');
const path = require('node:path');
const http = require('node:http');
const root = path.resolve(__dirname, '..');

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
                start(options.worker.command, [
                    'worker', '--server', origin, '--codebases', '.',
                    '--auto-approve', 'safe', '--name', options.worker.name,
                    '--port', env.WORKER_PORT || env.CODETETHER_WORKER_PORT || '18889',
                ], env, 'inherit');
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
                startDependents(match[1]).catch(() => { log('API liveness check failed.\n'); finish(1); });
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
        const build = spawn('cargo', ['build', '--manifest-path', 'rust-api/Cargo.toml', '--locked', '--offline', '--target-dir', target, '--bin', 'codetether-api'],
            { cwd: root, stdio: 'inherit' });
        build.once('error', () => resolve(1));
        build.once('close', code => resolve(code ?? 1));
    });
    if (status) return status;
    return supervise(path.join(target, 'debug/codetether-api'), ['--listen', '127.0.0.1:0'],
        process.execPath, [path.join(root, 'scripts/dev-web.cjs'), portArgs[0] || '3004'], {
            worker,
            env: { ...process.env, CODETETHER_POLICY_DATA_FILE: process.env.CODETETHER_POLICY_DATA_FILE || path.join(root, 'policies/data.json') },
        });
}
module.exports = { supervise, probeApi };
if (require.main === module) main().then(code => { process.exitCode = code; })
    .catch(error => { console.error(error.message); process.exitCode = 1; });
