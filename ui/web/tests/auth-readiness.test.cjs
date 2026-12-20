const React = require('react')
const { renderToString } = require('react-dom/server')
const { render, screen, cleanup } = require('@testing-library/react')
jest.mock('@/app/(auth)/actions', () => ({ startWorkspaceSignIn: jest.fn() }))
jest.mock('next-auth/react', () => ({
  useSession: () => ({ status: 'unauthenticated', data: null }),
}))
jest.mock('next/navigation', () => ({
  useRouter: () => ({ push: jest.fn() }),
  useSearchParams: () => new URLSearchParams(),
}))
jest.mock('@/components/AuthLayout', () => ({
  AuthLayout: ({ children }) => React.createElement('main', null, children),
}))
const Register = require('@/app/(auth)/register/page').default
const Login = require('@/app/(auth)/login/login-form').default
const { useClientReady } = require('@/hooks/useClientReady')
afterEach(cleanup)

test('hydration readiness is false for server-rendered client-only actions', () => {
  function Readiness() {
    return React.createElement(
      'button',
      { disabled: !useClientReady() },
      'Submit',
    )
  }
  expect(renderToString(React.createElement(Readiness))).toContain(
    'disabled=""',
  )
  render(React.createElement(Readiness))
  expect(screen.getByRole('button', { name: 'Submit' })).toBeEnabled()
})

test('signup cannot submit credentials through a native GET before hydration', () => {
  const markup = renderToString(React.createElement(Register))
  expect(markup).toContain('method="post"')
  expect(markup).toMatch(/<button[^>]*disabled=""/)
})

test('hydrated signup enables the submit handler', () => {
  render(React.createElement(Register))
  expect(screen.getByRole('button', { name: 'Get started free' })).toBeEnabled()
  expect(
    screen.getByRole('button', { name: 'Get started free' }).closest('form'),
  ).toHaveAttribute('method', 'post')
})

test('password login uses POST as a safe native fallback', () => {
  render(React.createElement(Login))
  expect(
    screen.getByRole('button', { name: 'Sign in to account' }).closest('form'),
  ).toHaveAttribute('method', 'post')
})

test('local login failure does not forward credentials to Keycloak', async () => {
  const { fireEvent, waitFor } = require('@testing-library/react')
  const previousFetch = global.fetch
  global.fetch = jest.fn().mockResolvedValue({ ok: false, status: 401 })
  try {
    render(React.createElement(Login))
    fireEvent.change(screen.getByLabelText('Email address'), { target: { value: 'local@example.test' } })
    fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'test-password' } })
    fireEvent.submit(screen.getByRole('button', { name: 'Sign in to account' }).closest('form'))
    await waitFor(() => expect(screen.getByText(/For a Keycloak account/)).toBeInTheDocument())
    expect(global.fetch).toHaveBeenCalledTimes(1)
    const [url, options] = global.fetch.mock.calls[0]
    expect(url).toMatch(/\/v1\/users\/login$/)
    expect(JSON.parse(options.body)).toEqual({ email: 'local@example.test', password: 'test-password' })
  } finally { global.fetch = previousFetch }
})

test('SSO uses the existing OIDC action without posting a password', async () => {
  const { fireEvent, waitFor } = require('@testing-library/react')
  const { startWorkspaceSignIn } = require('@/app/(auth)/actions')
  startWorkspaceSignIn.mockClear()
  render(React.createElement(Login))
  fireEvent.click(screen.getByTestId('keycloak-sso-button'))
  await waitFor(() => expect(startWorkspaceSignIn).toHaveBeenCalledTimes(1))
  const form = startWorkspaceSignIn.mock.calls[0][0]
  expect(form.get('callbackUrl')).toBe('/dashboard')
  expect(form.has('password')).toBe(false)
})

test('local login still stores the native API credential and matching cookie', async () => {
  const { fireEvent, waitFor } = require('@testing-library/react')
  const previousFetch = global.fetch
  global.fetch = jest.fn().mockResolvedValue({
    ok: true,
    json: async () => ({ access_token: 'local-test-token', user: { id: 'local-user' } }),
  })
  try {
    render(React.createElement(Login))
    fireEvent.change(screen.getByLabelText('Email address'), { target: { value: 'local@example.test' } })
    fireEvent.change(screen.getByLabelText('Password'), { target: { value: 'test-password' } })
    fireEvent.submit(screen.getByRole('button', { name: 'Sign in to account' }).closest('form'))
    await waitFor(() => expect(localStorage.getItem('a2a_token')).toBe('local-test-token'))
    expect(document.cookie).toContain('a2a_token=local-test-token')
    expect(JSON.parse(localStorage.getItem('a2a_user'))).toEqual({ id: 'local-user' })
    expect(global.fetch).toHaveBeenCalledTimes(1)
  } finally {
    global.fetch = previousFetch
    localStorage.clear()
    document.cookie = 'a2a_token=; path=/; max-age=0'
  }
})
