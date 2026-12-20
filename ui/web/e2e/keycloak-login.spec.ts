import { test, expect } from '@playwright/test'

const baseURL = process.env.KEYCLOAK_E2E_BASE_URL
const username = process.env.KEYCLOAK_E2E_USERNAME
const password = process.env.KEYCLOAK_E2E_PASSWORD
const issuer = process.env.KEYCLOAK_E2E_ISSUER ||
  'https://auth.quantum-forge.io/realms/quantum-forge'

// Auth traces contain credentials, authorization codes, and session cookies.
test.use({ ignoreHTTPSErrors: true, trace: 'off', video: 'off', screenshot: 'off' })

test.describe('Live Keycloak authorization-code login', () => {
  test.skip(!baseURL || !username || !password,
    'Requires an explicit local UI URL and dedicated Keycloak test credentials')

  test('creates a session, opens the dashboard, and survives reload', async ({ page, context }) => {
    test.setTimeout(180_000)
    const origin = new URL(baseURL!).origin
    await page.goto(`${origin}/login`)
    await page.getByRole('button', { name: /keycloak|single sign|SSO/i }).click()
    await page.waitForURL(url => url.origin === new URL(issuer).origin)
    const authorization = new URL(page.url())
    expect(authorization.pathname).toBe(`${new URL(issuer).pathname}/protocol/openid-connect/auth`)
    expect(authorization.searchParams.get('redirect_uri')).toBe(`${origin}/api/auth/callback/keycloak`)
    expect(authorization.searchParams.get('code_challenge_method')).toBe('S256')
    expect(Boolean(authorization.searchParams.get('state'))).toBe(true)
    await page.locator('#username').fill(username!)
    await page.locator('#password').fill(password!)
    await page.locator('#kc-login').click({ noWaitAfter: true })
    await page.waitForURL(url => url.origin === origin, { timeout: 120_000 })
    const response = await context.request.get(`${origin}/api/auth/session`)
    expect(response.status()).toBe(200)
    const session = await response.json()
    expect(Boolean(session?.user)).toBe(true)
    expect(Boolean(session?.error)).toBe(false)
    await page.goto(`${origin}/dashboard`)
    await expect(page).toHaveURL(new RegExp(`${origin.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}/dashboard`))
    await page.reload()
    const persisted = await (await context.request.get(`${origin}/api/auth/session`)).json()
    expect(Boolean(persisted?.user)).toBe(true)
  })
})
