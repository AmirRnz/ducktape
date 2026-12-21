# DuckTape Architecture & Engineering Trade-Offs

DuckTape connects two Windows systems (**Server** and **Client**) over a local network into a unified workspace:

1. **Low-Latency Software KVM:** Mouse, keyboard, scroll, and clipboard sharing across any configured display edge.
2. **On-Demand Smart-Sleep Extended Display & Window Teleport:** Extends the Server desktop onto the Client screen only when windows are actually present on the virtual monitor, dropping video capture, encoding, and decode load to zero when empty.

---

## 1. Software KVM Input Pipeline

| Approach | Capture Path | Transport | Reliability & Latency Characteristics | DuckTape Choice |
| :--- | :--- | :--- | :--- | :--- |
| Hook-only UDP + DTLS | `WH_MOUSE_LL` + `WH_KEYBOARD_LL` | UDP + DTLS | Subject to pointer acceleration mismatch; uncoalesced 1000 Hz floods degrade Wi-Fi; discrete packet loss can leave modifiers stuck | Not selected |
| Single TCP Stream | `WH_MOUSE_LL` + `WH_KEYBOARD_LL` | TCP (`TCP_NODELAY`) | Packet loss triggers TCP Head-of-Line blocking across mouse, keyboard, and clipboard | Not selected |
| **DuckTape Hybrid** | **`WH_KEYBOARD_LL` + 2-instruction `WH_MOUSE_LL` gate + dynamic `WM_INPUT` (`GetRawInputBuffer`)** | **Blocking UDP (`socket2`) + ChaCha20-Poly1305 + `K=8` unacked event tail + separate `TCP_NODELAY` clipboard** | Eliminates TCP HoL blocking on pointer input while guaranteeing button/key state convergence | **Selected** |

### Input Design Details
- **Lock-free hook path:** Keyboard and mouse hooks never allocate, lock mutexes, or touch sockets. Captured events are pushed into a 4096-slot single-producer single-consumer ring buffer (`rtrb`).
- **250 Hz motion coalescing + 0 ms discrete flush:** Flooding half-duplex 802.11n/ac Wi-Fi links with 1,000 small datagrams per second increases airtime contention and tail latency. Pure pointer deltas are coalesced at 4 ms intervals (downshifting to 125 Hz if jitter increases), while key presses, mouse buttons, and wheel events flush immediately (`0 ms`).
- **Stuck-key prevention:** Each input datagram carries the last unacked discrete event tail plus authoritative `mod_mask` and `btn_mask` bitmasks (with a 250 ms drag release grace window).
- **Absolute desktop coordinates & relative Game Mode:** Standard desktop mode uses virtual-desktop absolute coordinates (`MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK`) so dropped motion packets never introduce cursor drift. Relative Mode (`MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE`) is toggleable for games and 3D viewports.
- **Wi-Fi Scan Shield (`WlanSetInterface`):** Suppresses periodic Windows background BSS roaming scans (100–400 ms latency spikes) on the Client while an active session is linked and restores normal OS behavior on disconnect.

---

## 2. On-Demand Extended Display & Window Projection

| Approach | Driver Needed | Idle Overhead | Compatibility (Menus, DPI, Chrome/Electron) | Verdict |
| :--- | :---: | :---: | :--- | :--- |
| Per-window WGC + offscreen parking | None | Low | Limited (`PostMessage` breaks on multi-HWND apps, dropdowns, and occlusion throttling) | Fallback (`Ctrl+Alt+Right`) |
| Always-on VDD stream | `IddCx` | Continuous encode/decode | Full Windows multi-monitor behavior | Not selected |
| **Smart-Sleep VDD + Edge-Guard** | `MttVDD` / `ParsecVDD` | **~0% CPU/GPU/network** | **Full Windows multi-monitor behavior** (drag across edge, Snap, menus) | **Primary architecture** |

When Smart-Sleep is enabled, a lightweight foreground/window monitor watches whether any visible Server window intersects the virtual display monitor. When zero windows intersect, DuckTape destroys the capture/encoder pipeline and puts the Client projection window into `SW_HIDE`, allowing the Client OS to operate undisturbed. As soon as a window is dragged across the monitor edge or teleported, the display channel wakes immediately.

---

## 3. Adaptive Hybrid Video Pipeline (`DuckTile` + Hardware H.264)

Desktop remote-display traffic alternates between two contrasting workloads: crisp static UI/text where chroma subsampling blurs ClearType subpixels, and continuous motion (video playback, scrolling, 3D) where lossless entropy coding saturates Wi-Fi bandwidth.

1. **Static UI & Text (`DuckTileLossless`):** Captures dirty and move rectangles via DXGI Desktop Duplication (`IDXGIOutputDuplication`), transmits compact scroll `MoveRect` blits (~20 bytes), computes XOR deltas against the shadow frame, splits BGRA into planar RGB streams, and compresses with pure-Rust `lz4_flex`. Produces bit-exact 4:4:4 ClearType rendering with sub-millisecond software decode.
2. **Sustained Motion (`H264AnnexB` / `DuckTileMotion`):**
   - On Servers with hardware encoding (AMD AMF ultra-low-latency path with `B_PIC_PATTERN=0` and `max_num_reorder_frames=0`, or Media Foundation MFT) paired with Clients supporting safe DXVA/MFT decoding, large motion transitions switch to hardware H.264.
   - On legacy Client GPUs (WDDM 1.2/1.3 or feature level 10.x where `FLIP_DISCARD` or `NV12` shader views are unreliable), DuckTape probes GPU capabilities at startup, falls back cleanly through `D3D11 DISCARD` / `GDI`, and uses `DuckTileMotion` (2×2 YCoCg quantization + LZ4) instead of risky hardware decoders.
   - **Text refinement pass:** ~150 ms after motion settles, DuckTile sends an exact 4:4:4 lossless key/delta pass over changed regions so text sharpens cleanly.
3. **Paced UDP + Reed-Solomon FEC:** Video payloads are split into ≤1180-byte shards protected by pure-Rust Reed-Solomon erasure coding (`reed-solomon-erasure`) and paced over short intervals to avoid router queue drops, keeping only the latest frame slot on the Client (zero frame queue buildup).

---

## 4. Security & Footprint

- **Toolchain & Dependencies:** Pure Rust (`x86_64-pc-windows-gnu`) producing static executables with zero third-party runtime DLLs (`ducktape.exe` and `DuckTape-Setup.exe` import only built-in Windows system DLLs).
- **Cryptography:** X25519 ephemeral + static identity keys, 6-digit PIN pairing verification, HKDF-SHA256 channel key derivation, and `ChaCha20-Poly1305` AEAD with 64-bit sliding-window replay protection (fast in software even on CPUs without AES-NI).
- **Process Separation:** The background tray daemon owns zero Direct2D/DirectWrite COM state (~3–6 MB resident working set). `ducktape.exe --settings` opens in a short-lived child process that frees all UI GPU resources upon closing.
