local function report_status(id)
    local status, err = sl.server.status(id)
    if not status then
        if err.code == "denied" then
            sl.log.warn(string.format("无权读取 %s 的状态（%s）", id, err.reason))
        else
            sl.log.error(string.format("读取 %s 失败，%s", id, err.message))
        end
        return
    end

    local message = string.format("%s 当前状态为 %s", id, status.state)
    if status.uptime_secs then
        message = message .. string.format("，已运行 %d 秒", status.uptime_secs)
    end
    sl.log.info(message)
end

function on_enable()
    -- 清单中的每个实例都需要用户单独授权，逐个处理读取结果。
    for _, id in ipairs(sl.server.declared_ids()) do
        report_status(id)
    end
end
