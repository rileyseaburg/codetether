'use server'

import { cookies } from 'next/headers'
import { AuthError } from 'next-auth'
import { redirect } from 'next/navigation'
import { signIn } from '@/auth'
import {
  localAuthRedirect,
  TENANT_AUTH_COOKIE,
  tenantProviderForRealm,
} from '@/lib/tenant-auth'

async function prepareSignIn(formData: FormData) {
  const realm = String(formData.get('realm') || '')
  const redirectTo = localAuthRedirect(
    String(formData.get('callbackUrl') || '/dashboard'),
  )
  tenantProviderForRealm(realm, 'https://auth.invalid/realms/default')
  const store = await cookies()
  if (realm) {
    store.set(TENANT_AUTH_COOKIE, realm, {
      httpOnly: true,
      secure: process.env.NODE_ENV === 'production',
      sameSite: 'lax',
      path: '/',
      maxAge: 900,
    })
  } else {
    store.delete(TENANT_AUTH_COOKIE)
  }
  return { realm, redirectTo }
}

export async function getWorkspaceSignInUrl(formData: FormData): Promise<string> {
  const { realm, redirectTo } = await prepareSignIn(formData)
  try {
    const url = await signIn('keycloak', { redirectTo, redirect: false })
    return typeof url === 'string' && url
      ? url
      : `/login?error=OAuthSignin&realm=${encodeURIComponent(realm)}`
  } catch (error) {
    if (!(error instanceof AuthError)) throw error
    return `/login?error=OAuthSignin&realm=${encodeURIComponent(realm)}`
  }
}

export async function startWorkspaceSignIn(formData: FormData) {
  const { realm, redirectTo } = await prepareSignIn(formData)
  try {
    await signIn('keycloak', { redirectTo })
  } catch (error) {
    if (!(error instanceof AuthError)) throw error
    redirect(`/login?error=OAuthSignin&realm=${encodeURIComponent(realm)}`)
  }
}