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

---@alias SLServerEventName 'server.started'|'server.stopped'

---@class SLServerEvent
---@field name SLServerEventName
---@field server_id string

---@class SeaLantern
---@field plugin SLPlugin
---@field log SLLog
sl = { server = {}, market = {}, events = {}, storage = {}, ui = {} }

---更新 manifest.ui 中 bind 声明的字段。
---@param fields table<string, string|number|boolean>
---@return boolean? ok
---@return SLError? err
function sl.ui.update(fields) end

---注册面板操作。按钮传入 nil，开关传入目标布尔值。
---@param action string
---@param callback fun(value: boolean?)
---@return boolean? ok
---@return SLError? err
function sl.ui.on(action, callback) end

---返回本次启用时宿主为动态服务器能力绑定的实例 ID，未绑定时返回 nil。
---@return string? id
function sl.server.selected_id() end

---仅列出清单为 server.status.read 静态声明的实例。动态选服请使用 selected_id。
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

---同一实例同一事件只保留最后一个回调。禁用后需要重新订阅。
---@param name SLServerEventName
---@param id string
---@param callback fun(event: SLServerEvent)
---@return boolean? subscribed
---@return SLError? err
function sl.events.on(name, id, callback) end

---@param name SLServerEventName
---@param id string
---@return boolean? ok
---@return SLError? err
function sl.events.off(name, id) end

---键不存在时返回 nil, nil。
---@param key string
---@return any value
---@return SLError? err
function sl.storage.get(key) end

---@param key string
---@param value string|boolean|number|table
---@return boolean? saved
---@return SLError? err
function sl.storage.set(key, value) end

---@param key string
---@return boolean? ok
---@return SLError? err
function sl.storage.remove(key) end

---@return string[]? keys
---@return SLError? err
function sl.storage.keys() end
