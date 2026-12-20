

--------------------------------
---- ADDED BY TUXSCULPT --------
--------------------------------

hl.config({
    general = {
        col = {
            active_border   = "rgb({{accent:bare}})",
            inactive_border = "rgb({{surface:bare}})",
        },
    },
    misc = {
        force_default_wallpaper = 0,
        disable_hyprland_logo   = true,
        background_color        = "rgb({{background:bare}})",
    },
    input = {
        kb_layout = "{{keyboard}}",
    },
})

hl.on("hyprland.start", function()
    for _, command in ipairs({ {{startup}} }) do
        hl.exec_cmd(command)
    end
end)
