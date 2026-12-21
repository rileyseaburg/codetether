'use client'

import { useCallback, useEffect, useRef, useState } from 'react'
import { OctagonPause, Play } from 'lucide-react'

type SwitchState = {
  tenant_id: string
  enabled: boolean
  active_sessions?: number
  pending_cancellations: number
  sessions_changed?: number
}

export function TenantSessionControl({
  apiBase,
  token,
}: {
  apiBase: string
  token: string
}) {
  const [state, setState] = useState<SwitchState | null>(null)
  const [busy, setBusy] = useState(true)
  const [error, setError] = useState('')
  const request = useCallback(
    async (signal: AbortSignal, enabled?: boolean) => {
      setBusy(true)
      setError('')
      try {
        const response = await fetch(`${apiBase}/v1/tenants/me/kill-switch`, {
          method: enabled === undefined ? 'GET' : 'POST',
          headers: {
            Authorization: `Bearer ${token}`,
            'Content-Type': 'application/json',
          },
          body: enabled === undefined ? undefined : JSON.stringify({ enabled }),
          credentials: 'omit',
          cache: 'no-store',
          signal,
        })
        if (!response.ok) {
          if (signal.aborted) return
          setState(null)
          const reason =
            response.status === 404
              ? 'The API is missing the session control endpoint.'
              : response.status === 403
                ? 'Tenant administrator permission is required.'
                : response.status === 401
                  ? 'Sign in again to manage sessions.'
                  : enabled === undefined
                    ? 'Session controls are unavailable.'
                    : 'Change unconfirmed. Check status before trying again.'
          setError(`${reason} (HTTP ${response.status})`)
          return
        }
        const data = await response.json()
        if (
          typeof data?.tenant_id !== 'string' ||
          !data.tenant_id.trim() ||
          typeof data.enabled !== 'boolean' ||
          !Number.isSafeInteger(data.pending_cancellations) ||
          data.pending_cancellations < 0
        )
          throw new Error('Invalid switch state')
        if (!signal.aborted) setState(data)
      } catch {
        if (signal.aborted) return
        setState(null)
        setError(
          enabled === undefined
            ? 'Could not load session controls.'
            : 'Change unconfirmed. Check status before trying again.',
        )
      } finally {
        if (!signal.aborted) setBusy(false)
      }
    },
    [apiBase, token],
  )
  const controller = useRef<AbortController | null>(null)
  useEffect(() => {
    const current = new AbortController()
    controller.current = current
    setState(null)
    void request(current.signal)
    return () => current.abort()
  }, [request])
  function toggle() {
    if (!state || !controller.current || busy) return
    const message = state.enabled
      ? `Allow new sessions for tenant ${state.tenant_id}? Queued work may start. Stopped sessions will stay stopped.`
      : `Stop all sessions for tenant ${state.tenant_id} across every workspace? Workers running matching sessions will exit. New sessions will be blocked.`
    if (window.confirm(message))
      void request(controller.current.signal, !state.enabled)
  }
  const panel = state?.enabled
    ? 'border-red-300 bg-red-50 dark:border-red-800 dark:bg-red-950/40'
    : error
      ? 'border-red-300 bg-white dark:border-red-800 dark:bg-gray-800'
      : 'border-gray-200 bg-white dark:border-gray-700 dark:bg-gray-800'
  const action = state?.enabled
    ? 'bg-green-700 hover:bg-green-800'
    : 'bg-red-700 ring-2 ring-red-700/30 ring-offset-2 ring-offset-white hover:bg-red-800 dark:ring-offset-gray-800'
  const active = state?.active_sessions
  const detail = state
    ? [
        state.tenant_id,
        state.enabled ? 'New sessions blocked' : 'New sessions allowed',
        active !== undefined && Number.isSafeInteger(active) && active >= 0
          ? `${active} active session${active === 1 ? '' : 's'}`
          : 'Active session count unavailable',
        state.enabled &&
          Number.isSafeInteger(state.sessions_changed) &&
          `${state.sessions_changed} marked stopped`,
        `${state.pending_cancellations} pending cancellation${state.pending_cancellations === 1 ? '' : 's'}`,
      ]
        .filter(Boolean)
        .join(' · ')
    : 'Checking status…'
  return (
    <section
      aria-label="Tenant session controls"
      aria-busy={busy}
      className={`mb-6 flex shrink-0 flex-wrap items-center justify-between gap-3 rounded-xl border p-4 ${panel}`}
    >
      <div className="min-w-0">
        <div className="flex items-center gap-2">
          <h2 className="font-semibold text-gray-900 dark:text-white">
            Tenant sessions
          </h2>
          {state?.enabled && (
            <span
              role="status"
              className="rounded-full bg-red-700 px-2.5 py-0.5 text-xs font-semibold tracking-wide text-white uppercase"
            >
              Blocked
            </span>
          )}
        </div>
        {error ? (
          <p
            role="alert"
            className="mt-1 text-sm font-medium text-red-700 dark:text-red-300"
          >
            {error}
          </p>
        ) : (
          <p
            aria-live="polite"
            className="mt-1 text-sm break-words text-gray-600 dark:text-gray-300"
          >
            {detail}
          </p>
        )}
      </div>
      <div className="flex flex-wrap items-center gap-3">
        <button
          type="button"
          disabled={busy}
          onClick={() =>
            controller.current && request(controller.current.signal)
          }
          className="text-sm font-medium text-cyan-700 hover:underline disabled:opacity-50 dark:text-cyan-300"
        >
          Check status
        </button>
        <button
          type="button"
          disabled={busy || !state}
          onClick={toggle}
          className={`flex items-center gap-2 rounded-lg px-4 py-2 text-sm font-semibold text-white disabled:cursor-not-allowed disabled:opacity-60 ${action}`}
        >
          {state?.enabled ? (
            <Play aria-hidden size={16} />
          ) : (
            <OctagonPause aria-hidden size={16} />
          )}
          {state?.enabled ? 'Allow new sessions' : 'Stop all sessions'}
        </button>
      </div>
    </section>
  )
}
