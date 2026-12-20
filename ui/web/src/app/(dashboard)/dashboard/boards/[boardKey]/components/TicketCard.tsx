'use client'

import type { Ticket } from '@/lib/boards/types'
import { ForgejoPrBadge } from './ForgejoPrBadge'

/** Select or drag a work item. @example <TicketCard ticket={ticket} onSelect={openTicket} /> */
export function TicketCard({ ticket, onSelect }: { ticket: Ticket; onSelect: (ticket: Ticket) => void }) {
  const agent = ticket.claimed_by_agent_id || ticket.target_agent_name
  const priorities = ['bg-red-100 text-red-800', 'bg-orange-100 text-orange-800',
    'bg-amber-100 text-amber-800', 'bg-blue-100 text-blue-800', 'bg-gray-100 text-gray-800']
  return <article draggable tabIndex={0} role="button" aria-label={`Open ${ticket.ticket_key}: ${ticket.title}`}
    onDragStart={(event) => {
      event.dataTransfer.setData('text/plain', ticket.ticket_key)
      event.dataTransfer.effectAllowed = 'move'
    }}
    onClick={() => onSelect(ticket)}
    onKeyDown={(event) => {
      if (event.target === event.currentTarget && (event.key === 'Enter' || event.key === ' ')) {
        event.preventDefault()
        onSelect(ticket)
      }
    }}
    className="cursor-grab space-y-2 rounded-lg border bg-white p-3 shadow-sm focus-visible:outline-cyan-500 dark:bg-gray-900">
    <div className="flex items-center justify-between gap-2 text-xs">
      <span className="font-mono">{ticket.ticket_key}</span>
      <span className={`rounded px-2 py-0.5 ${priorities[ticket.priority] ?? priorities[4]}`}>P{ticket.priority}</span>
    </div>
    <h3 className="break-words text-sm font-medium">{ticket.title}</h3>
    <div className="flex flex-wrap gap-1 text-xs">{ticket.labels.map((label) => <span key={label} className="rounded bg-gray-100 px-2 py-0.5 text-gray-700">{label}</span>)}</div>
    <div className="flex flex-wrap gap-1 text-xs">{agent && <span className="rounded bg-cyan-100 px-2 py-0.5 text-cyan-800">{ticket.claimed_by_agent_id ? 'Claimed' : 'Agent'}: {agent}</span>}{(ticket.claimed_by_worker_id || ticket.target_worker_id) && <span className="rounded bg-violet-100 px-2 py-0.5 text-violet-800">Worker: {ticket.claimed_by_worker_id || ticket.target_worker_id}</span>}{ticket.active_task_id && <span className="rounded bg-green-100 px-2 py-0.5 text-green-800">Task running</span>}</div>
    {ticket.blocked_reason && <p title={ticket.blocked_reason} className="rounded bg-red-100 px-2 py-1 text-xs text-red-800">Blocked: {ticket.blocked_reason}</p>}
    <ForgejoPrBadge links={ticket.forgejo_links} />
  </article>
}