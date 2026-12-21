'use client'

import { memo } from 'react'
import ReactMarkdown from 'react-markdown'
import remarkGfm from 'remark-gfm'
import remarkBreaks from 'remark-breaks'

const REMARK_PLUGINS = [remarkGfm, remarkBreaks]

export const TaskResultMarkdown = memo(function TaskResultMarkdown({
  content,
}: {
  content: string
}) {
  return <ReactMarkdown remarkPlugins={REMARK_PLUGINS}>{content}</ReactMarkdown>
})
