import type { Ticket } from '@/lib/boards/types'
import { rowLayout, type Row } from './tableBacklogModel'

/** One ticket row. The key stays a real button so the row is reachable from the keyboard. */
export function TableBacklogRow({
  row,
  onSelect,
}: {
  row: Row
  onSelect: (ticket: Ticket) => void
}) {
  return (
    <tr
      onClick={() => onSelect(row.ticket)}
      className={`${rowLayout} cursor-pointer border-b border-gray-100 [&>*]:px-3 [&>*]:py-2.5 [&>*:first-child]:pl-5 hover:bg-gray-50 dark:border-gray-800 dark:hover:bg-gray-800/60`}
    >
      <th scope="row" className="text-left font-normal">
        <button
          type="button"
          onClick={(event) => {
            event.stopPropagation()
            onSelect(row.ticket)
          }}
          className="text-cyan-700 underline focus-visible:outline-cyan-600 dark:text-cyan-300"
        >
          {row.ticket_key}
        </button>
      </th>
      <td>
        <span
          title={row.title}
          className="line-clamp-2 font-medium break-words text-gray-950 dark:text-white"
        >
          {row.title}
        </span>
        <span className="block truncate text-xs text-gray-500 sm:hidden dark:text-gray-400">
          {row.ticket_type} · P{row.priority}
        </span>
      </td>
      <td className="hidden md:block">
        <span className="block truncate">{row.ticket_type}</span>
      </td>
      <td className="hidden tabular-nums sm:block">{row.priority}</td>
      <td className="hidden truncate lg:block" title={row.column}>
        {row.column}
      </td>
      <td className="hidden truncate xl:block" title={row.assignee}>
        {row.assignee}
      </td>
      <td className="hidden tabular-nums 2xl:block">{row.pull_requests}</td>
    </tr>
  )
}
