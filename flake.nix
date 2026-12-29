{
  description = "Tern with right-to-left terminal text";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    { nixpkgs, rust-overlay, ... }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      eachSystem =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              overlays = [ rust-overlay.overlays.default ];
            }
          )
        );
    in
    {
      devShells = eachSystem (
        pkgs:
        let
          # Tests start shells and tools from /bin and /usr/bin, which NixOS
          # lacks. Each gets a short $TMPDIR of its own: nix develop's long one
          # wraps the shells' prompts, and the daemon refuses sockets in the
          # sandbox's /tmp, whose owner it can't recognize.
          testRunner = pkgs.buildFHSEnv {
            name = "tern-test-runner";
            targetPkgs = p: [
              p.bashInteractive
              p.fish
              p.python3
              # The multi-call binary's processes aren't named after the tool.
              (pkgs.lib.hiPrio (p.coreutils.override { singleBinary = false; }))
            ];
            runScript = pkgs.writeShellScript "run" ''
              dir=$(mktemp -d /tmp/tern.XXXXXX) || exit
              trap 'rm -rf -- "$dir"' EXIT
              TMPDIR=$dir "$@"
            '';
          };

          nextest = pkgs.writeShellScriptBin "cargo-nextest" ''
            export CARGO_TARGET_${pkgs.stdenv.hostPlatform.rust.cargoEnvVarTarget}_RUNNER=${testRunner}/bin/tern-test-runner
            exec ${pkgs.cargo-nextest}/bin/cargo-nextest "$@"
          '';
        in
        {
          default = pkgs.mkShell (
            {
              packages = [
                (pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml)
                (if pkgs.stdenv.hostPlatform.isLinux then nextest else pkgs.cargo-nextest)
                # Tests start bash from PATH; mkShell's own has no completion.
                pkgs.bashInteractive
                pkgs.cmake
                pkgs.just
                pkgs.pkg-config
                pkgs.python3
              ];
            }
            // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
              # Opened at run time (dlopen), so nothing links them into the binary.
              LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [
                pkgs.libGL
                pkgs.libxkbcommon
                pkgs.vulkan-loader
                pkgs.wayland
              ];
            }
          );
        }
      );

      packages.aarch64-darwin =
        let
          pkgs = import nixpkgs {
            system = "aarch64-darwin";
            overlays = [ rust-overlay.overlays.default ];
          };
          tern = pkgs.callPackage ./nix/package.nix { };
        in
        {
          inherit tern;
          default = tern;
        };

      formatter = eachSystem (pkgs: pkgs.nixfmt);
    };
}
