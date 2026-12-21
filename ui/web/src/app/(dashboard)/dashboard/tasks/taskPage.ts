import { readTaskQueue } from '@/lib/task-queue-response'

export interface Task {
  id: string
  title?: string
  prompt?: string
  agent_type: string
  status: string
  created_at: string
  result?: string
  workspace_id?: string
  priority?: number
  started_at?: string
  completed_at?: string
  error?: string
  worker_id?: string
  target_agent_name?: string
  modelRequested?: string
  modelUsed?: string
  session_id?: string
  viaKnative: boolean
}

export const initialQuery = {
  page: 1,
  size: 10,
  status: 'all',
  workspace: 'all',
}
export type TaskQuery = typeof initialQuery

export function taskParams({ page, size, status, workspace }: TaskQuery) {
  // Native task lists have no total. One extra row proves the next page exists.
  return {
    offset: (page - 1) * size,
    limit: size + 1,
    ...(status !== 'all' && { status }),
    ...(workspace !== 'all' && { workspace_id: workspace }),
  }
}

function text(value: unknown) {
  return typeof value === 'string' && value.trim() ? value : undefined
}

function readTask(row: Record<string, unknown>): Task {
  const metadata =
    row.metadata && typeof row.metadata === 'object'
      ? (row.metadata as Record<string, unknown>)
      : {}
  const field = (key: string) => text(row[key]) ?? text(metadata[key])
  return {
    id: String(row.id),
    title: text(row.title),
    prompt: text(row.prompt) ?? text(row.description),
    agent_type: text(row.agent_type) ?? 'Unknown',
    status: String(row.status),
    created_at: String(row.created_at),
    result: text(row.result),
    workspace_id: text(row.workspace_id) ?? text(row.codebase_id),
    priority: typeof row.priority === 'number' ? row.priority : undefined,
    started_at: text(row.started_at),
    completed_at: text(row.completed_at),
    error: text(row.error),
    worker_id: text(row.worker_id),
    target_agent_name: field('target_agent_name'),
    modelRequested: field('model_ref') ?? field('model'),
    modelUsed: field('model_used'),
    session_id: field('session_id'),
    viaKnative: metadata.dispatched_via_knative === true,
  }
}

export function readPage(data: unknown, query: TaskQuery, firstId?: string) {
  const { offset, limit } = taskParams(query)
  const rows = readTaskQueue(data)
  const suppliedTotal =
    data && typeof data === 'object' && 'total' in data ? data.total : undefined
  // Older servers can ignore offset/limit and return the whole queue.
  const unpaged =
    rows.length > limit ||
    (offset > 0 && firstId !== undefined && rows[0]?.id === firstId)
  const matching = rows
    .map(readTask)
    .filter(
      (task) =>
        (query.status === 'all' || query.status === task.status) &&
        (query.workspace === 'all' || query.workspace === task.workspace_id),
    )
  const start = unpaged ? offset : 0
  const tasks = matching.slice(start, start + query.size)
  let total: number | undefined
  if (unpaged) total = matching.length
  else if (
    typeof suppliedTotal === 'number' &&
    Number.isSafeInteger(suppliedTotal) &&
    suppliedTotal >= offset + matching.length
  )
    total = suppliedTotal
  else if (matching.length < limit) total = offset + matching.length
  return { tasks, total }
}
