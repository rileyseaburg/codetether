WITH boundary AS (
 SELECT date_trunc('day', CURRENT_TIMESTAMP AT TIME ZONE 'UTC') AT TIME ZONE 'UTC' AS today
)
SELECT jsonb_build_object(
 'active_rules', (SELECT count(*) FROM agent_rules WHERE tenant_id=$1 AND enabled),
 'active_health_checks', (SELECT count(*) FROM health_checks WHERE tenant_id=$1 AND enabled),
 'rule_triggers_today', (SELECT count(*) FROM agent_rule_runs r JOIN agent_rules p ON p.id=r.rule_id WHERE r.tenant_id=$1 AND p.tenant_id=$1 AND r.status='task_created' AND r.started_at>=boundary.today),
 'failed_health_checks', (SELECT count(*) FROM health_checks WHERE tenant_id=$1 AND last_status='failed'),
 'running_loops', (SELECT count(*) FROM perpetual_loops WHERE tenant_id=$1 AND status='running'),
 'loop_iterations_today', (SELECT count(*) FROM perpetual_loop_iterations i JOIN perpetual_loops p ON p.id=i.loop_id WHERE p.tenant_id=$1 AND i.started_at>=boundary.today),
 'marketing_decisions_today', (SELECT count(*) FROM autonomous_decisions WHERE tenant_id=$1 AND source IN ('marketing_automation','marketing_orchestrator') AND created_at>=boundary.today)
) FROM boundary
