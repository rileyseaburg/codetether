'use client'

import type { TicketForgejoLink } from '@/lib/boards/types'

/** Show linked PR checks and reviews. @example <ForgejoPrBadge links={ticket.forgejo_links} /> */
export function ForgejoPrBadge({ links }: { links?: TicketForgejoLink[] }) {
  const prs = links?.filter((link) => link.link_type === 'pull_request') ?? []
  if (!prs.length) return null
  return <span className="flex flex-wrap gap-1">
    {prs.map((link) => {
      const ciColor = link.ci_state === 'success' ? 'bg-green-500'
        : link.ci_state === 'failure' || link.ci_state === 'error' ? 'bg-red-500' : 'bg-amber-500'
      const review = link.review_verdict === 'approved' ? '✓ Approved'
        : link.review_verdict === 'changes_requested' ? '↻ Changes requested'
          : link.review_verdict === 'blocked' ? '⊘ Blocked' : '◷ Review pending'
      const content = <>
        <span aria-label={`CI: ${link.ci_state}`} title={`CI: ${link.ci_state}`} className={`h-2 w-2 rounded-full ${ciColor}`} />
        <span>{link.external_number === null ? 'PR' : `#${link.external_number}`}</span>
        <span>{review}</span>
      </>
      const className = 'inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-xs'
      const url = link.external_url
      return url && /^https?:\/\//i.test(url)
        ? <a key={link.id} href={url} target="_blank" rel="noreferrer" draggable={false}
            onClick={(event) => event.stopPropagation()} onKeyDown={(event) => event.stopPropagation()}
            title={`${link.repository}: ${link.remote_state}`} className={className}>
            {content}
          </a>
        : <span key={link.id} title={`${link.repository}: ${link.remote_state}`} className={className}>
            {content}
          </span>
    })}
  </span>
}