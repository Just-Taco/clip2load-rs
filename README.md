# clip2load 2.1 (Rust edition)

Makes GTA V Rockstar Editor clips that were recorded on a FiveM server open in story mode.

> ### ❤ Credit where it's due
> **clip2load is a project by [Frostcloud](https://thefrostcloud.com).** The original app, the idea and the
> block-list format are theirs: **[Frostcloud-Development/clip2load-repository](https://github.com/Frostcloud-Development/clip2load-repository)**.
> Go give them a star.
>
> This repository is an independent, unofficial rewrite of clip2load in Rust with a new UI. It isn't affiliated
> with or endorsed by Frostcloud. Following the original's license, it is released under the
> [GNU AGPL v3](LICENSE).

![clip2load](screenshot.jpg)

## Download

Grab **`clip2load.exe`** from the [latest release](../../releases/latest) and run it. Nothing needs to be
installed: no .NET, no installer. It needs the WebView2 runtime, which is already part of Windows 10 and 11.

The app keeps its data (`storage/` and `backups/`) next to the exe, so put it in a folder of its own.

## How to use it

1. **Pick your clips.** Clips are read from GTA V's clips folder
   (`%LOCALAPPDATA%\Rockstar Games\GTA V\videos\clips`). Each ticked clip is checked, and the number of server
   maps it uses is shown next to it.
2. **Choose what to remove.** Tick the server maps you want gone; usually that's all of them. Ticked names are
   saved to your removal list, so they're already ticked next time.
3. **Fix.** Each changed clip is backed up first, then patched. **Preview** shows what would change without
   writing anything. **Undo** puts the originals back.

Why it works: when you record on a FiveM server, the clip remembers every custom map the server streamed.
Story mode doesn't have those files, so the clip won't open. clip2load blanks out those references.

## Differences from clip2load 1.0

| | 1.0 (.NET) | 2.x (Rust) |
|---|---|---|
| Runtime | needs .NET 8 Desktop Runtime | single portable exe |
| Find resources | type them by hand | **auto-detects** FiveM resources in the selected clips; tick to remove |
| Matching | one full scan per pattern | one Aho-Corasick pass for all names, plus byte-regex for wildcards |
| Parallelism | sequential | up to 4 clips at once |
| Writes | overwrite in place | atomic temp file + rename |
| Backups | every selected file | only files that change, plus a `manifest.json` |
| Restore | manual | one-click Undo, or restore any backup session (also reads 1.0 backups) |
| Preview | – | dry run without writing |
| UI | WinForms | black-and-white Tailwind UI in a native WebView2 window (Tauri), guided 3-step flow |
| Telemetry | Sentry | none |
| CLI | – | `clip2load scan …`, `clip2load patch …` |

For exact names, the patched output is byte-for-byte identical to 1.0's. In 1.0, wildcard rules like
`mymap_*` were matched against whole text runs, which in real clips always start with `https://`, so they
never matched. Here, `*` and `?` match resource-name characters only, so a wildcard removes exactly what the
matching exact names would.

The block-list format (`storage/blocked_resources.dat`) is the same as 1.0's. Put `clip2load.exe` in your
old clip2load folder and it picks up your existing list and backups.

Detected resources are tagged by what the clip references from them:
- **map**: `.ymap`, `.ytyp`, `.ybn`, `.ynv` or `.ynd` files. These are what usually stop a clip loading.
- **assets**: other streamed files.
- **script**: only a `resource.rpf`.

## Build from source

Needs:
- Rust with the MSVC toolchain, i.e. Visual Studio Build Tools with the C++ workload.
- Node.js, for the Tailwind CLI.

```powershell
npm install
npm run build
```

`npm run build` compiles `styles/input.css` into `ui/app.css`, then runs `cargo build --release`. The frontend is
embedded in `target\release\clip2load.exe`.

```text
src/engine.rs    matching, patching, resource detection, backups
src/storage.rs   block list (1.0-compatible) and settings
src/gui.rs       Tauri commands the frontend calls
src/main.rs      GUI or CLI entry point
ui/              index.html, app.js (plain JS) and the generated app.css
styles/input.css Tailwind v4 source
```

## CLI

```text
clip2load scan  [-a] <clip|folder>...
clip2load patch [-r name]... [-i] [--replace TEXT] [-n] <clip|folder>...
```

Without `-r`, `patch` uses the GUI's saved block list. `-n` is a dry run.

## License

[GNU Affero General Public License v3.0](LICENSE), the same license as the
[original clip2load](https://github.com/Frostcloud-Development/clip2load-repository) by Frostcloud.
This is a modified, rewritten version of their work.
