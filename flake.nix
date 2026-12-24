{
  description = "vecanim — Zero-allocation vector animation & 2D rigging engine (Rust, C/C++ SDK, AOT compiler)";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";
  };

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
    in
    {
      overlays.default = final: _prev:
        let
          vaPkgs = import ./nix/packages.nix { pkgs = final; };
        in
        {
          inherit (vaPkgs)
            libvecanim
            libvecanim-zero-alloc
            vecanimc
            vecanim
            ;
        };

      packages = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          vaPkgs = import ./nix/packages.nix { inherit pkgs; };
        in
        {
          inherit (vaPkgs)
            libvecanim
            libvecanim-zero-alloc
            vecanimc
            vecanim
            ;
          default = vaPkgs.vecanim;
        }
      );

      checks = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          vaPkgs = import ./nix/packages.nix { inherit pkgs; };
        in
        {
          c-sdk-e2e = vaPkgs.cSdkCheck;
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
          vaPkgs = import ./nix/packages.nix { inherit pkgs; };
        in
        {
          default = pkgs.mkShell {
            inputsFrom = [ vaPkgs.libvecanim ];
            packages = [
              pkgs.rustc
              pkgs.cargo
              pkgs.clippy
              pkgs.rustfmt
              pkgs.pkg-config
              pkgs.cmake
              pkgs.taplo
              vaPkgs.libvecanim
              vaPkgs.vecanimc
            ];
          };
        }
      );
    };
}
