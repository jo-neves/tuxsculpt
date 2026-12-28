# Written by tuxsculpt. Says where Home Manager and its packages come from.
{
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-{{release}}";
    home-manager = {
      url = "github:nix-community/home-manager/release-{{release}}";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs = { nixpkgs, home-manager, ... }: {
    homeConfigurations."{{user}}" = home-manager.lib.homeManagerConfiguration {
      pkgs = nixpkgs.legacyPackages.x86_64-linux;
      modules = [ ./home.nix ];
    };
  };
}
