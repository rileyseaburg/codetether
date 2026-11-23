#!/usr/bin/env node
// Supervise the native API and UI. No Python or package dependencies.
const { spawn } = require('node:child_process');
const path = require('node:path');
const root = path.resolve(__dirname, '..');

function supervise(apiCommand, apiArgs, uiCommand, uiArgs, options = {}) {
    const launch = options.spawn || spawn;
    const log = options.log || (chunk => process.stderr.write(chunk));
    const env = options.env || process.env;
    return new Promise(resolve => {
        let api, ui, stopping = false, buffer = '', timer, killTimer;
        const children = new Set();
        const signals = new Map();
        function finish(code) {
            if (stopping) return;
            stopping = true;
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
        api = start(apiCommand, apiArgs, env, ['ignore', 'inherit', 'pipe']);
        api.stderr.on('data', chunk => {
            log(chunk);
            if (stopping || ui) return;
            buffer += chunk.toString();
            let end;
            while ((end = buffer.indexOf('\n')) >= 0) {
                const line = buffer.slice(0, end);
                buffer = buffer.slice(end + 1);
                const match = /^Rust API listening on (http:\/\/127\.0\.0\.1:(\d+));/.exec(line);
                if (!match) continue;
                if (Number(match[2]) < 1 || Number(match[2]) > 65535) return finish(1);
                clearTimeout(timer);
                log(`API listening at ${match[1]}; starting UI.\n`);
                if (options.worker) {
                    start(options.worker.command, [
                        'worker', '--server', match[1], '--codebases', '.',
                        '--auto-approve', 'safe', '--name', options.worker.name,
                    ], env, 'inherit');
                }
                ui = start(uiCommand, uiArgs, {
                    ...env,
                    API_URL: match[1],
                    A2A_SERVER_URL: match[1],
                    A2A_AGENT_URL: match[1],
                    CODETETHER_DEV_API_URL: match[1],
                }, 'inherit');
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
        const command = path.resolve(root, process.env.CODETETHER_RUST_BIN || 'codetether-agent/target/debug/codetether');
        const fs = require('node:fs');
        try { fs.accessSync(command, fs.constants.X_OK); }
        catch { throw new Error('Set CODETETHER_RUST_BIN to an executable CodeTether worker binary.'); }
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
        process.execPath, [path.join(root, 'scripts/dev-web.cjs'), portArgs[0] || '3001'], {
            worker,
            env: { ...process.env, CODETETHER_POLICY_DATA_FILE: process.env.CODETETHER_POLICY_DATA_FILE || path.join(root, 'policies/data.json') },
        });
}
module.exports = { supervise };
if (require.main === module) main().then(code => { process.exitCode = code; })
    .catch(error => { console.error(error.message); process.exitCode = 1; });
