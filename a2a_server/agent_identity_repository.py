"""Read-only binding access for the remaining Python authentication path."""

from a2a_server.agent_identity_binding import AgentIdentityBinding
from a2a_server.agent_identity_binding_cache import get as cached
from a2a_server.agent_identity_binding_cache import put
from a2a_server.agent_identity_errors import IdentityUpstreamError


_SELECT_SPIFFE = """
SELECT provisioning_id, persona_id, spiffe_id, keycloak_subject,
       keycloak_realm, roles, groups, policy_binding_id, policy_revision,
       provenance_id, tenant_id
FROM agent_identity_bindings WHERE spiffe_id = $1
"""


async def get_binding(spiffe_id: str) -> AgentIdentityBinding | None:
    """Load the OPA authority attached to one authenticated SPIFFE ID."""
    existing = cached(spiffe_id)
    if existing:
        return existing
    pool = await _database_pool()
    async with pool.acquire() as connection:
        row = await connection.fetchrow(_SELECT_SPIFFE, spiffe_id)
    result = (
        AgentIdentityBinding(
            **{field: row[field] for field in AgentIdentityBinding.__dataclass_fields__}
        )
        if row else None
    )
    if result:
        put(result)
    return result


async def _database_pool() -> object:
    from a2a_server.database import get_pool  # noqa: PLC0415

    pool = await get_pool()
    if pool is None:
        raise IdentityUpstreamError('identity binding database is unavailable')
    return pool
