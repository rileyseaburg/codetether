"""
Authentication API endpoints for A2A Server.

Provides REST endpoints for:
- Authentication status and current user metadata
"""


from fastapi import APIRouter, Depends
from pydantic import BaseModel

from .keycloak_auth import (
    keycloak_auth,
    require_auth,
    UserSession,
)

router = APIRouter(prefix='/v1/auth', tags=['Authentication'])


class AuthStatusResponse(BaseModel):
    available: bool
    keycloak_url: str
    realm: str
    client_id: str


# Endpoints


@router.get('/status', response_model=AuthStatusResponse)
async def get_auth_status():
    """Check if authentication service is available."""
    return AuthStatusResponse(
        available=True,
        keycloak_url=keycloak_auth.keycloak_url,
        realm=keycloak_auth.realm,
        client_id=keycloak_auth.client_id,
    )


@router.get('/me')
async def get_current_user_info(user: UserSession = Depends(require_auth)):
    """Get current authenticated user info."""
    return {
        'userId': user.user_id,
        'sessionId': user.session_id,
        'email': user.email,
        'username': user.username,
        'name': user.name,
        'roles': user.roles,
        'expiresAt': user.expires_at.isoformat(),
    }
