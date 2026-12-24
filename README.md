# LiveWall

Tiny Rust live-wallpaper app for Windows. No installer, one `.exe`.

## Download

Grab `livewall.exe` from the [latest release](../../releases/latest).

## Use

- Double-click `livewall.exe`. With no image chosen yet it shows a placeholder gradient.
- Right-click the tray icon (bottom-right, near the clock) to:
  - **Choose image/GIF...** — pick a `.gif`, `.png`, `.jpg`/`.jpeg` or `.bmp` to use as your wallpaper (GIFs animate).
  - **Enable start with Windows** — runs automatically the moment you log in (Task Scheduler, "At log on").
  - **Exit**.
- Your choice is remembered (`%APPDATA%\livewall.cfg`) and reloaded next launch.
- Also makes the taskbar transparent/blurred on launch.

Command line:

```
livewall.exe path\to\file.gif   # run with a specific file
livewall.exe --install          # just register the startup task, don't run
livewall.exe --uninstall        # remove the startup task
```

## Known limits

- Video files (mp4) are not supported yet — GIF or a static image only.
- Transparent taskbar uses an undocumented Windows API (`SetWindowCompositionAttribute`); a future Windows update could break it.
- Windows cannot run a full desktop wallpaper before you log in (there's no desktop session yet) — it starts the instant you log in instead.
- Tested via CI build only; multi-monitor setups use the combined virtual screen and stretch the image to fill it.

## Build locally (on Windows)

```
cargo build --release
```

Binary lands at `target/release/livewall.exe`.
