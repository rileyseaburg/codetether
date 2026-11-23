-- Queue admission completes with the database commit, without a broker publish.
ALTER TABLE agent_trigger_operations DROP CONSTRAINT agent_trigger_operations_phase_check;
ALTER TABLE agent_trigger_operations DROP CONSTRAINT agent_trigger_operations_check1;
ALTER TABLE agent_trigger_operations ADD CONSTRAINT agent_trigger_operations_phase_check
 CHECK (phase IN ('admitted','provisioning','provisioned','publishing','published','queued'));
ALTER TABLE agent_trigger_operations ADD CONSTRAINT agent_trigger_operations_completion_check
 CHECK (status<>'completed' OR phase IN ('published','queued'));
