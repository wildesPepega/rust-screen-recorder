self:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.programs.rust-screen-recorder;
in
{
  options.programs.rust-screen-recorder = {
    enable = lib.mkEnableOption "Rust Screen Recorder, instant replay and recording for KDE Plasma";

    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.rust-screen-recorder;
      defaultText = lib.literalExpression "rust-screen-recorder.packages.\${pkgs.stdenv.hostPlatform.system}.rust-screen-recorder";
      description = "The Rust Screen Recorder package to install.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];
  };
}
