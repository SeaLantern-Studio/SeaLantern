function on_enable()
    local result, err = sl.market.search({
        source = "Modrinth",
        query = "paper",
        page = 1,
        page_size = 3,
    })
    if not result then
        sl.log.warn("市场搜索失败，" .. err.message)
        return
    end

    sl.log.info(string.format("共找到 %d 项资源，本页显示 %d 项", result.total, #result.resources))
    for _, item in ipairs(result.resources) do
        sl.log.info(string.format("%s（%s）", item.name, item.id))
    end
end
