# viminal

A GPU-accelerated terminal emulator written in Rust with GPUI and native Vim keybindings.

## Overview

viminal pairs shell vi-mode at the prompt with a built-in Vim state machine for scrollback, splits, search, hints, and multiline prompt editing. Interactive TUI apps (`nvim`, `htop`, `tmux`, `lazygit`) are detected via terminal mode flags and receive keys directly without interference.

## Features

- GPU-rendered grid built on GPUI and `alacritty_terminal`
- Hybrid Vim workflow: starts in Normal mode at the prompt (`PSReadLine`, Zsh, Bash, Fish) and switches into scrollback on `k`, `<C-u>`, `<C-b>`, `/`, `?`, `:`, `v`, `V`, or `<C-v>`
- Composable Vim motions, counts, registers, Visual / Line / Block selection, text objects (`iw`, quotes, brackets, `ic`/`io` command zones, `iu` URL/path/SHA), marks, jumplist, macros, `.` repeat, and custom keymaps
- Inline multiline prompt editor (`<C-Space>e`) over a per-pane IPC channel (Named Pipe on Windows, FIFO on Unix)
- Splits, tabs, and live-switchable Sidebar / Topbar layouts (`<C-Space>b`)
- Semantic prompts (`OSC 133`), CWD tracking (`OSC 7`), clickable `OSC 8` hyperlinks, `OSC 52` clipboard write, Kitty keyboard protocol, Windows `win32-input-mode`, SGR mouse, synchronized output (`DECSET 2026`), and dark/light theme reporting (`DECSET 2031`)
- Built-in themes (`tokyo-night`, `catppuccin-mocha`, `gruvbox-dark`, `nord`, `light`), WCAG contrast adjustment, session save/load, and hot-reloaded TOML config

## Building

Requires a recent stable Rust toolchain.

```sh
cargo build --release --bin viminal
```

On Linux, install the GPUI system libraries first (`libxkbcommon-dev`, `libxcb1-dev`, `libwayland-dev`, `libfontconfig1-dev`, `libvulkan-dev`).

## Usage

```sh
viminal [--shell <program>] [--theme <name>] [--session <name>] [--win32-input]
```

### Keybindings

| Keys | Action |
|---|---|
| `<C-\><C-n>` or `<C-Space>[` | Enter scrollback Normal mode |
| `<C-\><C-p>` | Toggle strict passthrough |
| `<C-Space>v` / `<C-Space>s` | Vertical / horizontal split |
| `<C-Space>h/j/k/l` | Move focus between panes |
| `<C-Space>>` / `<C-Space><` / `<C-Space>=` | Resize / equalize panes |
| `<C-Space>z` / `<C-Space>x` | Zoom / close pane |
| `<C-Space>t` / `n` / `p` / `W` | New / next / previous / close tab (`Alt+1..9` to jump) |
| `<C-Space>b` / `<C-Space>B` | Switch Sidebar / Topbar, or collapse Sidebar |
| `<C-Space>f` / `<C-Space>F` | Hint mode (yank / open URL, path, SHA, or custom rule) |
| `<C-Space>e` / `<C-Space>E` | Edit live prompt inline / open scrollback in `$EDITOR` |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Zoom font (`Cmd` on macOS) |

Ex commands (`:` with Tab completion and history): `:split`, `:vsplit`, `:tabnew`, `:tabn`, `:tabp`, `:tabc`, `:theme <name>`, `:set <opt>`, `:w <path>`, `:save-session <name>`, `:load-session <name>`, `:'<,'>!<cmd>`, `:noh`, `:clear`, `:q`.

## Configuration

Copy [`assets/viminal.example.toml`](assets/viminal.example.toml) to:

- Windows: `%APPDATA%\viminal\viminal.toml`
- macOS: `~/Library/Application Support/viminal/viminal.toml`
- Linux: `~/.config/viminal/viminal.toml`

Changes reload automatically while running.

## Workspace Layout

- `crates/vim`: pure-Rust Vim engine (no UI or PTY dependencies)
- `crates/term`: PTY session, VT/OSC scanner, input encoders, shell hooks, config
- `crates/ui`: GPUI renderer, workspace chrome, and `viminal` binary

## Testing

```sh
cargo test --workspace
```

## License

Dual-licensed under Apache-2.0 or MIT.
