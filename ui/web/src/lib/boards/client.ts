import type { Board, ClaimRole, DispatchTicketResponse, ForgejoSyncMode, Ticket, TicketComment } from './types'
/** Fetch with caller-owned tenant routing/auth. @example const fetcher: TenantFetcher = authenticatedFetch */
export type TenantFetcher = (path: string, init?: RequestInit) => Promise<Response>
async function request<T>(fetcher: TenantFetcher, path: string, method = 'GET', body?: unknown): Promise<T> {
  const response = await fetcher(path, {
    method, ...(body === undefined ? {} : {
      headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body),
    }),
  })
  if (!response.ok) {
    const text = await response.text()
    throw new Error(`HTTP ${response.status}${text ? `: ${text}` : ` ${response.statusText}`}`)
}
  return response.json() as Promise<T>
}
const boardPath = (id: string) => `/v1/boards/${encodeURIComponent(id)}`, ticketPath = (id: string) => `/v1/tickets/${encodeURIComponent(id)}`
/** Dispatch a ticket to the runtime. @example await dispatchTicket(fetcher, 'ENG-1', { workspace_id: 'ws' }) */
export function dispatchTicket(fetcher: TenantFetcher, keyOrId: string, body: {
  workspace_id?: string | null; target_agent_name?: string | null; target_worker_id?: string | null; model_ref?: string | null; role?: ClaimRole
}): Promise<DispatchTicketResponse> {
  return request(fetcher, `${ticketPath(keyOrId)}/dispatch`, 'POST', body)
}
/** Start a prompt-driven board task. @example await kickoffBoardPrompt(fetcher, 'ENG', { prompt: 'Fix login' }) */
export function kickoffBoardPrompt(fetcher: TenantFetcher, board: string, body: {
  prompt: string; title?: string; workspace_id?: string | null; target_agent_name?: string | null
  target_worker_id?: string | null; priority?: number
}): Promise<DispatchTicketResponse & { forgejo_repository?: string | null }> {
  return request(fetcher, `${boardPath(board)}/prompt`, 'POST', body)
}
/** List tenant boards. @example const boards = await listBoards(fetcher) */
export function listBoards(fetcher: TenantFetcher): Promise<Board[]> { return request(fetcher, '/v1/boards') }
/** Read a board by key or ID. @example const board = await getBoard(fetcher, 'ENG') */
export function getBoard(fetcher: TenantFetcher, keyOrId: string): Promise<Board> { return request(fetcher, boardPath(keyOrId)) }
/** Create a tenant board. @example await createBoard(fetcher, { key: 'ENG', name: 'Engineering' }) */
export function createBoard(fetcher: TenantFetcher, body: {
  key: string; name: string; description?: string; workspace_id?: string; default_forgejo_repo?: string
  forgejo_issue_sync_mode?: ForgejoSyncMode
}): Promise<Board> {
  return request(fetcher, '/v1/boards', 'POST', body)
}
/** List filtered board tickets. @example await listTickets(fetcher, 'ENG', { category: 'ready' }) */
export function listTickets(fetcher: TenantFetcher, board: string, params?: Record<string, string>): Promise<Ticket[]> {
  const query = new URLSearchParams(params).toString()
  return request(fetcher, `${boardPath(board)}/tickets${query ? `?${query}` : ''}`)
}
/** Read ticket details. @example const ticket = await getTicket(fetcher, 'ENG-1') */
export function getTicket(fetcher: TenantFetcher, keyOrId: string): Promise<Ticket> {
  return request(fetcher, ticketPath(keyOrId))
}
/** Create a board ticket. @example await createTicket(fetcher, 'ENG', { title: 'Fix login' }) */
export function createTicket(fetcher: TenantFetcher, board: string, body: Record<string, unknown>): Promise<Ticket> {
  return request(fetcher, `${boardPath(board)}/tickets`, 'POST', body)
}
/** Patch using the current version. @example await patchTicket(fetcher, 'ENG-1', { version: ticket.version, title: 'Updated' }) */
export function patchTicket(fetcher: TenantFetcher, keyOrId: string, body: Record<string, unknown>): Promise<Ticket> {
  return request(fetcher, ticketPath(keyOrId), 'PATCH', body)
}
/** Move to a column slug; backend overrides are unsupported.
 * @example await transitionTicket(fetcher, 'ENG-1', { to_column: 'ready' }) */
export async function transitionTicket(fetcher: TenantFetcher, keyOrId: string, body: {
  to_column: string; allow_override?: boolean
}): Promise<Ticket> {
  if (body.allow_override) throw new Error('The backend does not support transition overrides.')
  return request(fetcher, `${ticketPath(keyOrId)}/transition`, 'POST', { column_slug: body.to_column })
}
/** Add discussion text. @example await addTicketComment(fetcher, 'ENG-1', { body: 'Ready for review' }) */
export function addTicketComment(fetcher: TenantFetcher, keyOrId: string, body: {
  body: string; comment_kind?: string
}): Promise<TicketComment> {
  return request(fetcher, `${ticketPath(keyOrId)}/comments`, 'POST', body)
}
/** Add an incoming dependency. @example await addTicketDependency(fetcher, 'ENG-2', { source_ticket: 'ENG-1', relation_type: 'blocks' }) */
export function addTicketDependency(fetcher: TenantFetcher, keyOrId: string, body: {
  source_ticket: string; relation_type: 'blocks' | 'relates_to' | 'duplicates'
}): Promise<unknown> {
  return request(fetcher, `${ticketPath(keyOrId)}/dependencies`, 'POST', body)
}