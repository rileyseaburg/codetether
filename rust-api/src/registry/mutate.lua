-- Standalone Redis: dynamic role-index keys share the legacy namespace.
-- Scripts serialize mutation with heartbeats; errors do not imply rollback.
local kind = redis.call('TYPE', KEYS[1]).ok
if kind ~= 'none' and kind ~= 'hash' then
    return redis.error_reply('WRONGTYPE agent record is not a hash')
end
if ARGV[1] == 'heartbeat' then
    if kind == 'none' then return 0 end
    redis.call('HSET', KEYS[1], 'last_seen', ARGV[3])
    return 1
end
local index_kind = redis.call('TYPE', KEYS[2]).ok
if index_kind ~= 'none' and index_kind ~= 'set' then
    return redis.error_reply('WRONGTYPE agent index is not a set')
end
local old_role = redis.call('HGET', KEYS[1], 'role')
local new_role = old_role
for i = 6, #ARGV, 2 do
    if ARGV[i] == 'role' then new_role = ARGV[i + 1] end
end
for _, role in pairs({old_role, new_role}) do
    if role and role ~= '' then
        local role_kind = redis.call('TYPE', 'agents:role:' .. role).ok
        if role_kind ~= 'none' and role_kind ~= 'set' then
            return redis.error_reply('WRONGTYPE role index is not a set')
        end
    end
end
if old_role and old_role ~= '' and (ARGV[1] == 'unregister' or old_role ~= new_role) then
    redis.call('SREM', 'agents:role:' .. old_role, ARGV[2])
end
if ARGV[1] == 'register' then
    for i = 6, #ARGV, 2 do redis.call('HSET', KEYS[1], ARGV[i], ARGV[i + 1]) end
    redis.call('SADD', KEYS[2], ARGV[2])
    if new_role and new_role ~= '' then redis.call('SADD', 'agents:role:' .. new_role, ARGV[2]) end
else
    redis.call('HSET', KEYS[1], 'status', 'inactive')
    redis.call('SREM', KEYS[2], ARGV[2])
end
redis.call('PUBLISH', 'events', ARGV[5])
redis.call('PUBLISH', 'events:' .. ARGV[4], ARGV[5])
return 1
