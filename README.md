# fragwin

A tiny Windows tray app: video wallpaper and a transparent taskbar.

## Features
- Muted, looping video wallpaper behind your desktop icons (primary monitor). MP4 (H.264) works best.
- Unloads the video while a maximized or fullscreen program is in front, to save memory.
- Transparent taskbar.
- Start with Windows.
- Set a still picture as the lock screen.

## Use
Run `fragwin.exe`, then click its tray icon (near the clock, possibly under the ^ arrow).
Put the exe in a permanent folder before turning on **Start with Windows**.

## Limits
- Windows doesn't let normal apps play video on the lock or sign-in screen, so only a still picture is possible there.
- The transparent taskbar uses an undocumented Windows call. Some Windows 11 builds ignore it.
- The exe isn't code-signed, so SmartScreen may warn you.

## Download
**[Download fragwin.exe](../../releases/latest/download/fragwin.exe)**

The link works after the first "Build exe" run in the Actions tab finishes.

## Build
`cargo build --release`
