local function check(ok, err)
    if not ok then
        error(err.message)
    end
end

function on_enable()
    local history, err = sl.storage.get("history")
    if err then
        error("无法读取启停记录，" .. err.message)
    end
    if history and history.last then
        sl.log.info(string.format("已恢复 %d 条记录，上次事件为 %s", history.count, history.last))
    end
    history = history or { count = 0 }
    history.paused = history.paused or false
    local detailed = false
    local labels = { ["server.started"] = "已启动", ["server.stopped"] = "已停止" }

    local function render()
        local last = labels[history.last] or "暂无记录"
        local summary = last
        if detailed then
            local mode = history.paused and "已暂停记录" or "记录中"
            summary = string.format("%s · 累计 %d 次 · %s", last, history.count, mode)
        end
        check(sl.ui.update({
            count = history.count,
            last = last,
            paused = history.paused,
            summary = summary,
        }))
    end

    local function save(next_history)
        check(sl.storage.set("history", next_history))
        history = next_history
        render()
    end

    -- 简略与详细视图仅在当前会话生效，暂停设置随记录一起保存。
    check(sl.ui.on("toggle_detail", function()
        detailed = not detailed
        render()
    end))
    check(sl.ui.on("set_paused", function(paused)
        save({ count = history.count, last = history.last, paused = paused })
    end))
    render()

    local function record(event)
        if history.paused then
            return
        end
        save({ count = history.count + 1, last = event.name, paused = false })
        sl.log.info(string.format("%s 第 %d 次状态变化，%s", event.server_id, history.count, event.name))
    end

    for _, name in ipairs({ "server.started", "server.stopped" }) do
        check(sl.events.on(name, "survival", record))
    end
end
