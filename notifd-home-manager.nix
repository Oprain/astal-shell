self: { pkgs, lib, config, ... }: let
  cfg = config.services.astal-notifd;
in {
  key = "astal-notifd-home-manager";

  options.services.astal-notifd = {
    enable = lib.mkEnableOption "the headless Astal notification daemon";
    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.astal-notifd;
      description = "The astal-notifd package.";
    };
    defaultTimeoutMs = lib.mkOption {
      type = lib.types.ints.between 0 600000;
      default = 5000;
      description = "Default popup timeout in milliseconds.";
    };
    maxHistory = lib.mkOption {
      type = lib.types.ints.between 1 1000;
      default = 100;
      description = "Maximum number of retained notifications.";
    };
    replace = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Replace an existing org.freedesktop.Notifications owner.";
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];
    systemd.user.services.astal-notifd = {
      Unit = {
        Description = "Astal Notification Daemon (Rust)";
        After = [ "graphical-session.target" ];
        PartOf = [ "graphical-session.target" ];
      };
      Service = {
        ExecStart = "${cfg.package}/bin/astal-notifd --default-timeout ${toString cfg.defaultTimeoutMs} --max-history ${toString cfg.maxHistory}"
          + lib.optionalString cfg.replace " --replace";
        Restart = "on-failure";
        RestartSec = 2;
      };
      Install.WantedBy = [ "graphical-session.target" ];
    };
  };
}
