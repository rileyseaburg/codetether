import { readEvents } from '@/lib/task-output-stream'
import type { BoardEvent } from './types'

/** Watch authenticated board changes until aborted; retries retain the cursor.
 * @example await watchBoardEvents({ apiUrl, boardId, signal, getHeaders, onEvent, onConnection, onError })
 */
export async function watchBoardEvents(options: {
  apiUrl: string; boardId: string; signal: AbortSignal
  getHeaders: () => Record<string, string>; onEvent: (ev: BoardEvent) => void
  onConnection: (connected: boolean) => void; onError: (msg: string | null) => void
  retryMs?: number
}): Promise<void> {
  const { signal } = options
  const url = `${options.apiUrl.replace(/\/$/, '')}/v1/boards/${encodeURIComponent(options.boardId)}/events`
  let cursor = ''
  while (!signal.aborted) {
    try {
      const headers = { ...options.getHeaders(), Accept: 'text/event-stream' }
      if (cursor) Object.assign(headers, { 'Last-Event-ID': cursor })
      const response = await fetch(url, { headers, signal, cache: 'no-store', credentials: 'omit' })
      if (!response.ok) {
        options.onError(`Board stream unavailable (HTTP ${response.status}).`)
        if ([401, 403, 404, 422].includes(response.status)) return
        throw new Error(`Board stream unavailable (HTTP ${response.status}).`)
      }
      if (!response.body || !response.headers.get('content-type')?.startsWith('text/event-stream')) {
        options.onError('Board stream returned an invalid response.')
        return
      }
      if (signal.aborted) return
      options.onConnection(true)
      options.onError(null)
      await readEvents(response.body, signal, (_event, data, id) => {
        if (signal.aborted) return true
        const value: unknown = JSON.parse(data)
        if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error('Invalid board event')
        const fields = value as Record<string, unknown>
        if (fields.type === 'connected') return false
        if (!/^\d+$/.test(id) || typeof fields.seq !== 'number' || !Number.isSafeInteger(fields.seq) || fields.seq < 1 ||
            BigInt(id) !== BigInt(fields.seq) || typeof fields.board_id !== 'string' ||
            !['ticket_id', 'event_type', 'actor_type', 'actor_id', 'created_at'].every(key => typeof fields[key] === 'string') ||
            !fields.payload || typeof fields.payload !== 'object' || Array.isArray(fields.payload) ||
            (fields.claim_epoch != null && (typeof fields.claim_epoch !== 'number' || !Number.isSafeInteger(fields.claim_epoch)))) {
          throw new Error('Invalid board event or cursor')
        }
        if (!cursor || BigInt(id) > BigInt(cursor)) {
          options.onEvent(value as BoardEvent)
          cursor = id
        }
        return false
      })
      if (!signal.aborted) options.onError('Board stream disconnected. Reconnecting…')
    } catch (error) {
      if (!signal.aborted) options.onError(error instanceof Error ? error.message : 'Board stream interrupted. Reconnecting…')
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