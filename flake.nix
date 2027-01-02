{
  description = "Instant replay, game and screen recording for KDE Plasma";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      inherit (nixpkgs) lib;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = f: lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      overlays.default = final: _prev: {
        rust-screen-recorder = final.callPackage ./nix/package.nix { };
      };

      packages = forAllSystems (pkgs: rec {
        default = rust-screen-recorder;
        rust-screen-recorder = pkgs.callPackage ./nix/package.nix { };
      });

      nixosModules.default = import ./nix/module.nix self;

      checks = forAllSystems (pkgs: {
        inherit (self.packages.${pkgs.stdenv.hostPlatform.system}) rust-screen-recorder;
      });

      devShells = forAllSystems (
        pkgs:
        let
          package = self.packages.${pkgs.stdenv.hostPlatform.system}.rust-screen-recorder;
        in
        {
          default = pkgs.mkShell {
            inputsFrom = [ package ];
            packages = with pkgs; [
              clippy
              rustfmt
              rust-analyzer
              ffmpeg
              pulseaudio
            ];
            env.LD_LIBRARY_PATH = lib.makeLibraryPath package.runtimeLibraries;
          };
        }
      );

      formatter = forAllSystems (pkgs: pkgs.nixfmt-tree);
    };
}
