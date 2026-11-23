-- Do not infer trusted admission plans from mutable historical task metadata.
ALTER TABLE github_mention_inbox ADD COLUMN admission_metadata JSONB;
ALTER TABLE github_mention_inbox ADD CONSTRAINT github_admission_metadata_object
    CHECK (admission_metadata IS NULL OR jsonb_typeof(admission_metadata) = 'object');
