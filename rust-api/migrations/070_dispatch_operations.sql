-- Journal admission and task creation share the caller's transaction.
-- Sending is committed before network I/O; sending/unknown never grant a retry.
CREATE TABLE IF NOT EXISTS dispatch_operations (
 tenant_id TEXT NOT NULL,
 user_id TEXT NOT NULL,
 operation_key TEXT NOT NULL,
 task_id TEXT NOT NULL UNIQUE,
 event_id TEXT NOT NULL UNIQUE,
 intent JSONB NOT NULL,
 event_body TEXT NOT NULL,
 target TEXT,
 backend TEXT NOT NULL CHECK(backend IN ('queue','broker')),
 phase TEXT NOT NULL DEFAULT 'prepared' CHECK(phase IN ('prepared','sending','accepted','queued','unknown')),
 task_timeout_seconds INTEGER NOT NULL CHECK(task_timeout_seconds BETWEEN 60 AND 604800),
 response JSONB,
 broker_status INTEGER,
 created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
 PRIMARY KEY(tenant_id,user_id,operation_key),
 CHECK((backend='broker' AND target IS NOT NULL) OR (backend='queue' AND target IS NULL)),
 CHECK((phase IN ('accepted','queued')) = (response IS NOT NULL)),
 CHECK((phase='accepted') = (broker_status IS NOT NULL)),
 CHECK(broker_status IS NULL OR broker_status BETWEEN 200 AND 299),
 CHECK(phase NOT IN ('sending','accepted','unknown') OR backend='broker'),
 CHECK(phase<>'queued' OR backend='queue')
);
