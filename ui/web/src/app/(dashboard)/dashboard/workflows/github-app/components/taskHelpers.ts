import { formatDate } from '../utils'
import type { WorkflowRun, WorkflowTask } from '../types'

export function runnerLabel(task: WorkflowTask): string {
  return (
    task.worker_name ||
    task.target_agent_name ||
    task.target_worker_id ||
    task.worker_id ||
    '-'
  )
}

export function runnerDetail(task: WorkflowTask): string {
  const details = []
  if (task.worker_status) details.push(task.worker_status)
  if (task.worker_last_seen)
    details.push(`seen ${formatDate(task.worker_last_seen)}`)
  if (!task.worker_name && task.target_agent_name) details.push('target agent')
  if (task.target_worker_id && task.target_worker_id !== task.worker_id)
    details.push(task.target_worker_id)
  return details.length ? details.join(' · ') : '-'
}

export function statusCopy(status: string) {
  if (status === 'running') return 'Agent is actively working'
  if (status === 'pending' || status === 'queued') return 'Waiting for a worker'
  if (status === 'failed') return 'Needs retry or triage'
  if (status === 'completed') return 'Finished'
  return status || 'Unknown state'
}

export function activeRows(rows: WorkflowTask[]) {
  return rows.filter((task) =>
    ['running', 'pending', 'queued'].includes(task.status),
  )
}

// Same date helper as dashboard/tasks/TaskGrid.tsx: compact in columns, full on hover.
export function dateLabel(value?: string, compact = false) {
  if (!value) return '—'
  const date = new Date(value)
  if (Number.isNaN(date.getTime())) return '—'
  return date.toLocaleString(
    undefined,
    compact
      ? { month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit' }
      : undefined,
  )
}

export type TaskSortKey =
  | 'title'
  | 'status'
  | 'route_state'
  | 'runner'
  | 'updated_at'
  | 'error_class'

export type TaskSort = {
  key: TaskSortKey
  direction: 'ascending' | 'descending'
}

const sortValues: Record<TaskSortKey, (task: WorkflowTask) => number | string> =
  {
    title: (task) => task.title || 'Untitled task',
    status: (task) => task.status,
    route_state: (task) => task.route_state,
    runner: runnerLabel,
    updated_at: (task) => {
      const time = Date.parse(task.updated_at ?? '')
      return Number.isNaN(time) ? 0 : time
    },
    error_class: (task) => task.error_class,
  }

// Sorts every loaded row before paging; ties keep the server order (stable sort).
export function sortTasks(
  rows: WorkflowTask[],
  sort?: TaskSort,
): WorkflowTask[] {
  if (!sort) return rows
  const value = sortValues[sort.key]
  return [...rows].sort((a, b) => {
    const left = value(a)
    const right = value(b)
    const diff =
      typeof left === 'number' && typeof right === 'number'
        ? left - right
        : String(left).localeCompare(String(right), undefined, {
            numeric: true,
          })
    return sort.direction === 'ascending' ? diff : -diff
  })
}

export function runsForTask(
  runs: WorkflowRun[],
  taskId: string,
): WorkflowRun[] {
  return runs.filter((run) => run.task_id === taskId)
}

// Header and body rows share this template so every breakpoint lines up, as in TaskGrid.
// Columns hidden at a breakpoint leave the grid: Route ≥sm, Runner ≥md, Error ≥lg, Updated ≥xl.
export const taskRowLayout =
  'grid items-center grid-cols-[1fr_7.5rem] sm:grid-cols-[1fr_7.5rem_7rem] md:grid-cols-[1fr_7.5rem_7rem_30%] lg:grid-cols-[1fr_7.5rem_7rem_22%_24%] xl:grid-cols-[1fr_7.5rem_7rem_17%_8.5rem_22%] [&>*]:min-w-0'
