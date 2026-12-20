-- Forced RLS for boards, columns, tickets and dependencies; explicit admin bypass.
-- Usage: set app.current_tenant_id in the transaction before accessing board data.
DO $$ BEGIN
    IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'a2a_admin') THEN
        CREATE ROLE a2a_admin NOLOGIN;
    END IF;
END $$;

CREATE OR REPLACE FUNCTION get_current_tenant_id()
RETURNS TEXT AS $$
DECLARE
    tenant_id TEXT;
BEGIN
    tenant_id := current_setting('app.current_tenant_id', true);
    IF tenant_id IS NULL OR tenant_id = '' THEN
        RETURN NULL;
    END IF;
    RETURN tenant_id;
EXCEPTION
    WHEN OTHERS THEN
        RETURN NULL;
END;
$$ LANGUAGE plpgsql STABLE SECURITY DEFINER;

ALTER TABLE boards ENABLE ROW LEVEL SECURITY;
ALTER TABLE boards FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_boards ON boards;
CREATE POLICY tenant_isolation_boards ON boards FOR ALL
    USING (tenant_id = get_current_tenant_id()) WITH CHECK (tenant_id = get_current_tenant_id());
DROP POLICY IF EXISTS admin_bypass_boards ON boards;
CREATE POLICY admin_bypass_boards ON boards FOR ALL TO a2a_admin USING (true) WITH CHECK (true);

ALTER TABLE board_columns ENABLE ROW LEVEL SECURITY;
ALTER TABLE board_columns FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_board_columns ON board_columns;
CREATE POLICY tenant_isolation_board_columns ON board_columns FOR ALL
    USING (tenant_id = get_current_tenant_id()) WITH CHECK (tenant_id = get_current_tenant_id());
DROP POLICY IF EXISTS admin_bypass_board_columns ON board_columns;
CREATE POLICY admin_bypass_board_columns ON board_columns FOR ALL TO a2a_admin USING (true) WITH CHECK (true);

ALTER TABLE tickets ENABLE ROW LEVEL SECURITY;
ALTER TABLE tickets FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_tickets ON tickets;
CREATE POLICY tenant_isolation_tickets ON tickets FOR ALL
    USING (tenant_id = get_current_tenant_id()) WITH CHECK (tenant_id = get_current_tenant_id());
DROP POLICY IF EXISTS admin_bypass_tickets ON tickets;
CREATE POLICY admin_bypass_tickets ON tickets FOR ALL TO a2a_admin USING (true) WITH CHECK (true);

ALTER TABLE ticket_dependencies ENABLE ROW LEVEL SECURITY;
ALTER TABLE ticket_dependencies FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_ticket_dependencies ON ticket_dependencies;
CREATE POLICY tenant_isolation_ticket_dependencies ON ticket_dependencies FOR ALL
    USING (tenant_id = get_current_tenant_id()) WITH CHECK (tenant_id = get_current_tenant_id());
DROP POLICY IF EXISTS admin_bypass_ticket_dependencies ON ticket_dependencies;
CREATE POLICY admin_bypass_ticket_dependencies ON ticket_dependencies FOR ALL TO a2a_admin
    USING (true) WITH CHECK (true);