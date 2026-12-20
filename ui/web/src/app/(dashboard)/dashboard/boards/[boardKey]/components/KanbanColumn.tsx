'use client'

import type { BoardColumn, Ticket } from '@/lib/boards/types'
import { TicketCard } from './TicketCard'

/** Display a workflow drop zone. @example <KanbanColumn column={column} tickets={tickets} onDropTicket={move} onSelect={openTicket} /> */
export function KanbanColumn({ column, tickets, onDropTicket, onSelect }: {
  column: BoardColumn
  tickets: Ticket[]
  onDropTicket: (ticketKey: string, columnSlug: string) => void
  onSelect: (ticket: Ticket) => void
}) {
  const limit = column.wip_limit
  const color = limit !== null && tickets.length > limit ? 'bg-red-100 text-red-800'
    : limit !== null && tickets.length === limit ? 'bg-amber-100 text-amber-800'
      : 'bg-gray-200 text-gray-700'
  return <section aria-label={column.name}
    onDragOver={(event) => { event.preventDefault(); event.dataTransfer.dropEffect = 'move' }}
    onDrop={(event) => {
      event.preventDefault()
      const key = event.dataTransfer.getData('text/plain')
      if (key) onDropTicket(key, column.slug)
    }}
    className="min-h-48 w-72 shrink-0 space-y-3 rounded-lg bg-gray-50 p-3 dark:bg-gray-800">
    <header className="flex items-center justify-between gap-2">
      <h2 className="font-semibold">{column.name}</h2>
      <span className={`rounded-full px-2 py-0.5 text-xs ${color}`}>{tickets.length}{limit !== null ? ` / ${limit}` : ''}</span>
    </header>
    {tickets.map((ticket) => <TicketCard key={ticket.id} ticket={ticket} onSelect={onSelect} />)}
  </section>
}