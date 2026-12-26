-- Drives src/tab_editor.lua in headless Neovim against a stand-in for the
-- herdr-jiyuu binary. Run with: just test-editor
local root = vim.fn.getcwd()
-- An editor that closes by accident must fail the run, not end it early.
local finished = false
vim.api.nvim_create_autocmd("VimLeavePre", { callback = function()
    if not finished then
        io.stderr:write("FAIL Neovim closed before the tests finished\n")
        os.exit(1)
    end
end })
local dir = vim.fn.tempname()
vim.fn.mkdir(dir, "p")

local function tab(id, label, panes, focused)
    local list = {}
    for _, pane in ipairs(panes) do
        list[#list + 1] = { pane_id = pane, kind = "codex", title = "chat " .. pane, status = "idle", status_icon = "." }
    end
    return { tab_id = id, workspace_id = "w", label = label, focused = focused or false, pane_count = #panes,
        agent_status = "idle", agent_count = #panes, status_icon = ".", panes = list }
end
local list = {
    { workspace_id = "w1", label = "human", tabs = { tab("t1", "0-a", { "p1" }), tab("t2", "1-b", { "p2", "p3" }, true), tab("t3", "2-c", { "p4" }) } },
    { workspace_id = "w2", label = "robots", tabs = { tab("t4", "0-d", { "p5" }) } },
}
local function write(name, text)
    local file = assert(io.open(dir .. "/" .. name, "w"))
    file:write(text)
    file:close()
end
write("list.json", vim.json.encode(list))
write("report.json", '{"moved":1,"closed":0,"forced":0,"error":null}')
write("status.json", vim.json.encode({
    { pane_id = "p2", chat = { terminal_id = "term1" }, kind = "claude", title = "a chat", status = "working", status_icon = "↻" },
    { pane_id = "p3", chat = { terminal_id = "term2" }, kind = "shell", title = "~/boku", status = "", status_icon = "", running = "npm" },
}))
-- Answer the closing prompt, and keep what it said.
local asked, answer
vim.fn.confirm = function(message)
    asked = message
    return answer
end
write("bin", '#!/bin/sh\nd=$(dirname "$0")\ncase "$*" in *--apply*) cat > "$d/save.json"; cat "$d/report.json";; *pane-status*) echo "$*" > "$d/asked"; cat "$d/status.json";; *) cat "$d/list.json";; esac\n')
vim.fn.setfperm(dir .. "/bin", "rwxr-xr-x")
vim.env.HERDR_JIYUU_BIN = dir .. "/bin"
vim.env.HERDR_JIYUU_SOCKET, vim.env.HERDR_JIYUU_TAB, vim.env.HERDR_JIYUU_PANE = "s", "t2", "p2"
vim.env.HERDR_JIYUU_MACHINE, vim.env.HERDR_JIYUU_NORD = "Local", "0"

local function keys(text)
    vim.api.nvim_feedkeys(vim.keycode(text), "xt", false)
end
-- The buffer as ids, such as "w1 t1 p1".
local function ids()
    return table.concat(vim.tbl_map(function(row)
        return row:match("\t(.*)$")
    end, vim.api.nvim_buf_get_lines(0, 0, -1, false)), " ")
end
local function go(id)
    vim.fn.search("\\t" .. id .. "$", "w")
end
local function closed(id)
    go(id)
    return vim.fn.foldclosed(".") ~= -1
end
local start = "w1 t1 p1 t2 p2 p3 t3 p4 w2 t4 p5"
local failures = 0
local function test(name, run)
    vim.cmd("enew!")
    asked, answer = nil, 2
    dofile(root .. "/src/tab_editor.lua")
    local ok, message = pcall(run)
    if not ok then
        failures = failures + 1
    end
    print((ok and "ok   " or "FAIL ") .. name .. (ok and "" or ": " .. message) .. "\n")
end
local function same(actual, expected)
    if actual ~= expected then
        error("\n  want " .. tostring(expected) .. "\n  got  " .. tostring(actual), 0)
    end
end
local function refused(pattern)
    os.remove(dir .. "/save.json")
    vim.cmd("messages clear")
    pcall(vim.cmd, "wq") -- Still running afterwards means :wq stayed open.
    local message = vim.fn.execute("messages")
    assert(message:find(pattern) and vim.bo.modified, "expected refusal '" .. pattern .. "', got " .. message)
    assert(not message:find("traceback"), message)
    assert(vim.fn.filereadable(dir .. "/save.json") == 0, "a refused save reached Herdr")
end

test("opens collapsed on the focused tab with labeled headings", function()
    same(ids(), start)
    same(vim.fn.getline(1), " w1=human, machine=Local\tw1")
    assert(vim.fn.getline("."):find("\tt2$"))
    assert(closed("t1") and closed("t2") and closed("t4"))
end)
test("Enter toggles panes, from a pane row too", function()
    go("t2") keys("<CR>")
    assert(not closed("t2") and closed("t1"))
    go("p3") keys("<CR>")
    assert(closed("t2"))
end)
test("n opens a tab for a pane match, not for its own row", function()
    vim.fn.setreg("/", "2-c\\|chat p3")
    keys("gg") keys("n")
    assert(vim.fn.getline("."):find("\tp3$") and not closed("t2"))
    go("p3") keys("n")
    assert(vim.fn.getline("."):find("\tt3$") and closed("t3"))
end)
test("J moves a pane into the next tab and opens it", function()
    go("t2") keys("<CR>") go("p3") keys("J")
    same(ids(), "w1 t1 p1 t2 p2 t3 p3 p4 w2 t4 p5")
    assert(vim.fn.getline("."):find("\tp3$"))
    assert(not closed("t3") and not closed("t2") and closed("t1"))
end)
test("K moves a pane back through tabs", function()
    go("t2") keys("<CR>") go("p2") keys("K")
    same(ids(), "w1 t1 p1 p2 t2 p3 t3 p4 w2 t4 p5")
    keys("K")
    same(ids(), "w1 t1 p2 p1 t2 p3 t3 p4 w2 t4 p5")
    keys("KK")
    same(ids(), "w1 t1 p2 p1 t2 p3 t3 p4 w2 t4 p5")
end)
test("panes cross workspaces both ways", function()
    go("t3") keys("<CR>") go("p4") keys("J")
    same(ids(), "w1 t1 p1 t2 p2 p3 t3 w2 t4 p4 p5")
    keys("K")
    same(ids(), start)
end)
test("J and K move a tab with its panes, open or closed", function()
    go("t2") keys("J")
    same(ids(), "w1 t1 p1 t3 p4 t2 p2 p3 w2 t4 p5")
    keys("J")
    same(ids(), "w1 t1 p1 t3 p4 w2 t2 p2 p3 t4 p5")
    assert(closed("t2"))
    go("t2") keys("<CR>KK")
    same(ids(), start)
    assert(not closed("t2"))
    go("t1") keys("K")
    same(ids(), start)
end)
test("selections move panes or tabs", function()
    go("t2") keys("<CR>") go("p2") keys("VjJ")
    same(ids(), "w1 t1 p1 t2 t3 p2 p3 p4 w2 t4 p5")
    keys("K<Esc>")
    same(ids(), start)
    go("t1") keys("Vj") keys("J<Esc>")
    same(ids(), "w1 t3 p4 t1 p1 t2 p2 p3 w2 t4 p5")
end)
test("a selection of panes and other tabs stays put", function()
    go("t2") keys("<CR>") go("p3") keys("VjJ<Esc>")
    same(ids(), start)
end)
test("dd, p, and undo work on folded tabs and on panes", function()
    go("t2") keys("dd")
    same(ids(), "w1 t1 p1 t3 p4 w2 t4 p5")
    go("t4") keys("p")
    same(ids(), "w1 t1 p1 t3 p4 w2 t4 p5 t2 p2 p3")
    keys("uu")
    same(ids(), start)
    go("t2") keys("zo") go("p3") keys("dd") go("t1") keys("p")
    same(ids(), "w1 t1 p1 p3 t2 p2 t3 p4 w2 t4 p5")
end)
test("one undo reverses one move", function()
    go("t2") keys("<CR>") go("p3") keys("J") keys("u")
    same(ids(), start)
end)
test("saves the arrangement, then reloads", function()
    go("t2") keys("<CR>") go("p3") keys("J")
    vim.cmd("write")
    local save = vim.json.decode(table.concat(vim.fn.readfile(dir .. "/save.json")))
    same(vim.inspect(save.original[1].tabs[2].pane_ids), vim.inspect({ "p2", "p3" }))
    same(vim.inspect(save.desired[1].tabs[3]), vim.inspect({ tab_id = "t3", pane_ids = { "p3", "p4" } }))
    same(ids(), start)
    assert(not vim.bo.modified and vim.fn.getline("."):find("\tp3$") and not closed("t2"))
end)
test("marks a tab that will close", function()
    go("t1") keys("<CR>") go("p1") keys("J")
    local found = vim.tbl_filter(function(mark)
        return mark[4].virt_text_pos ~= "overlay"
    end, vim.api.nvim_buf_get_extmarks(0, vim.api.nvim_create_namespace("herdr"), 0, -1, { details = true }))
    same(found[1][4].virt_text[1][1], "closes on save")
    same(found[2][4].virt_text[1][1], "→ 3 panes")
end)
test("shows what will change on a collapsed tab", function()
    go("t2") keys("<CR>") go("p3") keys("dd") go("t1") keys("p")
    assert(closed("t1"))
    vim.cmd("redraw!")
    local row, text = vim.fn.screenpos(0, vim.fn.line("."), 1).row, ""
    for column = 1, vim.o.columns do
        text = text .. vim.fn.screenstring(row, column)
    end
    assert(text:find("1 pane .*→ 2 panes"), text)
end)
-- Overlay marks, as "id:branch".
local function branches()
    local out = {}
    for _, mark in ipairs(vim.api.nvim_buf_get_extmarks(0, vim.api.nvim_create_namespace("herdr"), 0, -1, { details = true })) do
        if mark[4].virt_text_pos == "overlay" then
            out[#out + 1] = vim.fn.getline(mark[2] + 1):match("\t(.*)$") .. mark[4].virt_text[1][1]
        end
    end
    return table.concat(out, " ")
end
local function redraw_marks()
    vim.cmd("doautocmd TextChanged")
end
test("draws branches that follow moves and undo", function()
    same(branches(), "p1└ p2├ p3└ p4└ p5└")
    go("t2") keys("<CR>") go("p3") keys("J")
    same(branches(), "p1└ p2└ p3├ p4└ p5└")
    keys("u") redraw_marks()
    same(branches(), "p1└ p2├ p3└ p4└ p5└")
end)
test("dd on a tab takes its panes, open or collapsed", function()
    for _, open in ipairs({ "", "<CR>" }) do
        go("t2") keys(open .. "dd") redraw_marks()
        same(ids(), "w1 t1 p1 t3 p4 w2 t4 p5")
        assert(vim.wo.statusline:find("2 panes will close"))
        keys("u") redraw_marks()
        same(ids(), start)
        assert(not vim.wo.statusline:find("will close"))
    end
    go("t2") keys("dd") go("t3") keys("p")
    same(ids(), "w1 t1 p1 t3 p4 t2 p2 p3 w2 t4 p5")
end)
test("paste keeps tabs whole and panes inside a tab", function()
    go("t3") keys("<CR>") go("t2") keys("dd") go("t3") keys("p")
    same(ids(), "w1 t1 p1 t3 p4 t2 p2 p3 w2 t4 p5")
    keys("u") go("p4") keys("P")
    same(ids(), "w1 t1 p1 t2 p2 p3 t3 p4 w2 t4 p5")
    go("t2") keys("<CR>") go("p2") keys("dd") go("w2") keys("p")
    same(ids(), "w1 t1 p1 t2 p3 t3 p4 w2 t4 p2 p5")
    assert(closed("t4") and closed("t1") and not closed("t3"))
end)
test("every way to delete an open tab row takes its panes", function()
    for _, delete in ipairs({ "2dd", "dj", "Vjx", "Vd", "VD" }) do
        go("t2") keys("<CR>" .. delete) redraw_marks()
        same(ids(), "w1 t1 p1 t3 p4 w2 t4 p5")
        keys("u")
        same(ids(), start)
    end
end)
test("a selected tab row takes its panes when deleted", function()
    go("t1") keys("<CR>") go("t2") keys("<CR>") go("p1") keys("Vjd")
    same(ids(), "w1 t1 t3 p4 w2 t4 p5")
end)
local function saved()
    return vim.fn.filereadable(dir .. "/save.json") == 1
end
test("asks before closing, and No keeps everything", function()
    os.remove(dir .. "/save.json")
    go("t2") keys("dd")
    refused("Nothing was saved")
    assert(asked:find("^Close 2 panes%?") and asked:find("● claude  ↻ working  a chat"), asked)
    assert(asked:find("○ shell .*~/boku  %(running: npm%)"), asked)
    same(vim.trim(table.concat(vim.fn.readfile(dir .. "/asked"))):match("pane%-status (.*)$"), "p2 p3")
    assert(vim.bo.modified and not saved())
    keys("u")
    same(ids(), start)
end)
test("Yes sends the save without the closed panes", function()
    write("report.json", '{"moved":0,"closed":2,"forced":1,"error":null}')
    answer = 1
    go("t2") keys("dd")
    local echoed, echo = {}, vim.api.nvim_echo
    vim.api.nvim_echo = function(chunks, ...)
        echoed[#echoed + 1] = chunks[1][1]
        return echo(chunks, ...)
    end
    vim.cmd("write")
    vim.api.nvim_exec_autocmds("VimResized", {})
    vim.wait(100, function() return #echoed == 3 end)
    local save = vim.json.decode(table.concat(vim.fn.readfile(dir .. "/save.json")))
    vim.cmd("write")
    keys("dd") -- A later resize must not bring back an old message.
    vim.api.nvim_exec_autocmds("VimResized", {})
    vim.wait(50)
    vim.api.nvim_echo = echo
    same(table.concat(echoed, "|"), "Closing 2 panes…" .. ("|Closed 2 panes. 1 chat did not exit by itself"):rep(3))
    same(#save.desired[1].tabs, 2)
    same(#save.original[1].tabs, 3)
    same(save.closing.p2.terminal_id, "term1")
end)
test("moving by cut and paste never asks", function()
    write("report.json", '{"moved":1,"closed":0,"forced":0,"error":null}')
    go("t2") keys("<CR>") go("p3") keys("dd") go("t1") keys("p")
    vim.cmd("write")
    same(asked, nil)
end)
test("refuses bad saves and keeps the edit", function()
    go("t4") keys("dd")
    refused("at least one pane in workspace w2")
    keys("u") go("w2") keys("dd")
    refused("heading is missing")
    keys("u") go("t2") keys("yyp")
    refused("appears twice")
    keys("u") go("t2") keys("zoAx<Esc>")
    refused("text was edited")
    same(asked, nil)
end)
test("reports a save that stopped partway", function()
    write("report.json", '{"moved":1,"closed":1,"forced":1,"error":"Moved 1 of 2 panes, then stopped: gone"}')
    vim.cmd("messages clear")
    pcall(vim.cmd, "wq")
    assert(vim.fn.execute("messages"):find("stopped: gone. 1 chat did not exit by itself"))
    assert(vim.bo.modified, ":wq would close over the message")
end)
finished = true
vim.fn.delete(dir, "rf")
vim.cmd(failures == 0 and "qa!" or "cq!")
