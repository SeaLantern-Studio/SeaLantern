function on_enable()
    local history, err = sl.storage.get("history")
    if err then
        error("无法读取启停记录，" .. err.message)
    end
    if history then
        sl.log.info(string.format("已恢复 %d 条记录，上次事件为 %s", history.count, history.last))
    else
        history = { count = 0 }
    end

    local function record(event)
        local next_history = { count = history.count + 1, last = event.name }
        local saved, write_err = sl.storage.set("history", next_history)
        if not saved then
            sl.log.error("保存启停记录失败，" .. write_err.message)
            return
        end
        history = next_history
        sl.log.info(string.format("%s 第 %d 次状态变化，%s", event.server_id, history.count, event.name))
    end

    for _, name in ipairs({ "server.started", "server.stopped" }) do
        local subscribed, subscribe_err = sl.events.on(name, "survival", record)
        if not subscribed then
            error("订阅 " .. name .. " 失败，" .. subscribe_err.message)
        end
    end
end
