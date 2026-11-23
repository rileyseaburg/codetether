"""Remaining legacy LiveKit bridge regressions (HTTP voice routes are Rust)."""
from unittest.mock import AsyncMock, Mock
import pytest
from livekit import api
from a2a_server.livekit_bridge import LiveKitBridge


@pytest.mark.asyncio
async def test_bridge_serializes_sdk_participant_response():
    fake = Mock()
    fake.livekit_api.room.list_participants = AsyncMock(
        return_value=api.ListParticipantsResponse(
            participants=[
                api.ParticipantInfo(
                    identity='worker',
                    kind=api.ParticipantInfo.AGENT,
                    attributes={'lk.agent.state': 'thinking'},
                ),
                api.ParticipantInfo(
                    identity='browser',
                    kind=api.ParticipantInfo.STANDARD,
                    attributes={'lk.agent.state': 'speaking'},
                ),
            ]
        )
    )
    result = await LiveKitBridge.list_participants(fake, 'room', strict=True)
    assert [(p['kind'], p['attributes']) for p in result] == [
        ('agent', {'lk.agent.state': 'thinking'}),
        ('standard', {'lk.agent.state': 'speaking'}),
    ]
    request = fake.livekit_api.room.list_participants.call_args.args[0]
    assert request.room == 'room'



@pytest.mark.asyncio
async def test_bridge_participant_outage_and_empty_room_are_distinct():
    fake = Mock()
    fake.livekit_api.room.list_participants = AsyncMock(
        side_effect=RuntimeError('participant service offline')
    )
    with pytest.raises(RuntimeError, match='participant service offline'):
        await LiveKitBridge.list_participants(fake, 'room', strict=True)
    assert await LiveKitBridge.list_participants(fake, 'room') == []
    fake.livekit_api.room.list_participants.side_effect = None
    fake.livekit_api.room.list_participants.return_value = (
        api.ListParticipantsResponse()
    )
    assert (
        await LiveKitBridge.list_participants(fake, 'room', strict=True) == []
    )



@pytest.mark.asyncio
async def test_bridge_strict_lookup_distinguishes_outage_from_absence():
    fake = Mock(livekit_api=Mock(room=Mock(list_rooms=AsyncMock())))
    fake.livekit_api.room.list_rooms.side_effect = RuntimeError(
        'service outage'
    )
    with pytest.raises(RuntimeError, match='service outage'):
        await LiveKitBridge.get_room_info(fake, 'room', strict=True)
    # Existing non-voice callers retain the best-effort compatibility contract.
    assert await LiveKitBridge.get_room_info(fake, 'room') is None
    fake.livekit_api.room.list_rooms.side_effect = None
    fake.livekit_api.room.list_rooms.return_value = Mock(rooms=[])
    assert await LiveKitBridge.get_room_info(fake, 'room', strict=True) is None
