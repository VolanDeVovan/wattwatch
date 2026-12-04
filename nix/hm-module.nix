self:
{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.wattwatch;
  toml = pkgs.formats.toml { };
in
{
  options.services.wattwatch = {
    enable = lib.mkEnableOption "the wattwatch daemon (a systemd user service)";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.default;
      defaultText = lib.literalExpression "wattwatch.packages.\${system}.default";
    };

    settings = lib.mkOption {
      inherit (toml) type;
      description = ''
        Contents of the config file, see config.example.toml. Devices go in
        `device`, a list of attribute sets.
      '';
      example = lib.literalExpression ''
        {
          broker = {
            host = "192.168.0.1";
            username = "wattwatch";
            password_file = "/run/secrets/wattwatch-mqtt";
          };
          device = [
            { name = "pc"; label = "PC"; type = "ecoflow"; serial = "MR51…"; }
          ];
        }
      '';
    };
  };

  config = lib.mkIf cfg.enable {
    # The CLI (`wattwatch status`, `wattwatch watch`) talks to the service.
    home.packages = [ cfg.package ];

    systemd.user.services.wattwatch = {
      Unit = {
        Description = "wattwatch: local power station telemetry";
        After = [ "network-online.target" ];
        X-Restart-Triggers = [ (toml.generate "wattwatch.toml" cfg.settings) ];
      };
      Service = {
        ExecStart = "${lib.getExe cfg.package} run --config ${toml.generate "wattwatch.toml" cfg.settings}";
        Restart = "always";
        RestartSec = 5;
      };
      Install.WantedBy = [ "default.target" ];
    };
  };
}
