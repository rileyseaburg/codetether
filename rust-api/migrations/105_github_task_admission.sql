ALTER TABLE github_mention_inbox ADD COLUMN task_id TEXT;
ALTER TABLE github_mention_inbox ADD COLUMN run_id TEXT;
ALTER TABLE github_mention_inbox ADD CONSTRAINT github_admission_pair
    CHECK ((task_id IS NULL) = (run_id IS NULL));
CREATE UNIQUE INDEX github_mention_task ON github_mention_inbox(task_id) WHERE task_id IS NOT NULL;
CREATE UNIQUE INDEX github_mention_run ON github_mention_inbox(run_id) WHERE run_id IS NOT NULL;
