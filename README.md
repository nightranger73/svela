# Svela — Minimal Linux Terminal in Rust

A GPU-accelerated minimal Linux terminal emulator written in Rust, tailored for tiling Wayland/X11 environments (Niri, Hyprland, Sway, River, i3):

<img width="960" height="600" alt="screenshot_20261203_171633" src="https://github.com/user-attachments/assets/2cfb31eb-3901-40b5-9210-f03125c8b71c" />

- **Minimal interface**: optional titlebar only, completely hideable via `~/.config/svela/config.toml` (`show_titlebar = false`), with live config hot-reload, customizable `[keybindings]`, rounded window corners (`border_radius`), and frosted-glass overlay blur (`blur_radius`).
- **Real PTY shell & modern VT emulation**: automatically spawns your default shell (`$SHELL`) or `-e <cmd>`, with 16/256/TrueColor ANSI support, real fontconfig Bold/Italic faces, curly/double/dotted/dashed & colored underlines (`SGR 4:3`, `SGR 58`), Synchronized Output (`DEC 2026`), Kitty Keyboard Protocol (`CSI > u`), 5,000-line scrollback with soft-wrap reflow on window resize, dirty-row incremental GPU uploads, zero-idle Linux `inotify` watch/hot-reload, pixel-exact geometric blocks/braille/box-drawing, OSC 7/8/52/133 shell integration (`svela --init zsh|bash|fish`), Quick Hints keyboard picker, size queries (`CSI 14t/16t/18t`, `TIOCGWINSZ`), and dynamic resize/HiDPI scaling.
- **Themes, opacity, and blur from config**: 6 built-in themes (`tokyo-night`, `catppuccin-mocha`, `gruvbox-dark`, `nord`, `kanagawa`, `paper-light`) with premultiplied alpha transparency and instant hot-reload across screen & scrollback.
- **Full Kitty Graphics Protocol support**: native APC parser (`t=d`, `t=f`, `t=t`, `o=z` zlib, `f=100|32|24`, `a=q|T|t|p|d`, chunking `m=1|0`), capability replies, scrollback-synced placements, and Lanczos3 anti-aliased scaling (works seamlessly with `fastfetch --logo` and `fastfetch --kitty-direct`).
- **`sv <filename>` side preview panel**: built-in shell helper with Bash, Zsh, and Fish tab completion that opens a resizable partial side overlay (`sv file:line`, `sv -w/--watch`, `cmd | sv`, `sv ./dir`, instant dismiss via `ESC`) featuring lightweight syntax highlighting (Rust, C/C++, Python, JS/TS, Bash, TOML, JSON, YAML, SQL, HTML/CSS), dedicated Diff mode (`git diff | sv`, hunk navigation `n`/`p`), internal search (`/`), go-to-top/bottom (`g`/`G`), tail-follow (`F`), Markdown with aligned GFM tables & clickable links, CSV/TSV tables, visual page-by-page PDF preview (`Alt+M` to toggle Markdown text), image/SVG zoom & pan (`+`/`-`/`0` + drag) with info bar, quick `$EDITOR` open (`e`), DOCX/ODT/EPUB, ZIP/TAR archives, binary hex dumps, and video frames.

## Linux Build Requirements

```bash
# Debian / Ubuntu
sudo apt install pkg-config libxkbcommon-dev libwayland-dev libvulkan-dev fontconfig ffmpeg

# Arch Linux
sudo pacman -S pkgconf libxkbcommon wayland vulkan-icd-loader fontconfig ffmpeg
```

## Build & Install

```bash
cargo build --release
./scripts/install.sh
```

`install.sh` installs:
1. The `svela` binary into `~/.local/bin/svela`
2. The `sv` helper script into `~/.local/bin/sv`
3. Tab completion for `sv` across **Bash**, **Zsh** (including Oh-My-Zsh), and **Fish**
4. The scalable SVG icon (`svela.svg`), desktop entry (`svela.desktop`), and `~/.config/svela/config.toml`

## Usage & Shortcuts

```bash
# Launch Svela (with optional working directory, title, compositor class, or command)
svela
svela -d ~/projects --class svela-float --title "Monitor" -e btop

# Enable shell integration for automatic CWD (OSC 7) & prompt/output hooks (OSC 133)
eval "$(svela --init zsh)"    # ~/.zshrc
eval "$(svela --init bash)"   # ~/.bashrc
svela --init fish | source    # ~/.config/fish/config.fish

# From inside the shell, open the side preview panel (ESC to close)
sv README.md
sv src/main.rs:42
sv -w ./app.log
git diff | sv
sv ./data.csv
sv ./src
sv ./screenshot.png
sv ./manual.pdf
sv ./demo.mp4

# Test Kitty graphics with fastfetch
fastfetch --kitty-direct ./image.png
```

All core shortcuts can be customized or disabled (`"none"`) under `[keybindings]` in `~/.config/svela/config.toml`:

- `ESC`: close the `sv` side preview panel (or clear `sv` search / close overlays)
- `Alt + ← / →` or drag left border: resize the `sv` panel
- `← / →` or `[` / `]`: step through sibling files/media (or PDF pages in visual PDF mode) when `sv` is open
- `/`, `n` / `N`: search inside the active `sv` document (`n`/`p` also jump between `@@` hunks in Diff mode)
- `g` / `G` / `F`: jump to top / bottom, or toggle live tail-follow mode (great with `sv -w app.log`)
- `+` / `-` / `0` + drag (or mouse wheel): zoom and pan images, visual SVGs, and PDF pages inside `sv`
- `e`: open the currently previewed file in `$VISUAL` / `$EDITOR` at the current line
- `Alt + M`: toggle rendered Markdown/CSV table/SVG/visual PDF vs. text/source view
- `Alt + W`: toggle word wrap in the `sv` text/Markdown viewer
- `Alt + T`: toggle the window titlebar at runtime
- `Ctrl + +` / `Ctrl + -` / `Ctrl + 0`: zoom terminal font size in/out/reset
- `Ctrl + Shift + H`: open keyboard **Quick Hints** over visible URLs, `file:line` paths, and git SHAs (type label to open, `Tab` or `Shift` to copy, `ESC` to cancel)
- `Ctrl + Shift + F`: open interactive scrollback search (`Enter` / `Shift + Enter` or `↑/↓` to jump matches)
- `Ctrl + Shift + O`: open the last command's output (OSC 133 or recent buffer) in the `sv` panel
- `Ctrl + Shift + ↑ / ↓`: jump between shell prompts (OSC 133)
- `Ctrl + Super (Win) + D`: toggle the left folder tree drawer (`↑/↓` or `j/k`, `←/→` or `h/l` to fold, `.` hidden folders, `Enter` to `cd`)
- `Ctrl + Super (Win) + V`: open the searchable & pinnable clipboard history overlay (type to filter, `↑/↓`, `Enter` or `Alt + 1–9` to paste, `Tab` to pin — persisted in `~/.local/share/svela/clipboard.json`, `Del` to remove, `ESC` to close)
- `Ctrl + Click` / `Alt + Click`: open URLs in browser / open `file:line` paths directly in `sv`; drag & drop files to paste escaped path (or hold `Alt` to preview in `sv`)
- Click & drag (double/triple-click for word/line): select text inside either the terminal or the `sv` preview panel (both Source and Markdown views)
- `Ctrl + Shift + C` / `Ctrl + Shift + V` / Middle-click: non-blocking copy/paste via system clipboard and PRIMARY selection (with bracketed paste & OSC 52 support)
- Mouse wheel / `Shift + PgUp/PgDn` / `Shift + ↑/↓` / `Shift + Home/End`: scroll terminal history (5,000-line scrollback); when hovering over an open `sv` panel, scrolls the previewed file

## Compositor Window Rules (Niri & Hyprland)

Svela natively sets `app_id = "svela"` on Wayland and `WM_CLASS = ("svela", "svela")` on X11.

On **Niri** (`~/.config/niri/config.kdl`):

```kdl
window-rule {
    match app-id=r#"^svela$"#
    opacity 0.90
    draw-border-with-background false
}
```

On **Hyprland** (`hyprland.conf`):

```ini
windowrulev2 = opacity 0.88 0.88, class:^(svela)$
layerrule = blur, svela
```

## Arch Linux Package (`svela-git`)

An AUR-ready `PKGBUILD` is included in `packaging/arch/PKGBUILD`:

```bash
cd packaging/arch
makepkg -si
# Generate .SRCINFO before pushing to AUR:
makepkg --printsrcinfo > .SRCINFO
```
