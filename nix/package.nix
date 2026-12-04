{ lib, rustPlatform }:

rustPlatform.buildRustPackage {
  pname = "wattwatch";
  version = (lib.importTOML ../Cargo.toml).package.version;

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.toml
      ../Cargo.lock
      ../src
      # The config test parses it.
      ../config.example.toml
    ];
  };

  cargoLock.lockFile = ../Cargo.lock;

  meta = {
    description = "Local telemetry from EcoFlow power stations, without their cloud";
    homepage = "https://github.com/VolanDeVovan/wattwatch";
    license = lib.licenses.mit;
    mainProgram = "wattwatch";
    platforms = lib.platforms.linux;
  };
}
