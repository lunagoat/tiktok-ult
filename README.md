# tiktok-ult

A native, phone-style TikTok client for Linux, written in Rust.

- `app/` — the UI: GTK4 + libadwaita, GStreamer playback (hardware decoding
  when available), swipe/wheel/keyboard navigation.
- `bridge/` — `ttu-bridge`, a helper process holding an offscreen tiktok.com
  webview. It keeps your session and signs API requests, so the client keeps
  working when TikTok changes its request signing. Its window only appears for
  logging in (and for direct messages, which use TikTok's web chat).

## Install

One-line install (works in `bash`, `zsh`, and `fish`):

```sh
curl -fsSL https://raw.githubusercontent.com/lunagoat/tiktok-ult/master/install.sh | sh
```

Or from a local checkout:

```sh
./install.sh                           # builds and installs ~/.local/bin/tiktok-ult + a launcher
cargo run --release -p tiktok-ult      # needs target/release/ttu-bridge: cargo build --release first
```

Run from a terminal, `tiktok-ult` detaches and gives the prompt back
(`TTU_FOREGROUND=1` keeps it attached).

Requirements (Arch names): `gtk4 libadwaita webkit2gtk-4.1 gstreamer
gst-plugins-base gst-plugins-good gst-plugins-bad gst-libav ffmpeg`.
`ffmpeg` is only used for LIVE streams.

## Controls

| Action | Input |
| --- | --- |
| Next / previous video | wheel, drag, `↓`/`↑`, `J`/`K`, PgDn/PgUp |
| Pause | click, `Space` |
| Like | double-click, `L` |
| Repost / remove repost | `R` |
| Favourite / comments / share | `F` / `C` / `S` |
| Playback speed | hold right third for temporary 2x; hold then drag down/up to choose 0.5–2x; share → Playback speed; `,`/`.` or `<`/`>` to step |
| Seek | progress bar, `←`/`→` |
| Mute | `M` |
| Search | `/` |
| Post a video | `+` in the tab bar (posted through TikTok Studio in the background) |
| Back | `Esc` |

## Phone-sized window on Hyprland

The UI always stays in a 9:16 column, but for a phone-shaped floating window:

    windowrulev2 = float, class:^(io\.github\.tiktok_ult)$
    windowrulev2 = size 450 900, class:^(io\.github\.tiktok_ult)$

## Debugging

    TTU_DEBUG=1 tiktok-ult                       # log API calls
    tiktok-ult --api /api/explore/item_list/ '{"categoryType":120,"count":16}'
    tiktok-ult --page /@tiktok

Session data lives in `~/.local/share/tiktok-ult/`.
