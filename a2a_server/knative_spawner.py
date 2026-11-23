"""Legacy Knative observations and deletion for the Python garbage collector.

Worker creation, template rendering, persistent volume provisioning, and public
status requests are implemented in rust-api. This module remains only until
knative_gc.py is migrated; it does not load template ConfigMaps.
"""

import asyncio
import logging
import os
from dataclasses import dataclass
from datetime import datetime, timezone
from enum import Enum
from typing import Any, Dict, List, Optional

logger = logging.getLogger(__name__)

# Configuration from environment
KNATIVE_ENABLED = os.environ.get('KNATIVE_ENABLED', 'false').lower() == 'true'
KUBERNETES_NAMESPACE = os.environ.get('KUBERNETES_NAMESPACE', 'a2a-server')
# Kubernetes client - imported conditionally
try:
    from kubernetes_asyncio import client, config
    from kubernetes_asyncio.client.rest import ApiException

    K8S_ASYNC_AVAILABLE = True
except ImportError:
    K8S_ASYNC_AVAILABLE = False
    logger.warning(
        'kubernetes_asyncio not installed. Legacy Knative cleanup disabled. '
        'Install with: pip install kubernetes_asyncio'
    )


class WorkerStatus(str, Enum):
    """Status of a Knative session worker."""

    PENDING = 'pending'
    CREATING = 'creating'
    READY = 'ready'
    RUNNING = 'running'
    SCALED_TO_ZERO = 'scaled_to_zero'
    FAILED = 'failed'
    NOT_FOUND = 'not_found'


@dataclass
class WorkerInfo:
    """Information about a session worker."""

    session_id: str
    tenant_id: str
    codebase_id: str
    status: WorkerStatus
    url: Optional[str] = None
    created_at: Optional[datetime] = None
    last_active: Optional[datetime] = None
    error_message: Optional[str] = None

    def to_dict(self) -> Dict[str, Any]:
        return {
            'session_id': self.session_id,
            'tenant_id': self.tenant_id,
            'codebase_id': self.codebase_id,
            'status': self.status.value,
            'url': self.url,
            'created_at': self.created_at.isoformat()
            if self.created_at
            else None,
            'last_active': self.last_active.isoformat()
            if self.last_active
            else None,
            'error_message': self.error_message,
        }


class KnativeSpawner:
    """Observe and delete session workers for the remaining Python GC."""

    def __init__(
        self,
        namespace: str = KUBERNETES_NAMESPACE,
    ):
        self.namespace = namespace
        self._api_client: Optional[client.ApiClient] = None
        self._custom_api: Optional[client.CustomObjectsApi] = None
        self._initialized = False
        self._init_lock = asyncio.Lock()

    async def _init_client(self) -> bool:
        """Initialize the Kubernetes async client."""
        if not K8S_ASYNC_AVAILABLE:
            logger.error('kubernetes_asyncio not available')
            return False

        if self._initialized:
            return True

        async with self._init_lock:
            if self._initialized:
                return True

            try:
                # Try in-cluster config first
                try:
                    config.load_incluster_config()
                    logger.info('Loaded in-cluster Kubernetes config')
                except config.ConfigException:
                    # Fall back to kubeconfig
                    kubeconfig_path = os.environ.get(
                        'KUBECONFIG', os.path.expanduser('~/.kube/config')
                    )
                    await config.load_kube_config(config_file=kubeconfig_path)
                    logger.info(f'Loaded kubeconfig from {kubeconfig_path}')

                self._api_client = client.ApiClient()
                self._custom_api = client.CustomObjectsApi(self._api_client)
                self._initialized = True

                return True

            except Exception as e:
                logger.error(f'Failed to initialize Kubernetes client: {e}')
                return False

    async def delete_session_worker(self, session_id: str) -> bool:
        """
        Delete a session's Knative Service and Trigger.

        Args:
            session_id: Session identifier

        Returns:
            True if deletion succeeded (or resources didn't exist)
        """
        if not KNATIVE_ENABLED:
            logger.warning('Knative spawning is disabled')
            return False

        if not await self._init_client():
            logger.error('Kubernetes client initialization failed')
            return False

        service_name = f'codetether-session-{session_id}'
        trigger_name = f'trigger-session-{session_id}'

        logger.info(f'Deleting Knative worker for session {session_id}')

        trigger_deleted = await self._delete_trigger(trigger_name)
        service_deleted = await self._delete_service(service_name)

        return trigger_deleted and service_deleted

    async def _delete_service(self, service_name: str) -> bool:
        """Delete a Knative Service."""
        try:
            await self._custom_api.delete_namespaced_custom_object(
                group='serving.knative.dev',
                version='v1',
                namespace=self.namespace,
                plural='services',
                name=service_name,
            )
            logger.info(f'Deleted Knative Service: {service_name}')
            return True
        except ApiException as e:
            if e.status == 404:
                logger.info(
                    f'Knative Service {service_name} not found (already deleted)'
                )
                return True
            logger.error(
                f'Failed to delete Knative Service {service_name}: {e}'
            )
            return False

    async def _delete_trigger(self, trigger_name: str) -> bool:
        """Delete a Knative Trigger."""
        try:
            await self._custom_api.delete_namespaced_custom_object(
                group='eventing.knative.dev',
                version='v1',
                namespace=self.namespace,
                plural='triggers',
                name=trigger_name,
            )
            logger.info(f'Deleted Knative Trigger: {trigger_name}')
            return True
        except ApiException as e:
            if e.status == 404:
                logger.info(
                    f'Knative Trigger {trigger_name} not found (already deleted)'
                )
                return True
            logger.error(
                f'Failed to delete Knative Trigger {trigger_name}: {e}'
            )
            return False

    async def get_worker_status(self, session_id: str) -> WorkerInfo:
        """
        Get the status of a session worker.

        Args:
            session_id: Session identifier

        Returns:
            WorkerInfo with current status
        """
        if not KNATIVE_ENABLED:
            return WorkerInfo(
                session_id=session_id,
                tenant_id='',
                codebase_id='',
                status=WorkerStatus.NOT_FOUND,
                error_message='Knative spawning is disabled',
            )

        if not await self._init_client():
            return WorkerInfo(
                session_id=session_id,
                tenant_id='',
                codebase_id='',
                status=WorkerStatus.FAILED,
                error_message='Kubernetes client initialization failed',
            )

        service_name = f'codetether-session-{session_id}'

        try:
            service = await self._custom_api.get_namespaced_custom_object(
                group='serving.knative.dev',
                version='v1',
                namespace=self.namespace,
                plural='services',
                name=service_name,
            )

            # Extract labels
            metadata = service.get('metadata', {})
            labels = metadata.get('labels', {})
            tenant_id = labels.get('codetether.run/tenant', '')
            codebase_id = labels.get('codetether.run/codebase', '')

            # Parse timestamps
            created_at = None
            if 'creationTimestamp' in metadata:
                created_at = datetime.fromisoformat(
                    metadata['creationTimestamp'].replace('Z', '+00:00')
                )

            # Determine status from conditions
            status_obj = service.get('status', {})
            conditions = status_obj.get('conditions', [])
            url = status_obj.get('url')

            # Check for ready condition
            ready_condition = next(
                (c for c in conditions if c.get('type') == 'Ready'), None
            )

            if ready_condition:
                if ready_condition.get('status') == 'True':
                    # Check if actually running or scaled to zero
                    # Knative services with 0 pods are still "Ready"
                    status = WorkerStatus.READY
                elif ready_condition.get('status') == 'False':
                    status = WorkerStatus.FAILED
                else:
                    status = WorkerStatus.PENDING
            else:
                status = WorkerStatus.CREATING

            return WorkerInfo(
                session_id=session_id,
                tenant_id=tenant_id,
                codebase_id=codebase_id,
                status=status,
                url=url,
                created_at=created_at,
            )

        except ApiException as e:
            if e.status == 404:
                return WorkerInfo(
                    session_id=session_id,
                    tenant_id='',
                    codebase_id='',
                    status=WorkerStatus.NOT_FOUND,
                )
            logger.error(f'Failed to get worker status: {e}')
            return WorkerInfo(
                session_id=session_id,
                tenant_id='',
                codebase_id='',
                status=WorkerStatus.FAILED,
                error_message=f'API error: {e.reason}',
            )

    async def list_session_workers(
        self,
        tenant_id: Optional[str] = None,
    ) -> List[WorkerInfo]:
        """
        List all session workers.

        Args:
            tenant_id: Filter by tenant (optional)

        Returns:
            List of WorkerInfo objects
        """
        if not KNATIVE_ENABLED:
            return []

        if not await self._init_client():
            return []

        try:
            # Build label selector
            label_selector = 'codetether.run/session'
            if tenant_id:
                label_selector = f'codetether.run/tenant={tenant_id}'

            services = await self._custom_api.list_namespaced_custom_object(
                group='serving.knative.dev',
                version='v1',
                namespace=self.namespace,
                plural='services',
                label_selector=label_selector,
            )

            workers = []
            for service in services.get('items', []):
                metadata = service.get('metadata', {})
                labels = metadata.get('labels', {})
                status_obj = service.get('status', {})

                # Extract session_id from name
                name = metadata.get('name', '')
                session_id = name.replace('codetether-session-', '')

                # Parse creation timestamp
                created_at = None
                if 'creationTimestamp' in metadata:
                    created_at = datetime.fromisoformat(
                        metadata['creationTimestamp'].replace('Z', '+00:00')
                    )

                # Determine status
                conditions = status_obj.get('conditions', [])
                ready_condition = next(
                    (c for c in conditions if c.get('type') == 'Ready'), None
                )

                if ready_condition and ready_condition.get('status') == 'True':
                    status = WorkerStatus.READY
                elif (
                    ready_condition and ready_condition.get('status') == 'False'
                ):
                    status = WorkerStatus.FAILED
                else:
                    status = WorkerStatus.PENDING

                workers.append(
                    WorkerInfo(
                        session_id=session_id,
                        tenant_id=labels.get('codetether.run/tenant', ''),
                        codebase_id=labels.get('codetether.run/codebase', ''),
                        status=status,
                        url=status_obj.get('url'),
                        created_at=created_at,
                    )
                )

            return workers

        except ApiException as e:
            logger.error(f'Failed to list session workers: {e}')
            return []

    async def close(self) -> None:
        """Close the Kubernetes client connection."""
        if self._api_client:
            await self._api_client.close()
            self._api_client = None
            self._custom_api = None
            self._initialized = False
            logger.info('Knative spawner client closed')


# Global spawner instance
knative_spawner = KnativeSpawner()


# Convenience functions
async def delete_session_worker(session_id: str) -> bool:
    """Delete a session's Knative worker."""
    return await knative_spawner.delete_session_worker(session_id)


async def get_worker_status(session_id: str) -> WorkerInfo:
    """Get the status of a session worker."""
    return await knative_spawner.get_worker_status(session_id)


async def list_session_workers(
    tenant_id: Optional[str] = None,
) -> List[WorkerInfo]:
    """List all session workers."""
    return await knative_spawner.list_session_workers(tenant_id=tenant_id)


# Public API
__all__ = [
    # Classes
    'KnativeSpawner',
    'WorkerStatus',
    'WorkerInfo',
    # Global instance
    'knative_spawner',
    # Convenience functions
    'delete_session_worker',
    'get_worker_status',
    'list_session_workers',
    # Configuration
    'KNATIVE_ENABLED',
    'KUBERNETES_NAMESPACE',
]
