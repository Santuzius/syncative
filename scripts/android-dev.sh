#!/usr/bin/env bash
# Builds Syncative for Android (arm64 unless ABI is set), installs it on the USB phone and starts it. Needs rustup with the Android targets and android/shell.nix (NDK, SDK, Gradle).
#   scripts/android-dev.sh            build, install, start
#   ABI=x86_64 scripts/android-dev.sh for the emulator
#   LIB_ONLY=1 scripts/android-dev.sh only builds the native libraries
#   BUILD_ONLY=1 scripts/android-dev.sh builds the APK without a phone (the Android check in .github/workflows/check.yml)
# The APK is the debug variant (with optimised native libraries), so `adb shell run-as io.github.santuzius.syncative` can reach the app's files.
set -euo pipefail
REPO="$(cd "$(dirname "$0")/.." && pwd)"
# The SDK is unfree, so Nix builds it locally, which takes several minutes; the GC root temp/android-sdk keeps it through garbage collections.
mkdir -p "$REPO/temp"
nix-build "$REPO/android/shell.nix" -A inputDerivation -o "$REPO/temp/android-sdk" 2>&1 >/dev/null | grep -v 'making symlink' >&2 || true
export ANDROID_NDK_HOME="${ANDROID_NDK_HOME:-$(nix-shell "$REPO/android/shell.nix" --run 'echo "$ANDROID_NDK_HOME"')}"
abi="${ABI:-arm64-v8a}"
log="$REPO/temp/android-cargo.log"
cd "$REPO/android"
rm -rf app/src/main/jniLibs
case "$abi" in arm64-v8a) triple=aarch64-linux-android ;; armeabi-v7a) triple=armv7-linux-androideabi ;; x86_64) triple=x86_64-linux-android ;; x86) triple=i686-linux-android ;; esac
# The build runs in the desktop dev shell for Go, libclang (for bindgen) and the C compiler that links the build scripts: a build script linked against another glibc than libclang's cannot load it. cargo-ndk comes from android/shell.nix, Rust from rustup, whose Android standard libraries cargo-ndk needs. bindgen gets the NDK's headers instead of the host's.
cargo_ndk_bin="$(nix-shell "$REPO/android/shell.nix" --run 'dirname "$(command -v cargo-ndk)"')"
export "BINDGEN_EXTRA_CLANG_ARGS_${triple//-/_}=--sysroot=$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/sysroot"
rust_bin="$(dirname "$(rustup which cargo)")"
export REPO abi cargo_ndk_bin rust_bin
# The dev shell's mold flags and host bindgen arguments are for the desktop build only; with its CC, CXX, AR and RANLIB set, cargo-ndk would replace those instead of setting the Android target's own, and host build scripts would get the NDK's compiler.
if ! nix-shell "$REPO/shell.nix" --run 'env -u RUSTFLAGS -u BINDGEN_EXTRA_CLANG_ARGS -u CC -u CXX -u AR -u RANLIB PATH="$rust_bin:$cargo_ndk_bin:$PATH" cargo ndk --platform 26 -t "$abi" -o app/src/main/jniLibs --manifest-path "$REPO/Cargo.toml" build --lib --release' > "$log" 2>&1; then
  if grep -q '^error' "$log"; then sed -n '/^error/,$p' "$log" | grep -v -e '^  cargo:' -e '^  go: downloading' | head -80; else tail -40 "$log"; fi
  exit 1
fi
# The Go part is a shared library on Android (see src/go/build.rs); cargo-ndk only copies the cdylib.
go_so="$(find "$REPO/target/$triple/release/build" -name libsyncative_go.so -printf '%T@ %p\n' | sort -n | tail -1 | cut -d' ' -f2)"
cp "$go_so" "app/src/main/jniLibs/$abi/"
[ -n "${LIB_ONLY:-}" ] && exit 0
gradle_log="$REPO/temp/android-gradle.log"
if ! nix-shell shell.nix --run 'gradle --quiet assembleDebug' > "$gradle_log" 2>&1; then
  grep -v 'making symlink' "$gradle_log" | tail -60; exit 1
fi
grep -v 'making symlink' "$gradle_log" || true
[ -n "${BUILD_ONLY:-}" ] && exit 0
adb ${SERIAL:+-s $SERIAL} install -r app/build/outputs/apk/debug/app-debug.apk >/dev/null
adb ${SERIAL:+-s $SERIAL} logcat -c
adb ${SERIAL:+-s $SERIAL} shell am start -n io.github.santuzius.syncative/.SyncativeActivity >/dev/null
