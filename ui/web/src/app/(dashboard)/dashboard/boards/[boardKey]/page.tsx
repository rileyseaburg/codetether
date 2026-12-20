'use client'
import { useCallback, useEffect, useRef, useState } from 'react'
import { useParams } from 'next/navigation'
import { useTenantApi, useTenantHeaders } from '@/hooks/useTenantApi'
import { useBoardStream } from '@/hooks/useBoardStream'
import { getBoard, listTickets, transitionTicket, type TenantFetcher } from '@/lib/boards/client'
import { useBoardRuntime } from '@/lib/boards/runtime'
import type { Board, Ticket } from '@/lib/boards/types'
import { KanbanBoard } from './components/KanbanBoard'
import { TableBacklogView } from './components/TableBacklogView'
import { DependencyGraphView } from './components/DependencyGraphView'
import { TicketDetailDrawer } from './components/TicketDetailDrawer'
import { PromptKickoffBar } from './components/PromptKickoffBar'
import { BoardTutorialCard } from './components/BoardTutorialCard'

/** Live board workspace. @example <BoardWorkspacePage /> */
export default function BoardWorkspacePage() {
  const { boardKey } = useParams<{ boardKey: string }>()
  const { apiUrl, tenantFetch, tenantId } = useTenantApi(), headers = useTenantHeaders()
  const [board, setBoard] = useState<Board | null>(null), [tickets, setTickets] = useState<Ticket[]>([])
  const [selected, setSelected] = useState<string | null>(null), [view, setView] = useState('Kanban')
  const [error, setError] = useState<string | null>(null)
  const [showGuide, setShowGuide] = useState(true)
  useEffect(() => { setShowGuide(localStorage.getItem(`codetether.boards.guide.${boardKey}`) !== 'false') }, [boardKey])
  const dismissGuide = () => { localStorage.setItem(`codetether.boards.guide.${boardKey}`, 'false'); setShowGuide(false) }
  const reopenGuide = () => { localStorage.setItem(`codetether.boards.guide.${boardKey}`, 'true'); setShowGuide(true) }
  const epoch = useRef(0), reads = useRef(0), pending = useRef(new Set<string>())
  const fetcher = useCallback<TenantFetcher>(async (path, init) => {
    const result = await tenantFetch<unknown>(path, init)
    if (result.error) throw new Error(result.error)
    return new Response(JSON.stringify(result.data), { headers: { 'Content-Type': 'application/json' } })
  }, [tenantFetch])
  const { agents, workers, workspaces } = useBoardRuntime(fetcher, Boolean(board))
  const getHeaders = useCallback((): Record<string, string> => {
    const token = localStorage.getItem('a2a_token') || localStorage.getItem('access_token')
    return { ...headers, ...(token && !headers.Authorization ? { Authorization: `Bearer ${token}` } : {}), ...(typeof tenantId === 'string' ? { 'X-Tenant-ID': tenantId } : {}) }
  }, [headers, tenantId])
  const refresh = useCallback(async () => {
    if (!board) return
    const current = epoch.current, read = ++reads.current
    try {
      const values = await listTickets(fetcher, board.id)
      if (current === epoch.current && read === reads.current && !pending.current.size) setTickets(values)
    } catch (cause: unknown) { if (current === epoch.current) setError(cause instanceof Error ? cause.message : 'Could not refresh tickets.') }
  }, [board, fetcher])
  useEffect(() => {
    const current = ++epoch.current
    setBoard(null); setTickets([]); setSelected(null); setError(null); pending.current.clear()
    void getBoard(fetcher, boardKey).then(async value => {
      const values = await listTickets(fetcher, value.id)
      if (current === epoch.current) { setBoard(value); setTickets(values) }
    }).catch((cause: unknown) => { if (current === epoch.current) setError(cause instanceof Error ? cause.message : 'Could not load board.') })
    return () => { epoch.current++ }
  }, [boardKey, fetcher])
  const stream = useBoardStream({ apiUrl, boardId: board?.id ?? null, getHeaders, onEvent: () => { void refresh() } })
  const onTransition = async (ticket: Ticket, slug: string) => {
    const column = board?.columns?.find(value => value.slug === slug), current = epoch.current
    if (!column || pending.current.has(ticket.id)) return
    pending.current.add(ticket.id); reads.current++; setError(null)
    setTickets(values => values.map(value => value.id === ticket.id ? { ...value, column_id: column.id, column_slug: slug, category: column.category } : value))
    try {
      const updated = await transitionTicket(fetcher, ticket.id, { to_column: slug })
      if (current === epoch.current) setTickets(values => values.map(value => value.id === ticket.id ? updated : value))
    } catch (cause: unknown) {
      if (current === epoch.current) { setTickets(values => values.map(value => value.id === ticket.id ? ticket : value)); setError(cause instanceof Error ? cause.message : 'Transition failed.') }
    } finally { if (current === epoch.current) { pending.current.delete(ticket.id); void refresh() } }
  }
  const select = (ticket: Ticket) => setSelected(ticket.id)
  return <main className="space-y-5 p-6">
    <header className="flex flex-wrap items-center justify-between gap-3"><h1 className="text-2xl font-bold">{board?.name ?? boardKey}</h1><div className="flex items-center gap-2">{!showGuide && <button type="button" onClick={reopenGuide} className="rounded border px-3 py-1 text-sm">Guide</button>}<span role="status" className={`rounded-full px-3 py-1 text-sm ${stream.connected ? 'bg-green-100 text-green-800' : 'bg-amber-100 text-amber-800'}`}>{stream.connected ? 'Live' : 'Disconnected / connecting'}</span></div></header>
    {(error || stream.error) && <div role="alert" className="rounded bg-red-50 p-3 text-red-800">{error}{error && stream.error && <br />}{stream.error}</div>}
    {!board ? <p role="status">{error ? 'Board unavailable.' : 'Loading board…'}</p> : <>
      <nav aria-label="Board views" className="flex gap-2">{['Kanban', 'Table', 'Graph'].map(name => <button type="button" key={name} aria-pressed={view === name} onClick={() => setView(name)} className={`rounded border px-3 py-2 ${view === name ? 'bg-blue-600 text-white' : ''}`}>{name}</button>)}</nav>
      {showGuide && <BoardTutorialCard board={board} tickets={tickets} workers={workers} workspaces={workspaces} apiUrl={apiUrl} onDismiss={dismissGuide} onOpenTicket={ticketId => setSelected(ticketId)} />}
      <PromptKickoffBar boardId={board.id} boardWorkspaceId={board.workspace_id} defaultRepo={board.default_forgejo_repo} fetcher={fetcher} agents={agents} workers={workers} workspaces={workspaces} onCreated={ticketId => { void refresh(); setSelected(ticketId) }} />
      {view === 'Kanban' ? <KanbanBoard board={board} tickets={tickets} onTransition={onTransition} onSelect={select} error={error} /> : view === 'Table' ? <TableBacklogView board={board} tickets={tickets} onSelect={select} /> : <DependencyGraphView tickets={tickets} onSelect={select} />}
      <TicketDetailDrawer ticket={tickets.find(ticket => ticket.id === selected) ?? null} fetcher={fetcher} onClose={() => setSelected(null)} boardWorkspaceId={board.workspace_id} agents={agents} workers={workers} workspaces={workspaces} onTicketChanged={() => void refresh()} />
    </>}
  </main>
}