{
  description = "test fixture: basic override chain";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { nixpkgs, ... }:
    {
      nixosConfigurations.myhost = nixpkgs.lib.nixosSystem {
        system = "x86_64-linux";
        modules = [
          ./hosts/myhost/default.nix
          ./modules/webserver.nix
          ./modules/defaults.nix
        ];
      };
    };
}
