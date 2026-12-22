# Written by tuxsculpt. Change anything you like.

if status is-interactive
    set -g fish_greeting

    alias ls 'eza --group-directories-first'
    alias ll 'eza --long --group-directories-first --git'
    alias la 'eza --long --all --group-directories-first --git'
    alias cat '{{bat}} --paging=never --style=plain'

    fzf --fish | source
    zoxide init fish | source
    starship init fish | source
end
