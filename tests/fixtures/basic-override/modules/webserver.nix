{ lib, ... }:
{
  options.services.example-web = {
    enable = lib.mkEnableOption "example web service";
    port = lib.mkOption {
      type = lib.types.port;
      default = 8080;
      description = "Port to listen on.";
    };
  };

  config.services.example-web = {
    enable = true;
    port = 9090;
  };
}
