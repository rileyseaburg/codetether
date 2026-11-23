"""Legacy authentication and usage helpers for Python callers.

Account registration, login, profile, API-key management and password reset are
implemented by the native Rust API. Remove these helpers as callers migrate.
"""

import os
import hashlib
import secrets
import logging
from datetime import datetime, timedelta, timezone
from typing import Optional, Dict, Any, List

from jose import jwt, JWTError
from fastapi import APIRouter, HTTPException, Depends, Request
from fastapi.security import (
    HTTPBearer,
    HTTPAuthorizationCredentials,
)

from .database import get_pool

logger = logging.getLogger(__name__)

# JWT Configuration
JWT_SECRET = os.environ.get('JWT_SECRET', secrets.token_urlsafe(32))
JWT_ALGORITHM = 'HS256'
JWT_EXPIRATION_HOURS = int(os.environ.get('JWT_EXPIRATION_HOURS', '24'))

# Keycloak Configuration (for validating Keycloak-issued tokens)
KEYCLOAK_ISSUER = os.environ.get(
    'KEYCLOAK_ISSUER', 'https://auth.quantum-forge.io/realms/quantum-forge'
)
KEYCLOAK_JWKS_URL = f'{KEYCLOAK_ISSUER}/protocol/openid-connect/certs'

# Cache for Keycloak JWKS
_keycloak_jwks_client = None

# Security
security = HTTPBearer(auto_error=False)

router = APIRouter(prefix='/v1/users', tags=['User Authentication'])


def hash_api_key(key: str) -> str:
    """Hash an API key using SHA256."""
    return hashlib.sha256(key.encode('utf-8')).hexdigest()


# ========================================
# JWT Token Management
# ========================================


def create_access_token(
    user_id: str, email: str, expires_delta: Optional[timedelta] = None
) -> tuple[str, datetime]:
    """Create a JWT access token."""
    if expires_delta is None:
        expires_delta = timedelta(hours=JWT_EXPIRATION_HOURS)

    expires_at = datetime.utcnow() + expires_delta

    payload = {
        'sub': user_id,
        'email': email,
        'type': 'access',
        'exp': expires_at,
        'iat': datetime.utcnow(),
    }

    token = jwt.encode(payload, JWT_SECRET, algorithm=JWT_ALGORITHM)
    return token, expires_at


def decode_access_token(token: str) -> Dict[str, Any]:
    """Decode and validate a JWT access token (HS256 self-issued or RS256 Keycloak)."""
    try:
        # First try HS256 (self-issued tokens)
        # Skip audience verification — OAuth 2.1 tokens include an 'aud' claim
        # but we validate auth at the middleware layer, not via JWT audience.
        payload = jwt.decode(
            token, JWT_SECRET, algorithms=[JWT_ALGORITHM],
            options={"verify_aud": False},
        )
        if payload.get('type') != 'access':
            raise HTTPException(status_code=401, detail='Invalid token type')
        return payload
    except JWTError:
        # Fall back to Keycloak RS256 token validation
        return decode_keycloak_token(token)


def _parse_realm_from_issuer(issuer: Optional[str]) -> Optional[str]:
    """Extract Keycloak realm from issuer URL."""
    if not issuer or '/realms/' not in issuer:
        return None
    realm_part = issuer.split('/realms/', 1)[1]
    realm_name = realm_part.split('/', 1)[0].strip()
    return realm_name or None


def _normalize_keycloak_identity(payload: Dict[str, Any]) -> Dict[str, Optional[str]]:
    """
    Normalize user identity claims from Keycloak payloads.

    Handles common cases where `sub` or `email` are missing from access tokens by
    deriving stable fallbacks.
    """
    subject = (
        payload.get('sub')
        or payload.get('sid')
        or payload.get('jti')
        or payload.get('user_id')
        or payload.get('id')
    )
    email = (
        payload.get('email')
        or payload.get('preferred_username')
        or payload.get('upn')
    )

    # If subject is missing but we have an email/username, derive a stable ID.
    if not subject and email:
        subject = f'keycloak:{hashlib.sha256(email.encode()).hexdigest()[:24]}'

    # If email is missing but we have a subject, provide a deterministic fallback.
    if not email and subject:
        email = f'{subject}@keycloak.local'

    return {
        'sub': subject,
        'email': email,
        'realm_name': _parse_realm_from_issuer(payload.get('iss')),
    }


def _decode_keycloak_token_unverified(token: str) -> Dict[str, Any]:
    """
    Decode a Keycloak token WITHOUT signature verification.

    WARNING: This is INSECURE and should only be used in dev environments
    where the backend cannot reach Keycloak's JWKS endpoint.

    Enable by setting ALLOW_UNVERIFIED_KEYCLOAK_TOKENS=true
    """
    from jose import jwt as jose_jwt

    logger.warning(
        'SECURITY WARNING: Decoding Keycloak token without verification!'
    )

    try:
        # Log token info for debugging
        token_parts = token.split('.')
        logger.warning(f'Token has {len(token_parts)} parts')
        logger.warning(f'Token prefix: {token[:100]}...')

        if len(token_parts) != 3:
            logger.error(
                f'Invalid JWT format: expected 3 parts, got {len(token_parts)}'
            )
            raise HTTPException(
                status_code=401, detail='Invalid token format - not a JWT'
            )

        # Decode without verification
        payload = jose_jwt.get_unverified_claims(token)
        logger.warning(f'Decoded payload keys: {list(payload.keys())}')
        logger.warning(
            f'Payload: sub={payload.get("sub")}, email={payload.get("email")}, iss={payload.get("iss")}'
        )

        identity = _normalize_keycloak_identity(payload)
        subject = identity.get('sub')
        email = identity.get('email')

        if not subject:
            logger.error(
                f'No subject found in token. Available claims: {list(payload.keys())}'
            )
            raise HTTPException(
                status_code=401, detail='Token missing subject claim'
            )
        if not email:
            logger.error(
                f'No email found in token. Available claims: {list(payload.keys())}'
            )
            raise HTTPException(
                status_code=401, detail='Token missing email claim'
            )

        logger.info(f'Token validated for user: {email} (sub: {subject})')

        # Update payload with found values
        payload['sub'] = subject
        payload['email'] = email

        # Check expiration manually (skip in dev mode with unverified tokens)
        exp = payload.get('exp')
        if exp:
            from datetime import datetime

            if datetime.utcnow().timestamp() > exp:
                # In dev mode, just warn about expired tokens but allow them
                logger.warning(
                    f'Token expired at {exp}, but allowing due to ALLOW_UNVERIFIED_KEYCLOAK_TOKENS=true'
                )

        return {
            'sub': subject,
            'email': email,
            'type': 'keycloak',
            'exp': payload.get('exp'),
            'iat': payload.get('iat'),
            'preferred_username': payload.get('preferred_username'),
            'name': payload.get('name'),
            'realm_name': identity.get('realm_name'),
            'roles': _extract_keycloak_roles(payload),
        }
    except HTTPException:
        raise
    except Exception as e:
        logger.error(f'Failed to decode unverified token: {e}')
        raise HTTPException(status_code=401, detail='Invalid token format')


def decode_keycloak_token(token: str) -> Dict[str, Any]:
    """Decode and validate a Keycloak-issued JWT token using JWKS."""
    import httpx
    from jose import jwt as jose_jwt
    from jose.exceptions import JWTError as JoseJWTError

    global _keycloak_jwks_client

    try:
        # Fetch JWKS from Keycloak (with caching)
        if _keycloak_jwks_client is None:
            logger.info(f'Fetching Keycloak JWKS from {KEYCLOAK_JWKS_URL}')
            try:
                response = httpx.get(KEYCLOAK_JWKS_URL, timeout=5.0)
                response.raise_for_status()
                _keycloak_jwks_client = response.json()
                logger.info(
                    f'Successfully fetched JWKS with {len(_keycloak_jwks_client.get("keys", []))} keys'
                )
            except httpx.HTTPError as e:
                logger.warning(
                    f'Failed to fetch Keycloak JWKS: {e}. Trying unverified decode.'
                )
                # Fall back to unverified decode for dev environments
                # This is INSECURE but allows local dev without Keycloak connectivity
                if (
                    os.environ.get(
                        'ALLOW_UNVERIFIED_KEYCLOAK_TOKENS', ''
                    ).lower()
                    == 'true'
                ):
                    return _decode_keycloak_token_unverified(token)
                raise

        # Get the key ID from the token header
        unverified_header = jose_jwt.get_unverified_header(token)
        kid = unverified_header.get('kid')

        # Find the matching key in JWKS
        rsa_key = None
        for key in _keycloak_jwks_client.get('keys', []):
            if key.get('kid') == kid:
                rsa_key = key
                break

        if not rsa_key:
            raise HTTPException(
                status_code=401, detail='Unable to find matching key'
            )

        # Decode and validate the token
        payload = jose_jwt.decode(
            token,
            rsa_key,
            algorithms=['RS256'],
            audience='account',  # Keycloak default audience
            issuer=KEYCLOAK_ISSUER,
            options={
                'verify_aud': False
            },  # Keycloak tokens may not have standard audience
        )

        # Normalize claims because some Keycloak access tokens omit standard claims.
        identity = _normalize_keycloak_identity(payload)
        if not identity.get('sub') or not identity.get('email'):
            raise HTTPException(
                status_code=401,
                detail='Invalid Keycloak token: missing identity claims',
            )

        # Map Keycloak claims to our format
        return {
            'sub': identity.get('sub'),
            'email': identity.get('email'),
            'type': 'keycloak',  # Mark as Keycloak token
            'exp': payload.get('exp'),
            'iat': payload.get('iat'),
            'preferred_username': payload.get('preferred_username'),
            'name': payload.get('name'),
            'realm_name': identity.get('realm_name'),
            'roles': _extract_keycloak_roles(payload),
        }
    except JoseJWTError as e:
        logger.error(f'Keycloak token validation error: {e}')
        raise HTTPException(
            status_code=401, detail=f'Invalid Keycloak token: {str(e)}'
        )
    except httpx.HTTPError as e:
        logger.error(f'Failed to fetch Keycloak JWKS: {e}')
        # Try unverified fallback for dev
        if (
            os.environ.get('ALLOW_UNVERIFIED_KEYCLOAK_TOKENS', '').lower()
            == 'true'
        ):
            logger.warning(
                'Using unverified token decode (ALLOW_UNVERIFIED_KEYCLOAK_TOKENS=true)'
            )
            return _decode_keycloak_token_unverified(token)
        raise HTTPException(status_code=503, detail='Unable to validate token')
    except Exception as e:
        logger.error(f'Unexpected error validating Keycloak token: {e}')
        raise HTTPException(status_code=401, detail='Token validation failed')


def _extract_keycloak_roles(payload: Dict[str, Any]) -> List[str]:
    """Extract roles from Keycloak token payload."""
    roles = []

    # Realm roles
    realm_access = payload.get('realm_access', {})
    roles.extend(realm_access.get('roles', []))

    # Client roles
    resource_access = payload.get('resource_access', {})
    for client in resource_access.values():
        if isinstance(client, dict):
            roles.extend(client.get('roles', []))

    return list(set(roles))  # Dedupe


# ========================================
# Current User Dependency
# ========================================


async def get_current_user(
    request: Request,
    credentials: Optional[HTTPAuthorizationCredentials] = Depends(security),
) -> Optional[Dict[str, Any]]:
    """Get current authenticated user from JWT or API key."""
    if not credentials:
        return None

    token = credentials.credentials

    # Check if it's an API key (starts with 'ct_')
    if token.startswith('ct_'):
        return await _get_user_from_api_key(token)

    # Otherwise treat as JWT
    try:
        payload = decode_access_token(token)

        # Handle Keycloak tokens (may not have user in our DB)
        if payload.get('type') == 'keycloak':
            # For Keycloak users, create a virtual user object from token claims
            # or look them up / create them in our database
            return await _get_or_create_keycloak_user(payload, request=request)

        # Handle OAuth 2.1 tokens (issued by /oauth/token)
        if payload.get('auth_source') == 'oauth':
            scope_str = payload.get('scope', '')
            return {
                'id': payload['sub'],
                'user_id': payload['sub'],
                'email': payload.get('email', f"{payload['sub']}@oauth"),
                'auth_source': 'oauth',
                'roles': ['editor'],
                'status': 'active',
                'scopes': scope_str.split() if scope_str else [],
            }

        # Handle self-issued tokens (user must exist in DB)
        user = await get_user_by_id(payload['sub'])
        if not user:
            raise HTTPException(status_code=401, detail='User not found')
        if user['status'] != 'active':
            raise HTTPException(status_code=401, detail='Account is not active')
        return user
    except HTTPException:
        raise
    except Exception as e:
        logger.error(f'Token validation error: {e}')
        raise HTTPException(status_code=401, detail='Invalid token')


async def _get_or_create_keycloak_user(
    payload: Dict[str, Any],
    request: Optional[Request] = None,
) -> Dict[str, Any]:
    """Resolve a Keycloak-authenticated user for APIs expecting user-shaped dicts."""
    identity = _normalize_keycloak_identity(payload)
    keycloak_sub = identity.get('sub')
    email = identity.get('email')
    realm_name = payload.get('realm_name') or identity.get('realm_name')

    if not keycloak_sub or not email:
        raise HTTPException(
            status_code=401,
            detail='Invalid Keycloak token: missing sub or email',
        )

    tenant_id = payload.get('tenant_id')
    if not tenant_id and request is not None:
        tenant_id = getattr(request.state, 'tenant_id', None) or request.headers.get(
            'X-Tenant-ID'
        )

    if not tenant_id and realm_name:
        try:
            from .database import get_tenant_by_realm

            tenant = await get_tenant_by_realm(realm_name)
            if tenant:
                tenant_id = tenant.get('id') or tenant.get('tenant_id')
        except Exception as e:
            logger.debug(f'Could not resolve tenant from realm {realm_name}: {e}')

    def _build_virtual_user() -> Dict[str, Any]:
        name = payload.get('name') or ''
        name_parts = name.split()
        first_name = name_parts[0] if name_parts else None
        last_name = ' '.join(name_parts[1:]) if len(name_parts) > 1 else None
        return {
            'id': keycloak_sub,
            'user_id': keycloak_sub,
            'email': email,
            'first_name': first_name,
            'last_name': last_name,
            'status': 'active',
            'tier': 'free',
            'tier_id': 'free',
            'keycloak_sub': keycloak_sub,
            'roles': payload.get('roles', []),
            'usage_count': 0,
            'usage_limit': 10,
            'tasks_used_this_month': 0,
            'tasks_limit': 10,
            'tenant_id': tenant_id,
            'realm_name': realm_name,
        }

    pool = await get_pool()
    if not pool:
        # If DB is unavailable, return a virtual user from token claims.
        logger.warning('Database unavailable, returning virtual Keycloak user')
        return _build_virtual_user()

    async with pool.acquire() as conn:
        # Link to an existing local account by email when available.
        user = await conn.fetchrow(
            'SELECT * FROM users WHERE lower(email) = lower($1)',
            email,
        )
        if user:
            user_dict = dict(user)
            if tenant_id and not user_dict.get('tenant_id'):
                try:
                    await conn.execute(
                        'UPDATE users SET tenant_id = $1 WHERE id = $2 AND tenant_id IS NULL',
                        tenant_id,
                        user_dict['id'],
                    )
                    user_dict['tenant_id'] = tenant_id
                except Exception as e:
                    logger.debug(
                        f'Failed to backfill tenant_id on user {user_dict.get("id")}: {e}'
                    )
            user_dict['keycloak_sub'] = keycloak_sub
            user_dict['roles'] = payload.get('roles', [])
            user_dict['realm_name'] = realm_name
            return user_dict

        # If no local self-service account exists, expose a virtual user.
        return _build_virtual_user()


async def require_user(
    user: Optional[Dict[str, Any]] = Depends(get_current_user),
) -> Dict[str, Any]:
    """Require authenticated user."""
    if not user:
        raise HTTPException(status_code=401, detail='Authentication required')
    return user


async def _get_user_from_api_key(api_key: str) -> Dict[str, Any]:
    """Validate API key and return associated user."""
    pool = await get_pool()
    if not pool:
        raise HTTPException(status_code=503, detail='Database unavailable')

    key_hash = hash_api_key(api_key)

    async with pool.acquire() as conn:
        row = await conn.fetchrow(
            """
            SELECT ak.*, u.*
            FROM api_keys ak
            JOIN users u ON ak.user_id = u.id
            WHERE ak.key_hash = $1 AND ak.status = 'active'
        """,
            key_hash,
        )

        if not row:
            raise HTTPException(status_code=401, detail='Invalid API key')

        # Check expiration
        if row['expires_at'] and row['expires_at'] < datetime.now(timezone.utc):
            raise HTTPException(status_code=401, detail='API key expired')

        # Update last used
        await conn.execute(
            'UPDATE api_keys SET last_used_at = NOW() WHERE id = $1', row['id']
        )

        return {
            'id': row['user_id'],
            'user_id': row['user_id'],
            'email': row['email'],
            'first_name': row['first_name'],
            'last_name': row['last_name'],
            'status': row['status'],
            'tenant_id': row['tenant_id'],
            'tasks_used_this_month': row['tasks_used_this_month'],
            'tasks_limit': row['tasks_limit'],
            'api_key_scopes': row['scopes'],
        }


# ========================================
# Database Operations
# ========================================


async def get_user_by_id(user_id: str) -> Optional[Dict[str, Any]]:
    """Get user by ID."""
    pool = await get_pool()
    if not pool:
        return None

    async with pool.acquire() as conn:
        row = await conn.fetchrow('SELECT * FROM users WHERE id = $1', user_id)
        return dict(row) if row else None


async def increment_task_usage(user_id: str) -> bool:
    """Increment user's task usage. Returns True if within limit."""
    pool = await get_pool()
    if not pool:
        return False

    async with pool.acquire() as conn:
        # Atomic increment and check
        result = await conn.fetchrow(
            """
            UPDATE users
            SET tasks_used_this_month = tasks_used_this_month + 1,
                updated_at = NOW()
            WHERE id = $1
            RETURNING tasks_used_this_month, tasks_limit
        """,
            user_id,
        )

        if result:
            return result['tasks_used_this_month'] <= result['tasks_limit']
        return False


# ========================================
# Usage Tracking Middleware
# ========================================


async def check_usage_limit(
    user: Dict[str, Any] = Depends(require_user),
) -> Dict[str, Any]:
    """Check if user is within their usage limit."""
    if user['tasks_used_this_month'] >= user['tasks_limit']:
        raise HTTPException(
            status_code=429,
            detail={
                'error': 'Usage limit exceeded',
                'used': user['tasks_used_this_month'],
                'limit': user['tasks_limit'],
                'message': 'Upgrade to Pro for unlimited tasks',
            },
        )
    return user
