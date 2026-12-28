# Written by tuxsculpt. Add your own settings, then apply them with: home-manager switch
{ pkgs, ... }:

{
  home.username = "{{user}}";
  home.homeDirectory = "/home/{{user}}";

  # Packages for you alone. Find more at https://search.nixos.org/packages
  home.packages = [
    # pkgs.ripgrep
  ];

  # The release you started with. Keep it, also after updates.
  home.stateVersion = "{{release}}";

  programs.home-manager.enable = true;
}
