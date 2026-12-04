{
  # Optional: plain `cargo build` works anywhere. The flake gives a package,
  # a home-manager module that runs the daemon as a user service, and a dev
  # shell with the MQTT client tools that are handy next to it.
  description = "wattwatch: local telemetry from EcoFlow power stations, without their cloud";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAll (pkgs: {
        default = self.packages.${pkgs.stdenv.hostPlatform.system}.wattwatch;
        wattwatch = pkgs.callPackage ./nix/package.nix { };
      });

      homeManagerModules.default = import ./nix/hm-module.nix self;

      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          # Rust itself comes from rustup and rust-toolchain.toml.
          packages = [ pkgs.mosquitto ];
        };
      });

      formatter = forAll (pkgs: pkgs.nixfmt);
    };
}
