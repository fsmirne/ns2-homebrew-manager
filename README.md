# NS2 Homebrew Manager (`ns2-homebrew-manager`)

A single-binary, cross-platform PC Homebrew Manager and local web dashboard for the **Nintendo Switch 2** (`kaiHEN` / `ounce-hbmenu` ecosystem), paired with the automated [`ns2-homebrew-store`](../ns2-homebrew-store) catalog.

## Features
- **Automated Homebrew Store:** Fetches the live Switch 2 catalog from [`ns2-homebrew-store`](https://github.com/fsmirne/ns2-homebrew-store) (automatically updated every 6 hours via GitHub Actions whenever upstream releases publish updates), plus supports adding custom third-party JSON repositories.
- **PC Library + 1-Click Update All:** Keeps a clean local mirror of your Switch 2 microSD layout (`switch/`, `kaihen/`, etc.) with SHA-256 verification, version comparison, and safe uninstall tracking (removes only managed files, never touches user saves or `Nintendo/`).
- **Direct SD Card Mode & Differential SD Sync:** Auto-detects inserted microSD cards (highlighting Switch SD layouts) and copies only new/changed files — or enable **Direct SD Mode** to manage directly on the card.
- **USB MTP Sync (No SD Card Removal!):**
  - **Windows:** Native Windows Portable Devices (**WPD**) COM API — zero external drivers or tools required.
  - **Linux & macOS:** Supports GVFS MTP mounts and `libmtp` (`mtp-tools`).
  - Works with Switch 2 MTP homebrew such as **Kai-MTP**, **OunceMTP**, and **NS2xUSBDirect** (as well as Switch 1 **DBI**).
- **Local `.nro` / `.zip` / `.ovl` Import:** Drag and drop any local homebrew package into the dashboard; smart archive inspection automatically places SD-root zips at `sd:/` and standalone `.nro` files into `sd:/switch/<app>/`.

## Quick Start

### Run from Binary
```powershell
# Windows
.\ns2-hbmgr.exe

# Point directly at a custom library folder or mounted SD card
.\ns2-hbmgr.exe --library-dir D:\ns2_library --sd-dir E:\
```
```bash
# macOS / Linux
./ns2-hbmgr --library-dir ~/ns2_library --sd-dir /Volumes/SWITCH2SD
```

Your browser will open automatically to `http://127.0.0.1:8085`.

### CLI Options
| Flag | Default | Description |
| :--- | :--- | :--- |
| `--library-dir <PATH>` | `./ns2_library` | Local PC directory storing staged SD files, config, and state |
| `--sd-dir <PATH>` | *(none)* | Default target microSD root directory |
| `--port <PORT>` | `8085` | Local HTTP port for the web dashboard |
| `--no-browser` | `false` | Do not auto-open the web browser on startup |

## Building from Source
Requires [Rust](https://rustup.rs/) (1.75+).
```bash
cargo build --release
# Output: target/release/ns2-hbmgr (or ns2-hbmgr.exe on Windows)
```

## Companion Store Repository
The automated catalog lives in its own repository: **`ns2-homebrew-store`**, which tracks Switch 2 homebrew releases (including `kaiHEN`, `Kai-MTP`, `NS2xUSBDirect`, `JKSV-NS2`, `hpak`, and community apps from `ouncebrew/hblist`) and regenerates `catalog.json` automatically every 6 hours.
