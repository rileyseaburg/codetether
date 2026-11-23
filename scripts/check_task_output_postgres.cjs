#!/usr/bin/env node
require('./task-output-storage/native-runner.cjs')({
    acknowledgement: 'TASK_OUTPUT_TEST_DATABASE', group: 'postgres-contract',
    tests: ['native_migrations_initialize_skip_and_rollback_failed_batches',
        'task_output_is_durable_serialized_and_run_fenced',
        'task_output_lock_ordering_and_snapshot_consistency',
        'output_transcripts_are_atomic_and_tenant_bound'],
});
