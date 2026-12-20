'use client'

import type { Board, Ticket } from '@/lib/boards/types'

/** Browse the backlog. @example <TableBacklogView board={board} tickets={tickets} onSelect={selectTicket} /> */
export function TableBacklogView({ board, tickets, onSelect }: {
  board: Board; tickets: Ticket[]; onSelect: (ticket: Ticket) => void
}) {
  return <div className="overflow-x-auto rounded border">
    <table className="w-full text-left text-sm">
      <caption className="sr-only">{board.name} ticket backlog</caption>
      <thead className="bg-gray-100 dark:bg-gray-800"><tr>{['Key', 'Title', 'Type', 'Priority', 'Column / category', 'Assigned / claimed agent', 'Forgejo PRs'].map(label => <th key={label} scope="col" className="p-3">{label}</th>)}</tr></thead>
      <tbody>{tickets.map(ticket => {
        const column = board.columns?.find(item => item.id === ticket.column_id)
        return <tr key={ticket.id} className="cursor-pointer border-t hover:bg-gray-50 dark:hover:bg-gray-800" onClick={() => onSelect(ticket)}>
          <th scope="row" className="p-3"><button type="button" className="text-blue-600 underline" onClick={event => { event.stopPropagation(); onSelect(ticket) }}>{ticket.ticket_key}</button></th>
          <td className="p-3">{ticket.title}</td><td className="p-3">{ticket.ticket_type}</td><td className="p-3">{ticket.priority}</td>
          <td className="p-3">{column?.name ?? ticket.column_slug ?? ticket.column_id} / {column?.category ?? ticket.category ?? '—'}</td>
          <td className="p-3">{[ticket.target_agent_name, ticket.claimed_by_agent_id, ticket.claimed_by_worker_id].filter(Boolean).join(' / ') || 'Unassigned'}</td>
          <td className="p-3">{ticket.forgejo_links?.filter(link => link.link_type === 'pull_request').length ?? 0}</td>
        </tr>
      })}</tbody>
    </table>
    {!tickets.length && <p className="p-4 text-gray-500">No tickets in this backlog.</p>}
  </div>
}