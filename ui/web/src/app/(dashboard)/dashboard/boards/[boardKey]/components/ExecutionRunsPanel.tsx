'use client'

import Link from 'next/link'
import type { TicketTaskLink } from '@/lib/boards/types'

/** Show execution history. @example <ExecutionRunsPanel links={ticket.task_links ?? []} /> */
export function ExecutionRunsPanel({ links }: { links: TicketTaskLink[] }) {
  return <section aria-label="Execution runs" className="space-y-3">
    <h3 className="font-semibold">Agent execution runs</h3>
    {!links.length && <p className="text-sm text-gray-500">No execution runs linked.</p>}
    <ul className="space-y-2">{links.map(link => <li key={link.id} className="rounded border p-3 text-sm">
      <p className="font-medium">{link.role} · {link.status}</p>
      <dl className="grid grid-cols-2 gap-1">
        <dt>Task / run</dt><dd className="break-all">{link.task_id} / {link.run_id ?? '—'}</dd>
        <dt>Worker</dt><dd className="break-all">{link.worker_id ?? '—'}</dd>
        <dt>Agent</dt><dd className="break-all">{link.agent_id ?? '—'}</dd>
        <dt>Claim epoch</dt><dd>{link.claim_epoch}</dd>
      </dl>
      <p className="whitespace-pre-wrap">{link.summary ?? 'No summary yet.'}</p>
      <Link className="text-blue-600 underline" href="/dashboard/sessions">View sessions</Link>
    </li>)}</ul>
  </section>
}