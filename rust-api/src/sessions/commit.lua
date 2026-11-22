-- KEYS: session, previous token index, new token index.
-- ARGV: id, expected-present, expected JSON, new JSON (empty for delete), ttl.
local current = redis.call('GET', KEYS[1])
if ARGV[2] == '0' then
    if current then return 0 end
elseif current ~= ARGV[3] then return 0 end
-- Validate index types before any writes; Redis scripts do not roll back errors.
local previous = redis.call('GET', KEYS[2])
local next_owner = redis.call('GET', KEYS[3])
if ARGV[4] ~= '' and next_owner and next_owner ~= ARGV[1] then return -1 end
if ARGV[4] == '' then
    redis.call('DEL', KEYS[1])
else
    redis.call('SET', KEYS[1], ARGV[4], 'EX', ARGV[5])
    redis.call('SET', KEYS[3], ARGV[1], 'EX', ARGV[5])
end
if previous == ARGV[1] and (ARGV[4] == '' or KEYS[2] ~= KEYS[3]) then redis.call('DEL', KEYS[2]) end
return 1
