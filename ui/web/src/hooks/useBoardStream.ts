'use client'

import { useEffect, useRef, useState } from 'react'
import { watchBoardEvents } from '@/lib/boards/stream'
import type { BoardEvent } from '@/lib/boards/types'

/** Subscribe to one board without reconnecting when callbacks change.
 * @example const { connected, error } = useBoardStream({ apiUrl, boardId, getHeaders, onEvent })
 */
export function useBoardStream(options: {
  apiUrl: string; boardId: string | null
  getHeaders: () => Record<string, string>; onEvent: (ev: BoardEvent) => void
}): { connected: boolean; error: string | null } {
  const { apiUrl, boardId, getHeaders, onEvent } = options
  const headersRef = useRef(getHeaders)
  const eventRef = useRef(onEvent)
  const [connected, setConnected] = useState(false)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    headersRef.current = getHeaders
    eventRef.current = onEvent
  }, [getHeaders, onEvent])

  useEffect(() => {
    const controller = new AbortController()
    const { signal } = controller
    setConnected(false)
    setError(null)
    if (boardId !== null) {
      void watchBoardEvents({
        apiUrl, boardId, signal,
        getHeaders: () => headersRef.current(),
        onEvent: (event) => { if (!signal.aborted) eventRef.current(event) },
        onConnection: (value) => { if (!signal.aborted) setConnected(value) },
        onError: (value) => { if (!signal.aborted) setError(value) },
      }).catch((cause: unknown) => {
        if (!signal.aborted) {
          setConnected(false)
          setError(cause instanceof Error ? cause.message : 'Board stream unavailable.')
        }
      })
    }
    return () => controller.abort()
  }, [apiUrl, boardId])

  return { connected, error }
}