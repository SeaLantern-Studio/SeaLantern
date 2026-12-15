---@meta

-- 供 LuaLS 补全使用。运行时由宿主注入 sl，无需加载此文件。

---@class SLPlugin
---@field id string
---@field name string
---@field version string
---@field api_version integer

---@class SLLog
---@field debug fun(message: string)
---@field info fun(message: string)
---@field warn fun(message: string)
---@field error fun(message: string)

---@class SLError
---@field code 'denied'|'invalid_request'|'unavailable'|'failed'
---@field reason? string 仅在权限被拒绝时提供的策略原因。
---@field message string

---@class SLServerSnapshot
---@field instance_id string
---@field state 'starting'|'running'|'stopping'|'stopped'
---@field pid? integer
---@field uptime_secs? integer
---@field error_message? string

---@alias SLMarketSource 'Modrinth'|'Spiget'

---@class SLMarketSearch
---@field source SLMarketSource
---@field query string
---@field page? integer 从 1 开始。
---@field page_size? integer 每页 1 至 100 项。

---@class SLMarketResource
---@field id string
---@field name string
---@field description string
---@field download_count integer
---@field version_count integer
---@field source SLMarketSource

---@class SLMarketResult
---@field resources SLMarketResource[]
---@field total integer
---@field offset integer
---@field limit integer

---@class SeaLantern
---@field plugin SLPlugin
---@field log SLLog
sl = { server = {}, market = {} }

---列出清单为 server.status.read 声明的实例，实际授权在读取时检查。
---@return string[]
function sl.server.declared_ids() end

---@param id string
---@return SLServerSnapshot? status
---@return SLError? err
function sl.server.status(id) end

---@param request SLMarketSearch
---@return SLMarketResult? result
---@return SLError? err
function sl.market.search(request) end
