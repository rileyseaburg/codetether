'use client'

import { useState } from 'react'
import { dispatchTicket, patchTicket, type TenantFetcher } from '@/lib/boards/client'
import type { AssignableAgent, AssignableWorker, AssignableWorkspace, DispatchTicketResponse, Ticket } from '@/lib/boards/types'
import { CopyableError } from '../../CopyableError'

/** Assign and dispatch a ticket to live runtime resources. @example <TicketRuntimePanel ticket={ticket} fetcher={fetcher} onUpdated={reload} /> */
export function TicketRuntimePanel({ ticket, fetcher, agents, workers, workspaces, boardWorkspaceId, onUpdated }: {
  ticket: Ticket; fetcher: TenantFetcher; agents: AssignableAgent[]; workers: AssignableWorker[]; workspaces: AssignableWorkspace[]; boardWorkspaceId?: string | null; onUpdated: () => void
}) {
  const [agent, setAgent] = useState(ticket.target_agent_name ?? ''), [worker, setWorker] = useState(ticket.target_worker_id ?? '')
  const [workspace, setWorkspace] = useState(ticket.workspace_id ?? boardWorkspaceId ?? ''), [model, setModel] = useState(ticket.model_ref ?? '')
  const [busy, setBusy] = useState(false), [error, setError] = useState(''), [result, setResult] = useState<DispatchTicketResponse | null>(null)
  const values = { target_agent_name: agent || null, target_worker_id: worker || null, workspace_id: workspace || null, model_ref: model || null }
  const awaitingRefresh = result && result.ticket_id === ticket.id && result.claim_epoch > ticket.claim_epoch
  const outstanding = ticket.active_task_id || ticket.task_links?.some(link => ['queued', 'running'].includes(link.status))
  const canDispatch = Boolean(workspace && !busy && !outstanding && !awaitingRefresh)
  const run = async (dispatch: boolean) => {
    if (busy || (dispatch && !canDispatch)) return
    setBusy(true); setError('')
    try { if (dispatch) setResult(await dispatchTicket(fetcher, ticket.id, values)); else await patchTicket(fetcher, ticket.id, { version: ticket.version, ...values }); onUpdated() }
    catch (cause: unknown) { setError(cause instanceof Error ? cause.message : 'Runtime action failed.') } finally { setBusy(false) }
  }
  return <section className="space-y-2 rounded border p-3"><h3 className="font-semibold">Runtime assignment</h3>
    <label className="block">Agent<select className="block w-full rounded border bg-transparent p-2" value={agent} onChange={e => setAgent(e.target.value)}><option value="">Unassigned</option>{agents.map(a => <option key={a.id} value={a.name}>{a.name}</option>)}</select></label>
    <label className="block">Worker<select className="block w-full rounded border bg-transparent p-2" value={worker} onChange={e => setWorker(e.target.value)}><option value="">Automatic</option>{workers.map(w => <option key={w.worker_id} value={w.worker_id}>{w.is_connected ? '● Online · ' : '○ Offline · '}{w.name || w.worker_id}</option>)}</select></label>
    <label className="block">Workspace<select className="block w-full rounded border bg-transparent p-2" value={workspace} onChange={e => setWorkspace(e.target.value)}><option value="">Select workspace</option>{boardWorkspaceId && !workspaces.some(w => w.id === boardWorkspaceId) && <option value={boardWorkspaceId}>{boardWorkspaceId} (board)</option>}{workspaces.map(w => <option key={w.id} value={w.id}>{w.name} ({w.path})</option>)}</select></label>
    <label className="block">Model<input className="block w-full rounded border bg-transparent p-2" value={model} onChange={e => setModel(e.target.value)} /></label>
    <div className="flex gap-2"><button type="button" disabled={busy} onClick={() => void run(false)} className="rounded border px-3 py-2 disabled:opacity-50">Save assignment</button><button type="button" disabled={!canDispatch} onClick={() => void run(true)} className="rounded bg-cyan-700 px-3 py-2 text-white disabled:opacity-50">Dispatch to Runtime</button></div>
    {outstanding && <p className="text-sm">This ticket already has a queued or running task. Wait for it to finish before dispatching again.</p>}
    {!workspaces.length && <p className="text-sm">No tenant workspaces are registered; dispatch requires a workspace.</p>}{error && <CopyableError message={error} />}{result && <p role="status">Dispatched task {result.task_id} to {result.agent_name}; notified {result.notified_workers} worker(s).</p>}
  </section>
}
