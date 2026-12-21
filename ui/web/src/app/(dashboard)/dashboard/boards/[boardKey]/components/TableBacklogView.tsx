'use client'

import { useEffect, useRef, useState } from 'react'
import type { Board, Ticket } from '@/lib/boards/types'
import { TableBacklogHeader } from './TableBacklogHeader'
import { TableBacklogPager } from './TableBacklogPager'
import { TableBacklogRow } from './TableBacklogRow'
import { sortRows, toRow, type BacklogPagination, type Sort } from './tableBacklogModel'

/** Browse the backlog. @example <TableBacklogView board={board} tickets={tickets} onSelect={selectTicket} /> */
export function TableBacklogView({ board, tickets, onSelect, pagination }: {
  board: Board
  tickets: Ticket[]
  onSelect: (ticket: Ticket) => void
  /** Omit to show every ticket. Omit `total` to page the supplied backlog locally. */
  pagination?: BacklogPagination
}) {
  const [sort, setSort] = useState<Sort>()
  const scroller = useRef<HTMLDivElement>(null)
  const rows = sortRows(tickets.map((ticket) => toRow(ticket, board)), sort)
  const size = Math.max(1, Math.floor(pagination?.size ?? 1) || 1)
  const lastPage = pagination ? Math.max(1, Math.ceil((pagination.total ?? rows.length) / size)) : 1
  const page = Math.min(Math.max(1, Math.floor(pagination?.page ?? 1) || 1), lastPage)
  const visible = pagination && pagination.total === undefined ? rows.slice((page - 1) * size, page * size) : rows
  useEffect(() => {
    if (scroller.current) scroller.current.scrollTop = 0
  }, [page, sort])
  return (
    <div className="overflow-hidden rounded border">
      <div
        ref={scroller}
        className="relative max-h-[max(24rem,65dvh)] overflow-auto scroll-pt-12 lg:max-h-[max(23rem,calc(100dvh-21rem))]"
      >
        <table
          aria-label={`${board.name} ticket backlog`}
          className="block w-full text-left text-sm text-gray-700 dark:text-gray-200"
        >
          <TableBacklogHeader sort={sort} onSort={setSort} />
          <tbody className="block">
            {visible.map((row) => (
              <TableBacklogRow key={row.ticket.id} row={row} onSelect={onSelect} />
            ))}
          </tbody>
        </table>
      </div>
      {!tickets.length && (
        <p className="p-4 text-gray-500">No tickets in this backlog.</p>
      )}
      {pagination && (
        <TableBacklogPager
          page={page}
          size={size}
          count={visible.length}
          total={pagination.total ?? rows.length}
          onChange={pagination.onChange}
        />
      )}
    </div>
  )
}
