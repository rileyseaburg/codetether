WITH selected AS (
 SELECT worker_id,name,models,last_seen FROM workers
 WHERE tenant_id=$1 ORDER BY last_seen DESC NULLS LAST,worker_id LIMIT 4097
), encoded AS (
 SELECT jsonb_build_object('worker_id',worker_id,'name',name,'models',COALESCE(models,'[]'::jsonb)) AS item,last_seen,worker_id FROM selected
)
SELECT CASE WHEN sum(octet_length(item::text)) OVER ()>900000
 THEN jsonb_build_object('oversized',true) ELSE item END
FROM encoded ORDER BY last_seen DESC NULLS LAST,worker_id
