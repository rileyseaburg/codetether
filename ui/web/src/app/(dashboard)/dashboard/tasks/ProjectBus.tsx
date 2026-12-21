import { useEffect, useState } from 'react'
import { watchWorkspaceEvents } from '@/lib/workspace-stream'

type Props = {
  apiUrl: string
  token: string
  tenantId?: string
  taskId: string
  workspaceId: string
  workspaceName?: string
}

// Workspace frames can replay and include unrelated tasks and session-only events.
export function milestone(
  event: string,
  data: string,
  taskId: string,
  workspace: string,
) {
  let frame
  try {
    frame = JSON.parse(data)
  } catch {
    return
  }
  if (
    frame?.task_id !== taskId ||
    ('workspace_id' in frame && frame.workspace_id !== workspace)
  )
    return
  const text = (value: unknown) =>
    typeof value === 'string' ? value.trim() : ''
  if (event === 'tool' || event === 'part.tool') {
    const name = text(event === 'tool' ? frame.tool : frame.tool_name)
    if (!name) return
    const failed = ['error', 'failed'].includes(
      frame.status ?? frame.state?.status,
    )
    return (failed ? 'Tool failed · ' : 'Tool · ') + name.slice(0, 64)
  }
  if (event === 'part.step-start') return 'Step started'
  if (event === 'part.step-finish') return 'Step finished'
  if (event === 'part.text' && (text(frame.text) || text(frame.delta)))
    return 'Output received'
  if (event === 'message' && frame.type === 'error') return 'Error reported'
  if ((event === 'message' || event === 'text') && text(frame.content))
    return 'Output received'
  if (event === 'status' && frame.type === 'step_start') return 'Step started'
  if (event === 'status' && frame.type === 'step_finish') return 'Step finished'
  if (event === 'status' && text(frame.status)) return 'Status changed'
}

export function ProjectBus({
  apiUrl,
  token,
  tenantId,
  taskId,
  workspaceId,
  workspaceName,
}: Props) {
  const [state, setState] = useState('Connecting…')
  const [items, setItems] = useState<string[]>([])
  useEffect(() => {
    const controller = new AbortController()
    const { signal } = controller
    void watchWorkspaceEvents({
      apiUrl,
      accessToken: token,
      tenantId,
      workspaceId,
      signal,
      onConnection: (live) => {
        if (!signal.aborted) setState(live ? 'Connected' : 'Offline')
      },
      onEvent: (event, data) => {
        if (signal.aborted) return
        const label = milestone(event, data, taskId, workspaceId)
        if (label)
          setItems((prev) =>
            prev[0] === label
              ? prev
              : [label, ...prev.filter((item) => item !== label)].slice(0, 3),
          )
      },
    })
    return () => controller.abort()
  }, [apiUrl, token, tenantId, taskId, workspaceId])

  return (
    <section
      aria-label="Project Bus"
      className="mb-4 rounded-lg border border-cyan-700/20 bg-cyan-50/60 p-3 text-sm dark:bg-cyan-950/30"
    >
      <div className="flex items-center gap-2">
        <h3 className="shrink-0 font-semibold">Project Bus</h3>
        <span className="truncate text-gray-600 dark:text-gray-400">
          {workspaceName || workspaceId}
        </span>
        <span className="ml-auto text-xs" role="status">
          {state}
        </span>
      </div>
      {items.length ? (
        <ol
          aria-label="Recent task activity, newest first"
          className="mt-2 flex flex-wrap gap-2"
        >
          {items.map((item) => (
            <li
              key={item}
              className="rounded bg-white px-2 py-1 text-xs first:font-semibold dark:bg-gray-800"
            >
              {item}
            </li>
          ))}
        </ol>
      ) : (
        <p className="mt-1 text-xs">
          {state === 'Offline'
            ? 'Activity unavailable. Refresh the task for its status.'
            : 'No activity received for this task yet.'}
        </p>
      )}
    </section>
  )
}
