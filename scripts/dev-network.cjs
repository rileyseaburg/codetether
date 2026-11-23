const net = require('node:net');
const os = require('node:os');
const { execFileSync } = require('node:child_process');

function lanAddress() {
    if (process.env.DEV_HOST) return process.env.DEV_HOST;
    try {
        const route = execFileSync('ip', ['-4', 'route', 'get', '1.1.1.1'], { encoding: 'utf8' });
        const match = route.match(/\bsrc\s+(\d+\.\d+\.\d+\.\d+)/);
        if (match) return match[1];
    } catch {}
    const addresses = Object.values(os.networkInterfaces()).flat()
        .filter(item => item.family === 'IPv4' && !item.internal);
    const address = addresses.find(item => item.address.startsWith('192.168.')) || addresses[0];
    if (!address) throw new Error('No LAN IPv4 address found. Set DEV_HOST to this machine’s network address.');
    return address.address;
}

async function availablePort(start) {
    if (!Number.isInteger(start) || start < 1 || start > 65535) throw new Error('Invalid development port');
    for (let port = start; port <= Math.min(start + 20, 65535); port++) {
        const free = await new Promise((resolve, reject) => {
            const server = net.createServer();
            server.once('error', error => {
                if (error.code === 'EADDRINUSE') resolve(false);
                else reject(error);
            });
            server.listen({ port, host: '::', exclusive: true }, () => server.close(() => resolve(true)));
        });
        if (free) return port;
    }
    throw new Error(`No free development port found starting at ${start}`);
}

module.exports = { lanAddress, availablePort };
if (require.main === module) {
    Promise.resolve().then(() => process.argv[2] === 'port'
        ? availablePort(Number(process.argv[3])) : lanAddress())
        .then(value => console.log(value))
        .catch(error => { console.error(error.message); process.exitCode = 1; });
}
