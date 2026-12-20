# DuckTape Architecture & Engineering Trade-offs

DuckTape links a **Windows 11 PC (Ethernet)** and an **old Windows 10 laptop (Wi-Fi)** into a unified dual-system workspace:

1. **Near-0ms Software KVM** across any monitor edge (Mouse, Keyboard, Clipboard).
2. **Smart-Sleep Virtual Second Monitor + Instant Window Teleport** so the laptop behaves as a native Windows 10 machine when empty (**0% capture/encode/network overhead**) and wakes instantaneously the moment you drag a PC window onto it or press the Teleport hotkey.

---

## 1. Software KVM Architecture Comparison

| Design | Capture Path | Transport | Latency / Reliability Pitfalls | DuckTape Choice |
| :--- | :--- | :--- | :--- | :--- |
| `lan-mouse` | `WH_MOUSE_LL` + `WH_KEYBOARD_LL` | UDP + DTLS | No Raw Input deltas; no motion coalescing; unreliable key UDP; spin-loops when `SendInput == 0` | Rejected |
| `Deskflow` / `MouseWithoutBorders` | `WH_MOUSE_LL` + `WH_KEYBOARD_LL` | TCP (`TCP_NODELAY`) | Single TCP stream suffers Head-of-Line blocking on Wi-Fi packet loss; heavy Qt/.NET footprint | Rejected |
| `quickvm` | `WH_MOUSE_LL` + warp | QUIC (`quinn` + Tokio) | Async runtime + TLS + C/NASM build dependencies; heavier CPU/RAM on old Win10 laptop | Rejected |
| **DuckTape Hybrid (`KMSwitch` + `LAN-KVM`)** | **`WH_KEYBOARD_LL` + 2-instruction `WH_MOUSE_LL` blocker + dynamic `WM_INPUT` (`GetRawInputBuffer`)** | **Raw blocking UDP (`socket2`) + ChaCha20-Poly1305 + `K=6` unacked event tail + separate `TCP_NODELAY` clipboard** | Requires careful `AtomicHeld`, `PostMessageW` on `HWND_MESSAGE`, `SIO_UDP_CONNRESET = FALSE`, and Wi-Fi scan guard | **Selected** |

### Why DuckTape's KVM Feels Instant Over Wi-Fi
- **Zero locks, zero allocations, zero I/O inside Windows hooks:** Events move via a wait-free 4096-slot SPSC ring buffer (`rtrb`).
- **250 Hz adaptive motion coalescing + 0 ms discrete flush:** Flooding a half-duplex 802.11n/ac Wi-Fi radio with 1000 packets/sec of mouse moves increases router airtime contention and tail latency. Coalescing pure motion to 4 ms (auto-downshifting to 125 Hz if jitter rises) while flushing clicks/keys/wheel immediately (`0 ms`) keeps Wi-Fi queues empty.
- **Zero stuck keys over lossy Wi-Fi:** Every UDP input datagram carries the last **6 unacked discrete events**, plus full `mod_mask` and `btn_mask` state bitmasks (with 250 ms release-only grace on mouse buttons).
- **Idempotent absolute desktop coordinates (with Game Mode toggle):** `MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK` bypasses Windows pointer acceleration ("Enhance Pointer Precision") and guarantees that a lost UDP motion packet causes zero cursor drift. A Game Mode toggle switches to `MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE`.
- **Wi-Fi Scan Shield (`WlanSetInterface`):** Suppresses periodic 100–400 ms Windows 10 background Wi-Fi roaming scans while linked and restores them on disconnect.

---

## 2. "Sometimes Second Monitor" / Window Projection Comparison

| Approach | Driver Needed? | Idle Overhead | Native Menus / Chrome / DPI | Interoperability & Edge Cases | Verdict |
| :--- | :---: | :---: | :---: | :--- | :--- |
| **A: Per-Window WGC + Offscreen Park** | None | Low | **Fragile** (`PostMessage` fails on Chrome/Electron/WPF/WinUI; popups/dropdowns separate HWNDs; Chromium occlusion throttling) | Fallback only (`Ctrl+Alt+S` single-window teleport) | Secondary fallback |
| **B: Always-On VDD + Fullscreen Viewer** | `IddCx` | High (continuous encode/decode) | 100% native | Fans spin and Wi-Fi stays busy even when empty; cursor gets lost on empty monitor | Rejected |
| **B+: Smart-Sleep VDD + KVM Edge-Guard** | `MttVDD` / `ParsecVDD` / dummy plug | **~0% CPU, 0% encode, 0 B/s** | **100% native** (drag across edge, Aero Snap, tooltips, dropdowns) | Sleeps when 0 PC windows overlap virtual display; Edge-Guard directs cursor to native Win10 unless dragging a window | **Primary Architecture** |
| **C: Miracast / RDP / Sunshine+Moonlight** | OS / 3rd-party | Low–Med | Varies (Miracast 100–300ms + needs Wi-Fi on PC; RDP Home blocked) | Doesn't unify KVM + auto-sleep laptop workflow | Rejected |

---

## 3. Adaptive Hybrid Codec for AMD RX 6600 XT → Old Intel HD Laptop

Hardware realities verified for our exact hardware class:
- **Host PC (`AMD Ryzen 5 5600X` + `Radeon RX 6600 XT`, VCN 3.0):** Supports ultra-low-latency 8-bit 4:2:0 H.264 encode (`~1.5–3 ms` via `amfrt64.dll`), **no 4:4:4 HW encode**, **no AV1 encode**.
- **Old Laptop (`Intel HD 3000 / 4000 / 4400 / 520`):**
  - HD 4000/520 supports H.264 8-bit 4:2:0 decode (4:4:4 falls back to CPU meltdown!).
  - HD 4000 drivers can crash when binding `NV12` decoder textures with `D3D11_BIND_SHADER_RESOURCE` (`VideoProcessorBlt` + `DISCARD` fallback avoids this).
  - HD 3000 (`WDDM 1.2`, `FL_10_1`) often fails modern D3D11VA/FLIP swapchains.

**DuckTape's Solution (`DuckTile` + Hardware H.264 + Auto-Tiered Presenter):**
1. **Static & Desktop UI (`DuckTile Lossless`):** Captures `IDXGIOutputDuplication` dirty/move rects, applies GPU-less `MoveRect` scroll blits (~20 B), XOR-deltas changed rectangles against the shadow frame, splits `BGRA` into planar `R|G|B`, and compresses with pure-Rust `lz4_flex`. Result: **pixel-exact 4:4:4 ClearType text**, **<0.3 ms decode** on decade-old CPUs, and **0 B/s** when idle.
2. **Sustained Motion / Video (`AMF / MFT H.264` or `DuckTile MotionLite`):**
   - If the laptop reports HW H.264 capability, sustained motion (>25% screen area) switches to **Direct AMD AMF** (`USAGE_ULTRA_LOW_LATENCY`, `B_PIC_PATTERN=0`, `LATENCY_CONSTRAINED_VBR`, `INTRA_REFRESH`, VUI `max_num_reorder_frames=0`) or Media Foundation MFT fallback.
   - If the laptop is too old for safe HW H.264, `DuckTile MotionLite` (2×2 YCoCg subsampling + quantization + LZ4) keeps CPU low and Wi-Fi bandwidth bounded.
   - **150 ms after motion stops**, DuckTape sends a crisp lossless `DuckTile` pass over changed tiles so text snaps back to 4:4:4 sharpness.
3. **Zero-Latency Hardware Cursor Channel:** Cursor shape is hash-cached over TCP and cursor position updates separately at input speed — never baked into the video stream.
4. **Paced UDP + Reed-Solomon FEC:** Chunks ≤1180 B paced across 1–2 ms with pure-Rust `reed-solomon-erasure` parity and zero frame buffering (latest complete frame always wins).

---

## 4. Security, Footprint & Toolchain

- **100% Pure Rust (`x86_64-pc-windows-gnu`):** Single self-contained `ducktape.exe` with **zero non-OS DLL dependencies** (no MSVC redist, no `.NET`, no `libgcc`/`libwinpthread`, no WebView2).
- **Cryptography:** Ephemeral + static **X25519** + 6-digit PIN **PAKE/HKDF** → **`ChaCha20-Poly1305`** (2–4× faster than AES-GCM on CPUs without AES-NI) with 64-bit sliding-window replay protection.
- **Memory Discipline:** Resident tray daemon loads **zero** Direct2D/DirectWrite/UI frameworks (~3–6 MB idle RAM). Settings UI runs in a lazy `--settings` child process using pure Win32 + Direct2D (`DEFAULT` → automatic WARP fallback) and exits on close to return 100% of GPU/UI memory.
