'use client'

import { useRef, useState } from 'react'
import type { Board, Ticket } from '@/lib/boards/types'
import { KanbanColumn } from './KanbanColumn'

export type KanbanBoardProps = {
  board: Board
  tickets: Ticket[]
  onTransition: (ticket: Ticket, toColumnSlug: string) => Promise<void>
  onSelect: (ticket: Ticket) => void
  error?: string | null
}

/** Render ordered, interactive workflow columns. @example <KanbanBoard board={board} tickets={tickets} onTransition={move} onSelect={openTicket} /> */
export function KanbanBoard(props: KanbanBoardProps) {
  const { board, tickets, onTransition, onSelect, error } = props
  const [dismissed, setDismissed] = useState<string | null>(null)
  const [transitionError, setTransitionError] = useState<string | null>(null)
  const pending = useRef(new Set<string>())
  const columns = [...(board.columns ?? [])].sort((a, b) => a.position - b.position)
  const visibleError = transitionError || (error !== dismissed ? error : null)
  async function drop(ticketKey: string, columnSlug: string) {
    const ticket = tickets.find((item) => item.ticket_key === ticketKey)
    const column = columns.find((item) => item.slug === columnSlug)
    if (!ticket || !column || ticket.column_id === column.id || pending.current.has(ticketKey)) return
    pending.current.add(ticketKey)
    setTransitionError(null)
    try {
      await onTransition(ticket, columnSlug)
    } catch (err: unknown) {
      setTransitionError(err instanceof Error ? err.message : 'Unable to move ticket.')
    } finally { pending.current.delete(ticketKey) }
  }
  return <div className="space-y-3 text-gray-900 dark:text-gray-100">
    {visibleError && <div role="alert" className="flex items-center justify-between gap-3 rounded bg-red-100 p-3 text-red-800">
      <span>{visibleError}</span>
      <button type="button" aria-label="Dismiss board error" onClick={() => {
        setDismissed(error ?? null)
        setTransitionError(null)
      }} className="rounded px-2 py-1 hover:bg-red-200">Dismiss</button>
    </div>}
    <div className="flex gap-4 overflow-x-auto pb-4">
      {columns.map((column) => <KanbanColumn key={column.id} column={column}
        tickets={tickets.filter((ticket) => ticket.column_id === column.id)}
        onDropTicket={(key, slug) => { void drop(key, slug) }} onSelect={onSelect} />)}
    </div>
  </div>
}