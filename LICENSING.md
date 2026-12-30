# Licensing
Copyright © 2022-2024 Hunter Wittenborn, © 2026 Alexander Menzel and contributors

The default license for this repository is the [GNU GPL](./LICENSE), version 3 or (at your option) any later version. It also covers Syncative as a whole, such as the app you download.

## Changes to the original
Syncative is a modified version of [Celeste](https://github.com/hwittenborn/celeste), forked on 2026-04-16 from commit 9ce1e33 and renamed in 2026. The git history records every change with its date.

## MIT License
The Go code in `src/go/`, including its bridge to Rust, was written for Syncative and is under the [MIT License](./src/go/LICENSE), so it can be reused in other projects. Two folders in it contain code by other authors and have their own license files, see below.

## Third-party parts
| Part | Source | License |
|---|---|---|
| `src/go/proton/api/` | [go-proton-api](https://github.com/ProtonMail/go-proton-api), © 2020 James Houlahan, © 2022 Proton AG | [MIT](https://github.com/ProtonMail/go-proton-api/blob/master/LICENSE) |
| `src/go/proton/drive/` | partly ported from [Proton-API-Bridge](https://github.com/rclone/Proton-API-Bridge), © 2023 Chun-Hung Tseng | [MIT](./src/go/proton/drive/LICENSE) |
| Icon paths in `src/icons.rs` | [Tabler Icons](https://tabler.io/icons), © 2020-2024 Paweł Kuna | MIT |
| Speedometer icon in `src/icons.rs` | [Ionicons](https://ionic.io/ionicons), © 2015-present Ionic | MIT |
| `assets/badge-obtainium.png` | [Obtainium](https://github.com/ImranR98/Obtainium), © Imran R. aka ImranR98, trimmed | GPL-3.0 |
| `assets/badge-appimage.svg` | Khushraj Rathod, from [docs.appimage.org](https://docs.appimage.org) | CC0 1.0 (public domain) |
