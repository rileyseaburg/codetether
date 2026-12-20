// Read-only verifier adapter: disable ONLY Jest's disk cache persistence.
// No application modules, SDK fixtures, assertions, or test results are changed.
const fs = require('node:fs')
const path = require('node:path')
const cacheDirectory = path.join(__dirname, 'readonly-cache')
const withinCache = (filename) =>
  String(filename).startsWith(`${cacheDirectory}${path.sep}`) ||
  String(filename) === cacheDirectory

const mkdirSync = fs.mkdirSync
fs.mkdirSync = function (directory, ...args) {
  if (withinCache(directory)) return undefined
  return mkdirSync.call(this, directory, ...args)
}

const atomicWrite = require('write-file-atomic')
const atomicSync = atomicWrite.sync
atomicWrite.sync = function (filename, ...args) {
  if (withinCache(filename)) return undefined
  return atomicSync.call(this, filename, ...args)
}

require('jest-haste-map').default.prototype._persist = function () {}
require('@jest/test-sequencer').default.prototype.cacheResults = function () {}

require('jest')
  .runCLI(
    {
      config: 'jest.settings-billing.config.cjs',
      runInBand: true,
      cache: false,
      cacheDirectory,
    },
    [process.cwd()],
  )
  .then(({ results }) => {
    process.exitCode = results.success ? 0 : 1
  })
  .catch((error) => {
    console.error(error)
    process.exitCode = 1
  })