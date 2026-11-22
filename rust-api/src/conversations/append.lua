-- One-key compare-and-set. Zero is a known conflict, never an uncertain write.
local current = redis.call('GET', KEYS[1])
if ARGV[1] == '0' then
    if current then return 0 end
elseif current ~= ARGV[2] then return 0 end
-- Match legacy append persistence: SET without expiry.
redis.call('SET', KEYS[1], ARGV[3])
return 1
