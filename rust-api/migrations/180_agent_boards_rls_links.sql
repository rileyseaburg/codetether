-- Forced RLS for task/Forgejo links, comments, events and automation rules.
-- Usage: set app.current_tenant_id; missing/empty context denies ordinary access.
ALTER TABLE ticket_task_links ENABLE ROW LEVEL SECURITY;
ALTER TABLE ticket_task_links FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_ticket_task_links ON ticket_task_links;
CREATE POLICY tenant_isolation_ticket_task_links ON ticket_task_links FOR ALL
    USING (tenant_id = get_current_tenant_id()) WITH CHECK (tenant_id = get_current_tenant_id());
DROP POLICY IF EXISTS admin_bypass_ticket_task_links ON ticket_task_links;
CREATE POLICY admin_bypass_ticket_task_links ON ticket_task_links FOR ALL TO a2a_admin
    USING (true) WITH CHECK (true);

ALTER TABLE ticket_forgejo_links ENABLE ROW LEVEL SECURITY;
ALTER TABLE ticket_forgejo_links FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_ticket_forgejo_links ON ticket_forgejo_links;
CREATE POLICY tenant_isolation_ticket_forgejo_links ON ticket_forgejo_links FOR ALL
    USING (tenant_id = get_current_tenant_id()) WITH CHECK (tenant_id = get_current_tenant_id());
DROP POLICY IF EXISTS admin_bypass_ticket_forgejo_links ON ticket_forgejo_links;
CREATE POLICY admin_bypass_ticket_forgejo_links ON ticket_forgejo_links FOR ALL TO a2a_admin
    USING (true) WITH CHECK (true);

ALTER TABLE ticket_comments ENABLE ROW LEVEL SECURITY;
ALTER TABLE ticket_comments FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_ticket_comments ON ticket_comments;
CREATE POLICY tenant_isolation_ticket_comments ON ticket_comments FOR ALL
    USING (tenant_id = get_current_tenant_id()) WITH CHECK (tenant_id = get_current_tenant_id());
DROP POLICY IF EXISTS admin_bypass_ticket_comments ON ticket_comments;
CREATE POLICY admin_bypass_ticket_comments ON ticket_comments FOR ALL TO a2a_admin
    USING (true) WITH CHECK (true);

ALTER TABLE ticket_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE ticket_events FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_ticket_events ON ticket_events;
CREATE POLICY tenant_isolation_ticket_events ON ticket_events FOR ALL
    USING (tenant_id = get_current_tenant_id()) WITH CHECK (tenant_id = get_current_tenant_id());
DROP POLICY IF EXISTS admin_bypass_ticket_events ON ticket_events;
CREATE POLICY admin_bypass_ticket_events ON ticket_events FOR ALL TO a2a_admin
    USING (true) WITH CHECK (true);

ALTER TABLE board_automation_rules ENABLE ROW LEVEL SECURITY;
ALTER TABLE board_automation_rules FORCE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_board_automation_rules ON board_automation_rules;
CREATE POLICY tenant_isolation_board_automation_rules ON board_automation_rules FOR ALL
    USING (tenant_id = get_current_tenant_id()) WITH CHECK (tenant_id = get_current_tenant_id());
DROP POLICY IF EXISTS admin_bypass_board_automation_rules ON board_automation_rules;
CREATE POLICY admin_bypass_board_automation_rules ON board_automation_rules FOR ALL TO a2a_admin
    USING (true) WITH CHECK (true);