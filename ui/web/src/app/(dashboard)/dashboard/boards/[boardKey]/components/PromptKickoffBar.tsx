'use client'
import { useState } from 'react'
import { kickoffBoardPrompt, type TenantFetcher } from '@/lib/boards/client'
import { useBoardRuntime } from '@/lib/boards/runtime'
import type { DispatchTicketResponse } from '@/lib/boards/types'
import { CopyableError } from '../../CopyableError'

type Runtime = ReturnType<typeof useBoardRuntime>
type Props = { boardId: string; boardWorkspaceId?: string | null; defaultRepo?: string | null; fetcher: TenantFetcher; agents: Runtime['agents']; workers: Runtime['workers']; workspaces: Runtime['workspaces']; onCreated: (ticketId: string) => void }

/** Prompt-driven SDLC kickoff for a board. @example <PromptKickoffBar {...props} /> */
export function PromptKickoffBar({ boardId, boardWorkspaceId, defaultRepo, fetcher, agents, workers, workspaces, onCreated }: Props) {
  const [prompt, setPrompt] = useState(''), [workspace, setWorkspace] = useState(boardWorkspaceId ?? ''), [agent, setAgent] = useState(''), [worker, setWorker] = useState(''), [result, setResult] = useState<DispatchTicketResponse | null>(null), [error, setError] = useState(''), [busy, setBusy] = useState(false)
  const choices = Array.from(new Set(['coder', 'build', ...agents.map(item => item.name)]))
  const chosenAgent = agent || (agents.some(item => item.name === 'coder') ? 'coder' : 'build')
  const hasWorkspace = workspaces.some(item => item.id === workspace)
  const submit = async () => {
    if (!hasWorkspace || !prompt.trim() || busy) return
    setBusy(true); setError('')
    try { const res = await kickoffBoardPrompt(fetcher, boardId, { prompt: prompt.trim(), workspace_id: workspace, target_agent_name: chosenAgent, ...(worker ? { target_worker_id: worker } : {}) }); setPrompt(''); setResult(res); onCreated(res.ticket_id) }
    catch (cause) { setError(cause instanceof Error ? cause.message : 'Could not start task.') }
    finally { setBusy(false) }
  }
  const selectClass = 'rounded border bg-white dark:border-gray-700 dark:bg-gray-950'
  return <section className="space-y-3 rounded-xl border border-gray-200 bg-white p-4 text-gray-900 shadow-sm dark:border-gray-700 dark:bg-gray-900 dark:text-gray-100" aria-label="Start SDLC task">
    <h2 className="font-semibold">Start a task and open a PR</h2>{defaultRepo && <span className="ml-2 text-xs font-normal text-gray-500 dark:text-gray-400">· {defaultRepo}</span>}<textarea className="w-full rounded border bg-white p-3 placeholder:text-gray-500 dark:border-gray-700 dark:bg-gray-950 dark:placeholder:text-gray-400" rows={3} placeholder="Describe the task to implement and open as a Pull Request…" value={prompt} onChange={event => setPrompt(event.target.value)} />
    <div className="flex flex-wrap gap-3"><label>Agent <select className={selectClass} value={chosenAgent} onChange={event => setAgent(event.target.value)}>{choices.map(name => <option key={name}>{name}</option>)}</select></label>
      <label>Workspace <select className={selectClass} value={workspace} onChange={event => setWorkspace(event.target.value)}><option value="">Select workspace</option>{workspaces.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}</select></label>
      <label>Worker <select className={selectClass} value={worker} onChange={event => setWorker(event.target.value)}><option value="">Any worker</option>{workers.map(item => <option key={item.worker_id} value={item.worker_id}>{item.name || item.worker_id}</option>)}</select></label>
      <button type="button" disabled={busy || !hasWorkspace || !prompt.trim()} onClick={() => void submit()} className="rounded bg-blue-600 px-4 py-2 text-white focus-visible:outline-2 focus-visible:outline-cyan-600 disabled:opacity-50">{busy ? 'Starting…' : 'Kick Off Task → PR'}</button></div>
    {!hasWorkspace && <p className="text-sm text-amber-800 dark:text-amber-300">Select an available workspace to start this task.</p>}{error && <CopyableError message={error} />}
    {result && <div role="status" className="flex flex-wrap items-center gap-2 text-sm text-gray-700 dark:text-gray-300">{result.ticket_key} · {result.suggested_branch} · Task {result.task_id} · Notified {result.notified_workers}<button type="button" onClick={() => onCreated(result.ticket_id)} className="rounded text-cyan-700 underline hover:text-cyan-600 dark:text-cyan-400 dark:hover:text-cyan-300">Open ticket</button></div>}
  </section>
}