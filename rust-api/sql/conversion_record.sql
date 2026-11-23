INSERT INTO conversion_events
    (id,event_type,email,user_id,session_id,gclid,variant_ids,value_dollars,
     order_id,metadata,funnel_forwarded,google_forwarded,created_at)
VALUES ($1,$2,$3,$4,$5,$6,$7::jsonb,$8::numeric,$9,$10::jsonb,FALSE,FALSE,$11::timestamptz)
