-- Marketing producers and their history endpoint use these audit sources.
ALTER TABLE autonomous_decisions
    DROP CONSTRAINT IF EXISTS autonomous_decisions_source_check;
ALTER TABLE autonomous_decisions
    ADD CONSTRAINT autonomous_decisions_source_check CHECK (source IN (
        'rule_engine', 'perpetual_loop', 'ralph', 'health_monitor', 'cron_scheduler',
        'marketing_automation', 'marketing_orchestrator', 'marketing_loop'
    ));
