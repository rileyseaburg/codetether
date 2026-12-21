'use client'

import { useCallback, useEffect, useState } from 'react'
import type { FormEvent } from 'react'
import Link from 'next/link'
import { useTenantApi } from '@/hooks/useTenantApi'
import { createBoard, listBoards } from '@/lib/boards/client'
import type { TenantFetcher } from '@/lib/boards/client'
import { useBoardRuntime } from '@/lib/boards/runtime'
import { CopyableError } from './CopyableError'
import type { Board } from '@/lib/boards/types'

/** Browse and create tenant boards. @example <BoardsPage /> */
export default function BoardsPage() {
  const { tenantFetch: fetchTenant, isLoading } = useTenantApi()
  const [boards, setBoards] = useState<Board[]>([])
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  // Adapt the hook's parsed result to the board client's Response contract.
  const tenantFetch = useCallback<TenantFetcher>(async (path, init) => {
    const result = await fetchTenant<unknown>(path, init)
    if (result.error) throw new Error(result.error)
    if (result.data === undefined) throw new Error('The board API returned no data.')
    return new Response(JSON.stringify(result.data), {
      headers: { 'Content-Type': 'application/json' },
    })
  }, [fetchTenant])
  const { workspaces } = useBoardRuntime(tenantFetch, !isLoading)
  useEffect(() => {
    if (isLoading) return
    let active = true
    setLoading(true)
    setBoards([])
    setError(null)
    listBoards(tenantFetch).then((data) => {
      if (active) setBoards(data)
    }).catch((err: unknown) => {
      if (active) setError(err instanceof Error ? err.message : 'Unable to load boards.')
    }).finally(() => { if (active) setLoading(false) })
    return () => { active = false }
  }, [tenantFetch, isLoading])
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (saving || loading || isLoading) return
    const form = event.currentTarget
    const fields = new FormData(form)
    const rawKey = String(fields.get('key') ?? '').trim()
    const key = rawKey.replace(/[-_\s]+/g, '').toUpperCase()
    const name = String(fields.get('name') ?? '').trim()
    const repo = String(fields.get('default_forgejo_repo') ?? '').trim(), workspace_id = String(fields.get('workspace_id') ?? '').trim()
    if (!key || !name) { setError('Board key and name are required.'); return }
    if (!/^[A-Z][A-Z0-9]{1,15}$/.test(key)) {
      setError('Board key must be 2–16 letters or digits starting with a letter (e.g. ENG).')
      return
    }
    setSaving(true)
    setError(null)
    try {
      const board = await createBoard(tenantFetch, { key, name, ...(repo ? { default_forgejo_repo: repo } : {}), ...(workspace_id ? { workspace_id } : {}) })
      setBoards((current) => [...current.filter((item) => item.id !== board.id), board])
      form.reset()
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : 'Unable to create board.')
    } finally { setSaving(false) }
  }
  return <section className="space-y-6 text-gray-900 dark:text-gray-100">
    <h1 className="text-2xl font-semibold">Boards</h1>
    {error && <CopyableError message={error} />}
    <form onSubmit={submit} className="flex flex-wrap items-end gap-3">
      <label className="text-sm">Key<input name="key" required placeholder="ENG" title="2–16 letters or digits, starting with a letter (spaces/hyphens stripped automatically)" className="block rounded border p-2 dark:bg-gray-900" /><span className="mt-1 block text-xs text-gray-500 dark:text-gray-400">2–16 chars, auto-uppercased (spaces/hyphens removed)</span></label>
      <label className="text-sm">Name<input name="name" required className="block rounded border p-2 dark:bg-gray-900" /></label>
      <label className="text-sm">Forgejo repository (optional)<input name="default_forgejo_repo" placeholder="owner/repository" className="block rounded border p-2 dark:bg-gray-900" /></label>
      <label className="text-sm">Workspace<select name="workspace_id" defaultValue="" className="block rounded border p-2 dark:bg-gray-900"><option value="">None</option>{workspaces.map(w => <option key={w.id} value={w.id}>{w.name} ({w.path})</option>)}</select></label>
      <button type="submit" disabled={saving || loading || isLoading} className="rounded bg-cyan-700 px-4 py-2 text-white disabled:opacity-50">{saving ? 'Creating…' : 'Create Board'}</button>
    </form>
    {loading || isLoading ? <p role="status">Loading boards…</p> : boards.length === 0 && <p>No boards yet.</p>}
    <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">{boards.map((b) => <Link key={b.id} href={`/dashboard/boards/${encodeURIComponent(b.key)}`} className="rounded-lg border p-4 hover:border-cyan-500">
      <span className="text-xs font-mono">{b.key}</span><h2 className="font-semibold">{b.name}</h2>
      <p className="break-words text-sm">{b.default_forgejo_repo || 'No default repository'}</p><p className="text-xs">Workspace: {workspaces.find(w => w.id === b.workspace_id)?.name || b.workspace_id || 'None'}</p>
      <p className="text-xs">Issue sync: {b.forgejo_issue_sync_mode}</p>
    </Link>)}</div>
  </section>
}