{
  lib,
  makeRustPlatform,
  rust-bin,
  cmake,
  pkg-config,
  python3,
  makeWrapper,
  rcodesign,
}:
# Tern.app for Apple silicon, as `just tern-install` builds it. It is signed ad
# hoc: macOS keys privacy grants to the build's hash, and Tern keeps its secrets
# in files, not the keychain. It carries no build commit, so it never updates
# itself.
let
  toolchain = rust-bin.fromRustupToolchainFile ../rust-toolchain.toml;
  rustPlatform = makeRustPlatform {
    cargo = toolchain;
    rustc = toolchain;
  };
in
rustPlatform.buildRustPackage {
  pname = "tern";
  # The upstream release this fork is merged up to.
  version = "1.0.7";

  src = lib.cleanSource ../.;

  cargoLock = {
    lockFile = ../Cargo.lock;
    allowBuiltinFetchGit = true;
  };

  nativeBuildInputs = [
    cmake
    pkg-config
    python3
    makeWrapper
    rcodesign
  ];
  dontUseCmakeConfigure = true;
  # The crates' bundled C libraries, as in upstream's releases.
  dontCargoUseSystemLibs = true;

  cargoBuildFlags = [
    "-p"
    "tern"
    "-p"
    "tern-tray"
  ];
  buildFeatures = [ "luau-jit" ];

  env = {
    TERN_VERSION = "1.0.7";
    CARGO_INCREMENTAL = "0";
  };

  # The tests need fixtures from the CDN.
  doCheck = false;

  installPhase = ''
    runHook preInstall
    release=target/$(rustc -vV | sed -n 's/^host: //p')/release
    mkdir -p $out/Applications
    HOME=$TMPDIR $release/tern bundle --helper $release/tern-tray --out $out/Applications
    runHook postInstall
  '';

  # Last, as nothing may change inside the bundle once it is signed.
  dontStrip = true;
  postFixup = ''
    rcodesign sign --entitlements-xml-path ${../app/tern/assets/macos-entitlements.plist} \
      $out/Applications/Tern.app
    makeWrapper $out/Applications/Tern.app/Contents/MacOS/tern $out/bin/tern \
      --set-default TERN_CRASH_REPORTS 0
  '';

  meta = {
    description = "GPU-accelerated terminal with persistent sessions and scripting";
    homepage = "https://github.com/noamsto/tern";
    license = lib.licenses.mit;
    mainProgram = "tern";
    platforms = [ "aarch64-darwin" ];
  };
}
