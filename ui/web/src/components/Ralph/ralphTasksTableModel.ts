import type { TaskQuery } from '@/app/(dashboard)/dashboard/tasks/taskPage'

export type RalphTask = {
  id: string
  title?: string
  status: string
  created_at: string
}

export type Row = {
  id: string
  story: string
  status: string
  created_at: string
}

export const columns = [
  { label: 'Task', key: 'id', style: '' },
  { label: 'Story', key: 'story', style: '' },
  { label: 'Status', key: 'status', style: '' },
  { label: 'Created', key: 'created_at', style: 'hidden sm:block' },
] as const

export type Sort = {
  key: (typeof columns)[number]['key']
  direction: 'ascending' | 'descending'
}

// Created is hidden below sm, so it only gets a track from sm up.
export const rowLayout =
  'grid items-center grid-cols-[7rem_1fr_7.75rem] sm:grid-cols-[7rem_1fr_8rem_9rem] [&>*]:min-w-0'

export function toRows(tasks: RalphTask[]): Row[] {
  return tasks.map((task) => ({
    id: task.id,
    story: task.title?.replace('Ralph: ', '') || 'Unknown',
    status: task.status,
    created_at: task.created_at,
  }))
}

export function sortRows(rows: Row[], sort: Sort | undefined) {
  if (!sort) return rows
  const { key, direction } = sort
  return rows.sort((a, b) => {
    const diff =
      key === 'created_at'
        ? Date.parse(a.created_at) - Date.parse(b.created_at)
        : a[key].localeCompare(b[key], undefined, { numeric: true })
    return direction === 'ascending' ? diff : -diff
  })
}

// Every task is already loaded, so pages are sliced from the full sorted list.
export function pageWindow(rows: Row[], query: TaskQuery) {
  const last = Math.max(1, Math.ceil(rows.length / query.size))
  const page = Math.min(query.page, last)
  const offset = (page - 1) * query.size
  return { page, visible: rows.slice(offset, offset + query.size) }
}
