WITH input AS (SELECT $2::jsonb AS v), linked AS (
 INSERT INTO analytics_identity_map(anonymous_id,tenant_id,user_id,workspace_id,email,user_linked_at,workspace_linked_at,last_seen_at)
 SELECT v->>'anonymous_id',$1,v->>'user_id',v->>'workspace_id',v->>'email',
 CASE WHEN v->>'user_id' IS NOT NULL THEN NOW() END,
 CASE WHEN v->>'workspace_id' IS NOT NULL THEN NOW() END,NOW()
 FROM input
 WHERE v->>'workspace_id' IS NULL OR EXISTS(SELECT 1 FROM workspaces WHERE id=v->>'workspace_id' AND tenant_id=$1)
 ON CONFLICT(anonymous_id) DO UPDATE SET
 user_id=COALESCE(EXCLUDED.user_id,analytics_identity_map.user_id),
 workspace_id=COALESCE(EXCLUDED.workspace_id,analytics_identity_map.workspace_id),
 email=COALESCE(EXCLUDED.email,analytics_identity_map.email),
 user_linked_at=CASE WHEN EXCLUDED.user_id IS NOT NULL AND analytics_identity_map.user_id IS NULL THEN NOW() ELSE analytics_identity_map.user_linked_at END,
 workspace_linked_at=CASE WHEN EXCLUDED.workspace_id IS NOT NULL AND analytics_identity_map.workspace_id IS NULL THEN NOW() ELSE analytics_identity_map.workspace_linked_at END,
 last_seen_at=NOW()
 WHERE analytics_identity_map.tenant_id=$1
 RETURNING anonymous_id
), backfilled AS (
 UPDATE analytics_events e SET
 user_id=COALESCE(e.user_id,input.v->>'user_id'),
 workspace_id=COALESCE(e.workspace_id,input.v->>'workspace_id')
 FROM input,linked
 WHERE e.anonymous_id=linked.anonymous_id AND e.tenant_id=$1
 RETURNING e.id
)
SELECT jsonb_build_object('success',true,'message','Identity linked') FROM linked
