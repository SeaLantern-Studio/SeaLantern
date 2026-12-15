-- 宿主在执行入口脚本前注入 sl。生命周期回调按需定义即可。
function on_load()
    sl.log.info(string.format("已加载 %s v%s", sl.plugin.name, sl.plugin.version))
end

function on_enable()
    sl.log.info("你好，SeaLantern！")
end

function on_disable()
    sl.log.info("已禁用 " .. sl.plugin.id)
end

function on_unload()
    sl.log.info("已卸载 " .. sl.plugin.id)
end
