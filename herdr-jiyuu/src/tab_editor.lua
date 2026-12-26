local function herdr(args, input)
    local command = {
        vim.env.HERDR_JIYUU_BIN,
        "--socket-path", vim.env.HERDR_JIYUU_SOCKET,
        "--tab-id", vim.env.HERDR_JIYUU_TAB,
        "--pane-id", vim.env.HERDR_JIYUU_PANE,
    }
    vim.list_extend(command, args)
    local result = vim.system(command, {
        text = true,
        stdin = input and vim.json.encode(input) or nil,
    }):wait()
    if result.code ~= 0 then
        error(vim.trim(result.stderr or ""), 0)
    end
    return vim.json.decode(result.stdout, { luanil = { object = true } })
end

local machine = vim.env.HERDR_JIYUU_MACHINE or ""
-- Every pane row stays in the buffer. Folds hide them, so the buffer is always
-- the full desired state and undo, dd, and p need no extra bookkeeping.
-- known maps a row's exact text to what it stands for.
-- pane_rows goes the other way, from a pane's ID to its row.
local original, known, pane_rows, tab_count = {}, {}, {}, 0

local function quantity(count, noun)
    return count .. " " .. noun .. (count == 1 and "" or "s")
end

local function clean(text)
    return (text:gsub("%c", " "))
end

local function pad(text, width)
    return text .. string.rep(" ", math.max(0, width - vim.fn.strdisplaywidth(text)))
end

local function clip(text, width)
    if vim.fn.strdisplaywidth(text) <= width then
        return text
    end
    return vim.fn.strcharpart(text, 0, width - 1) .. "…"
end

-- The columns of a pane row, in the order the Agents screen uses.
local function describe(pane)
    local agent = pane.status ~= ""
    return (agent and "● " or "○ ") .. pad(clip(clean(pane.kind), 10), 7) .. " "
        .. pad(agent and pane.status_icon .. " " .. pane.status or "", 10) .. " "
        .. clip(clean(pane.title), 72)
end

-- Read the live list and return its rows and the row of the focused tab.
local function load()
    local rows, focused = {}, 1
    original, known, pane_rows, tab_count = {}, {}, {}, 0
    local function add(text, kind, id, extra)
        local row = text .. "\t" .. id
        rows[#rows + 1] = row
        known[row] = vim.tbl_extend("force", { kind = kind, id = id }, extra or {})
    end
    for _, workspace in ipairs(herdr({ "tab-order" })) do
        local heading = " " .. workspace.workspace_id .. "=" .. clean(workspace.label)
        if machine ~= "" then
            heading = heading .. ", machine=" .. machine
        end
        add(heading, "workspace", workspace.workspace_id)
        local group = { workspace_id = workspace.workspace_id, tabs = {} }
        original[#original + 1] = group
        local width = 0
        for _, tab in ipairs(workspace.tabs) do
            width = math.max(width, math.min(24, vim.fn.strdisplaywidth(tab.label)))
        end
        for _, tab in ipairs(workspace.tabs) do
            local status = tab.agent_count > 0 and tab.status_icon .. " " .. tab.agent_status or ""
            local agents = tab.agent_count > 0 and "  " .. quantity(tab.agent_count, "agent") or ""
            add(string.format("%s %s  %s  %s%s",
                tab.focused and "◆" or " ", pad(clean(tab.label), width), pad(status, 10),
                pad(quantity(tab.pane_count, "pane"), 7), agents),
                "tab", tab.tab_id, { panes = #tab.panes })
            tab_count = tab_count + 1
            if tab.focused or tab.tab_id == vim.env.HERDR_JIYUU_TAB then
                focused = #rows
            end
            local pane_ids = {}
            for _, pane in ipairs(tab.panes) do
                add("    " .. describe(pane), "pane", pane.pane_id)
                pane_rows[pane.pane_id] = rows[#rows]
                pane_ids[#pane_ids + 1] = pane.pane_id
            end
            group.tabs[#group.tabs + 1] = { tab_id = tab.tab_id, pane_ids = pane_ids }
        end
    end
    return rows, focused
end

if vim.env.HERDR_JIYUU_NORD == "1" then
    vim.o.termguicolors = true
    local panel = "#2e3440"
    local text = "#eceff4"
    local muted = "#a0aabd"
    local accent = "#88c0d0"
    local highlights = {
        Normal = { fg = text, bg = panel },
        LineNr = { fg = muted, bg = panel },
        CursorLine = { fg = panel, bg = accent, bold = true },
        CursorLineNr = { link = "CursorLine" },
        Visual = { fg = text, bg = "#43505d" },
        WinBar = { fg = muted, bg = panel },
        StatusLine = { fg = muted, bg = panel },
        ModeMsg = { fg = accent, bg = panel },
        HerdrWorkspace = { fg = text, bold = true, bg = "#3b4252" },
        HerdrStatusCyan = { fg = accent, bold = true },
        HerdrStatusBlocked = { fg = "#ebcb8b", bold = true },
        HerdrActiveTab = { fg = accent, bold = true },
        HerdrAgentName = { fg = text, bold = true },
        HerdrTerminal = { fg = muted },
        HerdrBranch = { fg = muted },
        HerdrPending = { fg = "#ebcb8b", italic = true },
        Folded = { fg = text, bg = panel },
    }
    for name, highlight in pairs(highlights) do
        vim.api.nvim_set_hl(0, name, highlight)
    end
else
    -- Use the terminal's own colors, as the Agents and Panes popups do.
    vim.o.termguicolors = false
    local teal = { ctermfg = 6, cterm = { bold = true } }
    local yellow = { ctermfg = 3, cterm = { bold = true } }
    local dim = { ctermfg = 8 }
    local highlights = {
        Normal = {},
        Folded = {},
        CursorLine = { cterm = { reverse = true } },
        Visual = { ctermfg = 0, ctermbg = 6 },
        WinBar = dim,
        StatusLine = dim,
        ModeMsg = teal,
        MoreMsg = teal,
        Question = yellow,
        HerdrWorkspace = { cterm = { bold = true } },
        HerdrStatusCyan = teal,
        HerdrStatusBlocked = yellow,
        HerdrActiveTab = teal,
        HerdrAgentName = { cterm = { bold = true } },
        HerdrTerminal = dim,
        HerdrBranch = dim,
        HerdrPending = yellow,
    }
    for name, highlight in pairs(highlights) do
        vim.api.nvim_set_hl(0, name, highlight)
    end
end

local buffer = vim.api.nvim_get_current_buf()
vim.api.nvim_buf_set_name(buffer, "herdr://tabs")
vim.bo.buftype = "acwrite"
vim.bo.bufhidden = "wipe"
vim.bo.swapfile = false
vim.wo.wrap = false
vim.wo.cursorline = true
vim.wo.conceallevel = 2
vim.wo.concealcursor = "nvic"
vim.opt.fillchars:append({ eob = " ", fold = " " })
vim.o.laststatus = 2
vim.o.ruler = false
local help = " Enter panes  ·  J/K move  ·  dd close  ·  V select  ·  :w apply  ·  :q! cancel"
vim.cmd([[syntax match HerdrWorkspace /^ \S[^\t]*/]])
vim.cmd([[syntax match HerdrStatusCyan /  \zs\%(\. idle\|✓ done\|? unknown\)\ze\s\+\d\+ panes\?/]])
vim.cmd([[syntax match HerdrAgent /^    ● .*/ contains=HerdrAgentDot,HerdrRowID]])
vim.cmd([[syntax match HerdrAgentDot /●/ contained nextgroup=HerdrAgentName]])
vim.cmd([[syntax match HerdrAgentName / \S\+ */ contained nextgroup=HerdrAgentStatus,HerdrAgentBlocked]])
vim.cmd([[syntax match HerdrAgentStatus /\%(\. idle\|✓ done\|? unknown\)/ contained]])
vim.cmd([[syntax match HerdrAgentBlocked /! blocked/ contained]])
vim.cmd([[syntax match HerdrTerminal /^    ○ .*/ contains=HerdrRowID]])
vim.cmd([[highlight default link HerdrAgentDot HerdrStatusCyan]])
vim.cmd([[highlight default link HerdrAgentStatus HerdrStatusCyan]])
vim.cmd([[highlight default link HerdrAgentBlocked HerdrStatusBlocked]])
vim.cmd([[syntax match HerdrStatusBlocked /  \zs! blocked\ze\s\+\d\+ panes\?/]])
vim.cmd([[syntax match HerdrRowID /\t[^\t]*$/ conceal]])
vim.cmd([[syntax match HerdrActiveTab /^◆/]])

local function row_at(line)
    return known[vim.api.nvim_buf_get_lines(buffer, line - 1, line, false)[1] or ""]
end

local function kind_at(line)
    local row = row_at(line)
    return row and row.kind
end

-- The last line of the tab that starts at this line.
local function tab_end(line)
    while kind_at(line + 1) == "pane" do
        line = line + 1
    end
    return line
end

local function tab_start(line)
    while line > 0 and kind_at(line) == "pane" do
        line = line - 1
    end
    return kind_at(line) == "tab" and line or nil
end

function _G.herdr_fold(line)
    local kind = kind_at(line)
    return kind == "tab" and ">1" or kind == "pane" and "1" or "0"
end
vim.wo.foldmethod = "expr"
vim.wo.foldexpr = "v:lua.herdr_fold(v:lnum)"
vim.wo.foldtext = ""
vim.wo.foldlevel = 0
vim.wo.foldminlines = 0
vim.wo.foldcolumn = "0"
vim.o.foldopen = "search"

local function open_tabs()
    local open = {}
    for line = 1, vim.api.nvim_buf_line_count(buffer) do
        local row = row_at(line)
        if row and row.kind == "tab" and vim.fn.foldclosed(line) == -1 then
            open[row.id] = true
        end
    end
    return open
end

local function set_open_tabs(open)
    vim.cmd("normal! zX")
    for line = 1, vim.api.nvim_buf_line_count(buffer) do
        local row = row_at(line)
        if row and row.kind == "tab" and open[row.id] and vim.fn.foldclosed(line) ~= -1 then
            vim.cmd(line .. "foldopen")
        end
    end
end

-- A search opens the tab it lands in. Close it again when the match is the tab's
-- own row, so Enter still opens it.
local function after_search(open)
    local line = vim.fn.line(".")
    local row = row_at(line)
    if row and row.kind == "tab" and not open[row.id] and vim.fn.foldclosed(line) == -1 then
        vim.cmd(line .. "foldclose")
    end
end
vim.api.nvim_create_autocmd("CmdlineLeave", {
    buffer = buffer,
    callback = function()
        if vim.fn.getcmdtype():find("[/?]") then
            local open = open_tabs()
            vim.schedule(function()
                after_search(open)
            end)
        end
    end,
})
for _, key in ipairs({ "n", "N" }) do
    vim.keymap.set("n", key, function()
        local open = open_tabs()
        local ok, message = pcall(vim.cmd, "normal! " .. key)
        if ok then
            vim.cmd("normal! zv")
            after_search(open)
        else
            vim.api.nvim_echo({ { message:gsub("^.-(E%d+:)", "%1"), "WarningMsg" } }, false, {})
        end
    end, { buffer = buffer })
end

-- Panes whose rows are gone. Saving closes them.
local function closing()
    local here, ids = {}, {}
    for _, text in ipairs(vim.api.nvim_buf_get_lines(buffer, 0, -1, false)) do
        here[text] = true
    end
    for _, group in ipairs(original) do
        for _, tab in ipairs(group.tabs) do
            for _, id in ipairs(tab.pane_ids) do
                if not here[pane_rows[id]] then
                    ids[#ids + 1] = id
                end
            end
        end
    end
    return ids
end

-- Draw the branches, and say what saving will do. Both depend on where rows are,
-- so they are drawn over the buffer and never become part of its text.
local marks = vim.api.nvim_create_namespace("herdr")
local function show_pending()
    vim.api.nvim_buf_clear_namespace(buffer, marks, 0, -1)
    for line = 1, vim.api.nvim_buf_line_count(buffer) do
        local row = row_at(line)
        if row and row.kind == "pane" then
            vim.api.nvim_buf_set_extmark(buffer, marks, line - 1, 2, {
                virt_text = { { kind_at(line + 1) == "pane" and "├" or "└", "HerdrBranch" } },
                virt_text_pos = "overlay",
                hl_mode = "combine",
            })
        elseif row and row.kind == "tab" then
            local panes = tab_end(line) - line
            if panes ~= row.panes then
                local text = panes == 0 and "closes on save" or "→ " .. quantity(panes, "pane")
                vim.api.nvim_buf_set_extmark(buffer, marks, line - 1, 0, {
                    virt_text = { { text, "HerdrPending" } },
                    -- Neovim leaves end-of-line text off collapsed rows.
                    virt_text_win_col = vim.fn.strdisplaywidth((vim.fn.getline(line):match("^[^\t]*"))) + 3,
                    hl_mode = "combine",
                })
            end
        end
    end
    local count = #closing()
    vim.wo.statusline = (count > 0 and " %#HerdrPending#" .. quantity(count, "pane") .. " will close%*  ·" or "")
        .. help .. "%<%=%m "
end
vim.api.nvim_create_autocmd({ "TextChanged", "TextChangedI" }, { buffer = buffer, callback = show_pending })

-- Replace the buffer with the live list. This also clears undo history, whose
-- rows may name tabs that no longer exist.
local function show(open, cursor_id)
    local rows, focused = load()
    local levels = vim.bo[buffer].undolevels
    vim.bo[buffer].undolevels = -1
    vim.api.nvim_buf_set_lines(buffer, 0, -1, false, rows)
    vim.bo[buffer].undolevels = levels
    vim.wo.winbar = " / search tabs and panes%=%<" .. quantity(tab_count, "tab") .. " "
    set_open_tabs(open)
    for line, text in ipairs(rows) do
        if known[text].id == cursor_id then
            focused = line
        end
    end
    vim.api.nvim_win_set_cursor(0, { focused, 0 })
    show_pending()
    vim.bo[buffer].modified = false
end
show({})

-- Ask with each pane's state as it is now, not as it was when the list loaded.
local function confirm_close(ids)
    local lines = { "Close " .. quantity(#ids, "pane") .. "? This interrupts chats and ends what is running there." }
    local chats = {}
    for _, pane in ipairs(herdr(vim.list_extend({ "pane-status" }, ids))) do
        chats[pane.pane_id] = pane.chat
        lines[#lines + 1] = "  " .. describe(pane) .. (pane.running and "  (running: " .. clean(pane.running) .. ")" or "")
    end
    return vim.fn.confirm(table.concat(lines, "\n"), "&Yes\n&No", 2, "Question") == 1 and chats or nil
end

local function announce(message, highlight)
    vim.cmd("redraw") -- Clear the closing prompt first.
    vim.api.nvim_echo({ { message, highlight } }, highlight == "ErrorMsg", {})
    local tick = vim.b[buffer].changedtick
    -- Closing a tab can make Herdr resize this pane, which wipes the message.
    vim.api.nvim_create_autocmd("VimResized", {
        group = vim.api.nvim_create_augroup("result", {}),
        buffer = buffer,
        once = true,
        callback = vim.schedule_wrap(function()
            if vim.api.nvim_buf_is_valid(buffer) and vim.b[buffer].changedtick == tick then
                vim.api.nvim_echo({ { message, highlight } }, false, {})
            end
        end),
    })
end

local function save()
    local desired, seen = {}, {}
    local group, tab
    local function refuse(line, message)
        error("Row " .. line .. ": " .. message, 0)
    end
    for line, text in ipairs(vim.api.nvim_buf_get_lines(buffer, 0, -1, false)) do
        local row = known[text]
        if not row then
            refuse(line, "this text was edited. Undo with u, and move whole rows.")
        end
        if seen[row.kind .. row.id] then
            refuse(line, "this row appears twice.")
        end
        seen[row.kind .. row.id] = true
        if row.kind == "workspace" then
            local expected = original[#desired + 1]
            if not expected or expected.workspace_id ~= row.id then
                refuse(line, "keep the workspace headings in their original order.")
            end
            group, tab = { workspace_id = row.id, tabs = {} }, nil
            desired[#desired + 1] = group
        elseif row.kind == "tab" then
            if not group then
                refuse(line, "keep tabs under a workspace heading.")
            end
            tab = { tab_id = row.id, pane_ids = {} }
            group.tabs[#group.tabs + 1] = tab
        else
            if not tab then
                refuse(line, "keep panes under a tab.")
            end
            tab.pane_ids[#tab.pane_ids + 1] = row.id
        end
    end
    if #desired ~= #original then
        error("A workspace heading is missing. Undo with u.", 0)
    end
    for _, workspace in ipairs(desired) do
        local panes = 0
        for _, item in ipairs(workspace.tabs) do
            panes = panes + #item.pane_ids
        end
        if panes == 0 then
            error("Keep at least one pane in workspace " .. workspace.workspace_id .. ".", 0)
        end
    end
    -- An error up to here means nothing changed, so the edit stays in the
    -- buffer.
    local gone = closing()
    local confirmed = #gone > 0 and confirm_close(gone) or nil
    if #gone > 0 and not confirmed then
        error("Nothing was saved. Undo with u to bring the rows back.", 0)
    end
    if #gone > 0 then
        vim.cmd("redraw")
        vim.api.nvim_echo({ { "Closing " .. quantity(#gone, "pane") .. "…" } }, false, {})
        vim.cmd("redraw")
    end
    local report = herdr({ "tab-order", "--apply" }, { original = original, desired = desired, closing = confirmed })
    local row = row_at(vim.api.nvim_win_get_cursor(0)[1])
    show(open_tabs(), row and row.id)
    local stuck = report.forced > 0
        and quantity(report.forced, "chat") .. " did not exit by " .. (report.forced == 1 and "itself" or "themselves")
        or nil
    if report.error then
        error(report.error .. (stuck and ". " .. stuck or ""), 0)
    end
    local done = {}
    if report.moved > 0 then
        done[#done + 1] = "Moved " .. quantity(report.moved, "pane")
    end
    if report.closed > 0 then
        done[#done + 1] = "Closed " .. quantity(report.closed, "pane")
    end
    done[#done + 1] = stuck
    local message = #done > 0 and table.concat(done, ". ")
        or report.reordered and "Tab order applied"
        or "Nothing to change. Pane order within a tab is not saved."
    announce(message, "MoreMsg")
end

vim.api.nvim_create_autocmd("BufWriteCmd", {
    buffer = buffer,
    callback = function()
        local ok, message = pcall(save)
        if not ok then
            -- A raised error would print a stack trace. Staying modified is what
            -- keeps :wq from closing the editor over the message.
            vim.bo[buffer].modified = true
            announce(message, "ErrorMsg")
        end
    end,
})

-- Move lines first..last so they follow the line `after`, as one undo step.
local function relocate(first, last, after)
    local top, bottom = math.min(first, after + 1), math.max(last, after)
    local lines = vim.api.nvim_buf_get_lines(buffer, top - 1, bottom, false)
    local moved, rest = {}, {}
    for index, text in ipairs(lines) do
        local line = top + index - 1
        local list = line >= first and line <= last and moved or rest
        list[#list + 1] = text
    end
    local result = after < first and vim.list_extend(moved, rest) or vim.list_extend(rest, moved)
    vim.api.nvim_buf_set_lines(buffer, top - 1, bottom, false, result)
    return after < first and after + 1 or after - (last - first)
end

-- Where panes land when they move one step: the line they should follow.
local function pane_destination(first, last, step)
    if step > 0 then
        local next_kind = kind_at(last + 1)
        if next_kind == "workspace" then
            return kind_at(last + 2) == "tab" and last + 2 or nil
        end
        return next_kind and last + 1
    end
    local above = kind_at(first - 1)
    if above == "pane" then
        return first - 2
    end
    -- Leave this tab for the end of the one above, past a heading if needed.
    local line = first - 2
    if kind_at(line) == "workspace" then
        line = line - 1
    end
    local kind = kind_at(line)
    return (kind == "pane" or kind == "tab") and line or nil
end

local function tab_destination(first, last, step)
    if step > 0 then
        local next_kind = kind_at(last + 1)
        if next_kind == "tab" then
            return tab_end(last + 1)
        end
        return next_kind == "workspace" and last + 1 or nil
    end
    if kind_at(first - 1) == "workspace" then
        return first > 2 and first - 2 or nil
    end
    return tab_start(first - 1) and tab_start(first - 1) - 1
end

-- Move a run of panes, or a run of tabs with their panes. Returns the new first
-- and last lines.
local function move_rows(first, last, step)
    local kind = kind_at(first)
    if kind == "tab" then
        last = tab_end(last)
    end
    for line = first, last do
        local here = kind_at(line)
        if not here or here == "workspace" or (kind == "pane" and here ~= "pane") then
            vim.api.nvim_echo({ { "Select panes from one tab, or whole tabs", "WarningMsg" } }, false, {})
            return
        end
    end
    local after = (kind == "pane" and pane_destination or tab_destination)(first, last, step)
    if not after then
        return
    end
    local open = open_tabs()
    local start = relocate(first, last, after)
    if kind == "pane" then
        open[row_at(tab_start(start)).id] = true
    end
    set_open_tabs(open)
    show_pending()
    return start, start + last - first
end

-- Neovim opens and closes folds as lines come and go. Keep each tab as it was.
local function edit_rows(run)
    local open = open_tabs()
    run()
    local cursor = vim.api.nvim_win_get_cursor(0)
    set_open_tabs(open)
    vim.api.nvim_win_set_cursor(0, cursor)
    show_pending()
end

-- Deletes work on whole rows, and a tab's row always takes its panes along.
-- Otherwise they would join the tab above.
local delete_register
function _G.herdr_delete()
    local first, last = vim.fn.line("'["), vim.fn.line("']")
    local tab = tab_start(last)
    if tab and tab >= first then
        last = tab_end(tab)
    end
    edit_rows(function()
        vim.cmd(first .. "," .. last .. "delete " .. delete_register)
    end)
end
for keys, modes in pairs({ d = { "n", "x" }, dd = "n", D = "x", x = "x", X = "x" }) do
    vim.keymap.set(modes, keys, function()
        delete_register = vim.v.register
        vim.o.operatorfunc = "v:lua.herdr_delete"
        return keys == "dd" and "g@_" or "g@"
    end, { buffer = buffer, expr = true })
end

-- Paste whole tabs between tabs, never into the middle of one, and panes into a
-- tab, never straight under a heading.
for _, key in ipairs({ "p", "P" }) do
    vim.keymap.set("n", key, function()
        local register, line = vim.v.register, vim.fn.line(".")
        local rows = vim.fn.getreg(register, 1, true)
        local pasted, here = known[rows[1] or ""], kind_at(line)
        if not pasted or not here then
            vim.cmd('normal! "' .. register .. key)
            return
        end
        local after = key == "p" and line or line - 1
        if pasted.kind == "tab" and here ~= "workspace" then
            after = key == "p" and tab_end(tab_start(line)) or tab_start(line) - 1
        elseif pasted.kind == "pane" and here == "workspace" then
            after = kind_at(line + 1) == "tab" and line + 1 or line
        elseif pasted.kind == "pane" and here == "tab" then
            after = vim.fn.foldclosed(line) ~= -1 and tab_end(line) or line
        end
        edit_rows(function()
            vim.api.nvim_buf_set_lines(buffer, after, after, false, rows)
            vim.api.nvim_win_set_cursor(0, { after + 1, 0 })
        end)
    end, { buffer = buffer })
end
for _, key in ipairs({ "u", "<C-r>" }) do
    vim.keymap.set("n", key, function()
        edit_rows(function()
            vim.cmd.normal({ args = { vim.v.count1 .. vim.keycode(key) }, bang = true })
        end)
    end, { buffer = buffer })
end

vim.keymap.set("n", "<CR>", function()
    if kind_at(vim.fn.line(".")) ~= "workspace" then
        vim.cmd("normal! za")
    end
end, { buffer = buffer })

for key, step in pairs({ J = 1, K = -1 }) do
    vim.keymap.set("n", key, function()
        local cursor = vim.api.nvim_win_get_cursor(0)
        local closed = vim.fn.foldclosed(cursor[1])
        local first = closed ~= -1 and closed or cursor[1]
        local start = move_rows(first, first, step)
        if start then
            vim.api.nvim_win_set_cursor(0, { start, cursor[2] })
        end
    end, { buffer = buffer })

    vim.keymap.set("x", key, function()
        local anchor, cursor = vim.fn.line("v"), vim.fn.line(".")
        local first, last = math.min(anchor, cursor), math.max(anchor, cursor)
        vim.cmd.normal({ args = { vim.keycode("<Esc>") }, bang = true })
        if vim.fn.foldclosed(first) ~= -1 then
            first = vim.fn.foldclosed(first)
        end
        local start, finish = move_rows(first, last, step)
        start, finish = start or first, finish or last
        if anchor > cursor then
            start, finish = finish, start
        end
        vim.api.nvim_win_set_cursor(0, { start, 0 })
        vim.cmd.normal({ args = { "V" }, bang = true })
        vim.api.nvim_win_set_cursor(0, { finish, 0 })
    end, { buffer = buffer })
end
