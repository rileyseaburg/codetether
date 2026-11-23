WITH candidates AS (
 SELECT t.*,row_number() OVER(PARTITION BY t.touchpoint_type ORDER BY
   CASE WHEN t.touchpoint_type='first_touch' THEN t.touched_at END ASC NULLS LAST,
   t.touched_at DESC,t.id) AS rank
 FROM analytics_touchpoints t
 JOIN analytics_identity_map i ON i.anonymous_id=t.anonymous_id AND i.tenant_id=$1
 JOIN analytics_events e ON e.id=t.event_id AND e.tenant_id=$1
 WHERE i.user_id=$2 AND t.touchpoint_type IN ('first_touch','last_touch','conversion_touch')
)
SELECT jsonb_build_object('user_id',$2::text,
 'first_touch_source',f.utm_source,'first_touch_medium',f.utm_medium,'first_touch_campaign',f.utm_campaign,'first_touch_at',f.touched_at,
 'last_touch_source',l.utm_source,'last_touch_medium',l.utm_medium,'last_touch_campaign',l.utm_campaign,'last_touch_at',l.touched_at,
 'conversion_source',c.utm_source,'conversion_medium',c.utm_medium,'conversion_campaign',c.utm_campaign,'conversion_at',c.touched_at)
FROM (SELECT 1) seed
LEFT JOIN candidates f ON f.touchpoint_type='first_touch' AND f.rank=1
LEFT JOIN candidates l ON l.touchpoint_type='last_touch' AND l.rank=1
LEFT JOIN candidates c ON c.touchpoint_type='conversion_touch' AND c.rank=1
