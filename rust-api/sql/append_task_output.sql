WITH inserted AS (
    INSERT INTO task_output_chunks(task_id,cursor,worker_id,output,timestamp,event)
    SELECT $1,COALESCE(MAX(cursor),0)+1,$2,$3,$4,$5::jsonb
    FROM task_output_chunks WHERE task_id=$1
    RETURNING cursor,timestamp
) SELECT jsonb_build_object('success',true,'cursor',cursor,'timestamp',timestamp)
FROM inserted
