-- Fresh databases need this helper before migration 010 creates RLS policies.
-- Preserve any existing deployment-specific implementation.
DO $migration$
BEGIN
    IF to_regprocedure('get_current_tenant_id()') IS NULL THEN
        EXECUTE $function$
            CREATE FUNCTION get_current_tenant_id()
            RETURNS TEXT AS $$
            BEGIN
                RETURN NULLIF(current_setting('app.current_tenant_id', true), '');
            END;
            $$ LANGUAGE plpgsql STABLE;
        $function$;
    END IF;
END
$migration$;
