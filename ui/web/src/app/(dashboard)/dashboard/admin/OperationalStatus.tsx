'use client'

import { useEffect, useState } from 'react'
import { Activity, Server } from 'lucide-react'

interface OperationalStatusProps {
  apiBase: string
  token: string
}

type Readiness = 'Checking…' | 'Ready' | 'Not ready' | 'Not ready (cutover incomplete)' | 'Unavailable'

export function OperationalStatus({ apiBase, token }: OperationalStatusProps) {
  const [workers, setWorkers] = useState<number | 'Checking…' | 'Unavailable'>(
    'Checking…',
  )
  const [readiness, setReadiness] = useState<Readiness>('Checking…')

  useEffect(() => {
    const controller = new AbortController()
    const options: RequestInit = {
      signal: controller.signal,
      credentials: 'omit',
      cache: 'no-store',
    }
    async function checkWorkers() {
      try {
        const response = await fetch(`${apiBase}/v1/worker/connected`, {
          ...options,
          headers: { Authorization: `Bearer ${token}` },
        })
        const data = response.ok ? await response.json() : null
        if (!controller.signal.aborted) {
          setWorkers(
            Array.isArray(data?.workers) ? data.workers.length : 'Unavailable',
          )
        }
      } catch {
        if (!controller.signal.aborted) setWorkers('Unavailable')
      }
    }

    async function checkReadiness() {
      try {
        if (apiBase === '/api/dev-backend') {
          const response = await fetch('/api/dev-readiness', options)
          const data = response.ok ? await response.json() : null
          if (controller.signal.aborted) return
          if (data?.status === 'ready') setReadiness('Ready')
          else if (data?.status === 'not_ready') {
            setReadiness(data.reason === 'application_cutover_incomplete'
              ? 'Not ready (cutover incomplete)' : 'Not ready')
          } else setReadiness('Unavailable')
          return
        }
        const response = await fetch(`${apiBase}/health/ready`, options)
        if (!controller.signal.aborted) {
          setReadiness(
            response.status === 200
              ? 'Ready'
              : response.status === 503
                ? 'Not ready'
                : 'Unavailable',
          )
        }
      } catch {
        if (!controller.signal.aborted) setReadiness('Unavailable')
      }
    }

    void checkWorkers()
    void checkReadiness()
    return () => controller.abort()
  }, [apiBase, token])

  return (
    <section aria-label="Operational status" className="mb-5 shrink-0">
      <dl
        aria-live="polite"
        className="flex flex-wrap items-center gap-x-6 gap-y-2 text-sm text-gray-600 dark:text-gray-300"
      >
        <div className="flex items-center gap-2">
          <dt className="flex items-center gap-2">
            <Server aria-hidden size={16} />
            Connected workers
          </dt>
          <dd className="font-semibold text-gray-900 tabular-nums dark:text-white">
            {workers}
          </dd>
        </div>
        <div className="flex items-center gap-2">
          <dt className="flex items-center gap-2">
            <Activity aria-hidden size={16} />
            API readiness
          </dt>
          <dd
            className={
              readiness === 'Ready'
                ? 'font-semibold text-green-700 dark:text-green-300'
                : 'font-semibold text-amber-800 dark:text-amber-300'
            }
          >
            {readiness}
          </dd>
        </div>
      </dl>
    </section>
  )
}
