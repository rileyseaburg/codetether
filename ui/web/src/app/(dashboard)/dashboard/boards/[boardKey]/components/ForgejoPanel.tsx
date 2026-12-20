'use client'

import type { TicketForgejoLink } from '@/lib/boards/types'

/** Show repository state. @example <ForgejoPanel links={ticket.forgejo_links ?? []} /> */
export function ForgejoPanel({ links }: { links: TicketForgejoLink[] }) {
  return <section aria-label="Forgejo links" className="space-y-3">
    <h3 className="font-semibold">Forgejo PRs &amp; CI</h3>
    {!links.length && <p className="text-sm text-gray-500">No linked repository resources.</p>}
    <ul className="space-y-2">{links.map(link => <li key={link.id} className="rounded border p-3 text-sm">
      <p className="font-medium">{link.link_type} · {link.repository} {link.external_number !== null ? `#${link.external_number}` : link.branch_name ?? link.head_sha}</p>
      {link.branch_name && <p className="break-all">Branch: {link.branch_name}</p>}
      <dl className="grid grid-cols-2 gap-1">
        <dt>Remote state</dt><dd>{link.remote_state}</dd>
        <dt>CI</dt><dd>{link.ci_state}</dd>
        <dt>Review</dt><dd>{link.review_verdict}</dd>
        <dt>Merge commit</dt><dd className="break-all">{link.merge_commit_sha ?? '—'}</dd>
      </dl>
      {link.external_url && /^https?:\/\//i.test(link.external_url) && <a className="text-blue-600 underline" href={link.external_url} target="_blank" rel="noopener noreferrer">Open in Forgejo ↗</a>}
    </li>)}</ul>
  </section>
}