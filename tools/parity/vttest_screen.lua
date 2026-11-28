-- The screen text nvim :terminal (libvterm) shows for a byte file (tools/parity/vttest_record.py, #1752).
-- usage: nvim --clean --headless -l vttest_screen.lua ROWS COLS BYTEFILE  -> the screen's ROWS lines
local rows, cols, file = tonumber(arg[1]), tonumber(arg[2]), arg[3]
vim.o.cmdheight = 0 -- so a ROWS-high float fits a 24-line headless editor
local buf = vim.api.nvim_create_buf(false, true)
vim.api.nvim_open_win(buf, true, { relative = 'editor', row = 0, col = 0, width = cols, height = rows })
-- Raw and no echo: the recorded bytes reach libvterm unchanged, and libvterm's answers to queries (DA)
-- are not echoed onto the screen.
vim.fn.jobstart({ 'sh', '-c', 'stty raw -echo; cat "$1"; sleep 30', 'sh', file }, { term = true })
vim.wait(1500)
assert(vim.api.nvim_win_get_height(0) == rows and vim.api.nvim_win_get_width(0) == cols, 'window size')
local lines = vim.api.nvim_buf_get_lines(buf, 0, -1, false)
for i = math.max(1, #lines - rows + 1), #lines do
  io.stdout:write(lines[i] .. '\n')
end
vim.cmd('qa!')
