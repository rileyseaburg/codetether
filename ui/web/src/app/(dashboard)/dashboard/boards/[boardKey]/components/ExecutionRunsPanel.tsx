'use client'

import Link from 'next/link'
import type { TicketTaskLink } from '@/lib/boards/types'

/** Show execution history. @example <ExecutionRunsPanel links={ticket.task_links ?? []} /> */
export function ExecutionRunsPanel({ links, activeTaskId }: { links: TicketTaskLink[]; activeTaskId?: string | null }) {
  const ordered = [...links].sort((a, b) => b.claim_epoch - a.claim_epoch)
  const current = ordered.find(link => link.task_id === activeTaskId) ?? ordered[0]
  const history = ordered.filter(link => link !== current)
  const renderLink = (link: TicketTaskLink) => <li key={link.id} className="rounded border p-3 text-sm">
      <p className="font-medium">{link.role} · {link.status}</p>
      <dl className="grid grid-cols-2 gap-1">
        <dt>Task / run</dt><dd className="break-all">{link.task_id} / {link.run_id ?? '—'}</dd>
        <dt>Worker</dt><dd className="break-all">{link.worker_id ?? '—'}</dd>
        <dt>Agent</dt><dd className="break-all">{link.agent_id ?? '—'}</dd>
        <dt>Claim epoch</dt><dd>{link.claim_epoch}</dd>
      </dl>
      <p className="whitespace-pre-wrap">{link.summary ?? 'No summary yet.'}</p>
      <Link className="text-blue-600 underline" href="/dashboard/sessions">View sessions</Link>
    </li>
  return <section aria-label="Execution runs" className="space-y-3">
    <h3 className="font-semibold">Agent execution</h3>
    {current ? <ul>{renderLink(current)}</ul> : <p className="text-sm text-gray-500">No execution runs linked.</p>}
    {history.length > 0 && <details>
      <summary className="cursor-pointer text-sm">Earlier dispatches ({history.length})</summary>
      <ul className="mt-2 space-y-2">{history.map(renderLink)}</ul>
    </details>}
  </section>
}
