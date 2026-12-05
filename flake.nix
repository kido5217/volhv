{
  description = "volhv — LLM harness with server-held project state and rich visualisation";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    { nixpkgs, ... }:
    let
      # Linux only: shellHook fixes are Linux-specific (LD_LIBRARY_PATH);
      # add darwin back only if a macOS box will actually host the server
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
    in
    {
      formatter = forAllSystems (system: nixpkgs.legacyPackages.${system}.nixfmt);

      devShells = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            name = "volhv-dev";

            packages = [
              # backend: Rust (Axum + SQLx/sqlite + Loro + Comrak)
              # mkShell already provides `cc` for linking
              pkgs.rustc
              pkgs.cargo
              pkgs.clippy
              pkgs.rustfmt
              pkgs.rust-analyzer # wrapper defaults RUST_SRC_PATH to bundled rust-lib-src
              pkgs.sqlx-cli # sqlite feature verified live (db create/drop round-trip)
              pkgs.pkg-config
              pkgs.openssl # native-tls for SQLx/Axum
              pkgs.sqlite

              # frontend tooling: web/ pnpm workspace (chat-first React
              # shell planned, PLAN.md change 7; engines: ^22.22.3 ||
              # ^24.15.0 || >=26)
              pkgs.nodejs # 24.x
              pkgs.pnpm
              pkgs.bun

              # tooling
              pkgs.just
              pkgs.git
              pkgs.nixfmt
              pkgs.util-linux # `script` for the pty probes (server-logging 5.1b)
            ];

            shellHook = ''
              # store-pinned rustc cannot dlopen native libs at runtime
              export LD_LIBRARY_PATH="${
                pkgs.lib.makeLibraryPath [
                  pkgs.openssl
                  pkgs.sqlite
                ]
              }''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

              # sqlx-cli convention; override per shell. (If a real .env is ever
              # wanted, it needs source_env_if_exists .env in .envrc — use flake
              # does not source it.)
              export DATABASE_URL="''${DATABASE_URL:-sqlite://''${PWD}/dev.db}"
            '';
          };
        }
      );
    };
}
