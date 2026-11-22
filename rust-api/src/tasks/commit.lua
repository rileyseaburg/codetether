-- Atomic compare-and-save/delete. Domain lifecycle rules are evaluated in Rust.
-- KEYS: task hash, all-task set, old-status set, new-status set.
-- ARGV: mode, id, expected field count (-1 means absent), expected pairs,
--       new field count, new pairs. Payloads are never decoded as Lua JSON.
local expected = tonumber(ARGV[3])
local cursor = 4
if expected == -1 then
    if redis.call('EXISTS', KEYS[1]) ~= 0 then return 0 end
else
    if redis.call('HLEN', KEYS[1]) ~= expected then return 0 end
    for i = 1, expected do
        if redis.call('HGET', KEYS[1], ARGV[cursor]) ~= ARGV[cursor + 1] then return 0 end
        cursor = cursor + 2
    end
end
-- Redis scripts do not roll back runtime errors: check types before writing.
for i = 2, 4 do
    local kind = redis.call('TYPE', KEYS[i]).ok
    if kind ~= 'none' and kind ~= 'set' then
        return redis.error_reply('WRONGTYPE task index is not a set')
    end
end
if ARGV[1] == 'delete' then
    redis.call('DEL', KEYS[1])
    redis.call('SREM', KEYS[2], ARGV[2])
    redis.call('SREM', KEYS[3], ARGV[2])
    return 1
end
local count = tonumber(ARGV[cursor])
cursor = cursor + 1
for i = 1, count do
    redis.call('HSET', KEYS[1], ARGV[cursor], ARGV[cursor + 1])
    cursor = cursor + 2
end
redis.call('SADD', KEYS[2], ARGV[2])
redis.call('SREM', KEYS[3], ARGV[2])
redis.call('SADD', KEYS[4], ARGV[2])
return redis.call('HGETALL', KEYS[1])
