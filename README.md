# uma-vdo-ninja

Stream Umamusume: Pretty Derby (Global, Steam) straight to [VDO.Ninja](https://vdo.ninja) from inside the game.
No OBS and no browser window on your side: press **Start streaming**, send the link, done.

A plugin for [Hachimi Edge](https://github.com/kairusds/Hachimi-Edge). It sends the game's picture and the game's own
sound, and nothing else on your PC: no Discord, no music from other programs, no desktop.

**Status:** works in the game (30 Dec 2026, AMD Radeon 860M). NVIDIA and Intel encoders are not tried yet.

## Install

You need Windows 10 or 11, the Steam version of the game, and Hachimi Edge already working in it
([how to install Hachimi Edge](https://hachimi.noccu.art/docs/hachimi/installing-windows)). Mods such as Hachimi are
against the game's terms: the risk to the account is yours.

`<game>` below is the game's folder, usually `C:\Program Files (x86)\Steam\steamapps\common\UmamusumePrettyDerby`.

1. **Close the game.**
2. **Copy the plugin.** Download `uma_vdo_ninja.dll` from the
   [latest release](https://github.com/RikiNozomu/uma-vdo-ninja/releases/latest) and put it in `<game>\hachimi\`.
3. **Tell Hachimi to load it.** Open `<game>\hachimi\config.json` in a text editor and add the DLL to `load_libraries`.
   Add the key if it is missing, and keep the plugins already listed:

   ```json
   "load_libraries": [
       "hachimi\\uma_vdo_ninja.dll"
   ]
   ```

4. **Start the game** and open Hachimi's menu (**Right arrow** key, unless you changed it). There is a new section, **Stream to VDO.Ninja**.

**Update:** close the game and replace the DLL. Your settings and your link stay.
**Remove:** close the game, take the line out of `load_libraries`, then delete the DLL and `<game>\hachimi\uma-vdo-ninja\`.

## Use

1. In Hachimi's menu, open **Stream to VDO.Ninja** and press **Start streaming**. Wait until it says `LIVE`.
2. Press **Copy URL** and send the link to your viewers. They open it in any modern browser; there is nothing to install.
3. Press **Stop streaming**, or just close the game. The stream ends for the viewers within about a second.

To show the game in OBS on another PC, add the link as a **Browser** source.

| In the menu | What it does |
|---|---|
| Start / Stop streaming | Starts or ends the stream. The line above shows its state and how many people are watching |
| Copy URL | Copies the viewers' link |
| Random stream ID | Makes a new link. The old one stops working; a running stream moves to the new one |
| Start streaming when the game starts | Goes live by itself each time you open the game |
| Video encoder | What compresses the picture, see below. Can be changed while streaming |
| Look for encoders again | Refreshes the list after you connect or remove a graphics card |

The link stays the same every time until you press **Random stream ID**.

> **Anyone with the link can watch.** With automatic streaming on, that is every time you play. If the link has gone
> further than you want, make a new one.

### Video encoder

| Choice | When |
|---|---|
| Automatic | The normal choice: the graphics card the game runs on, or the CPU if that card cannot do it |
| A graphics card by name | To move the work to another card in the PC |
| CPU | When the graphics card's encoder gives trouble. Costs the game more speed |

### What viewers see

- Hachimi's own menu is never in the stream.
- Overlays drawn by other plugins are in the stream only if those plugins come **before** this one in `load_libraries`.
  Put this plugin first for a clean picture, last to show the overlays.

### More settings

`<game>\hachimi\uma-vdo-ninja\settings.txt`, one `key = value` per line. Edit it with the game closed.

| Key | Meaning | Default |
|---|---|---|
| `height` | Tallest picture sent, 240 to 2160. A smaller game window is sent at its own size | 1080 |
| `fps` | Most frames per second, 10 to 120. Never more than the game itself draws | 60 |
| `bitrate_kbps` | Picture quality, 500 to 50000 | 6000 |

Every viewer gets their own copy, so the upload is `bitrate_kbps` times the number of viewers: 3 viewers at 6000 need
about 18 Mbps. Lower it if the picture stutters for everyone.

## If something is wrong

| Problem | Try |
|---|---|
| No **Stream to VDO.Ninja** section | Check the line in `config.json` (two backslashes, commas between entries) and that the DLL is in `<game>\hachimi\` |
| `Problem: cannot reach VDO.Ninja` | Internet or firewall: the game must be allowed to connect to vdo.ninja |
| `Problem: video encoder: ...` | Choose another **Video encoder**, then start again |
| `No sound from the game yet` stays | Restart the game. uma-replay-studio's sound dump uses the same connection: switch it off |
| The viewer has no sound | Browsers mute a page until it is clicked: click on it |
| The picture breaks up or stutters | Lower `bitrate_kbps`, or have fewer viewers |
| The game does not start | Take the line out of `load_libraries` again |

## Build

`cargo build --release` on Windows (MSVC) gives `target\release\uma_vdo_ninja.dll`.
On Linux with mingw-w64: `cargo build --release --target x86_64-pc-windows-gnu`.
`cargo test` runs the tests.

## Third-party code

VDO.Ninja's Rust SDK ([source](https://github.com/steveseguin/ninjasdk/tree/c0f326583b96de8278f8ce0d60f2898af7945cd8),
MPL-2.0, unchanged), webrtc-rs (MIT / Apache-2.0) and libopus (BSD) are built into the DLL.
