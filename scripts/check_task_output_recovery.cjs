#!/usr/bin/env node
require('./task-output-storage/native-runner.cjs')({
    acknowledgement: 'TASK_OUTPUT_RECOVERY_DOCKER', group: 'postgres-recovery',
    tests: ['native_output_survives_backend_crash_during_commit'],
});
