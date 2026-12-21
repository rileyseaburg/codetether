import type { Board, Ticket } from '@/lib/boards/types'

// Layout mirrors dashboard/tasks/TaskGrid.tsx. Hidden columns leave the grid so header and body cells stay aligned.
export const rowLayout =
  'grid items-center grid-cols-[7rem_1fr] sm:grid-cols-[7rem_1fr_4.5rem] md:grid-cols-[7rem_1fr_6rem_4.5rem] lg:grid-cols-[7rem_1fr_6rem_4.5rem_18%] xl:grid-cols-[7rem_1fr_6rem_4.5rem_16%_20%] 2xl:grid-cols-[7rem_1fr_5rem_4.5rem_14%_18%_5rem] [&>*]:min-w-0'

export const columns = [
  { label: 'Key', key: 'ticket_key', style: '' },
  { label: 'Title', key: 'title', style: '' },
  { label: 'Type', key: 'ticket_type', style: 'hidden md:block' },
  { label: 'Priority', key: 'priority', style: 'hidden sm:block' },
  { label: 'Column / category', key: 'column', style: 'hidden lg:block' },
  { label: 'Assigned / claimed agent', key: 'assignee', style: 'hidden xl:block' },
  { label: 'Forgejo PRs', key: 'pull_requests', style: 'hidden 2xl:block' },
] as const

export type SortKey = (typeof columns)[number]['key']
export type Sort = { key: SortKey; direction: 'ascending' | 'descending' }
export type BacklogPage = { page: number; size: number }
export type BacklogPagination = BacklogPage & {
  /** Omit to page the supplied backlog locally; supply when `tickets` is already one server page. */
  total?: number
  onChange: (change: Partial<BacklogPage>) => void
}

export type Row = {
  ticket: Ticket
  ticket_key: string
  title: string
  ticket_type: string
  priority: number
  column: string
  assignee: string
  pull_requests: number
}

export function toRow(ticket: Ticket, board: Board): Row {
  const column = board.columns?.find((item) => item.id === ticket.column_id)
  return {
    ticket,
    ticket_key: ticket.ticket_key,
    title: ticket.title,
    ticket_type: ticket.ticket_type,
    priority: ticket.priority,
    column: `${column?.name ?? ticket.column_slug ?? ticket.column_id} / ${column?.category ?? ticket.category ?? '—'}`,
    assignee:
      [ticket.target_agent_name, ticket.claimed_by_agent_id, ticket.claimed_by_worker_id]
        .filter(Boolean)
        .join(' / ') || 'Unassigned',
    pull_requests:
      ticket.forgejo_links?.filter((link) => link.link_type === 'pull_request').length ?? 0,
  }
}

/** Same cycle as TaskGrid: ascending, then descending, then back to the original order. */
export function nextSort(current: Sort | undefined, key: SortKey): Sort | undefined {
  if (current?.key !== key) return { key, direction: 'ascending' }
  return current.direction === 'ascending' ? { key, direction: 'descending' } : undefined
}

export function sortRows(rows: Row[], sort: Sort | undefined): Row[] {
  if (!sort) return rows
  const { key } = sort
  const sign = sort.direction === 'ascending' ? 1 : -1
  return [...rows].sort((a, b) => {
    const diff =
      key === 'priority' || key === 'pull_requests'
        ? a[key] - b[key]
        : a[key].localeCompare(b[key], undefined, { numeric: true })
    return sign * diff
  })
}
