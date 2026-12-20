const createJestConfig = require('next/jest')({ dir: __dirname })
module.exports = createJestConfig({
  rootDir: __dirname,
  testEnvironment: 'node',
  testMatch: ['<rootDir>/tests/monitor-stream.test.cjs', '<rootDir>/tests/monitor-activity.test.cjs', '<rootDir>/tests/task-output-stream.test.cjs'],
  modulePathIgnorePatterns: ['<rootDir>/.next/'],
  moduleNameMapper: { '^@/(.*)$': '<rootDir>/src/$1' },
})
