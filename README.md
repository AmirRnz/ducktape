<p align="center">
  <img src="assets/ducktape.png" width="128" alt="DuckTape"/>
</p>

<h1 align="center">DuckTape</h1>

<p align="center">
  Fast, lightweight software KVM and zero-driver app window sharing over LAN.
</p>

<p align="center">
  <a href="https://github.com/AmirRnz/ducktape/actions/workflows/ci.yml"><img src="https://github.com/AmirRnz/ducktape/actions/workflows/ci.yml/badge.svg" alt="CI"/></a>
  <a href="https://github.com/AmirRnz/ducktape/releases"><img src="https://img.shields.io/github/v/release/AmirRnz/ducktape?color=F5C518" alt="Release"/></a>
  <img src="https://img.shields.io/badge/platform-Windows%2010%20%2F%2011%20(x64)-2F3640" alt="Platform"/>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-F5C518" alt="MIT License"/></a>
</p>

---

DuckTape lets one keyboard and mouse seamlessly control two computers side by side over your local network, and project any running application window onto the Client screen as an interactive native desktop window—with automatic off-screen window parking when a secondary or virtual display is attached.

## Features

- **Low-Latency Software KVM:** Moves pointer, keyboard, scroll, and clipboard (`Ctrl+C` / `Ctrl+V` for text and images) smoothly across any configured screen edge.
- **Native App Window Sharing:** Captures an individual Server window directly via Windows Graphics Capture (`WGC`) with automatic `PrintWindow` fallback—no custom driver bundled in DuckTape, and works out of the box on single-monitor PCs.
- **Off-Screen Secondary Display Parking:** If your Server PC has a secondary display space (such as a $3 HDMI/DP dummy plug or the signed open-source [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)), DuckTape automatically parks the shared window there—completely off your primary monitor—so **100% of apps** (including UWP/Store apps like Calculator, Electron apps like Discord, right-click menus, and drag-and-drop) work natively without ever popping over your main screen. DuckTape fences your PC mouse off the parking display, restores main-monitor focus when your cursor returns, and moves every parked window right back to your primary monitor when sharing stops.
- **Two-Way Interactive Control:** Opens a resizable native window on the Client; clicks, scroll wheel, keyboard input, and window resizes drive the live application on the Server, and closing the viewer simply stops sharing without closing the app.
- **Resilient Over Wi-Fi:** Adaptive motion coalescing with immediate discrete event flushes, unacked event tail + state bitmask recovery over UDP so keys or mouse buttons never get stuck on packet loss, and suppression of periodic Windows Wi-Fi background roaming scans while connected.
- **Crisp `DuckTile` Video Pipeline:** Streams lossless 4:4:4 `DuckTile` dirty-tile deltas for crisp text and code, switching automatically to adaptive `DuckTile Motion` during heavy scrolling/video followed by a lossless refinement pass.
- **End-to-End Local Encryption:** Peer authentication via X25519 key exchange + 6-digit PIN verification, with all control, input, and video streams encrypted using `ChaCha20-Poly1305` on your LAN. Zero cloud services or accounts required.
- **Small Native Footprint:** Pure Rust binaries compiled directly against Win32, Direct2D, Direct3D 11, and DXGI with no `.NET`, runtime redistributables, or embedded browser engines.

## Platform Support & Requirements

| Component | Supported Platforms |
| :--- | :--- |
| **Operating System** | Windows 10 (1903+) and Windows 11 (x64) |
| **Architecture** | `x86_64` |
| **Network** | Local LAN (Ethernet and/or Wi-Fi on the same subnet) |
| **Privileges** | Standard user for daily operation; UAC prompt once for firewall rules, sign-in auto-start, or installer |

> **Scope:** Windows x64 is the currently supported target. Cross-platform support (Linux / macOS) is planned for future releases.

## Installation & Quick Start

Download the latest release from [**GitHub Releases**](https://github.com/AmirRnz/ducktape/releases):

1. **Installer (Recommended):** Run `DuckTape-Setup.exe` on both machines.
   - Choose **Server** on the PC whose mouse, keyboard, or app windows you want to share.
   - Choose **Client** on the PC sitting beside it.
   - The installer configures LocalSubnet firewall rules, optional sign-in startup, and launches DuckTape into Settings.
2. **Portable Executable:** Download `ducktape.exe` and run it directly without installation. Firewall and startup rules can be configured with one click inside Settings or the tray menu.

### Pairing Your Devices

1. Open **Settings** on both machines (opens automatically on first launch if unpaired).
2. Confirm one machine is set to **Server** and the other to **Client**.
3. On one machine, click **Generate** to create a 6-digit pairing PIN.
4. Type that PIN on the other machine and click **Pair**.
5. On the **Server**, drag the **Client** monitor tile to match your physical desk layout and click **Save & Apply**.

### Sharing an App Window

- Press `Ctrl + Alt + Right`, drag an app window against the configured screen edge, or right-click the **Tray Icon → Share Window** to pick any open Server window.
- Interact directly inside the Client window (click, scroll, type, or resize); close the Client window or choose **Stop Sharing** in the tray when finished.
- **Want shared apps completely hidden from your main PC monitor?** Add a second display space to the Server PC (a cheap HDMI/DisplayPort dummy plug, or the free signed [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver)). DuckTape detects it automatically—shared apps park off-screen there while streaming to your Client and return to your primary monitor as soon as you close the viewer.

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl + Alt + Right` | Share or stop sharing the active Server window with the Client |
| `Ctrl + Alt + Shift + R` | Release captured mouse and keyboard back to the Server |

## CLI Reference

```text
ducktape.exe                        Start system tray daemon
ducktape.exe --settings             Open Settings window
ducktape.exe --server               Start in Server role
ducktape.exe --client               Start in Client role
ducktape.exe --pair [PIN]           Trigger PIN pairing on running daemon
ducktape.exe --status               Query running daemon status
ducktape.exe --peers                List saved and online peers
ducktape.exe --connect <ID>         Connect to a specific paired peer
ducktape.exe --disconnect           Disconnect current peer into standby
ducktape.exe --share-window [HWND]  Share active or specific window to client
ducktape.exe --stop-share           Stop sharing the current window
ducktape.exe --quit                 Shut down running daemon cleanly
ducktape.exe --benchmark            Run local input, codec & GPU benchmarks
```

`DuckTape-Setup.exe` also supports silent deployment via `--silent --role server|client`, `--verify-payload`, and `--uninstall`.

## Architecture

DuckTape separates control, input, and video streams to prevent head-of-line blocking:
- **Discovery:** UDP probe beacons (`41970`) across cached peer IP, per-interface subnet broadcast, global broadcast, and multicast (`239.255.77.77`).
- **Control & Clipboard:** `TCP_NODELAY` channel (`41971`) for key exchange, window wake/sleep/resize/input routing, and clipboard transfers.
- **Input:** Raw Input + low-level hooks over a wait-free SPSC ring buffer into encrypted UDP (`41972`).
- **Window Video:** Direct3D 11 Windows Graphics Capture (`WGC`) + DWM `PrintWindow` fallback encoded with `DuckTile` 4:4:4 dirty-tile & motion frames over paced UDP with Reed-Solomon FEC (`41973`).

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
