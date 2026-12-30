# Syncative package, built fully inside the Nix sandbox: the Go c-archive (librclone + native Proton client) is built by src/go/build.rs from vendored Go modules, so no pre-built libsyncative_go.a and no network access are needed.
{
  lib,
  pkgs,
  craneLib,
  buildGoModule,
  fetchFromGitHub,
  runCommand,
  makeWrapper,
  makeDesktopItem,
  copyDesktopItems,
  src,
}:

let
  cargoToml = lib.importTOML ../Cargo.toml;
  version = cargoToml.workspace.package.version;

  # The project's dev shell is the single source of build and runtime dependencies.
  shell = import ../shell.nix { inherit pkgs; };

  # src/go/proton/api is a git submodule, which flake sources (and GitHub tarballs) don't include; pin the same commit here. Keep `rev` in sync with `git submodule status`.
  protonApi = fetchFromGitHub {
    owner = "ProtonMail";
    repo = "go-proton-api";
    rev = "79fbe0626d9b737a5a2b447e1f66e4bee4717763";
    hash = "sha256-4avLvz4a6m1MTmwULFDkZiPydJNWPe4HFD6vZNJIQqA=";
  };

  fullSrc = runCommand "syncative-source-${version}" { } ''
    cp -r ${src} $out
    chmod -R u+w $out
    rm -rf $out/src/go/proton/api $out/target $out/temp
    cp -r ${protonApi} $out/src/go/proton/api
  '';

  # Fixed-output derivation holding `go mod vendor` of src/go (including the replaced ./proton/api). Update `vendorHash` when src/go/go.mod or go.sum change: set it to lib.fakeHash, build, and copy the hash from the error.
  goModules =
    (buildGoModule {
      pname = "syncative-go";
      inherit version;
      src = fullSrc;
      modRoot = "src/go";
      vendorHash = "sha256-bOYdpvhFykqEjwx8VYi74DS93PjBiFodQokngSA8SIg=";
    }).goModules;

  # Shared by the dependency build and the package, so the package can reuse the dependencies' target directory.
  commonArgs = {
    pname = "syncative";
    inherit version;
    # Git dependencies (the iced, iced_android and android-activity forks) are fetched by the commit in Cargo.lock.
    cargoVendorDir = craneLib.vendorCargoDeps { cargoLock = ../Cargo.lock; };

    # Some dependencies use unstable rustc features gated behind RUSTC_BOOTSTRAP. libsqlite3-sys links nixpkgs' SQLite instead of compiling its bundled copy.
    env = {
      RUSTC_BOOTSTRAP = 1;
      LIBSQLITE3_SYS_USE_PKG_CONFIG = 1;
    };

    # Nix brings its own Rust toolchain.
    nativeBuildInputs = builtins.filter (p: !(builtins.elem (p.pname or "") [ "rustc" "cargo" ])) shell.nativeBuildInputs;
    buildInputs = shell.buildInputs ++ [ pkgs.sqlite ];
  };

  # Every crate this workspace depends on, compiled once per Cargo.lock: its source holds only the manifests and build scripts, which crane replaces with empty stand-ins, so editing the code doesn't rebuild it. The check workflow caches it between runs.
  cargoArtifacts = craneLib.buildDepsOnly (commonArgs // {
    src = lib.fileset.toSource {
      root = ../.;
      fileset = lib.fileset.unions [ ../Cargo.toml ../Cargo.lock ../build.rs ../src/go/Cargo.toml ../src/go/build.rs ];
    };
    # Only `cargo build` and the test build are needed; `cargo check` would compile everything a third time.
    cargoCheckCommand = "true";
  });

  desktopItem = makeDesktopItem {
    name = "syncative";
    desktopName = "Syncative";
    genericName = "File Synchronization Client";
    comment = "Sync local folders with Google Drive, Proton Drive or Dropbox";
    exec = "syncative";
    icon = "syncative-icon";
    categories = [ "Utility" "FileTransfer" "Network" ];
    keywords = [ "sync" "cloud" "backup" "rclone" ];
    startupWMClass = "syncative";
  };
in
craneLib.buildPackage (commonArgs // {
  inherit cargoArtifacts;
  src = fullSrc;

  nativeBuildInputs = commonArgs.nativeBuildInputs ++ [
    makeWrapper
    copyDesktopItems
  ];

  preBuild = ''
    cp -r --no-preserve=mode ${goModules} src/go/vendor
    export GOFLAGS=-mod=vendor GOPROXY=off GOTOOLCHAIN=local GOCACHE=$TMPDIR/go-cache
  '';

  desktopItems = [ desktopItem ];

  # For the check workflow, which keeps it in its cache.
  passthru = { inherit cargoArtifacts; };

  # The cdylib is the Android app's library and of no use here.
  postInstall = ''
    rm -rf $out/lib
    install -Dm 644 assets/syncative-icon.svg $out/share/icons/hicolor/scalable/apps/syncative-icon.svg
  '';

  # winit/wgpu load Wayland, X11 and Vulkan libraries at run time.
  postFixup = ''
    wrapProgram $out/bin/syncative \
      --prefix LD_LIBRARY_PATH : ${shell.LD_LIBRARY_PATH}
  '';

  meta = {
    description = "GUI file synchronization client for Google Drive, Proton Drive and Dropbox";
    homepage = "https://github.com/Santuzius/syncative";
    license = lib.licenses.gpl3Plus;
    mainProgram = "syncative";
    platforms = lib.platforms.linux;
  };
})
