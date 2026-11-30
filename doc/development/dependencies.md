# Dependency updates

Dependabot (`.github/dependabot.yml`) looks for updates and opens pull requests into `develop`: Rust crates and Go modules Monday to Thursday at 12, 16 and 20 o'clock (Berlin time), the flake's inputs at 9 and the GitHub Actions at 10 o'clock every Monday, so their pull requests are merged before the first crate run and its checks build with the new nixpkgs. Dependabot checks each crate or module on its own against the current lock file, so an update that needs a newer version of another direct dependency is only proposed once that one is merged; the repeated runs pick it up a few hours later. A new version is proposed only once it has been out for three days, Dependabot's default cooldown. GitHub reads the configuration from `main`.

- **Groups:** one pull request for all patch updates and one for all minor updates of each language; each major update gets its own.
- **Left out:** the iced, iced_android and android-activity forks, which move together by hand ([release.md](../packaging/release.md#the-android-forks)), the rclone fork and resty, pinned through `replace` ([release.md](../packaging/release.md#the-rclone-fork)), and every `github.com/ProtonMail/*` module: they come with go-proton-api and follow its versions, and some are Proton's own `-proton` builds, which an upstream release would replace. The AppImage's base image `ubuntu:22.04` sets its minimum glibc and stays as it is.

## Checks and merging

`.github/workflows/check.yml` runs on GitHub's runners for every pull request into `develop`, Dependabot's and anyone else's, for every push to `develop`, and by hand on any branch (Actions → Check → Run workflow):

1. **vendorHash** (Dependabot only): if `src/go/go.sum` changed, it builds once with `lib.fakeHash`, puts the hash the build names into `nix/package.nix`, and pushes that commit onto the pull request.
2. **Build and tests:** `nix build .#syncative-source`, which also runs `cargo test`, `go test ./...` in `src/go`, and the Android debug APK for arm64 (`BUILD_ONLY=1 scripts/android-dev.sh`), the only build that compiles the Android-only crates such as `jni` and the Kotlin side.
3. **Merge** (Dependabot only, after all three pass): squashed into `develop` if every update in the pull request is safe by its version number:
   - a patch update (`1.4.2 → 1.4.3`, `0.13.1 → 0.13.2`)
   - a minor update from 1.0 on (`1.4.2 → 1.5.0`), which semver keeps compatible
   - a flake input moving to a newer commit, which has no version number; the build has to pass

   A major update, a minor update below 1.0 (`0.13 → 0.14`, where semver allows breaking changes), a pre-release or an update without readable details stays open for review.

Both build jobs keep what they compiled in the GitHub Actions cache, so a pull request rebuilds only what it changed: the Nix job the dependencies, which `nix/package.nix` builds as a package of their own (`cargoArtifacts`, with [crane](https://github.com/ipetkov/crane)) that changes only with `Cargo.lock`, the manifests or nixpkgs; the Android job the Nix store with the SDK, the compiled crates, the Go build cache and Gradle's downloads. Only runs on `develop` save these caches, because a cache saved by a pull request is visible to that pull request alone; GitHub deletes caches unused for 7 days and the oldest ones beyond 10 GB per repository.

The tests don't cover the providers, the GUI or Android at run time, so an update that passed can still break something. It reaches users only with a release: test `develop` before releasing, and `git revert` the squashed commit of an update that broke it.
