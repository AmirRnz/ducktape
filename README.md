<p align="center">
  <img src="assets/ducktape.png" width="140" alt="DuckTape Logo"/>
</p>

<h1 align="center">DuckTape</h1>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-FFD22B.svg" alt="MIT License"/></a>
</p>

**Ultra-optimized, single-binary Windows 11 (PC) ↔ Windows 10 (Laptop) Software KVM & Smart Second Monitor.**

Control your Windows 10 laptop beside your PC monitor with the same mouse and keyboard at near-zero software latency, and drag or teleport PC windows onto the laptop screen just like a second monitor—without burning CPU, GPU, or Wi-Fi airtime on your old laptop when no PC window is projected.

---

## Easiest Setup: 1-Click Installer (`DuckTape-Setup.exe`)

1. Run **`DuckTape-Setup.exe`** on your **Windows 11 PC** and on your **Windows 10 laptop** (Windows asks UAC permission **once**).
2. The installer automatically detects Windows 11 (PC Host) vs Windows 10 (Laptop Client), and with one click:
   - Installs to `C:\Program Files\DuckTape` + creates Desktop & Start Menu shortcuts + registers a clean Add/Remove Programs uninstaller.
   - Configures LocalSubnet Windows Firewall rules (Private & Public Wi-Fi).
   - Enables automatic startup on Windows boot (`Task Scheduler`, battery-safe & infinite runtime).
   - Optimizes your Windows 10 laptop Wi-Fi power/roaming settings (when Laptop is selected).
   - Launches DuckTape and opens **Settings & Monitor Layout** immediately.
3. On one device click **Generate** to get a 6-digit PIN, enter it on the other device, click **Pair!**, drag the **Laptop** monitor tile to match your desk layout, and click **Save & Apply**.
4. *(Optional, for native drag-onto-second-monitor on Windows 11)* Tick **"Install Virtual Second Monitor Driver"** during setup (or run `scripts\install-vdd.ps1` later).

> **Portable mode (`ducktape.exe` only):** You can also copy `ducktape.exe` anywhere without installing—buttons in the tray/Settings automatically request 1-click UAC permission whenever setting Firewall or Auto-Start.

---

## Key Features & Performance Design

- **Zero-Bloat Native Binaries:** 100% pure Rust, zero `.NET`, zero `WebView2`, zero VC++ redistributable or external DLLs. Resident tray daemon uses ~8 MB private RAM and <0.05% idle CPU.
- **Near-0ms KVM Input Pipeline:**
  - Hybrid `WH_KEYBOARD_LL` + 2-instruction `WH_MOUSE_LL` blocker + dynamic `WM_INPUT` (`GetRawInputBuffer`) pre-acceleration deltas inside a wait-free `rtrb` SPSC ring buffer.
  - Adaptive 250 Hz motion coalescing (prevents half-duplex Wi-Fi airtime saturation) with **0 ms immediate flush** on every click, keystroke, and wheel event.
  - Last-8 discrete event tail + state bitmasks (`mod_mask`, `btn_mask` with 250 ms drag grace) over encrypted UDP (`ChaCha20-Poly1305` — 2–4× faster than AES-GCM on old CPUs lacking AES-NI) so keys and clicks never get stuck on packet loss.
  - Separate `TCP_NODELAY` clipboard channel (text & LZ4 images) so large pastes never stall mouse movement.
- **Smart-Sleep Virtual Second Monitor + Instant Window Teleport:**
  - Works with any signed Virtual Display Driver (`VirtualDrivers/Virtual-Display-Driver` or `ParsecVDD` via `scripts/install-vdd.ps1`) OR an HDMI dummy plug — plus a **zero-driver single-window teleport fallback** (`Ctrl+Alt+Right`).
  - **Smart-Sleep (`0%` Idle Overhead):** Automatically sleeps capture, encoding, and the laptop viewer whenever 0 PC windows occupy the virtual monitor, keeping your laptop in native Windows 10 mode. The instant you drag a window across the monitor edge (or press `Ctrl+Alt+Right`), the stream wakes.
- **Adaptive Hybrid Codec (`DuckTile 4:4:4` + Hardware H.264):**
  - Static UI & code/text use **DuckTile** (`MoveRect` + XOR-delta + planar RGB + `lz4_flex`) for pixel-exact 4:4:4 ClearType text and sub-millisecond decoding on decade-old laptop CPUs.
  - Sustained full-screen motion automatically engages AMD AMF ultra-low-latency H.264 (or `DuckTile MotionLite` on GPUs too old for safe DXVA) and refines text back to 4:4:4 ~150 ms after motion stops.
  - Automatically probes legacy WDDM 1.2/1.3 GPUs (Intel HD 3000/4000) to avoid `FLIP_DISCARD` / `NV12` SRV crashes, falling back smoothly through D3D11 `DISCARD` and GDI.
- **Auto-Start, Auto-Link & Wi-Fi Scan Shield:**
  - 4-layer discovery (cached peer IP unicast + per-physical-adapter broadcast + global broadcast + multicast `239.255.77.77`) + OS IP-change & sleep-resume triggers.
  - `WlanSetInterface` disables periodic Windows 10 background Wi-Fi roaming scans (100–400 ms lag spikes) while linked.

---

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl + Alt + Right` | **Teleport** active PC window to Laptop (or stream active window without a virtual display) |
| `Ctrl + Alt + Space` | **Toggle** between projected PC monitor and native Windows 10 laptop view |
| `Ctrl + Alt + Shift + R` | **Emergency Release** cursor/keys back to PC |

---

## Build from Source

Requires Rust (`stable-x86_64-pc-windows-gnu`) and MSYS2 `mingw-w64-x86_64-binutils` (`as`, `dlltool`, `windres`):

```powershell
.\scripts\build.ps1 -Test -Release
```

Architecture & engineering comparisons are documented in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

---

## License

DuckTape is open-source software licensed under the **MIT License** — see [LICENSE](LICENSE) for full text. Anyone is free to use, modify, distribute, and build upon it with attribution.
