'use client'

import { useId } from 'react'
import type { Ticket } from '@/lib/boards/types'

/** Explore blocking dependencies. @example <DependencyGraphView tickets={tickets} onSelect={selectTicket} /> */
export function DependencyGraphView({ tickets, onSelect }: {
  tickets: Ticket[]; onSelect: (ticket: Ticket) => void
}) {
  const marker = useId().replace(/:/g, '')
  const height = Math.max(400, Math.ceil(tickets.length / 4) * 150 + 100)
  const nodes = new Map(tickets.map((ticket, index) => [ticket.id, {
    ticket, x: 110 + (index % 4) * 210, y: 80 + Math.floor(index / 4) * 150,
  }]))
  const edges = [...new Map(tickets.flatMap(ticket => ticket.dependencies ?? [])
    .filter(edge => edge.relation_type === 'blocks' && nodes.has(edge.source_ticket_id) && nodes.has(edge.target_ticket_id))
    .map(edge => [`${edge.source_ticket_id}:${edge.target_ticket_id}`, edge])).values()]
  if (!tickets.length) return <p className="p-4 text-gray-500">No tickets to graph.</p>
  return <section aria-label="Ticket dependency graph" className="overflow-x-auto rounded border p-3">
    <p className="text-sm text-gray-500">Arrows point from blocking ticket to blocked ticket.</p>
    {!edges.length && <p className="text-sm">No blocking dependencies on this board.</p>}
    <svg viewBox={`0 0 850 ${height}`} className="min-w-[650px] w-full" aria-label="Blocking relationships">
      <defs><marker id={marker} viewBox="0 0 10 10" refX="9" refY="5" markerWidth="7" markerHeight="7" orient="auto-start-reverse"><path d="M 0 0 L 10 5 L 0 10 z" fill="currentColor" /></marker></defs>
      {edges.map(edge => {
        const from = nodes.get(edge.source_ticket_id)!, to = nodes.get(edge.target_ticket_id)!
        const dx = to.x - from.x, dy = to.y - from.y
        const inset = Math.min(80 / (Math.abs(dx) || 1), 30 / (Math.abs(dy) || 1))
        const path = from === to ? `M ${from.x + 80} ${from.y} c 70 -90 -230 -90 -160 0` : `M ${from.x + dx * inset} ${from.y + dy * inset} L ${to.x - dx * inset} ${to.y - dy * inset}`
        return <path key={`${edge.source_ticket_id}:${edge.target_ticket_id}`} d={path} fill="none" stroke="currentColor" strokeWidth="2" markerEnd={`url(#${marker})`}><title>{from.ticket.ticket_key} blocks {to.ticket.ticket_key}</title></path>
      })}
      {[...nodes.values()].map(({ ticket, x, y }) => <foreignObject key={ticket.id} x={x - 80} y={y - 30} width="160" height="60">
        <button type="button" onClick={() => onSelect(ticket)} title={`${ticket.ticket_key}: ${ticket.title}`} className="h-full w-full rounded border border-blue-500 bg-white px-2 text-left text-sm shadow dark:bg-gray-900">
          <strong className="block text-blue-600">{ticket.ticket_key}</strong><span className="block truncate">{ticket.title}</span>
        </button>
      </foreignObject>)}
    </svg>
  </section>
}