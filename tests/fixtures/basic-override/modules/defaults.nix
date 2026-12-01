{ lib, ... }:
{
  # 低优先级的兜底值：会被 webserver.nix 的裸赋值压死——静态层的败者重建测试素材
  config.services.example-web.port = lib.mkDefault 7070;
}
