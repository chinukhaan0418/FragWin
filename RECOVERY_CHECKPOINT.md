# fragwin checkpoint (2026-12-23)
Goal: tiny Rust Windows app (video wallpaper, lock screen, transparent taskbar), exe downloadable from GitHub repo `fragwin`.
Done: src/main.rs, build.rs, app.manifest, release workflow, README.
State: cross-compiles for x86_64-pc-windows-gnu (Rust 1.100.1). NOT run on Windows. MSVC build in Actions not tested.
Next: upload to GitHub, check the Actions run, test each tray menu item on Windows.
