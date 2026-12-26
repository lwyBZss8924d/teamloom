--!strict
-- Native Tern Cockpit Block for teamloom.
-- Displays multi-host swarm daemon seats, Duplex A2A telemetry, Kanban progress, and PR Circuit Breakers.

local ui = tern.ui
local POLL_MS = 15 * 1000
local CMD_TIMEOUT_MS = 10 * 1000

type State = {
	cx: BlockCx,
	data: any?,
	problem: string?,
	loading: boolean,
	fetched: number?,
	timer: TimerHandle?,
}

local running: { [number]: State } = {}

local function retire(state: State)
	if running[state.cx.pane] == state then
		running[state.cx.pane] = nil
	end
	if state.timer then
		state.timer:cancel()
		state.timer = nil
	end
	state.loading = false
	state.data = nil
	state.problem = nil
	state.fetched = nil
end

local function refresh(state: State)
	if state.loading or running[state.cx.pane] ~= state then
		return
	end
	state.loading = true
	local ok = pcall(function()
		tern.process.run(
			{ "teamloom", "board", "view" },
			{
				timeout_ms = CMD_TIMEOUT_MS,
				env = { NO_COLOR = "1" },
			},
			function(result: ProcessResult, _)
				if running[state.cx.pane] ~= state then
					return
				end
				state.loading = false
				if result.status == 0 and result.stdout and #result.stdout > 0 then
					local parsedOk, decoded = pcall(function()
						return tern.json.decode(result.stdout)
					end)
					if parsedOk and type(decoded) == "table" then
						state.data = decoded
						state.problem = nil
						state.fetched = os.time()
					else
						state.problem = "Invalid JSON from teamloom board view"
					end
				else
					state.problem = if result.timed_out
						then "Timed out running teamloom board view"
						else ("teamloom board view exited " .. tostring(result.status))
				end
				state.cx:render()
			end
		)
	end)
	if not ok then
		state.loading = false
		state.problem = "Cannot run teamloom board view"
		state.cx:render()
	end
end

local function poll(state: State)
	state.timer = tern.timer(POLL_MS, function()
		if running[state.cx.pane] ~= state then
			return
		end
		state.timer = nil
		refresh(state)
		poll(state)
	end)
end

local function rich(parts: { Span | string }): Node
	return ui.text(parts)
end

local function main_view(state: State): Node
	local d = state.data
	if not d then
		if state.problem then
			return ui.col({ ui.lines({ rich({ ui.span(state.problem, "warning") }) }) })
		end
		return ui.progress(nil, "Querying teamloom board view…")
	end

	local rows: { Node } = {}
	local teams = if type(d.teams) == "table" then d.teams else {}
	local circuits = if type(d.pr_circuits) == "table" then d.pr_circuits else {}

	table.insert(
		rows,
		rich({
			ui.span("teamloom ", "strong"),
			ui.span("epoch=" .. tostring(d.leader_epoch or "?") .. "  ", "muted"),
			ui.span("seats=" .. tostring(#teams) .. "  ", "strong"),
			ui.span(
				"a2a=" .. tostring(d.total_a2a_messages or 0) .. " (" .. tostring(d.unread_a2a_messages or 0) .. " unread)  ",
				"muted"
			),
			ui.span("points=" .. tostring(d.project_points or 0), "strong"),
		})
	)

	if type(d.retro) == "table" and type(d.retro.overall) == "table" then
		local w = d.retro.overall
		table.insert(rows, rich({
			ui.span("Merged " .. tostring(w.merged) .. "  ", "strong"),
			ui.span("conforming " .. tostring(w.conforming) .. "  both reviews " .. tostring(w.four_eye_pass), "muted"),
		}))
	end

	table.insert(rows, rich({ ui.span("--- PR Gate-Loop Circuits ---", "muted") }))
	if #circuits == 0 then
		table.insert(rows, rich({ ui.span("  No PR circuits tracked.", "dim") }))
	else
		for _, c in circuits do
			table.insert(
				rows,
				rich({
					ui.span("  PR #" .. tostring(c.pr_number) .. " ", "strong"),
					ui.span(
						"[" .. tostring(c.status) .. " obj=" .. tostring(c.objection_count) .. "/" .. tostring(c.max_objections) .. "] ",
						"muted"
					),
					ui.span(
						"ci=" .. tostring(c.ci_state) .. " ver=" .. tostring(c.verifier_verdict) .. " deliv=" .. tostring(c.delivery_verdict),
						"dim"
					),
				})
			)
		end
	end

	table.insert(rows, rich({ ui.span("--- Daemon Seats ---", "muted") }))
	for _, t in teams do
		table.insert(
			rows,
			rich({
				ui.span("  [" .. tostring(t.role) .. "] ", "strong"),
				ui.span(tostring(t.team_name) .. " ", "strong"),
				ui.span("(" .. tostring(t.host) .. "/" .. tostring(t.client) .. ") ", "muted"),
				ui.span("state=" .. tostring(t.state), "dim"),
			})
		)
	end

	return ui.col({ ui.lines(rows) })
end

local function dock_view(state: State): Node
	local parts: { Span | string } = {
		ui.span("r refresh", "dim"),
	}
	if state.loading then
		table.insert(parts, ui.span("  refreshing…", "muted"))
	elseif state.fetched then
		table.insert(parts, ui.span("  updated " .. os.date("%H:%M:%S", state.fetched), "muted"))
	end
	if state.problem then
		table.insert(parts, ui.span("  " .. state.problem, "warning"))
	end
	return ui.col({ ui.lines({ ui.text(parts) }) })
end

tern.block.define("cockpit", {
	init = function(cx: BlockCx, _args: { string }, _saved: any): State
		local prev = running[cx.pane]
		if prev then
			retire(prev)
		end
		local state: State = {
			cx = cx,
			data = nil,
			problem = nil,
			loading = false,
			fetched = nil,
			timer = nil,
		}
		running[cx.pane] = state
		refresh(state)
		poll(state)
		return state
	end,

	unmount = function(state: State, _cx: BlockCx)
		retire(state)
	end,

	title = function(state: State): string?
		if state.data and type(state.data.teams) == "table" then
			return "TeamLoom (" .. tostring(#state.data.teams) .. " seats)"
		end
		return "TeamLoom"
	end,

	view = function(state: State, _cx: BlockCx): BlockView
		return {
			main = main_view(state),
			dock = dock_view(state),
		}
	end,

	key = function(state: State, key: Key, _cx: BlockCx): boolean?
		if key.ctrl or key.alt or key.meta then
			return false
		end
		local k = key.text or key.name
		if k == "r" then
			refresh(state)
			return true
		end
		return false
	end,
})
