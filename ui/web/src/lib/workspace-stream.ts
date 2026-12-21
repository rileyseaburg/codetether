import { readEvents } from './task-output-stream'

/** Workspace streams replay on reconnect and reject query parameters and cursors. */
export async function watchWorkspaceEvents(options: {
  apiUrl: string
  workspaceId: string
  accessToken?: string
  tenantId?: string
  signal: AbortSignal
  onConnection: (connected: boolean) => void
  onEvent: (event: string, data: string) => void
  onRetriesExhausted?: () => void
}) {
  const { apiUrl, workspaceId, signal, tenantId, onConnection, onEvent } = options
  const url = `${apiUrl.replace(/\/+$/, '')}/v1/agent/workspaces/${encodeURIComponent(workspaceId)}/events`
  let failures = 0
  while (!signal.aborted) {
    try {
      const token = options.accessToken || localStorage.getItem('a2a_token') || localStorage.getItem('access_token')
      if (!token) return
      const response = await fetch(url, {
        signal, credentials: 'omit', cache: 'no-store',
        headers: {
          Accept: 'text/event-stream',
          Authorization: `Bearer ${token}`,
          ...(tenantId ? { 'X-Tenant-ID': tenantId } : {}),
        },
      })
      if (signal.aborted) return
      if (response.ok && response.body && response.headers.get('content-type')?.startsWith('text/event-stream')) {
        failures = 0
        onConnection(true)
        await readEvents(response.body, signal, (event, data) => {
          if (!signal.aborted) onEvent(event, data)
          return signal.aborted
        })
      } else {
        await response.body?.cancel()
        if (response.status < 500 && response.status !== 429) return
      }
    } catch {
      // Reconnect after transport failures, unless the workspace changed.
    } finally {
      if (!signal.aborted) onConnection(false)
    }
    if (signal.aborted) return
    if (options.onRetriesExhausted && failures >= 10) {
      options.onRetriesExhausted()
      return
    }
    const delay = options.onRetriesExhausted ? Math.min(1000 * 2 ** failures++, 30000) : 3000
    await new Promise<void>((resolve) => {
      const finish = () => {
        clearTimeout(timer)
        signal.removeEventListener('abort', finish)
        resolve()
      }
      const timer = setTimeout(finish, delay)
      signal.addEventListener('abort', finish, { once: true })
    })
  }
}
