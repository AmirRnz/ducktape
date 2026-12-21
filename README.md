<p align="center">
  <img src="assets/ducktape.png" width="128" alt="DuckTape"/>
</p>

<h1 align="center">DuckTape</h1>

<p align="center">
  Fast, lightweight software KVM and on-demand virtual second display for Windows.
</p>

<p align="center">
  <a href="https://github.com/AmirRnz/ducktape/actions/workflows/ci.yml"><img src="https://github.com/AmirRnz/ducktape/actions/workflows/ci.yml/badge.svg" alt="CI"/></a>
  <a href="https://github.com/AmirRnz/ducktape/releases"><img src="https://img.shields.io/github/v/release/AmirRnz/ducktape?color=F5C518" alt="Release"/></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20(x64)-2F3640" alt="Platform"/>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-F5C518" alt="MIT License"/></a>
</p>

---

DuckTape lets one keyboard and mouse seamlessly control two Windows machines side by side over your local network, and optionally extends your Server desktop onto the Client screen as an on-demand second display. When no windows are placed on the extended display, video capture and streaming sleep automatically so the Client uses zero decode overhead and operates normally as an independent PC.

## Features

- **Low-Latency Software KVM:** Moves pointer, keyboard, scroll, and clipboard (`Ctrl+C` / `Ctrl+V` for text and images) smoothly across any configured screen edge.
- **Resilient Over Wi-Fi:** Adaptive 250 Hz motion coalescing with immediate discrete event flushes, an unacked event tail + state bitmask recovery over UDP so keys or mouse buttons never get stuck on packet loss, and automatic suppression of periodic Windows Wi-Fi background roaming scans while connected.
- **On-Demand Extended Display (Smart-Sleep):** Pairs with an open-source Virtual Display Driver (`MttVDD` / `ParsecVDD`) or a fallback single-window teleport shortcut (`Ctrl+Alt+Right`). Capture and encoding sleep completely whenever no Server windows occupy the virtual monitor.
- **Hybrid `DuckTile` + Hardware H.264 Pipeline:** Streams crisp lossless 4:4:4 `MoveRect` + XOR-delta LZ4 tiles (`DuckTile`) for desktop text and code, automatically switches to low-latency hardware H.264 during sustained full-screen motion, and adapts swapchain/decoder presentation for older WDDM GPUs.
- **End-to-End Local Encryption:** Peer authentication via X25519 key exchange + 6-digit PIN verification, with all control, input, and video streams encrypted using `ChaCha20-Poly1305` on your LAN. Zero cloud services or accounts required.
- **Small Native Footprint:** Pure Rust binaries compiled directly against Win32, Direct2D, Direct3D 11, and DXGI with no `.NET`, runtime redistributables, or embedded browser engines.

## Platform Support & Requirements

| Component | Supported Platforms |
| :--- | :--- |
| **Operating System** | Windows 10 (1809+) and Windows 11 (x64) |
| **Architecture** | `x86_64` |
| **Network** | Local LAN (Ethernet and/or Wi-Fi on the same subnet) |
| **Privileges** | Standard user for daily operation; UAC prompt once for firewall rules, sign-in auto-start, or installer |

> **Scope:** Windows x64 is the currently supported target. Cross-platform support (Linux / macOS) is planned for future releases.

## Installation & Quick Start

Download the latest release from [**GitHub Releases**](https://github.com/AmirRnz/ducktape/releases):

1. **Installer (Recommended):** Run `DuckTape-Setup.exe` on both machines.
   - Choose **Server** on the PC whose mouse and keyboard you want to share.
   - Choose **Client** on the PC whose screen sits beside it.
   - The installer configures LocalSubnet firewall rules, optional sign-in startup, and launches DuckTape into Settings.
2. **Portable Executable:** Download `ducktape.exe` and run it directly without installation. Firewall and startup rules can be configured with one click inside Settings or the tray menu.

### Pairing Your Devices

1. Open **Settings** on both machines (opens automatically on first launch if unpaired).
2. Confirm one machine is set to **Server** and the other to **Client**.
3. On one machine, click **Generate** to create a 6-digit pairing PIN.
4. Type that PIN on the other machine and click **Pair**.
5. On the **Server**, drag the **Client** monitor tile to match your physical desk layout and click **Save & Apply**.

### Virtual Second Display (Optional)

To drag any application window smoothly across the screen edge onto the Client:
- Tick **Install Virtual Display Driver** during Server installation, or click **Virtual Display Driver** in Settings (runs `scripts/install-vdd.ps1`).
- Without a virtual display driver installed, you can still stream the active foreground window using `Ctrl+Alt+Right`.

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl + Alt + Right` | Send the active Server window to the Client display |
| `Ctrl + Alt + Space` | Toggle between the extended display view and the Client desktop |
| `Ctrl + Alt + Shift + R` | Release captured mouse and keyboard back to the Server |

## CLI Reference

```text
ducktape.exe                    Start system tray daemon
ducktape.exe --settings         Open Settings window
ducktape.exe --server           Start in Server role
ducktape.exe --client           Start in Client role
ducktape.exe --pair [PIN]       Trigger PIN pairing on running daemon
ducktape.exe --status           Query running daemon status
ducktape.exe --quit             Shut down running daemon cleanly
ducktape.exe --benchmark        Run local input, codec & GPU benchmarks
```

`DuckTape-Setup.exe` also supports silent deployment via `--silent --role server|client`, `--verify-payload`, and `--uninstall`.

## Architecture

DuckTape separates control, input, and video streams to prevent head-of-line blocking:
- **Discovery:** UDP probe beacons (`41970`) across cached peer IP, per-interface subnet broadcast, global broadcast, and multicast (`239.255.77.77`).
- **Control & Clipboard:** `TCP_NODELAY` channel (`41971`) for key exchange, display wake/sleep signals, and clipboard transfers.
- **Input:** Raw Input + low-level hooks over a wait-free SPSC ring buffer into encrypted UDP (`41972`).
- **Video:** Adaptive hybrid DXGI Desktop Duplication encoder (`DuckTile` 4:4:4 + hardware H.264) over paced UDP with Reed-Solomon FEC (`41973`).

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for detailed design trade-offs.

## Building from Source

Requires [Rust](https://rustup.rs/) (`stable-x86_64-pc-windows-gnu` toolchain) and MSYS2 `mingw-w64-x86_64-binutils` (`windres`, `dlltool`, `as`, `ld`):

```powershell
# Run workspace unit tests and build dist\ducktape.exe + dist\DuckTape-Setup.exe
.\scripts\build.ps1 -Test -Release
```

## Roadmap

- Multi-client layout topologies beyond 1:1 Server–Client pairs
- Linux (Wayland/X11) and macOS Client/Server support
- Signed installer binaries

## License

DuckTape is released under the [MIT License](LICENSE).
