# Workspaces

A small native desktop app (Rust + GPUI) for working on several repos at once: one window, a
workspace per client, a ticket per branch with a git worktree in every repo, a simple editor, and a
Claude panel that runs your Claude Code CLI.

It reads and writes the same folders as the PhpStorm plugin
[Worktree Workspaces](https://github.com/Tygovanommen/worktree-workspaces), so both can be used on
the same workspaces:

```
~/PhpstormProjects/acme/        a workspace
  .workspace.json              repos, base branches, branch pattern
  main/backend  main/frontend  the real clones
  LOGIN-42/backend  frontend   a ticket: worktrees on feature/LOGIN-42
```

## Status

Early. Built and tested on Linux only; the macOS and Windows builds have not been run yet.
See `PLAN.md` for scope and `docs/` for notes and screenshots.

## Run from source

Needs a current stable Rust (`rustup update`), git, and for the Claude panel the
[Claude Code CLI](https://code.claude.com) logged in once (`claude`).

```
cargo run --release -p workspaces --bin workspaces
```

macOS needs the Xcode command line tools (`xcode-select --install`). Windows needs the Visual
Studio C++ build tools with a Windows SDK. To make a macOS app bundle:

```
cargo build --release -p workspaces --bin workspaces
scripts/bundle-macos.sh target/release/workspaces dist     # dist/Workspaces.app (unsigned)
```

Workspaces are looked for in `~/PhpstormProjects`; set `WS_PROJECTS_DIR` to use another folder.

## Develop

```
cargo test -p ws_core                               # logic, no GUI
cargo clippy --workspace --all-targets -- -D warnings
scripts/verify-ui.sh                                # Linux: drives the real UI on a virtual display
```

`crates/core` holds all logic (git, tickets, Claude CLI, search) and has no GUI code.
`crates/app` is the GPUI interface. `docs/GPUI_NOTES.md` has the GPUI patterns used here.

File icons are from [Material Icon Theme](https://github.com/material-extensions/vscode-material-icon-theme)
(MIT); fonts are Inter and JetBrains Mono (OFL). Licences are next to the files in `crates/app/assets/`.

## License

MIT
