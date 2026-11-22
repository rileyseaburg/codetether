-- Compare every observed field before removing indexes. A new heartbeat or
-- registration wins over an old discovery scan, including a previously absent hash.
local count = tonumber(ARGV[3])
if redis.call('HLEN', KEYS[1]) ~= count then return 0 end
for i = 4, #ARGV, 2 do
    if redis.call('HGET', KEYS[1], ARGV[i]) ~= ARGV[i + 1] then return 0 end
end
local role = redis.call('HGET', KEYS[1], 'role')
if not role or role == '' then role = string.match(ARGV[1], '^([^:]*):') end
local index_kind = redis.call('TYPE', KEYS[2]).ok
if index_kind ~= 'none' and index_kind ~= 'set' then
    return redis.error_reply('WRONGTYPE registry index is not a set')
end
if role and role ~= '' then
    local role_kind = redis.call('TYPE', 'agents:role:' .. role).ok
    if role_kind ~= 'none' and role_kind ~= 'set' then
        return redis.error_reply('WRONGTYPE role index is not a set')
    end
end
redis.call('SREM', KEYS[2], ARGV[1])
if role and role ~= '' then redis.call('SREM', 'agents:role:' .. role, ARGV[1]) end
redis.call('HSET', KEYS[1], 'status', 'stale', 'stale_at', ARGV[2])
return 1
