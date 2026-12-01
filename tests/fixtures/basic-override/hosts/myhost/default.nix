{ lib, ... }:
{
  # host 层用 mkForce 压制一切：priority 链 mkForce(50) < 裸赋值(100) < mkDefault(1000)
  config.services.example-web.port = lib.mkForce 443;
  system.stateVersion = "25.11";
}
