--!strict
-- Window command & shortcut to open or focus the TeamLoom Cockpit inside Tern.

local KIND = "teamloom.cockpit"

local function open_cockpit(cx: WindowCx)
	for _, pane in cx.session:panes() do
		if string.sub(pane.title, 1, #"TeamLoom") == "TeamLoom" then
			cx.layout:focus(pane.pane)
			return
		end
	end
	if cx:new_block(KIND, nil, "beside") == nil then
		cx:toast("error", "TeamLoom plugin is not loaded on this host", "Run `tern plugin link` on this host.")
	end
end

tern.command({
	id = "open",
	title = "Open TeamLoom Cockpit",
	icon = "merge",
	run = open_cockpit,
})

tern.bind("alt+shift+cmd+l", "plugin.teamloom.open")
