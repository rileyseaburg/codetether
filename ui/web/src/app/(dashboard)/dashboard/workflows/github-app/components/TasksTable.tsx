import { useEffect, useRef, useState } from 'react'
import { ArrowDown, ArrowUp, ArrowUpDown } from 'lucide-react'
// TaskGrid.tsx is reused as-is; only its exported pager is needed here.
import { TaskPager } from '../../../tasks/TaskGrid'
import { useGithubAppWorkflows } from '../GithubAppWorkflowsContext'
import { ActiveTaskCards } from './ActiveTaskCards'
import { TaskRow } from './TaskRow'
import {
  activeRows,
  runsForTask,
  sortTasks,
  taskRowLayout,
  type TaskSort,
  type TaskSortKey,
} from './taskHelpers'

const columns: { label: string; key: TaskSortKey; style: string }[] = [
  { label: 'Task', key: 'title', style: '' },
  { label: 'Status', key: 'status', style: '' },
  { label: 'Route', key: 'route_state', style: 'hidden sm:block' },
  { label: 'Runner', key: 'runner', style: 'hidden md:block' },
  { label: 'Updated', key: 'updated_at', style: 'hidden xl:block' },
  { label: 'Error', key: 'error_class', style: 'hidden lg:block' },
]

export function TasksTable() {
  const { data } = useGithubAppWorkflows()
  const rows = data?.tasks || []
  const runs = data?.runs || []
  const active = activeRows(rows)
  const [sort, setSort] = useState<TaskSort>()
  const [page, setPage] = useState(1)
  const [size, setSize] = useState(10)
  const [expandedId, setExpandedId] = useState<string | null>(null)
  const scroller = useRef<HTMLDivElement>(null)
  const activeRow = useRef<HTMLTableRowElement>(null)
  // The endpoint returns every task, so sorting and paging happen in the browser.
  const sorted = sortTasks(rows, sort)
  const last = Math.max(1, Math.ceil(sorted.length / size))
  const current = Math.min(page, last)
  const pageRows = sorted.slice((current - 1) * size, current * size)

  // A refresh can shrink the queue past the page being viewed or drop the open
  // task. Adjusting state during render keeps both from going stale.
  if (page > last) setPage(last)
  if (expandedId && !rows.some((task) => task.id === expandedId)) {
    setExpandedId(null)
  }
  useEffect(() => {
    if (scroller.current) scroller.current.scrollTop = 0
  }, [current, sort])
  useEffect(() => {
    const row = activeRow.current
    const container = scroller.current
    if (row && container) {
      const header = container.querySelector('thead')
      container.scrollTop = row.offsetTop - (header?.offsetHeight ?? 0)
    }
  }, [expandedId])

  function toggleSort(key: TaskSortKey) {
    setSort((value) =>
      value?.key !== key
        ? { key, direction: 'ascending' }
        : value.direction === 'descending'
          ? undefined
          : { key, direction: 'descending' },
    )
    setPage(1)
    setExpandedId(null)
  }

  function changeQuery(change: { page?: number; size?: number }) {
    setExpandedId(null)
    if (change.size) {
      setSize(change.size)
      setPage(1)
    } else if (change.page) {
      setPage(change.page)
    }
  }

  return (
    <section className="overflow-hidden rounded-3xl border border-slate-200 bg-white shadow-sm">
      <div className="border-b border-slate-200 p-5">
        <div className="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
          <div>
            <h2 className="text-lg font-semibold text-slate-950">
              Agent activity
            </h2>
            <p className="mt-1 text-sm text-slate-500">
              Live GitHub App tasks. Running rows mean a worker has claimed the
              task and is doing work.
            </p>
          </div>
          <span className="rounded-full bg-sky-100 px-3 py-1 text-xs font-semibold text-sky-800">
            {active.length} active
          </span>
        </div>
      </div>
      <ActiveTaskCards rows={active} />
      <div
        ref={scroller}
        className="relative max-h-[max(24rem,65dvh)] scroll-pt-12 overflow-auto lg:max-h-[max(23rem,calc(100dvh-21rem))]"
      >
        <table
          aria-label="GitHub App agent tasks"
          className="block w-full text-left text-sm text-gray-700 dark:text-gray-200"
        >
          <thead className="sticky top-0 z-10 block bg-gray-50 dark:bg-gray-800">
            <tr className={taskRowLayout}>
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
                      title={`Sort tasks by ${label}`}
                      className="inline-flex items-center gap-1.5 py-1 text-xs font-semibold hover:text-cyan-700 dark:hover:text-cyan-300"
                      onClick={() => toggleSort(key)}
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
            {pageRows.map((task) => (
              <TaskRow
                key={task.id}
                task={task}
                runs={runsForTask(runs, task.id)}
                open={task.id === expandedId}
                onToggle={(selected) =>
                  setExpandedId((value) =>
                    value === selected.id ? null : selected.id,
                  )
                }
                activeRowRef={activeRow}
              />
            ))}
            {!rows.length ? (
              <tr className="block">
                <td
                  colSpan={columns.length}
                  className="block px-5 py-8 text-center text-gray-500 dark:text-gray-400"
                >
                  No recent GitHub App task rows found.
                </td>
              </tr>
            ) : null}
          </tbody>
        </table>
      </div>
      {/* TaskPager reads only page and size; the filter fields satisfy its TaskQuery type. */}
      {rows.length > 0 && (
        <TaskPager
          query={{ page: current, size, status: 'all', workspace: 'all' }}
          count={pageRows.length}
          total={sorted.length}
          onChange={changeQuery}
        />
      )}
    </section>
  )
}
