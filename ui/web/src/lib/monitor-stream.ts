import { readEvents } from './task-output-stream'

export async function watchMonitor(options: {
  apiUrl: string
  signal: AbortSignal
  getHeaders: () => Record<string, string>
  onMessage: (message: Record<string, unknown>) => void
  onConnection: (connected: boolean) => void
  onError: (message: string | null) => void
  retryMs?: number
}): Promise<void> {
  let cursor = ''
  const { signal } = options
  while (!signal.aborted) {
    try {
      const headers = { ...options.getHeaders(), Accept: 'text/event-stream' }
      if (cursor) Object.assign(headers, { 'Last-Event-ID': cursor })
      const response = await fetch(`${options.apiUrl.replace(/\/$/, '')}/v1/monitor/stream`, {
        headers, signal, cache: 'no-store',
      })
      if (!response.ok) {
        options.onError(`Activity stream unavailable (HTTP ${response.status}).`)
        if ([401, 403, 404, 422].includes(response.status)) return
        throw new Error('Stream unavailable')
      }
      if (!response.body || !response.headers.get('content-type')?.startsWith('text/event-stream')) {
        options.onError('Activity stream returned an invalid response.')
        return
      }
      await readEvents(response.body, signal, (event, data, id) => {
        if (!/^\d+$/.test(id)) throw new Error('Invalid activity cursor')
        const value = JSON.parse(data)
        if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('Invalid activity')
        if (value.type === 'connected') {
          cursor = id
          options.onConnection(true)
          options.onError(null)
        } else if (!cursor || BigInt(id) > BigInt(cursor)) {
          if (event === 'message') options.onMessage(value)
          cursor = id
        }
        return false
      })
    } catch {
      if (!signal.aborted) options.onError('Activity stream interrupted. Reconnecting…')
    } finally {
      options.onConnection(false)
    }
    if (!signal.aborted) await new Promise<void>((resolve) => {
      const finish = () => { clearTimeout(timer); signal.removeEventListener('abort', finish); resolve() }
      const timer = setTimeout(finish, options.retryMs ?? 2000)
      signal.addEventListener('abort', finish, { once: true })
      if (signal.aborted) finish()
    })
  }
}
