'use client'

import { useEffect, useId, useRef, useState } from 'react'
import { addTicketComment, getTicket, type TenantFetcher } from '@/lib/boards/client'
import type { AssignableAgent, AssignableWorker, AssignableWorkspace, Ticket } from '@/lib/boards/types'
import { TicketRuntimePanel } from './TicketRuntimePanel'
import { ForgejoPanel } from './ForgejoPanel'
import { ExecutionRunsPanel } from './ExecutionRunsPanel'
import { CopyableError } from '../../CopyableError'

/** Inspect and discuss a ticket. @example <TicketDetailDrawer ticket={ticket} fetcher={fetcher} onClose={close} /> */
export function TicketDetailDrawer({ ticket, fetcher, onClose, boardWorkspaceId, agents = [], workers = [], workspaces = [], onTicketChanged }: {
  ticket: Ticket | null; fetcher: TenantFetcher; onClose: () => void; boardWorkspaceId?: string | null; agents?: AssignableAgent[]; workers?: AssignableWorker[]; workspaces?: AssignableWorkspace[]; onTicketChanged?: () => void
}) {
  const dialog = useRef<HTMLDialogElement>(null), revision = useRef(0), titleId = useId()
  const [detail, setDetail] = useState<Ticket | null>(null)
  const [body, setBody] = useState(''), [error, setError] = useState<string | null>(null)
  const [loading, setLoading] = useState(false), [saving, setSaving] = useState(false)
  useEffect(() => {
    const current = ++revision.current
    setDetail(null); setError(null); setBody(''); setSaving(false)
    if (!ticket) return
    setLoading(true)
    void getTicket(fetcher, ticket.id).then(value => {
      if (revision.current === current) setDetail(value)
    }).catch((cause: unknown) => {
      if (revision.current === current) setError(cause instanceof Error ? cause.message : 'Could not load ticket.')
    }).finally(() => { if (revision.current === current) setLoading(false) })
    return () => { revision.current++ }
  }, [ticket, fetcher])
  useEffect(() => {
    const element = dialog.current
    if (ticket && element && !element.open) element.showModal()
    return () => { element?.close() }
  }, [ticket?.id])
  if (!ticket) return null
  const shown = detail?.id === ticket.id ? detail : ticket
  const submit = async () => {
    if (!body.trim() || saving || loading) return
    const current = revision.current
    setSaving(true); setError(null)
    try {
      const comment = await addTicketComment(fetcher, ticket.id, { body: body.trim() })
      if (current === revision.current) {
        setDetail(value => ({ ...(value ?? ticket), comments: [...(value?.comments ?? ticket.comments ?? []), comment] }))
        setBody('')
      }
    } catch (cause: unknown) {
      if (current === revision.current) setError(cause instanceof Error ? cause.message : 'Could not add comment.')
    } finally { if (current === revision.current) setSaving(false) }
  }
  return <dialog ref={dialog} aria-labelledby={titleId} onCancel={onClose} className="fixed inset-y-0 left-auto right-0 m-0 h-dvh max-h-none w-full max-w-xl overflow-y-auto bg-white p-6 text-gray-900 shadow-xl backdrop:bg-black/40 dark:bg-gray-900 dark:text-gray-100">
    <header className="flex items-start justify-between gap-4"><h2 id={titleId} className="text-xl font-semibold">{shown.ticket_key}: {shown.title}</h2><button type="button" onClick={onClose} aria-label="Close ticket details">✕</button></header>
    {loading && <p role="status">Loading ticket details…</p>}
    {error && <CopyableError message={error} />}
    <div className="my-5 space-y-6">
      <section><h3 className="font-semibold">Description</h3><p className="whitespace-pre-wrap">{shown.description || 'No description.'}</p></section>
      <section><h3 className="font-semibold">Acceptance criteria</h3><ul className="list-inside list-disc">{shown.acceptance_criteria.map((criterion, i) => <li key={i}>{criterion}</li>)}</ul></section>
      <TicketRuntimePanel ticket={shown} fetcher={fetcher} boardWorkspaceId={boardWorkspaceId} agents={agents} workers={workers} workspaces={workspaces} onUpdated={() => { void getTicket(fetcher, shown.id).then(value => setDetail(value)).catch((cause: unknown) => setError(cause instanceof Error ? cause.message : 'Could not reload ticket.')).finally(() => onTicketChanged?.()) }} />
      <ForgejoPanel links={shown.forgejo_links ?? []} /><ExecutionRunsPanel links={shown.task_links ?? []} activeTaskId={shown.active_task_id} />
      <section><h3 className="font-semibold">Comments</h3>
        {!shown.comments?.length && <p>No comments yet.</p>}
        <ol className="space-y-3">{shown.comments?.map(comment => <li key={comment.id} className="rounded border p-3"><p className="text-sm">{comment.author_id} · {comment.comment_kind} · <time dateTime={comment.created_at}>{comment.created_at}</time></p><p className="whitespace-pre-wrap">{comment.body}</p></li>)}</ol>
        <form className="mt-3 space-y-2" onSubmit={event => { event.preventDefault(); void submit() }}>
          <label className="block">Add comment<textarea className="block w-full rounded border bg-transparent p-2" required value={body} onChange={event => setBody(event.target.value)} disabled={saving} /></label>
          <button type="submit" disabled={loading || saving || !body.trim()} className="rounded bg-blue-600 px-3 py-2 text-white disabled:opacity-50">{saving ? 'Posting…' : 'Post comment'}</button>
        </form>
      </section>
    </div>
  </dialog>
}
