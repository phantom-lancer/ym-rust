<div align="center">

<img src="docs/logo.png" width="112" height="112" alt="">

# Yandex Music RS

Yandex Music in a single 26 MB exe: the same interface, 13 times less memory.

[Русский](README.md) · **English**

[![Release](https://img.shields.io/github/v/release/SpolzerMod/yamusic-rs?color=ffd60a&labelColor=1c1c1f)](https://github.com/SpolzerMod/yamusic-rs/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/SpolzerMod/yamusic-rs/total?color=2b2b30&labelColor=1c1c1f)](https://github.com/SpolzerMod/yamusic-rs/releases)
[![Stars](https://img.shields.io/github/stars/SpolzerMod/yamusic-rs?color=2b2b30&labelColor=1c1c1f)](https://github.com/SpolzerMod/yamusic-rs/stargazers)

<a href="https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs.exe"><img height="40" alt="Download for Windows" src="https://img.shields.io/badge/Windows-download%20.exe-ffd60a?style=for-the-badge&logo=windows&logoColor=white&labelColor=1c1c1f"></a>&nbsp;
<a href="#linux"><img height="40" alt="Linux: deb, rpm, AppImage" src="https://img.shields.io/badge/Linux-deb%20%C2%B7%20rpm%20%C2%B7%20AppImage-ffd60a?style=for-the-badge&logo=linux&logoColor=white&labelColor=1c1c1f"></a>&nbsp;
<a href="https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs-arm64-v8a.apk"><img height="40" alt="Download for Android" src="https://img.shields.io/badge/Android-download%20.apk-ffd60a?style=for-the-badge&logo=android&logoColor=white&labelColor=1c1c1f"></a>

<br><br>

<img src="docs/compare.gif" width="100%" alt="Slider: the official app on the left, Yandex Music RS on the right. Album and artist pages in light and dark themes">

<sub>Official app on the left, RS on the right. Same account, same page, same moment.</sub>

</div>

<br>

The official Yandex Music desktop app is a website inside Electron: seven processes and about 850 MB
of RAM. RS copies it down to the pixel, with the same fonts, colours and pages, but it is written
in Rust and draws its own window. One file, one process, 64 MB. Builds for Windows, Linux and Android.

This is an unofficial project, not affiliated with Yandex. You need your Yandex account, and Yandex
Plus for full-length tracks, just like in the official app. The interface is in Russian, English,
Uzbek or Kazakh, like the official app.

## What it does

Everything you are used to in the official app: My Wave, your collection, search, podcasts and
audiobooks, lyrics, the equalizer, the mini player. And a few things it doesn't have:

- a classic look, like the old Microsoft Store app, with its own Radio;
- downloads to regular files with cover art and tags, sorted into "Artist/Album" folders;
- a "Lite" mode without animations;
- "Listening to …" status in Discord.

<img src="docs/lyrics.gif" width="100%" alt="RS full-screen player: cover on the left, lyrics scrolling along with the track on the right">

## Numbers

| Windows | Official | RS |
| :--- | ---: | ---: |
| RAM | 852 MB | **64 MB** |
| Processes | 7 | **1** |
| Size on disk | 356 MB | **26 MB** |
| CPU | 2.9% | **0.4%** |

| Android | Official | RS |
| :--- | ---: | ---: |
| APK size | 59 MB | **12.5 MB** |
| RAM | ~235 MB | **~100 MB** |
| CPU in background | 15–26% | **2%** |

<details>
<summary><b>How it was measured</b></summary>

<br>

<img src="docs/live.gif" width="100%" alt="RAM and CPU over 50 seconds. The official app stays around 800–850 MB, RS around 60 MB. CPU averages 2.9% vs 0.4%">

Both apps run the same scripted scenario one after another: launch, For You and Trends with
scrolling at 10 s, a track at 24 s, the full-screen player with lyrics at 32 s. Private Bytes and
CPU time of all the app's processes are sampled every half second; RAM in the table is at the end.
Size is the installed official app folder against one `yamusic-rs.exe`.

Windows 11, Core i3-13100, 2560×1440 at 125%, window 1280×800. Android is an Android 15 emulator
playing in the background. Your numbers will differ, the gap stays about the same.

</details>

## Install

### Windows

1. Download [`yamusic-rs.exe`](https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs.exe)
   and put it in any folder. There is no installer, it's all one file.
2. Run it. The app shows a code: enter it at [ya.ru/device](https://ya.ru/device) from any device.

The exe isn't signed, so SmartScreen may say "Windows protected your PC" on first launch. Click
"More info", then "Run anyway". The exe is built by GitHub Actions from source, see
[how to check](#how-do-i-check-the-exe-was-built-from-this-source).

<details>
<summary><b>Updating and uninstalling</b></summary>

<br>

The app checks for new versions itself. The "Update" button downloads the new exe, checks its
SHA-256 against the release and restarts. If the folder isn't writable (like `Program Files`), it
opens the release page and you replace the file by hand.

To uninstall: turn off autostart in the settings if you enabled it, delete `yamusic-rs.exe` and the
`%APPDATA%\yamusic-rs` folder with settings and cache. Downloaded tracks are in `Music\Яндекс Музыка`.

</details>

### Linux

| System | File | Install |
| :--- | :--- | :--- |
| Debian, Ubuntu, Mint | `yamusic-rs_<version>-1_amd64.deb` | `sudo apt install ./yamusic-rs_*.deb` |
| Fedora, openSUSE | `yamusic-rs-<version>-1.x86_64.rpm` | `sudo dnf install ./yamusic-rs-*.rpm` |
| Arch | [`PKGBUILD`](packaging/aur/PKGBUILD) | `makepkg -si` |
| Anything else | [`yamusic-rs-x86_64.AppImage`](https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs-x86_64.AppImage) | `chmod +x` and run |

For ARM (Raspberry Pi 4/5, Asahi Linux) use the same files with `arm64` or `aarch64` in the name.
The app shows up in the menu as "Яндекс Музыка RS", sign-in is the same code.

<details>
<summary><b>AppImage won't start, updating, uninstalling</b></summary>

<br>

If the AppImage says `Cannot mount AppImage`, install `fuse3` or run it like this:
`APPIMAGE_EXTRACT_AND_RUN=1 ./yamusic-rs-x86_64.AppImage`.

The app tells you about new versions, a package installs over the old one with the same command.
Remove it with `apt remove` or `dnf remove`. Settings are in `~/.config/yamusic-rs`, cache in
`~/.cache/yamusic-rs`, the token in the keyring as "Яндекс Музыка RS".

</details>

### Android

Download [`yamusic-rs-arm64-v8a.apk`](https://github.com/SpolzerMod/yamusic-rs/releases/latest/download/yamusic-rs-arm64-v8a.apk)
on your phone, allow installs from your browser or file manager and sign in with the code at
[ya.ru/device](https://ya.ru/device). Music keeps playing in the background and is controlled from
the notification. New versions show up in the profile, the APK installs over the old one.

## Platforms

| System | |
| :--- | :--- |
| **Windows 11** x64 | Main platform, every version is tested. |
| **Windows 10** x64 | Works, not tested regularly. Window corners are square. |
| **Linux** x86_64 and ARM64 | glibc 2.35+: Ubuntu 22.04+, Debian 12+, Mint 21+, Fedora, openSUSE, Arch. Wayland and X11. |
| **Android** 8+ | 64-bit ARM. |
| Aurora OS | Unofficial build by [danilvoe](https://github.com/danilvoe/yamusic-rs/releases), not tested by us. |
| Windows on ARM | Should work through x64 emulation, not tested. |
| Windows 7 and 8.1 | Not supported: current Rust doesn't build for them. |
| macOS | Not planned. |

RS takes fonts and icons from the installed official app, or downloads them once from
music.yandex.ru.

## FAQ

#### Is it safe? Where does my token go?

The app never sees your password: you sign in with a code at ya.ru/device. The token is stored
encrypted (DPAPI on Windows, the keyring on Linux) and only goes to `yandex.ru` and `yandex.net`.
Besides that the app talks to GitHub for updates and to Discord on the same computer if the status
is on. No telemetry. Details and how to revoke the token are in [SECURITY.md](SECURITY.md).

#### How do I check the exe was built from this source?

Releases are built by GitHub Actions from the tag, nothing is uploaded by hand. File hashes are
printed in the build log ("SHA-256" step) and match the release. The build is reproducible: the exe,
the Linux binary and the `.deb` come out byte-for-byte identical from the same code, so you can fork
it as `yamusic-rs`, build the same tag and compare. Hash of a downloaded file:

```powershell
Get-FileHash .\yamusic-rs.exe -Algorithm SHA256
```

#### Why so little memory?

The original is a website in Chromium with separate processes for the window, the page, the GPU and
audio. RS is a regular program: the UI is written in [Slint](https://slint.dev) and drawn by
[Skia](https://skia.org) on the CPU. A GPU would make scrolling a bit cheaper, but the driver alone
takes 100–150 MB.

#### How do I switch to the classic look?

Settings → Interface → Classic. Sign-in, collection and settings are shared between the two looks.

#### Can it start in the tray?

Yes, `yamusic-rs.exe --tray`. A second launch doesn't open a second copy, it shows the open window.

#### Something broke

The log is in `%APPDATA%\yamusic-rs\log.txt`, on Linux in `~/.config/yamusic-rs/log.txt`. The
Yandex API is unofficial and changes sometimes. Open an [issue](https://github.com/SpolzerMod/yamusic-rs/issues/new/choose),
the form tells you what to attach. Questions go to [discussions](https://github.com/SpolzerMod/yamusic-rs/discussions/categories/q-a).

## Contributing

Found a bug or a mismatch with the original? Open an [issue](https://github.com/SpolzerMod/yamusic-rs/issues/new/choose).
If it's about token or update security, don't use issues, use
[Report a vulnerability](https://github.com/SpolzerMod/yamusic-rs/security/advisories/new).

Want to send code? Building and pull requests are covered in [CONTRIBUTING.md](CONTRIBUTING.md),
easier tasks are labelled [good first issue](https://github.com/SpolzerMod/yamusic-rs/labels/good%20first%20issue).

RS is free and has no ads. If it's useful to you, you can chip in via
[CloudTips](https://pay.cloudtips.ru/p/befb620d) or just star the repo.

<a href="https://star-history.com/#SpolzerMod/yamusic-rs&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=SpolzerMod/yamusic-rs&type=Date&theme=dark">
    <img alt="Star history" src="https://api.star-history.com/svg?repos=SpolzerMod/yamusic-rs&type=Date" width="100%">
  </picture>
</a>

## Development

```bash
git clone https://github.com/SpolzerMod/yamusic-rs
cd yamusic-rs
cargo run-fast
```

You need Rust 1.95+, Build Tools with C++ on Windows, a C compiler and library headers on Linux.
Details are in [CONTRIBUTING.md](CONTRIBUTING.md).

- `crates/core` — the core without UI: Yandex API, player, audio, cache and settings;
- `src/` and `ui/` — the window for Windows and Linux;
- `android/` — the Android shell.

The UI isn't drawn by eye: colours and sizes are taken from the original's CSS by scripts in
`tools/`, new screens are compared with it pixel by pixel. Code layout is in
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

### Contributors

<a href="https://github.com/SpolzerMod/yamusic-rs/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=SpolzerMod/yamusic-rs" alt="Project contributors">
</a>

## License

The code is licensed under [GNU GPL 3.0](LICENSE): you can use, change and share it, but a modified
version you distribute must use the same license and come with source. Copyright © 2026 Spolzer.

The application icon is the official Yandex Music icon and belongs to its rights holder. Yandex fonts,
icons and dictionaries are not part of the repository: RS reads them from your computer or from
music.yandex.ru.
