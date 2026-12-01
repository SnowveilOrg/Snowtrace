{
  description = "Snowtrace — Nix Configuration Intelligence";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      pkgsFor =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ rust-overlay.overlays.default ];
        };
      # 独立 input 锚定 stable 工具链，与 nixpkgs 滚动解耦（design.md 第 6 节决策）
      toolchainFor =
        pkgs:
        pkgs.rust-bin.stable.latest.default.override {
          extensions = [
            "rustfmt"
            "clippy"
            "rust-src"
            "rust-analyzer"
          ];
        };
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          toolchain = toolchainFor pkgs;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = toolchain;
            rustc = toolchain;
          };
        in
        {
          default = rustPlatform.buildRustPackage {
            pname = "snowtrace";
            version = "0.1.0";
            src = ./.;
            cargoLock.lockFile = ./Cargo.lock;
            # 测试中的 probe 用例需要 nix 命令与网络,沙箱内跳过
            doCheck = false;
            meta = {
              description = "Nix configuration intelligence engine";
              license = pkgs.lib.licenses.mit;
              mainProgram = "snowtrace";
            };
          };
        }
      );

      apps = forAllSystems (system: {
        default = {
          type = "app";
          program = "${self.packages.${system}.default}/bin/snowtrace";
        };
      });

      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          toolchain = toolchainFor pkgs;
        in
        {
          default = pkgs.mkShell {
            packages = [
              toolchain
              pkgs.statix
              pkgs.deadnix
              pkgs.nixfmt-rfc-style
              pkgs.nodejs
              pkgs.python3
            ];
            # 防止系统 rustup 的影子 toolchain 干扰
            shellHook = ''
              unset RUSTUP_TOOLCHAIN 2>/dev/null || true
            '';
          };
        }
      );

      checks = forAllSystems (system: {
        build = self.packages.${system}.default;
      });
    };
}
