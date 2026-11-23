"""
Remaining Python application routes during native API migration.

A2A JSON-RPC and execution are served exclusively by the Rust API.
"""

import logging
import os
from typing import Optional, Callable, List
from datetime import datetime

from fastapi import FastAPI
from fastapi.middleware.cors import CORSMiddleware
from fastapi.staticfiles import StaticFiles
import uvicorn

from .task_manager import TaskManager, PersistentTaskManager
from .database import DATABASE_URL
from .message_broker import MessageBroker, InMemoryMessageBroker
from .agent_card import AgentCard
from .monitor_api import (
    agent_router,
)
from .worker_sse import worker_sse_router
from .forgejo_webhooks import forgejo_webhook_router
from .tenant_middleware import TenantContextMiddleware
from .policy_middleware import PolicyAuthorizationMiddleware

try:
    from .github_app import (
        github_webhook_router,
        rudder_incident_router,
    )

    GITHUB_APP_ROUTES_AVAILABLE = True
except ImportError:
    github_webhook_router = None
    rudder_incident_router = None
    GITHUB_APP_ROUTES_AVAILABLE = False

# Import policy engine for centralized authorization
try:
    from .policy import close_policy_client, opa_health, require_permission

    POLICY_ENGINE_AVAILABLE = True
except ImportError:
    POLICY_ENGINE_AVAILABLE = False
    close_policy_client = None
    opa_health = None
    require_permission = None

# OAuth is handled by Keycloak - no custom OAuth server needed

# A2A protocol transport is owned by the native Rust API.

logger = logging.getLogger(__name__)


def _cors_allowed_origins() -> List[str]:
    """Return browser origins allowed to call the API.

    Tenant dashboards are served from per-tenant subdomains such as
    https://quantum-forge.codetether.run and call the shared API origin.
    Include those known production origins by default and allow operators to
    extend/override the list without a code change via CORS_ALLOWED_ORIGINS.
    """
    defaults = [
        'https://codetether.run',
        'https://api.codetether.run',
        'https://docs.codetether.run',
        'https://quantum-forge.codetether.run',
        'http://localhost:3000',
        'http://localhost:8000',
    ]
    configured = os.getenv('CORS_ALLOWED_ORIGINS') or os.getenv(
        'A2A_CORS_ALLOWED_ORIGINS'
    )
    if not configured:
        return defaults

    origins = [
        origin.strip() for origin in configured.split(',') if origin.strip()
    ]
    # Preserve the safe production defaults unless explicitly disabled.
    if os.getenv('CORS_REPLACE_DEFAULT_ORIGINS', '').lower() in {
        '1',
        'true',
        'yes',
    }:
        return origins

    return list(dict.fromkeys([*defaults, *origins]))


class A2AServer:
    """Remaining Python webhook and worker application; no A2A transport."""

    def __init__(
        self,
        agent_card: AgentCard,
        task_manager: Optional[TaskManager] = None,
        message_broker: Optional[MessageBroker] = None,
        auth_callback: Optional[Callable[[str], bool]] = None,
    ):
        self.agent_card = agent_card
        self.task_manager = task_manager or PersistentTaskManager(DATABASE_URL)
        self.message_broker = message_broker or InMemoryMessageBroker()
        self.auth_callback = auth_callback

        # Create FastAPI app
        self.app = FastAPI(
            title=f'A2A Server - {agent_card.card.name}',
            description=agent_card.card.description,
            version=agent_card.card.version,
        )

        # Middleware execution order is reverse of registration order in
        # Starlette.  Register inner middleware first, outermost last.

        # Add policy authorization middleware (OPA enforcement)
        # Runs after tenant extraction in the request lifecycle.
        self.app.add_middleware(PolicyAuthorizationMiddleware)

        # Add tenant context middleware (extracts tenant from JWT)
        self.app.add_middleware(TenantContextMiddleware)

        # Add CORS middleware — registered last so it is the outermost layer.
        # This ensures CORS headers are present on ALL responses, including
        # 401/403 errors from auth middleware.
        self.app.add_middleware(
            CORSMiddleware,
            allow_origins=_cors_allowed_origins(),
            allow_credentials=True,
            allow_methods=['*'],
            allow_headers=['*'],
        )

        self._setup_routes()


        # Background automation is hosted by the native Rust API.

        # Shutdown policy engine HTTP client
        if POLICY_ENGINE_AVAILABLE and close_policy_client:

            @self.app.on_event('shutdown')
            async def shutdown_policy_client():
                try:
                    await close_policy_client()
                except Exception:
                    pass

    def _setup_routes(self) -> None:
        """Setup FastAPI routes."""

        @self.app.get('/health')
        async def health_check():
            """Health check endpoint."""
            result = {
                'status': 'healthy',
                'timestamp': datetime.utcnow().isoformat(),
            }
            if POLICY_ENGINE_AVAILABLE and opa_health:
                result['policy_engine'] = await opa_health()
            return result

        @self.app.get('/agents')
        async def discover_agents():
            """Discover other agents through the message broker."""
            agents = await self.message_broker.discover_agents()
            return [agent.model_dump() for agent in agents]

        # Include agent integration routes (/v1/agent/*)
        self.app.include_router(agent_router)
        logger.info('Agent API router mounted at /v1/agent')

        # Voice session routes are served by the native Rust API.

        # Include worker SSE routes for push-based task distribution
        self.app.include_router(worker_sse_router)

        # Include tenant management routes

        # Include billing API routes for subscription management

        # Include remaining GitHub App webhook and incident routes
        if (
            GITHUB_APP_ROUTES_AVAILABLE
            and github_webhook_router
            and rudder_incident_router
        ):
            self.app.include_router(github_webhook_router)
            self.app.include_router(rudder_incident_router)
            logger.info(
                'GitHub App routes mounted at /v1/webhooks/github and /v1/integrations/rudder/log-incidents'
            )

        self.app.include_router(forgejo_webhook_router)
        logger.info('Forgejo webhook route mounted at /v1/webhooks/forgejo')

        # Mount static files for analytics.js and other assets
        import os

        static_dir = os.path.join(os.path.dirname(__file__), 'static')
        if os.path.exists(static_dir):
            self.app.mount(
                '/static', StaticFiles(directory=static_dir), name='static'
            )
            logger.info(f'Static files mounted at /static from {static_dir}')

    async def start(self, host: str = '0.0.0.0', port: int = 8000) -> None:
        """Start the A2A server."""
        # Start message broker
        await self.message_broker.start()

        # Register this agent
        await self.message_broker.register_agent(self.agent_card.card)

        logger.info(f'Starting A2A server for {self.agent_card.card.name}')

        # Start the server
        config = uvicorn.Config(
            self.app,
            host=host,
            port=port,
            log_level='info',
            proxy_headers=True,
            forwarded_allow_ips='*',
        )
        server = uvicorn.Server(config)
        await server.serve()

    async def stop(self) -> None:
        """Stop the A2A server."""
        # Unregister this agent
        await self.message_broker.unregister_agent(self.agent_card.card.name)

        # Stop message broker
        await self.message_broker.stop()

        logger.info(f'Stopped A2A server for {self.agent_card.card.name}')
