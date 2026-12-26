{
  description = "Make coding agents speak the Agent Client Protocol, with the same capabilities whatever the agent";

  nixConfig = {
    extra-substituters = [ "https://acp-adapter.cachix.org" ];
    extra-trusted-public-keys = [
      "acp-adapter.cachix.org-1:0Zm6IZggT0ivR1xiy7CaZ2dlP5XPasM8gB8CxE+rwJk="
    ];
  };

  inputs = {
    nixpkgs.url = "https://channels.nixos.org/nixos-unstable/nixexprs.tar.xz";
    rust-overlay = {
      url = "git+https://github.com/oxalica/rust-overlay?shallow=1";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
    nix-github-release = {
      url = "github:lambdalisue/nix-github-release/v0.1.3";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      crane,
      nix-github-release,
      ...
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs systems (system: f system);
      pkgsFor =
        system:
        import nixpkgs {
          inherit system;
          overlays = [ (import rust-overlay) ];
        };
    in
    {
      packages = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          inherit (pkgs) lib;
          rust = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
          craneLib = (crane.mkLib pkgs).overrideToolchain (_: rust);
          # The tag this flake was fetched at, from VERSION; see
          # github:lambdalisue/nix-github-release.
          version = nix-github-release.lib.version { inherit self; };
          build = {
            pname = "acp-adapter";
            # Cargo.toml's placeholder, so the dependency layer stays cached
            # across releases; the package itself is stamped with the version.
            version = "0.0.0";
            src = lib.fileset.toSource {
              root = ./.;
              fileset = lib.fileset.unions [
                ./Cargo.toml
                ./Cargo.lock
                ./crates
              ];
            };
            strictDeps = true;
            buildInputs = lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.libiconv ];
            # The tests run in CI and with `just test`.
            doCheck = false;
          };
          acp-adapter = craneLib.buildPackage (
            nix-github-release.lib.stampCargo { inherit pkgs version; } (
              build // { cargoArtifacts = craneLib.buildDepsOnly build; }
            )
          );
        in
        {
          inherit acp-adapter;
          default = acp-adapter;
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = pkgsFor system;
          rust = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
          # Say why each package beyond these is here.
          packages = [
            rust
            pkgs.just
            # `just workflows`: the workflow files' lint and audit.
            pkgs.actionlint
            pkgs.zizmor
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.libiconv ];
          # Claude Code is unfree; nothing else in the shells is.
          agentPkgs = import nixpkgs {
            inherit system;
            config.allowUnfreePredicate = pkg: nixpkgs.lib.getName pkg == "claude-code";
          };
        in
        rec {
          # Cross-link Darwin code on Linux; the SDK is a build input only.
          cross = pkgs.mkShell {
            packages = [
              # Without rust-src: with it, rustc writes the standard library's
              # own paths, in /nix/store, into what it builds.
              (rust.override {
                extensions = [ ];
                targets = [ "aarch64-apple-darwin" ];
              })
              pkgs.cargo-zigbuild
              pkgs.just
            ];
            MACOSX_DEPLOYMENT_TARGET = "11.0";
            SDKROOT = pkgs.runCommand "macos-sdk-26.1" { } ''
              mkdir -p "$out"
              tar -xJf ${
                pkgs.fetchurl {
                  url = "https://github.com/joseluisq/macosx-sdks/releases/download/26.1/MacOSX26.1.sdk.tar.xz";
                  sha256 = "beee7212d265a6d2867d0236cc069314b38d5fb3486a6515734e76fa210c784c";
                }
              } -C "$out" --strip-components=1
            '';
          };
          default = pkgs.mkShell { inherit packages; };
          # The agents acp-adapter runs, at the versions nixpkgs carries, to
          # record a replay fixture or try a backend by hand. Kept out of the
          # default shell: CI replays recordings and never runs an agent, and
          # these are large. Each agent still needs the user's own sign-in.
          agents = pkgs.mkShell {
            packages = packages ++ [
              agentPkgs.claude-code
              agentPkgs.codex
              agentPkgs.gemini-cli
              agentPkgs.opencode
              agentPkgs.goose-cli
              agentPkgs.qwen-code
              agentPkgs.pi-coding-agent
            ];
          };
        }
      );

      formatter = forAllSystems (system: nixpkgs.legacyPackages.${system}.nixfmt);
    };
}
