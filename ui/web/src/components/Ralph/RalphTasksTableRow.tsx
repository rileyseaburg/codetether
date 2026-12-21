import { rowLayout, type Row } from './ralphTasksTableModel'

// Same palette as TaskGrid so a status reads the same in both tables.
const colors: Record<string, string> = {
  completed:
    'bg-emerald-50 text-emerald-800 dark:bg-emerald-950 dark:text-emerald-300',
  running: 'bg-blue-50 text-blue-800 dark:bg-blue-950 dark:text-blue-300',
  pending: 'bg-amber-50 text-amber-800 dark:bg-amber-950 dark:text-amber-300',
  failed: 'bg-red-50 text-red-800 dark:bg-red-950 dark:text-red-300',
  assigned:
    'bg-violet-50 text-violet-800 dark:bg-violet-950 dark:text-violet-300',
  // The legacy Ralph runner reports "working" where the native queue says "running".
  working: 'bg-blue-50 text-blue-800 dark:bg-blue-950 dark:text-blue-300',
}

function pill(status: string) {
  return (
    colors[status] ??
    'bg-gray-100 text-gray-700 dark:bg-gray-800 dark:text-gray-300'
  )
}

function dateLabel(value: string, compact = false) {
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return '—'
  return date.toLocaleString(
    undefined,
    compact
      ? { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }
      : undefined,
  )
}

export function RalphTasksTableRow({ task }: { task: Row }) {
  const created = dateLabel(task.created_at, true)
  return (
    <tr
      className={`${rowLayout} border-b border-gray-100 hover:bg-gray-50 dark:border-gray-800 dark:hover:bg-gray-700/40 [&>td]:px-3`}
    >
      <td title={task.id} className="first:pl-5">
        <span className="block truncate py-2.5 font-mono text-xs">
          {task.id.slice(0, 8)}...
        </span>
      </td>
      <td>
        <span
          title={task.story}
          className="line-clamp-2 py-2.5 font-medium break-words text-gray-950 dark:text-white"
        >
          {task.story}
        </span>
        <span className="block truncate text-xs text-gray-500 sm:hidden dark:text-gray-400">
          {created}
        </span>
      </td>
      <td>
        <span
          className={`inline-flex max-w-full items-center gap-1.5 rounded-full px-2 py-1 text-xs font-medium capitalize ${pill(task.status)}`}
        >
          <span className="size-1.5 shrink-0 rounded-full bg-current" />
          <span className="truncate">{task.status}</span>
        </span>
      </td>
      <td
        className="hidden text-xs tabular-nums sm:block"
        title={dateLabel(task.created_at)}
      >
        {created}
      </td>
    </tr>
  )
}
