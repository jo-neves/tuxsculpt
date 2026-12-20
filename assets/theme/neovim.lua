-- Written by tuxsculpt. Your own color scheme replaces it: set one in init.lua.
if vim.g.colors_name then
    return
end

vim.o.termguicolors = true
vim.o.background = "{{background_kind}}"

local groups = {
    Normal = { fg = "{{text}}", bg = "{{background}}" },
    NormalFloat = { fg = "{{text}}", bg = "{{panel}}" },
    CursorLine = { bg = "{{panel}}" },
    LineNr = { fg = "{{muted}}" },
    CursorLineNr = { fg = "{{accent}}", bold = true },
    Visual = { bg = "{{selection}}" },
    Search = { fg = "{{background}}", bg = "{{yellow}}" },
    Pmenu = { fg = "{{text}}", bg = "{{panel}}" },
    PmenuSel = { fg = "{{background}}", bg = "{{accent}}" },
    StatusLine = { fg = "{{text}}", bg = "{{surface}}" },
    Comment = { fg = "{{muted}}", italic = true },
    Constant = { fg = "{{yellow}}" },
    String = { fg = "{{green}}" },
    Identifier = { fg = "{{text}}" },
    Function = { fg = "{{blue}}" },
    Statement = { fg = "{{magenta}}" },
    PreProc = { fg = "{{magenta}}" },
    Type = { fg = "{{cyan}}" },
    Special = { fg = "{{accent}}" },
    Error = { fg = "{{red}}" },
    DiagnosticError = { fg = "{{red}}" },
    DiagnosticWarn = { fg = "{{yellow}}" },
    DiagnosticInfo = { fg = "{{blue}}" },
    Directory = { fg = "{{blue}}" },
}
for name, colors in pairs(groups) do
    vim.api.nvim_set_hl(0, name, colors)
end
