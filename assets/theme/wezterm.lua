-- Written by tuxsculpt. Change anything you like.
local wezterm = require("wezterm")
local config = wezterm.config_builder()

config.colors = {
    background = "{{background}}",
    foreground = "{{text}}",
    cursor_bg = "{{accent}}",
    cursor_border = "{{accent}}",
    cursor_fg = "{{background}}",
    selection_bg = "{{selection}}",
    selection_fg = "{{text}}",
    ansi = { "{{surface}}", "{{red}}", "{{green}}", "{{yellow}}", "{{blue}}", "{{magenta}}", "{{cyan}}", "{{text}}" },
    brights = { "{{muted}}", "{{red}}", "{{green}}", "{{yellow}}", "{{blue}}", "{{magenta}}", "{{cyan}}", "{{text}}" },
}

return config
