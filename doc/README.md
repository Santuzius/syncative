# Documentation

For users, see the [README](../README.md) and the [privacy policy](../PRIVACY.md). These pages are for working on Syncative.

- **Development**
  - [Architecture](development/architecture.md): the parts of the process, start-up, the layers and what each may use, where to look for a task
  - [Conventions](development/conventions.md): branches, versions, commits, file locations, UI text, the rename from Celeste
  - [Testing](development/testing.md): the isolated desktop test instance, mock remotes, Android tests
  - [Remote changes](development/remote-changes.md): when a sync pass lists the remote and when the database stands in for it
  - [Network drive](development/network-drive.md): the beta folder mode that mounts a remote folder instead of syncing it
  - [Dependency updates](development/dependencies.md): Dependabot, the checks on pull requests, which updates merge by themselves
  - [cargo-config.example.toml](development/cargo-config.example.toml): building against local checkouts of the forks
  - [Android build](../android/README.md)
- **Packaging**
  - [Making a release](packaging/release.md): APK, AppImage, Nix, the Android forks, AppImageHub
  - [Snap](packaging/snap.md)
- **Providers**
  - [Proton Drive](providers/proton.md): app version, sign-in through the browser and with the password, refused sign-ins, whose signatures count, the two formats for file contents
  - [MEGA](providers/mega.md): research notes, plan and progress of the beta provider
  - [ownCloud, Filen, Koofr, Jottacloud](providers/new-providers.md): research notes and plan for four beta providers
  - [Sign-in through rclone's apps and Google client IDs](providers/rclone-apps.md): Dropbox and OneDrive on rclone's apps, why Google Drive needs the user's own client ID, the guide that creates it
  - [OneDrive](providers/onedrive.md): sign-in, change log, what is untested
- [To do](todo.md)
- [img/](img/): screenshots for the README and store pages
