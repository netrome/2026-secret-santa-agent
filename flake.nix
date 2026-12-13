{
  description = "Secret santa coordinator: a zink chat bot";

  # Same two inputs as zink: nixpkgs, plus rust-overlay for a toolchain new
  # enough for zink's crates (edition 2024, rust >= 1.97).
  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { self, nixpkgs, rust-overlay }:
    let
      systems = [ "x86_64-linux" "aarch64-linux" ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f (import nixpkgs {
        inherit system;
        overlays = [ rust-overlay.overlays.default ];
      }));
      toolchainFor = pkgs: pkgs.rust-bin.stable.latest.default;
    in
    {
      # `nix build` / `nix run . -- --data ./data ...`
      packages = forAllSystems (pkgs:
        let
          rustToolchain = toolchainFor pkgs;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = rustToolchain;
            rustc = rustToolchain;
          };
        in
        rec {
          secret-santa = rustPlatform.buildRustPackage {
            pname = "secret-santa";
            version = "0.1.0";
            src = ./.;
            cargoLock = {
              lockFile = ./Cargo.lock;
              # zink is a git dependency; its rev is pinned in Cargo.lock.
              allowBuiltinFetchGit = true;
            };
            meta.mainProgram = "secret-santa";
          };
          default = secret-santa;
        });

      # `nix develop` — cargo, clippy, rustfmt.
      devShells = forAllSystems (pkgs: {
        default = pkgs.mkShell {
          packages = [ (toolchainFor pkgs) ];
        };
      });

      formatter = forAllSystems (pkgs: pkgs.nixpkgs-fmt);
    };
}
