# uma-vdo-ninja

Hachimi Edge plugin (Rust cdylib, Windows x86-64, plugin API v3) for Umamusume (Global): streams the game's
picture and sound straight to VDO.Ninja, no OBS or browser. Same conventions as uma-sound-replace (`api.rs`,
`settings.rs`, `sys.rs`).

## Asked by the user (keep)
Random stream ID button, start and stop buttons, copy URL button, automatic streaming toggle, the stream ends
when the game closes, selectable encoder.

## Layout
- `src/lib.rs`: `hachimi_init_v3`, menu section, present callback; `first_frame` = window subclass, encoder
  list, auto start. No il2cpp and no hooks.
- `src/stream.rs`: controller thread (tokio), start / stop / fail / `shutdown`, `Media` = where encoders push.
  VDO.Ninja's own Rust SDK (`vdoninja`, git rev pinned; not on crates.io).
- `src/fanout.rs`: one track for many viewers (the SDK's sample track binds one viewer only), sequence numbers
  per viewer. A new viewer asks for keyframes 4 times: the first one gets lost while the connection settles.
  PLI never reaches us through the SDK, so a keyframe comes every 2 s (`encoder.rs`).
- `src/capture.rs` (render thread): back buffer -> 3 keyed-mutex shared textures; never waits; nothing at all
  while nobody watches. Hachimi draws its menu after the callback, so it is not in the stream.
- `src/encoder.rs` (own thread, own D3D11 device): video processor RGB -> NV12, then a Media Foundation H.264
  encoder: hardware per adapter (`MFTEnum2` + `MFT_ENUM_ADAPTER_LUID`) or Microsoft's CPU one. Another card or
  the CPU gets the picture through memory. "auto" = the game's card, else CPU; a named one that fails stops the
  stream with its reason.
- `src/audio.rs`: CRI master bus (`criAtomExAsr_SetBusFilterCallback`, bus 0) -> Opus. One callback per bus:
  uma-replay-studio's sound dump (diagnostic) uses the same one.
- `src/wndproc.rs`: `WM_DESTROY` / `WM_ENDSESSION` -> goodbye to viewers, 1.5 s at most. Not `WM_CLOSE`: the
  game can still ask to confirm.
- `src/h264.rs`, `src/menu.rs`, `src/settings.rs`, `src/sys.rs`.

## Gotchas
- `AcquireSync` in windows-rs returns Ok on a timeout: use `encoder::acquire`.
- A viewer page on a local signalling server needs `&wss2=`, not `&wss=`.
- Microsoft's CPU encoder fails on a flush before streaming begins, and never names the colours in its stream
  (the media type's colour attributes change nothing). Chrome still shows them right (checked with the VDO.Ninja
  page); ffplay does not.

## Rules
- Host callbacks run inside `catch_unwind` (release uses `panic = "unwind"`).
- A stream problem never disturbs the game: skip the picture, or end the stream with a message in the menu.

## Commands
- `cargo test` (`tests/viewers.rs`: several viewers on a local signalling server)
- `cargo build --release` -> `target/release/uma_vdo_ninja.dll`; Linux: `--target x86_64-pc-windows-gnu`
- `cargo run --example fake_game`: a clip to VDO.Ninja without the game.
- `encoder_check.exe [seconds] [encoder]` (Windows): every encoder of the PC, without the game.
