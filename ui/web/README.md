# CodeTether Web

CodeTether's web application combines the product dashboard, public website, authentication, billing, and server-side API routes. This directory was previously named `marketing-site`.

The app uses Next.js 16 (App Router), React 19, TypeScript, Tailwind CSS 4, and Auth.js/NextAuth with Keycloak. It connects to CodeTether backend services for agent execution and platform data.

## Application structure

| Path | Purpose |
| --- | --- |
| `src/app/(dashboard)/` | Product dashboard: workspaces, tasks, sessions, workers, workflows, integrations, billing, and settings |
| `src/app/(auth)/` | Authentication pages |
| `src/app/(main)/` | Public website and landing pages |
| `src/app/api/` | Next.js server-side API routes |
| `src/auth.ts`, `src/middleware.ts` | Authentication configuration and request middleware |
| `src/components/` | Shared UI components |
| `src/hooks/`, `src/lib/` | Hooks, API clients, and application logic |
| `src/lib/api/generated/` | Generated OpenAPI client |
| `src/content/`, `src/styles/`, `public/` | Site content, styles, and static assets |
| `tests/`, `e2e/` | Regression and browser tests |

## Local development

The local API requires PostgreSQL. `make dev` respects an existing `DATABASE_URL` (or `A2A_DATABASE_URL`). If neither is set, it creates a dedicated local PostgreSQL 16 container using Docker, binds it to localhost, and saves the generated connection URL in the ignored root `.env`. Database data persists in a Docker volume; local container metadata lives in `.codetether/dev/`. Start Docker before the first run.

After completing the dependency, environment, and certificate setup below, start the API and web UI together from the repository root:

```bash
make dev
```

Wait for **UI ready — open on your network** and open the printed LAN URL, such as `https://192.168.50.101:3004`. To also start a local agent worker, use `make dev-with-worker`. If a port is busy, check the terminal for the selected port. Set `WEB_PORT` explicitly with `make dev WEB_PORT=3002`; the Keycloak redirect URI and Web Origin must match the printed LAN host and port. Set `DEV_HOST=192.168.50.101` to select a particular network interface.

Startup uses the checked-in API client. To regenerate it from the local API before starting the UI, run `make dev GENERATE_API=1`.

Each UI port uses its own development cache under `.next/instances/<port>/`, so another running UI does not lock the new instance out. If UI startup fails, `make dev` exits with an error and stops the API it started.

The launcher sets `CODETETHER_DEV_ORIGIN` to the printed LAN URL. In development, the auth route accepts that exact origin and Next.js allows its hostname for development assets. Other LAN hosts and ports are not automatically trusted.

When starting the API and UI together, `make dev` keeps the HTTP API URL
server-side. Browser API calls use `/api/dev-backend` on the UI's HTTPS origin,
which Next.js proxies to the selected local API port. This avoids cross-origin
preflights, mixed content, and browser requests to another device's localhost.

The dashboard checks local API reachability through `/api/dev-backend/health/live`.
This check can pass while individual services are unavailable. Workspace events
use a bearer header and omit cookies so session credentials stay out of URLs.

Local user and role management also requires the API's
[Keycloak admin gateway](../../rust-api/README.md#keycloak-role-catalog).
Configure `CODETETHER_KEYCLOAK_ADMIN_GATEWAY_ADDR` (a loopback socket address),
`CODETETHER_KEYCLOAK_ADMIN_GATEWAY_TOKEN` (from the secret manager), and
`KEYCLOAK_REALM` for the native API. Keep the gateway token server-side.
Restart the development API after changing its environment. When the gateway
is absent, the admin page explains the missing configuration and offers a retry.

#### Running `next dev` manually (without `scripts/dev-web.cjs`)

When you run `next dev` directly (for example, inside `ui/web/` after a
directory move), you must pass the same origin and proxy variables that
`scripts/dev-web.cjs` injects:

- `CODETETHER_DEV_ORIGIN`, `NEXTAUTH_URL`, `AUTH_URL`: exact HTTPS origin you
  open in the browser (e.g. `https://192.168.50.101:3004`). Without
  `CODETETHER_DEV_ORIGIN`, `/api/auth/*` rejects non-loopback LAN hosts with
  `400 Unrecognized authentication host` (see [request-origin.ts](src/lib/request-origin.ts)).
- `NEXT_PUBLIC_API_URL=/api/dev-backend`: keeps browser fetches same-origin.
  Without it, client code falls back to the external/production backend URL and
  triggers CORS preflight failures (`net::ERR_FAILED`).
- `API_URL`, `A2A_API_BACKEND`, `COGNITION_API_BACKEND`,
  `CODETETHER_DEV_API_URL`: local backend origin (e.g. `http://127.0.0.1:<port>`).
  Without these, Next.js server-side proxy routes (`/api/v1/*`, `/api/dev-backend/*`)
  return `500 Internal Server Error`.

Example from `ui/web/`:

```bash
CODETETHER_DEV_ORIGIN=https://192.168.50.101:3004 \
NEXTAUTH_URL=https://192.168.50.101:3004 \
AUTH_URL=https://192.168.50.101:3004 \
NEXT_PUBLIC_API_URL=/api/dev-backend \
API_URL=http://127.0.0.1:<api-port> \
A2A_API_BACKEND=http://127.0.0.1:<api-port> \
COGNITION_API_BACKEND=http://127.0.0.1:<api-port> \
CODETETHER_DEV_API_URL=http://127.0.0.1:<api-port> \
npx next dev --webpack -p 3004 \
  --experimental-https \
  --experimental-https-key ./certs/localhost-key.pem \
  --experimental-https-cert ./certs/localhost.pem \
  --hostname 0.0.0.0
```

The API automatically initializes its schema and applies pending numbered SQL migrations before starting background services. Applied migrations are recorded in PostgreSQL and skipped on later starts. Concurrent API starts serialize this step with a database lock; a failed migration prevents startup. To run the same migration check separately, use `make dev-migrate` from the repository root.

To run only the UI against the backend configured in `web/.env.local`, use `make dev-web`. This does not start the API or require a local database. If port 3001 is occupied, choose another explicitly: `make dev-web WEB_PORT=3002`.

### Web dependency and certificate setup

Use Node.js 22 to match the [Docker build](Dockerfile), and npm. From the repository root:

```bash
cd web
npm ci
```

Create `web/.env.local` with configuration for your development backend and Keycloak client. Keep secrets out of source control. Check for overrides in `.env.development.local` if the app uses unexpected settings.

The development script serves **https://localhost:3001** using webpack and expects these local certificate files:

- `certs/localhost.pem`
- `certs/localhost-key.pem`

If you use `mkcert`, generate them from `web/`:

```bash
mkdir -p certs
mkcert -install
mkcert -cert-file certs/localhost.pem -key-file certs/localhost-key.pem localhost 127.0.0.1 ::1 "$(node ../scripts/dev-network.cjs host)"
npm run dev
```

With `npm run dev`, open **https://localhost:3001**. With `make dev`, use the printed LAN URL. The certificate must include that LAN IP, and other devices must trust your development CA. Run subsequent npm commands in `web/`.

### Environment configuration

| Variable | Purpose |
| --- | --- |
| `NEXTAUTH_URL` | External web origin; use `https://localhost:3001` with the default development script |
| `AUTH_SECRET` | Auth.js session secret; generate a local value with `openssl rand -base64 32` |
| `KEYCLOAK_ISSUER` | Full realm issuer URL, such as `https://your-keycloak.example/realms/your-realm` |
| `KEYCLOAK_CLIENT_ID` | Registered Keycloak client ID; defaults to `a2a-monitor` |
| `KEYCLOAK_PUBLIC_CLIENT` | `true` for a public client, or `false` for a confidential client |
| `KEYCLOAK_CLIENT_SECRET` | Required for a confidential client |
| `NEXT_PUBLIC_API_URL` | Browser-facing API base URL; must be reachable by the browser |
| `API_URL` | Server-side backend URL used by authentication-related backend calls |
| `A2A_API_BACKEND` | Backend origin for `/api/v1/*` and `/api/tenant/*` rewrites |
| `COGNITION_API_BACKEND` | Backend origin for `/api/cognition/*` and `/api/swarm/*` rewrites |

Instead of `KEYCLOAK_ISSUER`, you can set `KEYCLOAK_URL` and `KEYCLOAK_REALM`; the issuer is then derived as `<KEYCLOAK_URL>/realms/<KEYCLOAK_REALM>`. See [authentication configuration](src/auth.ts) for supported aliases and defaults.

The rewrite variables are optional, but the corresponding proxies are disabled when unset. Configure them before starting or building the app. See [next.config.js](next.config.js) for the exact routing rules. Variables prefixed with `NEXT_PUBLIC_` are exposed to the browser and must not contain secrets. Individual integrations may require additional service-specific configuration.

### Keycloak login

Configure your development Keycloak client with the redirect URI:

```text
https://localhost:3001/api/auth/callback/keycloak
```

Set its Web Origin to `https://localhost:3001`. If you access the app through another hostname or port, update `NEXTAUTH_URL` and the client's allowed redirect URI and origin to match.

For public clients, set `KEYCLOAK_PUBLIC_CLIENT=true` and omit the client secret. For confidential clients, set `KEYCLOAK_PUBLIC_CLIENT=false` and provide `KEYCLOAK_CLIENT_SECRET`.

- `Invalid parameter: redirect_uri`: check the callback scheme, hostname, port, and path against the client's allowlist.
- `unauthorized_client` or `Invalid client credentials`: check the client ID, secret, and public/confidential mode.

For LAN development, register the **exact printed origin and port**, including
`/api/auth/callback/keycloak` in the redirect URI. A redirect registered for port
3001 does not cover port 3004. If client credentials are rejected, check both
`.env.local` and `.env.development.local`; the latter can override a corrected
secret. Restart `make dev` after updating credentials.

To verify the live authorization-code flow with a dedicated test account, supply
`KEYCLOAK_E2E_USERNAME` and `KEYCLOAK_E2E_PASSWORD` through your secret manager or
environment, then run from `web/`:

```bash
KEYCLOAK_E2E_BASE_URL=https://192.168.50.101:3004 \
  npx playwright test e2e/keycloak-login.spec.ts
```

The test checks PKCE/state, the callback, an authenticated session, dashboard
access, and session persistence after reload. It is skipped without explicit
test credentials and disables traces, screenshots, and videos for this flow.

Tenant signup and SSO also require the shared callback to be allowed by the tenant's client. See [authentication rollout notes](UI_VALIDATION.md).

## Validation

```bash
npm run lint
npm run test:auth
npm run test:ui
npm run test:voice
npx tsc --noEmit --incremental false
```

`test:auth` covers authentication helpers and callback flows. `test:ui` runs the configured Jest projects for dashboard navigation, settings/billing, task and session resilience, model selection, workspace home, and signup/checkout. `test:voice` runs the separate voice suite.

Browser tests use Playwright. Start the target application separately; the Playwright configuration does not start a development server. Set `BASE_URL` explicitly because its default is `https://codetether.run`:

```bash
npx playwright install chromium
BASE_URL=https://localhost:3001 npm run test:e2e
```

The browser must trust your development certificate. Use `npm run test:e2e:ui` or `npm run test:e2e:headed` with the same `BASE_URL` for interactive runs. See [UI validation notes](UI_VALIDATION.md) and [signup/checkout tests](tests/README.signup-checkout.md) for suite-specific setup and scope.

## API client generation

Regenerate the client from a running backend's OpenAPI schema:

```bash
# Defaults to https://api.codetether.run/openapi.json
npm run generate:api

# Uses http://localhost:8001/openapi.json
npm run generate:api:local

# Choose another schema endpoint
OPENAPI_URL=https://your-api.example/openapi.json npm run generate:api
```

The generator writes to `src/lib/api/generated/`. Make API changes in the backend schema and regenerate the client rather than editing generated files. Configuration lives in [openapi-ts.config.ts](openapi-ts.config.ts). Protobuf client output is configured separately in [buf.gen.yaml](../specification/grpc/buf.gen.yaml).

## Production build and deployment

```bash
npm run build
npm run start
```

The production server defaults to port 3000; set its public authentication origin and backend configuration for the target environment. Next.js is configured to emit standalone output for the container build.

The [Dockerfile](Dockerfile) installs dependencies, runs the UI and authentication suites, builds the app, and packages the standalone server. To build from the repository root:

```bash
docker build -t codetether-web ./web
```

For the existing image promotion workflow and deployment configuration, see [GitOps promotion](../docs/marketing-gitops-promotion.md).

## UI licensing

The UI incorporates the Pocket template and components from Tailwind Plus. See [LICENSE.md](LICENSE.md) for the applicable Tailwind Plus license terms.
