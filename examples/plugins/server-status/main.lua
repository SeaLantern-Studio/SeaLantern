local states = {
    starting = "启动中",
    running = "运行中",
    stopping = "停止中",
    stopped = "已停止",
}

function on_enable()
    local id = assert(sl.server.selected_id(), "请先选择服务器")
    local instance = #id <= 1024 and id or id:sub(1, utf8.offset(id, 251) - 1) .. "…"
    local function refresh()
        local status, err = sl.server.status(id)
        if not status then
            assert(sl.ui.update({ instance = instance, state = "读取失败" }))
            if err.code == "denied" then
                sl.log.warn(string.format("无权读取 %s 的状态（%s）", id, err.reason))
            else
                sl.log.error(string.format("读取 %s 失败，%s", id, err.message))
            end
            return
        end

        assert(sl.ui.update({ instance = instance, state = states[status.state] or "未知" }))
        local message = string.format("%s 当前状态为 %s", id, status.state)
        if status.uptime_secs then
            message = message .. string.format("，已运行 %d 秒", status.uptime_secs)
        end
        sl.log.info(message)
    end

    assert(sl.ui.on("refresh", refresh))
    refresh()
end
