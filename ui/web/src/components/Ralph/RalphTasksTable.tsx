'use client'

import { useEffect, useRef, useState } from 'react'
import { TaskPager } from '@/app/(dashboard)/dashboard/tasks/TaskGrid'
import {
  initialQuery,
  type TaskQuery,
} from '@/app/(dashboard)/dashboard/tasks/taskPage'
import { RalphRefreshIcon } from '../ui/RalphIcons'
import { RalphTasksTableHeader } from './RalphTasksTableHeader'
import { RalphTasksTableRow } from './RalphTasksTableRow'
import {
  pageWindow,
  sortRows,
  toRows,
  type RalphTask,
  type Sort,
} from './ralphTasksTableModel'

// Sortable, paged task list that mirrors the dashboard TaskGrid layout.
export function RalphTasksTable({
  tasks,
  onRefresh,
}: {
  tasks: RalphTask[]
  onRefresh: () => void
}) {
  const [sort, setSort] = useState<Sort>()
  const [query, setQuery] = useState<TaskQuery>({ ...initialQuery })
  const scroller = useRef<HTMLDivElement>(null)
  const { page, visible } = pageWindow(sortRows(toRows(tasks), sort), query)

  useEffect(() => {
    if (scroller.current) scroller.current.scrollTop = 0
  }, [page, sort])

  if (tasks.length === 0) return null

  // Same contract as the tasks page: a change starts again from the first page
  // unless the change itself names a page.
  function changeQuery(change: Partial<TaskQuery>) {
    setQuery((current) => ({ ...current, page: 1, ...change }))
  }

  return (
    <div className="overflow-hidden rounded-lg bg-white shadow-sm dark:bg-gray-800 dark:ring-1 dark:ring-white/10">
      <div className="flex items-center justify-between border-b border-gray-200 p-4 dark:border-gray-700">
        <h2 className="text-sm font-semibold text-gray-950 dark:text-white">
          Ralph Tasks
        </h2>
        <button
          type="button"
          aria-label="Refresh tasks"
          title="Refresh tasks"
          onClick={onRefresh}
          className="inline-flex size-8 items-center justify-center rounded-md text-gray-600 hover:bg-gray-100 focus-visible:outline-cyan-600 dark:text-gray-300 dark:hover:bg-gray-700"
        >
          <RalphRefreshIcon className="h-4 w-4" />
        </button>
      </div>
      <div
        ref={scroller}
        className="relative max-h-[max(24rem,65dvh)] scroll-pt-12 overflow-auto lg:max-h-[max(23rem,calc(100dvh-21rem))]"
      >
        <table
          aria-label="Ralph tasks"
          className="block w-full text-left text-sm text-gray-700 dark:text-gray-200"
        >
          <RalphTasksTableHeader sort={sort} onSort={setSort} />
          <tbody className="block">
            {visible.map((task) => (
              <RalphTasksTableRow key={task.id} task={task} />
            ))}
          </tbody>
        </table>
      </div>
      <TaskPager
        query={{ ...query, page }}
        count={visible.length}
        total={tasks.length}
        onChange={changeQuery}
      />
    </div>
  )
}
