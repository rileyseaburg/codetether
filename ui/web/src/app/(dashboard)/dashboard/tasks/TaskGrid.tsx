import { Fragment, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import {
  ArrowDown,
  ArrowUp,
  ArrowUpDown,
  Bot,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronsLeft,
  ChevronsRight,
  Server,
} from 'lucide-react'
import { getWorkerV1AgentWorkersWorkerIdGet } from '@/lib/api'
import type { Task, TaskQuery } from './taskPage'

function taskAction(task: Task) {
  if (task.error || ['failed', 'error', 'timed_out'].includes(task.status)) return 'Review failure'
  if (task.result) return 'Read result'
  if (['running', 'working'].includes(task.status)) return 'Follow progress'
  if (['pending', 'queued', 'assigned'].includes(task.status)) return 'Awaiting start'
  return 'View details'
}

const colors: Record<string, string> = {
  completed:
    'bg-emerald-50 text-emerald-800 dark:bg-emerald-950 dark:text-emerald-300',
  running: 'bg-blue-50 text-blue-800 dark:bg-blue-950 dark:text-blue-300',
  pending: 'bg-amber-50 text-amber-800 dark:bg-amber-950 dark:text-amber-300',
  failed: 'bg-red-50 text-red-800 dark:bg-red-950 dark:text-red-300',
  assigned:
    'bg-violet-50 text-violet-800 dark:bg-violet-950 dark:text-violet-300',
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

const columns = [
  { label: 'Task', key: 'title', style: '' },
  { label: 'Status', key: 'status', style: '' },
  { label: 'Agent', key: 'agent_type', style: 'hidden sm:block' },
  { label: 'Workspace', key: 'workspace', style: 'hidden lg:block' },
  { label: 'Priority', key: 'priority', style: 'hidden xl:block' },
  { label: 'Created', key: 'created_at', style: 'hidden md:block' },
] as const

// Keep hidden columns out of the layout even when a detail cell spans the row.
const rowLayout =
  'grid items-center grid-cols-[1fr_7.75rem] sm:grid-cols-[1fr_8rem_23%] md:grid-cols-[1fr_8rem_19%_9rem] lg:grid-cols-[1fr_8rem_17%_16%_9rem] xl:grid-cols-[1fr_8rem_17%_16%_6rem_9rem] [&>*]:min-w-0'

type Sort = {
  key: (typeof columns)[number]['key']
  direction: 'ascending' | 'descending'
}

export function TaskGrid({
  tasks,
  workspaces,
  expandedId,
  onToggle,
  children,
  page,
}: {
  page: number
  tasks: Task[]
  workspaces: { id: string; name: string }[]
  expandedId: string | null
  onToggle: (task: Task, button: HTMLButtonElement) => void
  children: ReactNode
}) {
  const [sort, setSort] = useState<Sort>()
  const scroller = useRef<HTMLDivElement>(null)
  const activeRow = useRef<HTMLTableRowElement>(null)
  useEffect(() => {
    if (scroller.current) scroller.current.scrollTop = 0
  }, [page, sort])
  useEffect(() => {
    const row = activeRow.current
    const container = scroller.current
    if (row && container) {
      const header = container.querySelector('thead')
      container.scrollTop = row.offsetTop - (header?.offsetHeight ?? 0)
    }
  }, [expandedId])
  const names = useMemo(
    () => new Map(workspaces.map((ws) => [ws.id, ws.name])),
    [workspaces],
  )
  const rows = useMemo(() => {
    const mapped = tasks.map((task) => ({
      ...task,
      title: task.title || task.prompt?.slice(0, 70) || 'Untitled task',
      workspace: task.workspace_id
        ? names.get(task.workspace_id) || task.workspace_id
        : '—',
    }))
    if (sort) {
      const { key, direction } = sort
      mapped.sort((a, b) => {
        const diff =
          key === 'priority'
            ? (a.priority ?? -1) - (b.priority ?? -1)
            : key === 'created_at'
              ? Date.parse(a.created_at) - Date.parse(b.created_at)
              : a[key].localeCompare(b[key], undefined, { numeric: true })
        return direction === 'ascending' ? diff : -diff
      })
    }
    return mapped
  }, [tasks, names, sort])
  return (
    <div
      ref={scroller}
      className="relative max-h-[max(24rem,65dvh)] overflow-auto scroll-pt-12 lg:max-h-[max(23rem,calc(100dvh-21rem))]"
    >
      <table
        aria-label="Task queue"
        className="block w-full text-left text-sm text-gray-700 dark:text-gray-200"
      >
        <thead className="sticky top-0 z-10 block bg-gray-50 dark:bg-gray-800">
          <tr className={rowLayout}>
            {columns.map(({ key, label, style }) => {
              const direction = sort?.key === key ? sort.direction : undefined
              const Icon =
                direction === 'ascending'
                  ? ArrowUp
                  : direction
                    ? ArrowDown
                    : ArrowUpDown
              return (
                <th
                  key={key}
                  scope="col"
                  aria-sort={direction}
                  className={`border-b border-gray-200 px-3 py-2 first:pl-5 dark:border-gray-700 ${style}`}
                >
                  <button
                    type="button"
                    title={`Sort this page by ${label}`}
                    className="inline-flex items-center gap-1.5 py-1 text-xs font-semibold hover:text-cyan-700 dark:hover:text-cyan-300"
                    onClick={() =>
                      setSort(
                        direction === 'descending'
                          ? undefined
                          : {
                              key,
                              direction:
                                direction === 'ascending'
                                  ? 'descending'
                                  : 'ascending',
                            },
                      )
                    }
                  >
                    {label}
                    <Icon
                      aria-hidden
                      className={`size-3.5 ${direction ? 'text-cyan-600' : 'text-gray-400'}`}
                    />
                  </button>
                </th>
              )
            })}
          </tr>
        </thead>
        <tbody className="block">
          {rows.map((task) => {
            const open = task.id === expandedId
            const Chevron = open ? ChevronDown : ChevronRight
            return (
              <Fragment key={task.id}>
                <tr
                  ref={open ? activeRow : undefined}
                  className={`${rowLayout} border-b border-gray-100 [&>td]:px-3 dark:border-gray-800 ${
                    open
                      ? 'bg-cyan-50 dark:bg-cyan-950/50'
                      : 'hover:bg-gray-50 dark:hover:bg-gray-800/60'
                  }`}
                >
                  <td>
                    <button
                      type="button"
                      aria-pressed={open}
                      aria-expanded={open}
                      aria-controls={open ? 'task-details' : undefined}
                      onClick={(event) => onToggle(task, event.currentTarget)}
                      className="flex w-full items-center gap-2 py-2.5 text-left focus-visible:outline-cyan-600"
                    >
                      <Chevron
                        aria-hidden
                        className="size-4 shrink-0 text-cyan-700 dark:text-cyan-400"
                      />
                      <span className="min-w-0">
                        <span
                          title={task.title}
                          className="line-clamp-2 font-medium break-words text-gray-950 dark:text-white"
                        >
                          {task.title}
                        </span>
                        <span className="block truncate text-xs text-cyan-800 dark:text-cyan-300">
                          {taskAction(task)}
                          <span className="lg:hidden"> · {task.workspace}</span>
                        </span>
                        <span className="block truncate text-xs text-gray-500 sm:hidden dark:text-gray-400">
                          {task.agent_type} · {dateLabel(task.created_at, true)}
                        </span>
                      </span>
                    </button>
                  </td>
                  <td>
                    <span
                      className={`inline-flex max-w-full items-center gap-1.5 rounded-full px-2 py-1 text-xs font-medium capitalize ${colors[task.status] ?? 'bg-gray-100 text-gray-700 dark:bg-gray-800 dark:text-gray-300'}`}
                    >
                      <span className="size-1.5 shrink-0 rounded-full bg-current" />
                      <span className="truncate">{task.status}</span>
                    </span>
                  </td>
                  <td className="hidden sm:block">
                    <span className="block truncate">{task.agent_type}</span>
                    {task.worker_id && (
                      <span
                        title={task.worker_id}
                        className="block truncate text-xs text-gray-500 dark:text-gray-400"
                      >
                        {task.worker_id}
                      </span>
                    )}
                  </td>
                  <td
                    className="hidden truncate lg:block"
                    title={task.workspace}
                  >
                    {task.workspace}
                  </td>
                  <td className="hidden xl:block">{task.priority ?? '—'}</td>
                  <td
                    className="hidden text-xs tabular-nums md:block"
                    title={dateLabel(task.created_at)}
                  >
                    {dateLabel(task.created_at, true)}
                  </td>
                </tr>
                {open && (
                  <tr className="block">
                    <td
                      colSpan={columns.length}
                      className="block border-b border-l-2 border-b-gray-200 border-l-cyan-600 bg-gray-50 p-3 sm:p-4 dark:border-b-gray-700 dark:bg-gray-950"
                    >
                      {children}
                    </td>
                  </tr>
                )}
              </Fragment>
            )
          })}
        </tbody>
      </table>
    </div>
  )
}

const pageButton =
  'inline-flex size-8 items-center justify-center rounded-md text-sm hover:bg-gray-100 focus-visible:outline-cyan-600 disabled:pointer-events-none disabled:opacity-35 dark:hover:bg-gray-800'

export function TaskPager({
  query,
  count,
  total,
  onChange,
}: {
  query: TaskQuery
  count: number
  total?: number
  onChange: (change: Partial<TaskQuery>) => void
}) {
  const { page, size } = query
  const offset = (page - 1) * size
  const last = total === undefined ? undefined : Math.ceil(total / size)
  const end = Math.min(last ?? page + 1, Math.max(5, page + 2))
  const pages = Array.from(
    { length: Math.min(5, end) },
    (_, i) => Math.max(1, end - 4) + i,
  )
  return (
    <nav
      aria-label="Task pagination"
      className="flex flex-wrap items-center justify-between gap-3 border-t border-gray-200 bg-white px-4 py-3 text-xs text-gray-600 tabular-nums dark:border-gray-700 dark:bg-gray-900 dark:text-gray-300"
    >
      <label className="flex items-center gap-2">
        Rows per page
        <select
          value={size}
          onChange={(event) => onChange({ size: Number(event.target.value) })}
          className="rounded-md border border-gray-200 bg-transparent py-1 pr-7 pl-2 text-sm dark:border-gray-700 dark:bg-gray-900"
        >
          {[10, 25, 50, 100].map((n) => (
            <option key={n}>{n}</option>
          ))}
        </select>
      </label>
      <span aria-live="polite">
        {total === undefined && 'Tasks '}
        {offset + 1}–{offset + count}
        {total !== undefined && ` of ${total}`}
      </span>
      <div className="flex max-w-full items-center gap-1">
        <button
          type="button"
          className={pageButton}
          aria-label="First page"
          disabled={page === 1}
          onClick={() => onChange({ page: 1 })}
        >
          <ChevronsLeft className="size-4" />
        </button>
        <button
          type="button"
          className={pageButton}
          aria-label="Previous page"
          disabled={page === 1}
          onClick={() => onChange({ page: page - 1 })}
        >
          <ChevronLeft className="size-4" />
        </button>
        {pages.map((n) => (
          <button
            type="button"
            key={n}
            aria-label={`Page ${n}`}
            aria-current={page === n ? 'page' : undefined}
            className={`${pageButton} aria-[current=page]:bg-cyan-700 aria-[current=page]:font-semibold aria-[current=page]:text-white`}
            onClick={() => {
              if (page !== n) onChange({ page: n })
            }}
          >
            {n}
          </button>
        ))}
        <button
          type="button"
          className={pageButton}
          aria-label="Next page"
          disabled={page === last}
          onClick={() => onChange({ page: page + 1 })}
        >
          <ChevronRight className="size-4" />
        </button>
        {last !== undefined && (
          <button
            type="button"
            className={pageButton}
            aria-label="Last page"
            disabled={page === last}
            onClick={() => onChange({ page: last })}
          >
            <ChevronsRight className="size-4" />
          </button>
        )}
      </div>
    </nav>
  )
}

type RequestOptions = { baseUrl: string; headers: Record<string, string> }

function WorkerDetails({
  id,
  request,
}: {
  id: string
  request: RequestOptions
}) {
  const [worker, setWorker] = useState<Record<string, unknown> | null>()
  useEffect(() => {
    const controller = new AbortController()
    const timeout = setTimeout(() => controller.abort(), 15000)
    let active = true
    async function load() {
      try {
        const { data } = await getWorkerV1AgentWorkersWorkerIdGet({
          ...request,
          path: { worker_id: id },
          signal: controller.signal,
        })
        if (active)
          setWorker(
            data &&
              typeof data === 'object' &&
              'worker_id' in data &&
              data.worker_id === id
              ? data
              : null,
          )
      } catch {
        if (active) setWorker(null)
      } finally {
        clearTimeout(timeout)
      }
    }
    void load()
    return () => {
      active = false
      clearTimeout(timeout)
      controller.abort()
    }
  }, [id, request])
  return (
    <div className="mt-4 border-t border-gray-200 pt-4 dark:border-gray-700">
      <h3 className="mb-3 flex items-center gap-2 text-sm font-semibold">
        <Server className="size-4" />
        Worker
      </h3>
      <dl className="space-y-2">
        <Fact label="Worker ID" value={id} />
        <Fact label="Registered name" value={worker?.name} />
        <Fact
          label="Runtime"
          value={worker?.worker_runtime_label ?? worker?.worker_runtime}
        />
        {typeof worker?.last_seen === 'string' && (
          <Fact label="Last seen" value={dateLabel(worker.last_seen)} />
        )}
      </dl>
      {!worker && (
        <p className="mt-2">
          {worker === null ? 'Worker details unavailable.' : 'Loading worker…'}
        </p>
      )}
    </div>
  )
}

function Fact({ label, value }: { label: string; value: unknown }) {
  if (typeof value !== 'string' || !value.trim()) return null
  return (
    <div className="grid grid-cols-[7rem_minmax(0,1fr)] gap-2">
      <dt className="text-gray-500 dark:text-gray-400">{label}</dt>
      <dd className="break-words">{value}</dd>
    </div>
  )
}

export function AgentDetails({
  task,
  request,
}: {
  task: Task
  request: RequestOptions
}) {
  return (
    <aside className="min-w-0 rounded-lg border border-gray-200 p-4 text-xs leading-5 text-gray-800 dark:border-gray-700 dark:text-gray-200">
      <h3 className="mb-3 flex items-center gap-2 text-sm font-semibold">
        <Bot className="size-4" />
        Agent execution
      </h3>
      <dl className="space-y-2">
        <Fact label="Agent type" value={task.agent_type} />
        <Fact label="Target agent" value={task.target_agent_name} />
        <Fact label="Requested model" value={task.modelRequested} />
        <Fact label="Model used" value={task.modelUsed} />
        <Fact label="Session ID" value={task.session_id} />
        <Fact
          label="Started"
          value={task.started_at && dateLabel(task.started_at)}
        />
        <Fact
          label="Completed"
          value={task.completed_at && dateLabel(task.completed_at)}
        />
      </dl>
      {task.worker_id ? (
        <WorkerDetails
          key={task.worker_id}
          id={task.worker_id}
          request={request}
        />
      ) : (
        <p className="mt-3 text-gray-500 dark:text-gray-400">
          No worker recorded.
        </p>
      )}
    </aside>
  )
}
