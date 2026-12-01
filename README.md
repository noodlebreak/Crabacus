<p align="center"><img src="assets/icon.png" width="160" alt="Crabacus icon: a crab counting on an abacus"></p>

<h1 align="center">Crabacus</h1>

<p align="center">A crab (Rust) counting furiously on an abacus: instant file counts and folder sizes for any folder tree.</p>

Crabacus is a small desktop app for Windows, Linux and macOS. Pick a folder once, such as a backup drive full of photos and videos. Crabacus reads the whole tree in one pass, then shows the file count, total size and subfolder count of every folder inside it. Browsing into subfolders reads from memory, so each click answers in under a millisecond.

## Features

- Index a root folder once. Every subfolder's totals are ready after that one scan.
- Sortable table of subfolders: files, size, subfolder count and share of the parent folder.
- Live progress while indexing: folders read, files counted and bytes so far, with a Cancel button. Other indexed folders stay browsable during a scan.
- Detects the drive type and picks the number of parallel reads: 2 for spinning disks (USB hard drives), up to 16 for SSDs, 8 for network drives.
- Saves the results, so reopening the app shows the last totals and their age. "Rescan" refreshes them.
- A command line tool, `crabacus-cli`, prints the totals for one or more folders.

## Speed

On an Apple Silicon Mac with an internal SSD, a folder of 102,241 files and 17,117 subfolders indexes in about 250 to 450 ms. 766,504 files take about 4 seconds. The first scan of a spinning USB drive is limited by the disk's seek time, so it is slower. Later visits read the saved index instantly.

## Download

Prebuilt executables are on the [Releases](https://github.com/noodlebreak/Crabacus/releases) page:

| System | File |
|---|---|
| Windows (x86_64) | `crabacus-windows-x86_64.exe` |
| Linux (x86_64) | `crabacus-linux-x86_64` |
| macOS (Apple Silicon) | `crabacus-macos-arm64` |

On Linux, mark the file executable first: `chmod +x crabacus-linux-x86_64`.

The executables are not signed with a paid certificate. Windows SmartScreen may ask for confirmation ("More info", then "Run anyway"). macOS may block a downloaded binary until it is allowed in System Settings, Privacy and Security.

## Build from source

Requires a recent stable [Rust](https://rustup.rs) toolchain.

```bash
git clone https://github.com/noodlebreak/Crabacus.git
cd Crabacus
cargo build --release
./target/release/crabacus            # the GUI
./target/release/crabacus-cli <dir>  # the command line tool
```

Ubuntu needs these libraries to build the GUI:

```bash
sudo apt-get install -y libxkbcommon-dev libwayland-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev
```

On macOS, `scripts/install-macos.sh` wraps the build into `~/Applications/Crabacus.app` and pins it to the Dock.

## What it reads and writes

Crabacus only lists folders and reads file sizes. It never opens, changes, moves or deletes your files. Symbolic links are counted as files and never followed.

The only file it writes is its saved index:

| System | Location |
|---|---|
| Windows | `%APPDATA%\crabacus\index.json` |
| macOS | `~/Library/Application Support/crabacus/index.json` |
| Linux | `$XDG_DATA_HOME/crabacus/index.json` (default `~/.local/share`) |

Sizes are logical file sizes, the same number a file's Properties window shows as "Size". They can differ from the space used on disk.

## License

[MIT](LICENSE). The software is provided "as is", without warranty of any kind.
