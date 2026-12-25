# Changes

## 0.7.0

The first public release. It's early, so try it next to your current server rather than instead of it.

**Which file to download**

- **Windows:** `windows-x86_64.zip`. Unpack it and double-click `rustshelf.exe`. Windows may warn that the publisher is unknown, because the program isn't signed. Scanning needs ffmpeg: `winget install Gyan.FFmpeg`
- **Linux or a NAS:** `linux-x86_64.tar.gz`, or `linux-arm64.tar.gz` for ARM machines such as a 64-bit Raspberry Pi. Both include the files for Docker.

`SHA256SUMS.txt` lets you check a download.

**New for Windows**

- Opens your browser when you double-click it, and explains itself if it can't start
- `rustshelf --background` runs it without a window, `rustshelf stop` stops it, and `rustshelf autostart on` starts it when you sign in
- Keeps its files in your own user folder
- Library folders can be on a network share, such as `\\nas\audiobooks`, or a whole drive
- Moved and renamed book folders are recognised, so your place is kept
