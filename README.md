<p align="center">
  <img src="assets/ducktape.png" width="140" alt="DuckTape Logo"/>
</p>

# DuckTape

**Ultra-optimized, single-binary Windows 11 (PC) ↔ Windows 10 (Laptop) Software KVM & Smart Second Monitor.**

Control your Windows 10 laptop beside your PC monitor with the same mouse and keyboard at near-zero software latency, and drag or teleport PC windows onto the laptop screen just like a second monitor—without burning CPU, GPU, or Wi-Fi airtime on your old laptop when no PC window is projected.

---

## Key Features & Performance Design

- **Zero-Bloat Single Native Binary (`ducktape.exe`):** 100% pure Rust, zero `.NET`, zero `WebView2`, zero VC++ redistributable or external DLLs. Resident tray daemon uses ~3–6 MB RAM and <0.05% idle CPU.
- **Near-0ms KVM Input Pipeline:**
  - Hybrid `WH_KEYBOARD_LL` + 2-instruction `WH_MOUSE_LL` blocker + dynamic `WM_INPUT` (`GetRawInputBuffer`) pre-acceleration deltas inside a wait-free `rtrb` SPSC ring buffer.
  - Adaptive 250 Hz motion coalescing (prevents Wi-Fi AP airtime bloat) with **0 ms immediate flush** on every click, keystroke, and wheel event.
  - Last-6 discrete event tail + state bitmasks (`mod_mask`, `btn_mask` with 250 ms drag grace) over encrypted UDP (`ChaCha20-Poly1305` — 2–4× faster than AES-GCM on old laptops lacking AES-NI) so keys and clicks never get stuck on packet loss.
  - Separate `TCP_NODELAY` clipboard channel (text & LZ4 images) so large pastes never stall mouse movement.
- **Smart-Sleep Virtual Second Monitor + Instant Window Teleport:**
  - Works with any signed Virtual Display Driver (`VirtualDrivers/Virtual-Display-Driver` or `ParsecVDD` via `scripts/install-vdd.ps1`) OR an HDMI dummy plug — plus a **zero-driver single-window teleport fallback** (`Ctrl+Alt+Right`).
  - **Smart-Sleep (`0%` Idle Overhead):** Automatically sleeps capture, encoding, and the laptop viewer whenever 0 PC windows occupy the virtual monitor, keeping your laptop in native Windows 10 mode. The instant you drag a window across the monitor edge (or press `Ctrl+Alt+Right`), the stream wakes.
- **Adaptive Hybrid Codec (`DuckTile 4:4:4` + Hardware H.264):**
  - Static UI & code/text use **DuckTile** (`MoveRect` + XOR-delta + planar RGB + `lz4_flex`) for pixel-exact 4:4:4 ClearType text and sub-millisecond decoding on decade-old laptop CPUs.
  - Sustained full-screen motion automatically engages AMD AMF ultra-low-latency H.264 (or `DuckTile MotionLite` on GPUs too old for safe DXVA) and refines text back to 4:4:4 ~150 ms after motion stops.
  - Automatically probes legacy WDDM 1.2/1.3 GPUs (Intel HD 3000/4000) to avoid `FLIP_DISCARD` / `NV12` SRV crashes, falling back smoothly through D3D11 `DISCARD` and GDI.
- **Auto-Start, Auto-Link & Wi-Fi Scan Shield:**
  - 4-layer discovery (`cached peer IP` + per-adapter physical broadcast + global broadcast + multicast `239.255.77.77`) + OS IP-change & sleep-resume triggers.
  - `WlanSetInterface` disables periodic Windows 10 Wi-Fi background roaming scans (100–400 ms lag spikes) while linked.
  - Task Scheduler logon registration configured with battery-safe and infinite-runtime (`PT0S`) flags.

---

## Quick Setup (PC + Old Laptop)

1. **Copy `ducktape.exe` (and `scripts/` if installing a Virtual Display)** to both your Windows 11 PC and Windows 10 laptop.
2. **Allow LocalSubnet Firewall Traffic** (run once on each machine as Administrator, or click **Setup Firewall** inside Settings):
   ```powershell
   .\ducktape.exe --setup-firewall
   ```
3. **Choose Roles & Pair Once:**
   - Launch `ducktape.exe` on both machines (appears in the system tray).
   - Double-click the tray icon on each machine to open **Settings & Monitor Layout**:
     - Set your PC to **PC Host (Win11)** and your laptop to **Laptop Client (Win10)**.
     - Click **Generate** on one machine to get a 6-digit PIN, type the same PIN into the other machine, and click **Pair!**.
   - Drag the **Laptop** tile around the **PC** tile to match your physical desk layout, then click **Save & Apply**.
4. **Enable Auto-Start on Boot:**
   - Click **Auto-Start: ON** in Settings (or run `ducktape.exe --install-autostart`). Both machines will automatically start and relink every boot and wake-from-sleep.
5. **(Optional, Recommended) Virtual Second Monitor on PC:**
   - Run `scripts\install-vdd.ps1` as Administrator on your Windows 11 PC (installs `VirtualDrivers/Virtual-Display-Driver`, or pass `-Driver ParsecVDD`), then set the virtual monitor's resolution to match your laptop at **100% scaling** in Windows Display Settings.
6. **(Optional, Recommended) Tune Old Laptop Wi-Fi:**
   - Run `scripts\optimize-wifi-laptop.ps1` once as Administrator on your Windows 10 laptop.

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
