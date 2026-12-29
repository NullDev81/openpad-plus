# OpenPad+

Notepad++ ergonomics and zero-plugin inspection modes in a single native Rust binary.

OpenPad+ is a fast, lightweight desktop text and code editor built on `gpui` and `tree-sitter`. It ships batteries-included with **Split Diff**, **JSON Tree**, and a **Hex viewer**—solving the most common "I need a plugin or another app" moments out of the box, with zero Electron bloat and zero telemetry.

<!-- Add a 10-second GIF here showing Editor -> JSON Tree -> Hex -> Split Diff -->

## Why OpenPad+?

- **Batteries-included inspection:** Switch any tab instantly between **Editor**, **Split Diff**, **JSON Tree**, and **Hex** views without hunting down or maintaining third-party plugins.
- **Native speed, low footprint:** Pure Rust binary (~14 MB, ~4.8 MB zipped) with GPU-accelerated rendering, viewport virtualization, and smooth scrolling.
- **Modern UX baseline:** Command Palette (`Ctrl+Shift+P`), live regex Find & Replace with match previews, Go to Line (`Ctrl+G`), Dark & soft Light themes, and custom system fonts.
- **Quiet reliability:** Silent Write-Ahead Log (WAL) crash recovery and atomic file saves keep your work intact without getting in your way.

## Features

- **Workspace:** Multi-tab editing, smart unsaved indicator, recent files, `LF` / `CRLF` line-ending switcher, word wrap, zoom controls, and optional Windows startup launch.
- **Editing:** 15-language `tree-sitter` syntax highlighting (with plain-text fallback for any format), coalesced undo/redo, drag selection, OS clipboard, smart indentation, line ops (duplicate, move, toggle comment), macro recording/replay, and a contextual Markdown toolbar.
- **Built-in Modes:** Side-by-side **Split Diff**, interactive **JSON Tree** with path inspection, and a paginated **Hex** viewer.

## Performance & Honest Guardrails

OpenPad+ uses memory-mapped I/O (`memmap2`) and viewport virtualization to stay responsive, paired with explicit safety caps so hostile or massive files never freeze the UI:

- **Syntax highlighting:** Active up to `512 KB` per file; larger files automatically fall back to plain-text rendering.
- **File & inspection caps:** Bounded file reads (`128 MB`), `Split Diff` (`4 MB`), `JSON Tree` (`16 MB`, max depth `64`, `10,000` entries), and regex backtracking limits to prevent UI hangs.
- **Platform note:** `v2.13.2` targets **Windows x64** as its primary platform and uses `gpui` hardware GPU acceleration (older VMs or headless RDP sessions without GPU drivers may behave differently).

## Install

### Via Cargo

```bash
cargo install openpad-plus-ui
openpad-plus
```

### Pre-Built Windows Binary

Download `openpad-plus-v2.13.2-windows-x64.zip` from [GitHub Releases](https://github.com/NullDev81/openpad-plus/releases), extract it, and run `openpad-plus.exe`.

### Build from Source

```bash
git clone https://github.com/NullDev81/openpad-plus.git
cd openpad-plus
cargo run --release -p openpad-plus-ui
```

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+N` / `Ctrl+O` / `Ctrl+S` | New tab / Open file / Save |
| `Ctrl+F` / `Ctrl+H` | Find / Replace (with regex & match preview) |
| `Ctrl+G` | Go to line |
| `Ctrl+Shift+P` | Command Palette |
| `Ctrl+Shift+R` | Record / replay macro |
| `Ctrl+Shift+M` | Toggle Markdown toolbar |
| `Ctrl+D` / `Ctrl+/` | Duplicate line / Toggle comment |
| `Alt+Up` / `Alt+Down` | Move line up / down |
| `Ctrl+,` | Open Settings |

## Roadmap

- Multi-cursor and column/block selection
- Additional config/DevOps lexers (`.ini`, `.conf`, Dockerfile, Terraform)
- Linux and macOS builds
- Extensible themes and user scripting

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
