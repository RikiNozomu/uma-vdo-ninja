# uma-vdo-ninja

A [Hachimi Edge](https://github.com/kairusds/Hachimi-Edge) plugin for Umamusume: Pretty Derby (Global, Steam)
that streams the game straight to [VDO.Ninja](https://vdo.ninja). No OBS, no browser window on your side.

**Status:** works in the game (30 Dec 2026, AMD Radeon 860M). NVIDIA and Intel encoders are not tried yet.

## Install
1. Close the game.
2. Download `uma_vdo_ninja.dll` from the [latest release](https://github.com/RikiNozomu/uma-vdo-ninja/releases/latest) and put it in the game's `hachimi` folder.
3. Add it to `load_libraries` in `hachimi\config.json`, keeping the plugins already listed: `"hachimi\\uma_vdo_ninja.dll"`.

Plugins that draw their own overlay appear in the stream only if they come **before** this one in that list.
Hachimi's own menu is never in the stream.

## Use
Open Hachimi's menu, section **Stream to VDO.Ninja**:

- **Start / Stop streaming**
- **Copy URL**: the link for viewers (also works as an OBS browser source)
- **Random stream ID**: a new link; the old one stops working. A running stream moves to the new link
- **Start streaming when the game starts**
- **Video encoder**: Automatic (the graphics card the game runs on, else the CPU), each graphics card with an
  H.264 encoder, or the CPU. Can be changed while streaming

The stream ends by itself when the game closes. Anyone who has the link can watch.

Only the game's own sound is sent, not Discord or music from other programs.
The picture is only encoded while someone watches; every viewer costs upload bandwidth of its own.

## Settings file
`hachimi\uma-vdo-ninja\settings.txt` (edit with the game closed):

| Key | Meaning | Default |
|---|---|---|
| `height` | tallest picture sent, 240-2160 | 1080 |
| `fps` | 10-120 | 60 |
| `bitrate_kbps` | per viewer, 500-50000 | 6000 |
| `stream_id`, `auto_start`, `encoder` | set from the menu | |

## Build
`cargo build --release` on Windows (MSVC) gives `target\release\uma_vdo_ninja.dll`.
On Linux with mingw-w64: `cargo build --release --target x86_64-pc-windows-gnu`.

## Third-party code
VDO.Ninja's Rust SDK ([source](https://github.com/steveseguin/ninjasdk/tree/c0f326583b96de8278f8ce0d60f2898af7945cd8),
MPL-2.0, unchanged), webrtc-rs (MIT / Apache-2.0) and libopus (BSD) are built into the DLL.
