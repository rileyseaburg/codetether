WITH input AS (SELECT $2::jsonb AS v), linked AS (
 INSERT INTO analytics_identity_map(anonymous_id,tenant_id,user_id,workspace_id,last_seen_at)
 SELECT v->>'anonymous_id',$1,v->>'user_id',v->>'workspace_id',NOW() FROM input
 WHERE (v->>'workspace_id' IS NULL OR EXISTS(SELECT 1 FROM workspaces WHERE id=v->>'workspace_id' AND tenant_id=$1))
 AND NOT EXISTS(SELECT 1 FROM analytics_touchpoints t LEFT JOIN analytics_events e ON e.id=t.event_id WHERE t.anonymous_id=v->>'anonymous_id' AND e.tenant_id IS DISTINCT FROM $1)
 ON CONFLICT(anonymous_id) DO UPDATE SET
 user_id=COALESCE(EXCLUDED.user_id,analytics_identity_map.user_id),
 workspace_id=COALESCE(EXCLUDED.workspace_id,analytics_identity_map.workspace_id),
 user_linked_at=CASE WHEN EXCLUDED.user_id IS NOT NULL AND analytics_identity_map.user_id IS NULL THEN NOW() ELSE analytics_identity_map.user_linked_at END,
 workspace_linked_at=CASE WHEN EXCLUDED.workspace_id IS NOT NULL AND analytics_identity_map.workspace_id IS NULL THEN NOW() ELSE analytics_identity_map.workspace_linked_at END,
 last_seen_at=NOW()
 WHERE analytics_identity_map.tenant_id=$1 RETURNING anonymous_id
), event AS (
 INSERT INTO analytics_events(event_time,event_type,event_category,anonymous_id,user_id,workspace_id,tenant_id,session_id,referrer,utm_source,utm_medium,utm_campaign,utm_term,utm_content,landing_page,page_url,page_title,user_agent,properties,conversion_value,currency)
 SELECT (v->>'timestamp')::timestamptz,v->>'event_type',v->>'event_category',linked.anonymous_id,v->>'user_id',v->>'workspace_id',$1,v->>'session_id',v->>'referrer',v->>'utm_source',v->>'utm_medium',v->>'utm_campaign',v->>'utm_term',v->>'utm_content',v->>'landing_page',v->>'page_url',v->>'page_title',$3,v->'properties',(v->>'conversion_value')::numeric,v->>'currency'
 FROM input,linked RETURNING *
), touches AS (
 INSERT INTO analytics_touchpoints(anonymous_id,user_id,workspace_id,touchpoint_type,referrer,utm_source,utm_medium,utm_campaign,utm_term,utm_content,landing_page,event_id,event_type,touched_at)
 SELECT e.anonymous_id,e.user_id,e.workspace_id,t.kind,e.referrer,e.utm_source,e.utm_medium,e.utm_campaign,e.utm_term,e.utm_content,e.landing_page,e.id,e.event_type,NOW()
 FROM event e CROSS JOIN (VALUES ('first_touch'),('last_touch'),('conversion_touch')) t(kind)
 WHERE t.kind!='conversion_touch' OR e.event_category='conversion'
 ON CONFLICT(anonymous_id,touchpoint_type) DO UPDATE SET
 user_id=COALESCE(EXCLUDED.user_id,analytics_touchpoints.user_id),workspace_id=COALESCE(EXCLUDED.workspace_id,analytics_touchpoints.workspace_id),
 referrer=EXCLUDED.referrer,utm_source=EXCLUDED.utm_source,utm_medium=EXCLUDED.utm_medium,utm_campaign=EXCLUDED.utm_campaign,utm_term=EXCLUDED.utm_term,utm_content=EXCLUDED.utm_content,landing_page=EXCLUDED.landing_page,event_id=EXCLUDED.event_id,event_type=EXCLUDED.event_type,touched_at=EXCLUDED.touched_at
 WHERE analytics_touchpoints.touchpoint_type!='first_touch'
 RETURNING id
), conversions AS (
 INSERT INTO analytics_conversions(event_id,conversion_type,conversion_value,currency,email,phone,user_id,workspace_id,x_click_id,fb_click_id,google_click_id,occurred_at)
 SELECT e.id,e.event_type,e.conversion_value,e.currency,e.properties->>'email',e.properties->>'phone',e.user_id,e.workspace_id,v->>'x_click_id',v->>'fb_click_id',v->>'google_click_id',e.event_time
 FROM event e,input WHERE e.event_category='conversion' RETURNING id
)
SELECT jsonb_build_object('success',true,'event_id',id,'message','Event '||event_type||' tracked') FROM event
