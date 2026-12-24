{ pkgs ? import <nixpkgs> { } }:
let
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
