#!/usr/bin/env node
// Provision only this checkout's local development database; never replace a supplied URL.
const fs = require('node:fs');
const path = require('node:path');
const crypto = require('node:crypto');
const { execFileSync } = require('node:child_process');
const root = path.resolve(__dirname, '..');
const stateDir = path.join(root, '.codetether', 'dev');
const stateFile = path.join(stateDir, 'postgres.json');
const configured = process.env.DATABASE_URL || process.env.A2A_DATABASE_URL;
const docker = (...args) => execFileSync('docker', args, {
    encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'],
    env: { ...process.env, POSTGRES_PASSWORD: state.password },
}).trim();
let state = fs.existsSync(stateFile) ? JSON.parse(fs.readFileSync(stateFile, 'utf8')) : null;
if (configured && configured !== state?.url) process.exit(0);
try {
    if (!state) {
        const suffix = crypto.createHash('sha256').update(root).digest('hex').slice(0, 10);
        state = { name: `codetether-dev-postgres-${suffix}`, password: crypto.randomBytes(24).toString('hex') };
        fs.mkdirSync(stateDir, { recursive: true, mode: 0o700 });
        fs.writeFileSync(stateFile, JSON.stringify(state), { mode: 0o600 });
    }
    let exists = false;
    try { docker('container', 'inspect', state.name); exists = true; } catch {}
    if (!exists) {
        console.log('Creating a dedicated local CodeTether PostgreSQL database...');
        docker('run', '-d', '--name', state.name,
            '--label', 'app=codetether-local-dev',
            '-e', 'POSTGRES_PASSWORD', '-e', 'POSTGRES_USER=codetether',
            '-e', 'POSTGRES_DB=codetether_dev',
            '-p', '127.0.0.1::5432',
            '-v', `${state.name}:/var/lib/postgresql/data`, 'postgres:16-alpine');
    } else {
        docker('start', state.name);
    }
    const port = docker('inspect', '--format', '{{(index (index .NetworkSettings.Ports "5432/tcp") 0).HostPort}}', state.name);
    const url = `postgresql://codetether:${state.password}@127.0.0.1:${port}/codetether_dev`;
    for (let attempt = 0; ; attempt++) {
        try { docker('exec', state.name, 'pg_isready', '-U', 'codetether', '-d', 'codetether_dev'); break; }
        catch { if (attempt >= 29) throw new Error('PostgreSQL did not become ready within 30 seconds.'); }
        Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 1000);
    }
    const envFile = path.join(root, '.env');
    let env = fs.existsSync(envFile) ? fs.readFileSync(envFile, 'utf8') : '';
    // Only update the generated URL if Docker assigned a new port after a restart.
    if (state.url && env.includes(`DATABASE_URL=${state.url}`)) {
        env = env.replace(`DATABASE_URL=${state.url}`, `DATABASE_URL=${url}`);
    } else if (!configured) {
        env += `\n# Local PostgreSQL managed by make dev (data persists in a Docker volume).\nDATABASE_URL=${url}\n`;
    }
    fs.writeFileSync(envFile, env, { mode: 0o600 });
    state.url = url;
    fs.writeFileSync(stateFile, JSON.stringify(state), { mode: 0o600 });
    console.log(`Local development PostgreSQL ready on 127.0.0.1:${port}.`);
} catch (error) {
    // Do not print child-process arguments or environment: these can contain credentials.
    console.error('Unable to prepare local PostgreSQL. Ensure Docker is running, or set your own development DATABASE_URL in .env.');
    process.exitCode = 1;
}
