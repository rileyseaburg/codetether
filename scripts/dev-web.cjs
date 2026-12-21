// Launch the UI and announce its LAN URL only after Next.js reports readiness.
const { spawn } = require('node:child_process');
const path = require('node:path');
const { lanAddress, availablePort } = require('./dev-network.cjs');

async function main() {
    const requested = Number(process.argv[2] || process.env.WEB_PORT || 3004);
    // Recheck immediately before launching: API initialization can take time.
    const port = await availablePort(requested);
    const url = `https://${lanAddress()}:${port}`;
    if (port !== requested) console.log(`Port ${requested} is busy; using ${port} for web.`);
    const child = spawn('npm', ['run', 'dev', '--', '--hostname', '0.0.0.0', '--port', String(port)], {
        cwd: path.resolve(__dirname, '../ui/web'),
        env: {
            ...process.env,
            NEXTAUTH_URL: url,
            AUTH_URL: url,
            CODETETHER_DEV_ORIGIN: url,
            CODETETHER_DEV_DIST_DIR: `.next/instances/${port}`,
            ...(process.env.CODETETHER_DEV_API_URL ? {
                NEXT_PUBLIC_API_URL: '/api/dev-backend',
                API_URL: process.env.CODETETHER_DEV_API_URL,
                A2A_SERVER_URL: process.env.CODETETHER_DEV_API_URL,
                A2A_AGENT_URL: process.env.CODETETHER_DEV_API_URL,
                A2A_API_BACKEND: process.env.CODETETHER_DEV_API_URL,
                COGNITION_API_BACKEND: process.env.CODETETHER_DEV_API_URL,
            } : {}),
        },
        stdio: ['inherit', 'pipe', 'pipe'],
        detached: true,
    });
    let announced = false;
    let recent = '';
    function output(chunk, stream) {
        stream.write(chunk);
        recent = (recent + chunk.toString().replace(/\x1b\[[0-9;]*m/g, '')).slice(-4096);
        if (!announced && /Ready in\s/.test(recent)) {
            announced = true;
            console.log(`\n✅ UI ready — open on your network: ${url}\n`);
        }
    }
    child.stdout.on('data', chunk => output(chunk, process.stdout));
    child.stderr.on('data', chunk => output(chunk, process.stderr));
    for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => {
        try { process.kill(-child.pid, signal); } catch {}
    });
    child.on('error', error => { console.error(error.message); process.exitCode = 1; });
    child.on('exit', code => {
        if (!announced) console.error(`UI failed to start at ${url}.`);
        process.exitCode = announced ? (code ?? 1) : (code || 1);
    });
}
main().catch(error => { console.error(error.message); process.exitCode = 1; });
