{ config, lib, ... }:
{
  # 条件 import 的目标模块:定义一个引用上游 option 的派生定义
  config.services.example-web-extra.enabled = lib.mkDefault config.services.example-web.enable;
}
