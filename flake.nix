{
  description = "Inspect Claude/Codex JSONL session logs";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { self, nixpkgs, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = nixpkgs.lib.genAttrs systems;
      treefmtFor =
        pkgs:
        pkgs.treefmt.withConfig {
          runtimeInputs = [
            pkgs.nixfmt
            pkgs.rustfmt
          ];
          settings = {
            tree-root-file = "flake.nix";
            formatter = {
              nixfmt = {
                command = "nixfmt";
                includes = [ "*.nix" ];
              };
              rustfmt = {
                command = "rustfmt";
                options = [
                  "--edition"
                  cargoToml.package.edition
                ];
                includes = [ "*.rs" ];
              };
            };
          };
        };
      cargoToml = builtins.fromTOML (builtins.readFile ./Cargo.toml);
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.rustPlatform.buildRustPackage {
            pname = "rust-inspect-jsonl";
            version = cargoToml.package.version;
            src = pkgs.lib.cleanSource ./.;
            cargoLock.lockFile = ./Cargo.lock;
            meta.mainProgram = "rust-inspect-jsonl";
          };
        }
      );

      checks = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = self.packages.${system}.default;
          formatting = pkgs.runCommand "check-formatting" { nativeBuildInputs = [ (treefmtFor pkgs) ]; } ''
            cp -r ${pkgs.lib.cleanSource ./.} source
            chmod -R u+w source
            cd source
            treefmt --ci --walk filesystem
            touch $out
          '';
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        {
          default = pkgs.mkShell {
            packages = with pkgs; [
              cargo
              cargo-deny
              clippy
              gnumake
              rust-analyzer
              rustc
              rustfmt
            ];
          };
        }
      );

      formatter = forAllSystems (
        system:
        let
          pkgs = nixpkgs.legacyPackages.${system};
        in
        pkgs.writeShellApplication {
          name = "treefmt-wrapper";
          runtimeInputs = [ (treefmtFor pkgs) ];
          text = ''
            args=()
            for arg in "$@"; do
              if [ "$arg" = "--check" ]; then
                args+=("--ci")
              else
                args+=("$arg")
              fi
            done
            exec treefmt "''${args[@]}"
          '';
        }
      );
    };
}
