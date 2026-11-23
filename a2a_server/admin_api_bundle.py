"""Administrative workload-identity routes awaiting native migration."""

from fastapi import APIRouter

from a2a_server.agent_identity_api import router as identity_router


router = APIRouter()
router.include_router(identity_router)
