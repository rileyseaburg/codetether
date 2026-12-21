'use client'

import dynamic from 'next/dynamic'
import { useState } from 'react'
import { usePathname } from 'next/navigation'

const MarketingChatPanel = dynamic(
  () => import('./MarketingChatPanel').then((m) => m.MarketingChatPanel),
  { ssr: false },
)

function ChatIcon({ className }: { className?: string }) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      fill="none"
      viewBox="0 0 24 24"
      strokeWidth={1.5}
      stroke="currentColor"
      className={className}
    >
      <path
        strokeLinecap="round"
        strokeLinejoin="round"
        d="M8.625 12a.375.375 0 1 1-.75 0 .375.375 0 0 1 .75 0Zm0 0H8.25m4.125 0a.375.375 0 1 1-.75 0 .375.375 0 0 1 .75 0Zm0 0H12m4.125 0a.375.375 0 1 1-.75 0 .375.375 0 0 1 .75 0Zm0 0h-.375M21 12c0 4.556-4.03 8.25-9 8.25a9.764 9.764 0 0 1-2.555-.337A5.972 5.972 0 0 1 5.41 20.97a5.969 5.969 0 0 1-.474-.065 4.48 4.48 0 0 0 .978-2.025c.09-.457-.133-.901-.467-1.226C3.93 16.178 3 14.189 3 12c0-4.556 4.03-8.25 9-8.25s9 3.694 9 8.25Z"
      />
    </svg>
  )
}

function CloseIcon({ className }: { className?: string }) {
  return (
    <svg
      xmlns="http://www.w3.org/2000/svg"
      fill="none"
      viewBox="0 0 24 24"
      strokeWidth={1.5}
      stroke="currentColor"
      className={className}
    >
      <path strokeLinecap="round" strokeLinejoin="round" d="M6 18 18 6M6 6l12 12" />
    </svg>
  )
}

export function ChatWidget() {
  const pathname = usePathname()
  const [isOpen, setIsOpen] = useState(false)

  // The workspace already has its own conversation workflow. Do not cover its
  // composer or primary actions with a second, unrelated chat launcher.
  if (pathname?.startsWith('/dashboard')) return null

  return (
    <div className="fixed bottom-6 right-6 z-50">
      {isOpen && <MarketingChatPanel onClose={() => setIsOpen(false)} />}

      <button
        type="button"
        onClick={() => setIsOpen((prev) => !prev)}
        className="w-[60px] h-[60px] rounded-full bg-cyan-500 text-white shadow-lg hover:bg-cyan-600 hover:scale-105 active:scale-95 transition-all flex items-center justify-center"
        aria-label={isOpen ? 'Close chat' : 'Open chat'}
      >
        {isOpen ? (
          <CloseIcon className="w-7 h-7" />
        ) : (
          <ChatIcon className="w-7 h-7" />
        )}
      </button>
    </div>
  )
}
