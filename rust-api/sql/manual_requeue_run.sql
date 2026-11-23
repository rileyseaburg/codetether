WITH inserted AS (
INSERT INTO task_runs(id,task_id,tenant_id,user_id,template_id,automation_id,
 priority,max_attempts,notify_email,notify_webhook_url,target_agent_name,
 required_capabilities,model_ref,dispatch_mode,task_timeout_seconds,github_issue_url,
 status,created_at,updated_at)
SELECT $1,$2,$3,user_id,template_id,automation_id,priority,max_attempts,
 notify_email,notify_webhook_url,target_agent_name,required_capabilities,model_ref,
 dispatch_mode,task_timeout_seconds,github_issue_url,'queued',$5::timestamptz,$5::timestamptz
FROM task_runs WHERE id=$4
RETURNING id
) SELECT to_jsonb(inserted) FROM inserted
