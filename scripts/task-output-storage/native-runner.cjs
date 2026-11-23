// Run the real Rust storage implementation in fresh test-owned Docker databases.
const { spawnSync } = require('node:child_process');
const { mkdirSync, readFileSync, writeFileSync } = require('node:fs');
const { createHash } = require('node:crypto');
const { resolve, join } = require('node:path');
const root = resolve(__dirname, '../..');
module.exports = function run({ acknowledgement, group, tests }) {
    if (process.env[acknowledgement] !== '1') {
        console.error(`Set ${acknowledgement}=1 to run against fresh test-owned Docker databases.`);
        process.exitCode = 2;
        return;
    }
    const base = resolve(root, process.env.TASK_OUTPUT_REPORT_DIR || `artifacts/task-output/${group}`);
    const directory = join(base, `${new Date().toISOString().replaceAll(':', '-')}-${process.pid}`);
    mkdirSync(directory, { recursive: true });
    const sources = ['rust-api/tests/postgres_wire.rs', 'rust-api/src/postgres/task_output.rs',
        'rust-api/src/postgres/output_transcript.rs', 'rust-api/sql/lock_output_task.sql',
        'rust-api/sql/append_task_output.sql', 'rust-api/sql/read_task_output.sql'];
    const hashes = Object.fromEntries(sources.map(path => [path,
        createHash('sha256').update(readFileSync(join(root, path))).digest('hex')]));
    const results = [];
    for (const test of tests) {
        const args = ['test', '--manifest-path', 'rust-api/Cargo.toml', '--locked', '--offline',
            '--test', 'postgres_wire', test, '--', '--ignored', '--exact'];
        const result = spawnSync('cargo', args, { cwd: root, encoding: 'utf8',
            timeout: 600000, maxBuffer: 16 * 1024 * 1024 });
        const output = (result.stdout || '') + (result.stderr || '');
        const passed = result.status === 0 && !result.error && /test result: ok\. 1 passed;/.test(output);
        writeFileSync(join(directory, `${test}.log`), output);
        results.push({ test, command: ['cargo', ...args], passed, exitCode: result.status,
            signal: result.signal, error: result.error?.message });
        process.stdout.write(output);
        writeFileSync(join(directory, 'result.json'), JSON.stringify({ evidenceLevel: 'local/native',
            reportDirectory: directory, sources: hashes, results }, null, 2));
        if (!passed) { process.exitCode = 1; break; }
    }
    console.log(`Native storage evidence: ${directory}`);
};
