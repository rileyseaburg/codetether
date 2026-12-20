/** Workflow state. @example const category: WorkflowCategory = 'ready' */
export type WorkflowCategory = 'backlog' | 'ready' | 'in_progress' | 'in_review' | 'changes_requested' | 'blocked' | 'done' | 'cancelled'
/** Work classification. @example const type: TicketType = 'task' */
export type TicketType = 'epic' | 'story' | 'task' | 'bug' | 'chore' | 'review'
/** Execution responsibility. @example const role: ClaimRole = 'implement' */
export type ClaimRole = 'triage' | 'prepare' | 'implement' | 'review' | 'fix' | 'remediate' | 'verify'
/** Forgejo synchronization policy. @example const mode: ForgejoSyncMode = 'link_only' */
export type ForgejoSyncMode = 'none' | 'link_only' | 'mirror_outbound' | 'bidirectional'
/** Ordered workflow column. @example const title = (column: BoardColumn) => column.name */
export type BoardColumn = {
  id: string; board_id: string; slug: string; name: string; category: WorkflowCategory
  position: number; wip_limit: number | null; is_default_entry: boolean; ticket_count?: number
}
/** Tenant-owned board. @example const title = (board: Board) => board.name */
export type Board = {
  id: string; tenant_id: string; workspace_id: string | null; key: string; name: string
  description: string; ticket_seq: number; default_forgejo_repo: string | null
  forgejo_issue_sync_mode: ForgejoSyncMode; auto_dispatch_ready: boolean
  auto_merge_on_gate_pass: boolean; columns?: BoardColumn[]; created_at: string; updated_at: string
}
/** Linked Forgejo resource. @example const url = (link: TicketForgejoLink) => link.external_url */
export type TicketForgejoLink = {
  id: string; repository: string; link_type: 'issue' | 'pull_request' | 'branch' | 'commit'
  external_number: number | null; branch_name: string | null; head_sha: string | null
  external_url: string | null; remote_state: 'open' | 'draft' | 'closed' | 'merged' | 'deleted'
  is_draft: boolean; ci_state: 'unknown' | 'pending' | 'success' | 'failure' | 'error'
  review_verdict: 'pending' | 'approved' | 'changes_requested' | 'blocked'; merge_commit_sha: string | null
}
/** Execution linked to a ticket. @example const task = (link: TicketTaskLink) => link.task_id */
export type TicketTaskLink = {
  id: string; task_id: string; run_id: string | null; claim_epoch: number; role: ClaimRole
  agent_id: string | null; worker_id: string | null; status: string; summary: string | null
  created_at: string; completed_at: string | null
}
/** Ticket discussion entry. @example const text = (comment: TicketComment) => comment.body */
export type TicketComment = {
  id: string; author_type: string; author_id: string
  comment_kind: 'comment' | 'handoff' | 'review_summary' | 'blocker' | 'system'
  body: string; created_at: string
}
/** Work item and optional relations. @example const key = (ticket: Ticket) => ticket.ticket_key */
export type Ticket = {
  id: string; board_id: string; column_id: string; column_slug?: string; category?: WorkflowCategory
  ticket_number: number; ticket_key: string; ticket_type: TicketType; title: string; description: string
  acceptance_criteria: string[]; priority: number; rank: number; labels: string[]
  target_agent_name: string | null; target_worker_id?: string | null; workspace_id?: string | null
  active_task_id?: string | null; required_capabilities: string[]; model_ref: string | null
  claimed_by_worker_id: string | null; claimed_by_agent_id: string | null; claim_role: ClaimRole | null
  claim_epoch: number; claim_lease_expires_at: string | null; blocked_reason: string | null; version: number
  dependencies?: Array<{ source_ticket_id: string; target_ticket_id: string; relation_type: string }>
  task_links?: TicketTaskLink[]; forgejo_links?: TicketForgejoLink[]; comments?: TicketComment[]
  created_at: string; updated_at: string
}
/** Durable board change event. @example const cursor = (event: BoardEvent) => event.seq */
export type BoardEvent = {
  seq: number; board_id: string; ticket_id: string; event_type: string; actor_type: string
  actor_id: string; claim_epoch?: number | null; payload: Record<string, unknown>; created_at: string
}
/** Live assignable CodeTether agent. @example const id = (agent: AssignableAgent) => agent.id */
export type AssignableAgent = { id: string; name: string; description?: string | null; mode?: string | null; model?: string | null; worker_id?: string | null; hidden?: boolean }
/** Live tenant worker. @example const online = (worker: AssignableWorker) => worker.is_connected */
export type AssignableWorker = { worker_id: string; name?: string | null; status?: string | null; is_connected?: boolean; models?: string[] }
/** Live tenant workspace. @example const path = (workspace: AssignableWorkspace) => workspace.path */
export type AssignableWorkspace = { id: string; name: string; path: string; worker_id?: string | null }
/** Runtime dispatch result. @example const task = (result: DispatchTicketResponse) => result.task_id */
export type DispatchTicketResponse = { ticket_id: string; ticket_key: string; task_id: string; workspace_id: string; agent_name: string; worker_id: string | null; claim_epoch: number; notified_workers: number; suggested_branch: string }