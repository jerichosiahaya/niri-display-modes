--!nonstrict
local binary = noctalia.expandPath("~/.local/bin/niri-display-modes")
local busy = false
local last = { ok = false, error = "Connecting to display controller…", outputs = {} }

local function publish(value)
    last = value
    noctalia.state.set("status", value)
end

local function execute(args, action)
    if busy or not binary then return end
    busy = true
    local argv = { binary }
    for _, arg in ipairs(args) do table.insert(argv, arg) end
    local started = noctalia.runAsync(argv, function(result)
        busy = false
        local ok, data = pcall(noctalia.json.decode, result.stdout or "")
        if not ok or type(data) ~= "table" then
            data = { ok = false, error = "Display controller did not respond", outputs = {} }
        end
        if data.ok == false and action then
            noctalia.notifyError("Display modes", data.error or "Could not change display mode")
        end
        publish(data)
        if action and data.ok == false then update() end
    end)
    if not started then
        busy = false
        publish({ ok = false, error = "Could not start display controller client", outputs = {} })
    end
end

function update()
    execute({ "status" }, false)
end

function onOutputsChanged()
    update()
end

noctalia.state.watch("request", function(request)
    if type(request) ~= "table" or request.action ~= "select" then return end
    if type(request.mode) ~= "string" or type(request.target) ~= "string" then return end
    if busy then
        noctalia.notifyError("Display modes", "A display operation is already in progress")
        return
    end
    execute({ "select", request.mode, request.target }, true)
end)

noctalia.setUpdateInterval(3000)
publish(last)
update()
