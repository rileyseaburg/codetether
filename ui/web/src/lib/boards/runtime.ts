'use client'

import { useEffect, useState } from 'react'
import type { TenantFetcher } from './client'
import type { AssignableAgent, AssignableWorker, AssignableWorkspace } from './types'

/** Live tenant routing data. @example const data = await fetchBoardRuntime(fetcher) */
export async function fetchBoardRuntime(fetcher: TenantFetcher) {
  const paths = ['/v1/agent/agents', '/v1/agent/workers', '/v1/agent/workspaces/list']
  const values = await Promise.all(paths.map(async path => {
    const response = await fetcher(path)
    if (!response.ok) throw new Error(`Runtime request failed (${response.status}).`)
    return response.json() as Promise<unknown>
  }))
  const array = <T,>(value: unknown, path: string, key?: string): T[] => {
    const result = Array.isArray(value) ? value : key && value && typeof value === 'object' ? (value as Record<string, unknown>)[key] : null
    if (!Array.isArray(result)) throw new Error(`Unexpected response from ${path}.`)
    return result as T[]
  }
  return { agents: array<AssignableAgent>(values[0], paths[0]).filter(agent => !agent.hidden), workers: array<AssignableWorker>(values[1], paths[1], 'workers'), workspaces: array<AssignableWorkspace>(values[2], paths[2], 'workspaces') }
}

/** Load live routing data when enabled. @example const { agents } = useBoardRuntime(fetcher) */
export function useBoardRuntime(fetcher: TenantFetcher, enabled = true) {
  const [data, setData] = useState<{ agents: AssignableAgent[]; workers: AssignableWorker[]; workspaces: AssignableWorkspace[] }>({ agents: [], workers: [], workspaces: [] })
  const [loading, setLoading] = useState(enabled), [error, setError] = useState<string | null>(null)
  useEffect(() => {
    let active = true
    if (!enabled) { setLoading(false); return () => { active = false } }
    setLoading(true); setError(null)
    void fetchBoardRuntime(fetcher).then(value => { if (active) setData(value) }).catch((cause: unknown) => { if (active) setError(cause instanceof Error ? cause.message : 'Unable to load runtime data.') }).finally(() => { if (active) setLoading(false) })
    return () => { active = false }
  }, [fetcher, enabled])
  return { ...data, loading, error }
}