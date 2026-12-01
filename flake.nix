{
  description = "volhv — LLM harness with server-held project state and rich visualisation";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
  };

  outputs =
    { nixpkgs, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "x86_64-darwin"
        "aarch64-darwin"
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
              pkgs.rust-analyzer
              pkgs.sqlx-cli # built with sqlite/postgres/mysql features
              pkgs.pkg-config
              pkgs.openssl # native-tls for SQLx/Axum
              pkgs.sqlite

              # frontend: Nuxt 4 (engines: ^22.22.3 || ^24.15.0 || >=26)
              pkgs.nodejs # 24.x
              pkgs.pnpm
              pkgs.bun

              # tooling
              pkgs.just
              pkgs.git
              pkgs.nixfmt
            ];

            shellHook = ''
              # store-pinned rustc cannot dlopen native libs at runtime
              export LD_LIBRARY_PATH="${
                pkgs.lib.makeLibraryPath [
                  pkgs.openssl
                  pkgs.sqlite
                ]
              }''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"

              # sqlx-cli convention; override per shell or via a real .env later
              export DATABASE_URL="''${DATABASE_URL:-sqlite://''${PWD}/dev.db}"

              # let direnv caches work without an interactive prompt
              if [ -n "''${DIRENV_FILE:-}" ]; then
                command -v direnv >/dev/null 2>&1 && direnv allow . >/dev/null 2>&1 || true
              fi
            '';
          };
        }
      );
    };
}
