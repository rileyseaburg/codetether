const fs = require('node:fs')
const path = require('node:path')
const crypto = require('node:crypto')
const { spawnSync } = require('node:child_process')

const commit = '8c666a9ef7c6ced29b06b829bb9a666b1a5d36aa'
const root = path.resolve(__dirname, '../../../..')
const parent = '/home/riley/A2A-Server-MCP'
const files = {
  billing: 'marketing-site/src/app/(dashboard)/dashboard/billing/page.tsx',
  tests: 'marketing-site/tests/settings-billing.test.cjs',
  settings: 'marketing-site/src/app/(dashboard)/dashboard/settings/page.tsx',
}
function run(command, args, options = {}) {
  const result = spawnSync(command, args, { cwd: root, encoding: 'utf8', ...options })
  if (result.error || result.status === null) throw result.error || new Error(result.stderr)
  return result
}
function parentState() {
  const values = ['HEAD', '--show-toplevel'].map((arg) => run('git', ['-C', parent, 'rev-parse', arg]).stdout)
  for (const file of Object.values(files)) values.push(fs.readFileSync(path.join(parent, file)))
  values.push(run('git', ['-C', parent, 'status', '--porcelain']).stdout)
  return crypto.createHash('sha256').update(values.join('\n')).digest('hex')
}
const before = parentState()
const report = { commit, parentHead: run('git', ['-C', parent, 'rev-parse', 'HEAD']).stdout.trim(), before }
for (const kind of ['billing', 'tests']) {
  const base = path.join(__dirname, `assessment-base-${kind}.txt`)
  const ancestor = run('git', ['show', `${commit}^:${files[kind]}`])
  if (ancestor.status !== 0) throw new Error(ancestor.stderr)
  fs.writeFileSync(base, ancestor.stdout)
  const merge = run('git', ['merge-file', '-p', path.join(parent, files[kind]), base, path.join(root, files[kind])])
  if (merge.status > 127) throw new Error(merge.stderr)
  const artifact = path.join(__dirname, `assessment-merge-${kind}.txt`)
  fs.writeFileSync(artifact, merge.stdout)
  report[kind] = { evidenceLevel: 'static/local', exit: merge.status, conflictBlocks: (merge.stdout.match(/^<<<<<<< /gm) || []).length, artifact }
}
const patch = run('git', ['show', '--format=', commit, '--', files.settings])
const dryRun = run('git', ['-C', parent, 'apply', '--check', '-'], { input: patch.stdout })
report.settingsDryRun = { evidenceLevel: 'static/local', exit: dryRun.status, stderr: dryRun.stderr }
for (const [label, args] of [['jest', ['.next/cache/worker-settings-billing/readonly-jest.cjs']], ['eslint', ['node_modules/eslint/bin/eslint.js', files.settings.replace('marketing-site/', ''), files.billing.replace('marketing-site/', '')]]]) {
  const result = run(process.execPath, args, { cwd: path.join(root, 'marketing-site') })
  const artifact = path.join(__dirname, `assessment-${label}.log`)
  fs.writeFileSync(artifact, result.stdout + result.stderr)
  report[label] = { evidenceLevel: label === 'jest' ? 'mocked local' : 'static/local', exit: result.status, artifact }
}
report.parentUnchanged = before === parentState()
if (!report.parentUnchanged) throw new Error('Parent state changed during assessment; inspect again')
fs.writeFileSync(path.join(__dirname, 'integration-assessment.json'), JSON.stringify(report, null, 2) + '\n')
console.log(JSON.stringify(report, null, 2))