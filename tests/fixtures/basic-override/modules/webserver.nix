{ config, lib, ... }:
{
  options.services.example-web = {
    enable = lib.mkEnableOption "example web service";
    port = lib.mkOption {
      type = lib.types.port;
      default = 8080;
      description = "Port to listen on.";
    };
  };

  imports = lib.optional true ./extra.nix;

  config.services.example-web = {
    enable = true;
    port = 9090;
  };

  # mkIf 条件定义 + config 引用:验证 condition_raw 与 references 提取
  config.services.example-web-extra = lib.mkIf config.services.example-web.enable {
    inherit (config.services.example-web) port;
  };
}
