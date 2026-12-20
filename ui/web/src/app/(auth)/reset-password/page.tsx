import type { Metadata } from 'next'
import ResetPasswordForm from './reset-password-form'

export const dynamic = 'force-dynamic'
export const metadata: Metadata = {
  title: 'Reset password — CodeTether',
  robots: { index: false, follow: false },
  referrer: 'no-referrer',
}

export default function ResetPasswordPage() {
  return <ResetPasswordForm />
}
