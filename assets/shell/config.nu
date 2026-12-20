# Written by tuxsculpt. Change anything you like.

$env.config.show_banner = false
$env.config.history.max_size = 20000

alias ll = ls --long
alias la = ls --long --all

# Nushell loads this folder by itself, after this file.
let autoload = ($nu.data-dir | path join "vendor" "autoload")
mkdir $autoload
starship init nu | save --force ($autoload | path join "starship.nu")
