# futae (二重)

![futae](assets/logo.svg)

A keyboard-driven two-pane file manager with vim keys, for Windows, macOS and Linux. Built with Rust and [GPUI](https://gpui.rs/).

![futae: preview, search in romaji, copy to the other pane, trash and undo](https://raw.githubusercontent.com/yukimemi/futae/main/demo/demo.gif)

The screen is two file lists and a log, in the tradition of あふｗ. The keys follow vim and [vifm](https://vifm.info/).

- **Two lists, nothing else.** No parent column and no permanent preview: name, size and date get all the room.
- **A tree where you want one.** `o` opens a directory in place, in either pane, and files can be copied and moved right into it.
- **Careful with files.** Copies get their real name only once they are complete, existing files are never overwritten, and `u` undoes copies, moves, renames and trashing. Renaming, moving and undoing are refused in a directory that another program has replaced meanwhile.
- **A preview when you ask for it.** `w` shows the text, image or directory under the cursor in place of the other pane. The images next to it are read ahead.
- **Explorer's icons**, including those of each program (Windows). Other systems get plain file and folder icons.
- **Works in the background.** Copies and moves queue up with a progress bar while you keep browsing.
- **Your fuzzy finder.** A key can start [kiri](https://github.com/yukimemi/kiri), fzf or zoxide and go to what you choose.
- **In Neovim too**, as a file tree: [futae.nvim](https://github.com/yukimemi/futae.nvim).
- **Japanese search.** `/giji` finds `議事録.txt`, through Migemo.
- **Drag and drop** between the panes and to and from other programs.
- **The Explorer context menu** (Windows), by right click or `\`. For the directory itself (New, Paste, ...), right-click the empty space, `Shift`+right-click anywhere, or press `|`. Hold `Ctrl` for the extended menu.

## Install

futae is at an early stage and has only been tried on Windows so far.

Download a binary for Windows (x86-64), macOS (Apple silicon) or Linux (x86-64) from [GitHub Releases](https://github.com/yukimemi/futae/releases/latest), or build it:

```sh
cargo install futae --locked
```

The crates.io version is built with the released GPUI, which can't drag files to other programs on Windows yet. The binaries on GitHub Releases can, and so can a build from this repository:

```sh
cargo build --release --locked
```

On Windows this needs the Visual Studio C++ build tools and a Windows SDK. See the [GPUI docs](https://gpui.rs/docs/installation) for the other systems.

## Use

```sh
futae [LEFT] [RIGHT] [--config FILE]
```

Without directories futae opens the ones in the config, or the ones that were open last time.

| Key | Action |
| --- | --- |
| `h` `j` `k` `l` | Parent, down, up, enter or open |
| `o` `zM` | Open or close the directory in place, close all of them. `h` inside one closes it too |
| `gg` `G` `5G` `3j` | First row, last row, row 5, three down |
| `Tab` | Other pane |
| `ma` `'a` | Bookmark this directory as `a`, go to bookmark `a`. `'` alone lists them |
| `w` | Show or hide the preview |
| `J` `K` | Scroll the preview |
| `Space` `v` `Ctrl-a` | Mark, mark a range, mark everything |
| `yy` `dd` `p` | Copy, cut, paste. Cut files stay where they are until pasted |
| `yp` `yn` `yd` | Copy the full path, the name, or the path of the directory it is in to the clipboard. With several marked, `yp` and `yn` copy a line for each, `yd` one for each different directory. End a range with `v` first, as `y` alone copies the files in it |
| `gc` `gm` | Copy or move to the other pane |
| `D` | Move to the trash |
| `u` | Undo the last file operation |
| `cw` `a` | Rename, create (a trailing `/` makes a directory) |
| `R` | Rename in the editor: the marked files, or all of them. `cw` does this too when several are marked |
| `/` `n` `N` | Search |
| `e` | Open in the editor |
| `za` | Show hidden files |
| `go` | Show this directory in the other pane |
| `ge` | Show the file in Explorer, Finder or the desktop's file manager |
| `Ctrl-w o` `Ctrl-w v` | One pane, two panes |
| `Ctrl-c` | Cancel the running file operation |
| `gl` | All messages, also by clicking the last ones at the bottom; `y` copies them |
| `?` | All keys |
| `q` | Quit |

Commands: `:cd DIR`, `:mkdir NAME`, `:sort name|ext|size|time` (with `!` reversed), `:delete` (for good, after asking), `:delmarks LETTERS` (removes bookmarks), `:q`, `:q!`.

With directories opened in place, `p`, `a`, `:mkdir`, `gc` and `gm` put files next to the cursor, or into the directory it is on if that is open. For `gc` and `gm` that is the cursor of the other pane. A directory that is marked takes along what is marked inside it; only for `R` each has a name of its own. `Ctrl-a` doesn't mark what an opened link leads to.

Dragging to the other pane copies; hold `Shift` when dropping to move. Dropped files go to the directory at the top of the pane. Dragging to other programs always offers a copy.

The preview takes the place of the other pane, but `gc` and `gm` still go there. It reads UTF-8, UTF-16, Shift_JIS and EUC-JP text, and doesn't download files that are only online, as in OneDrive. Images can be JPEG, PNG, WebP, GIF, BMP, TIFF, ICO, SVG and HEIC/HEIF; HEIC needs no codec from the system.

`R` opens the names in your editor, one per line. Edit them and save the file: futae lists the changes and asks before it renames. Keep one line per file; swapping names is fine, and `u` brings all of them back. The editor is `editor` from the config, or `VISUAL` or `EDITOR`, or the default program for text files. On macOS and Linux, an editor that runs in a terminal has to be started in one, for example `editor = ["wezterm", "start", "--", "nvim"]`.

Undoing a copy moves it to the trash. On macOS, files in the trash have to be put back with the Finder.

## Update

futae looks for a new release in the background when it starts, at most once a day, and installs it without asking. The log says so, and the new version runs from the next start. `auto_update = false` in the config turns this off. If the config fails to load, futae skips automatic updates.

`futae --check-update` only tells whether there is a newer release, and `futae --self-update` installs it right away. Updates are the binaries from GitHub Releases, also when futae was installed with Cargo. Only `--self-update` falls back to `cargo install` for such an installation, if the binary can't be downloaded.

## Configure

futae reads `config.toml` from `~/.config/futae` if that directory exists, on every system. Otherwise from `%APPDATA%\futae` on Windows, `$XDG_CONFIG_HOME/futae` on Linux and `~/Library/Application Support/futae` on macOS. Everything is optional.

```toml
left = "~/src"
right = "~/Downloads"
show_hidden = false
sort = "name"          # name, ext, size or time
confirm_trash = true
editor = ["code"]      # without it, files open in their default program
font_family = "Yu Gothic UI"
font_size = 14
preview_font_family = "BIZ UDGothic"
icons = true
auto_update = true

[bookmarks]            # 'd goes to ~/dotfiles
d = "~/dotfiles"

[keys]                 # names as in the list below; "none" removes a key
"<C-g>" = "trash"
"q" = "none"
```

futae also merges `config.*.toml` and `config.local.toml` from the same directory over `config.toml`. The files are templates, read with [teravars](https://github.com/yukimemi/teravars), so one config can serve several machines:

```toml
[vars]
work = '{{ home() }}/work'   # single quotes, because of the \ in Windows paths

[bookmarks]
w = '{{ vars.work }}'
s = '{% if is_windows() %}C:/Windows{% else %}/usr{% endif %}'
```

Your keys win: a default key that starts with one of them, or the other way round, is dropped. `?` lists what is left.

### Find files with kiri, fzf and others

A key can run any command that prints a path. It gets a terminal in the pane's directory; futae then goes to the first path printed, whether a directory, a file or a line of grep output:

```toml
[pick]
"<C-p>" = "kiri files"
"<C-g>" = "kiri grep"
"gz" = "zoxide query -i"
"gf" = "fd --type f | fzf"
```

The command is run by `cmd` on Windows and `sh` elsewhere. `terminal` sets the program to run it in, such as `terminal = ["wezterm", "start", "--"]`; the default is the console on Windows, Terminal on macOS and `x-terminal-emulator` on Linux.

### Keys

Action names: `down` `up` `half-page-down` `half-page-up` `page-down` `page-up` `top` `bottom` `parent` `enter` `toggle-directory` `close-all` `switch-pane` `sync-other` `swap-panes` `only` `split` `preview` `preview-down` `preview-up` `goto-bookmark` `set-bookmark` `mark` `mark-all` `visual` `escape` `yank` `cut` `copy-path` `copy-name` `copy-directory` `paste` `copy-to-other` `move-to-other` `trash` `undo` `rename` `rename-in-editor` `create` `edit` `file-manager` `context-menu` `folder-menu` `search` `search-next` `search-previous` `command-line` `toggle-hidden` `reload` `cancel-job` `log` `help` `quit`.

## Use from an editor

`futae --serve` opens no window and answers requests on standard input, one JSON object per line. [futae.nvim](https://github.com/yukimemi/futae.nvim) uses it.

```
{"id": 1, "method": "tree", "root": "/home/me/src", "open": ["/home/me/src/futae"]}
{"id": 2, "method": "rename", "from": "/home/me/src/a.txt", "name": "b.txt"}
```

Each request gets a reply with its `id` and a `result` or an `error`. File operations are queued, and a `finished` event with their `request` says how they went, and what was moved where. The methods are described in [serve.rs](src/core/serve.rs).

## Demo

The GIF above is recorded from the real window by `demo/record.py`. The **Regenerate demo GIF** workflow records it again; run on `main`, it opens a pull request with the new one. `bash demo/regen.sh` does the same on Linux, with the packages listed in the workflow.

## License

MIT.
