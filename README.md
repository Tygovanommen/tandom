<p align="center">
  <img src="docs/logo/icon.svg" width="96" alt="Tandom icon">
</p>

<h1 align="center">Tandom</h1>

<p align="center">
  <b>One window for all your projects. Backend and frontend side by side. A ticket is a tab, and Claude sits next to your code.</b>
</p>

![Tandom with the file tree, editor and Claude panel](docs/shots/full-with-claude.png)

Working on several tickets that each touch a backend and a frontend repo usually means stashing,
switching branches, or juggling a pile of editor windows. Tandom gives every client a workspace,
every ticket its own folder with a [git worktree](https://git-scm.com/docs/git-worktree) of each
repo, and one Claude panel that can read and change all of them.

It is a small native app written in Rust with [GPUI](https://gpui.rs). It is not a full IDE: it has
a simple editor for quick changes, and opens a repo in PhpStorm or Zed for heavy work.

> **Status: early.** Built and tested on Linux. The macOS and Windows builds are new and need
> feedback. Expect rough edges.

## What it does

- **Workspaces in one window.** A coloured badge per workspace in the left rail. Click to switch;
  open files and Claude sessions stay as you left them.
- **Several repos per workspace.** One file tree, one search and one Claude conversation across
  backend and frontend.
- **Tickets as worktrees.** *New ticket* creates a worktree in every repo you tick, on
  `feature/<ticket>`, and copies `.env`, `vendor/` and `node_modules/` from your main checkout.
  *Finish ticket* removes them again and refuses while there is uncommitted work.
- **Git state at a glance.** Branch and changes per repo in the status bar and the ticket menu;
  changed files are coloured in the tree.
- **Git like PhpStorm.** Next to the ticket in the title bar: the branch (or "2 branches"), and
  Update Project (blue ↙), Commit (✓) and Push (↗) with counts of commits to pull and to push.
  The branch opens the branches popup: search, the main actions, and per repo the local and
  remote branches with Checkout, New Branch from, Compare with current, Merge into current,
  Rebase onto and Delete. Update Project asks merge or rebase once and remembers it.
  The left panel has a *Commit* view next to *Project*: changed files per repo with check boxes,
  message, Amend, Commit and Commit and Push, Rollback. A changed file opens as a side-by-side
  or unified diff with syntax colours (green added, red deleted, blue modified), F7 / Shift+F7
  to step through changes, Rollback and Open in editor. Nothing is ever forced: merges and
  rebases do not start with uncommitted changes and are undone on a conflict, branch delete
  refuses unmerged branches, and Rollback asks first and names the files it deletes.
- **Search.** `Cmd/Ctrl+Shift+O` finds files by name and text across all repos of the ticket.
- **Claude panel.** Runs the Claude Code CLI you already have. Several sessions per ticket,
  history, model picker, attach or paste files and images, stop, and settings for login or API key,
  permissions and sounds.
- **Works with the PhpStorm plugin.** Same folders and the same `.workspace.json` as
  [Worktree Workspaces](https://github.com/Tygovanommen/worktree-workspaces), so you can use both
  on the same projects.

## Install on macOS

You need git, the Xcode command line tools, a current stable Rust, and for the Claude panel the
[Claude Code CLI](https://code.claude.com), logged in once by running `claude` in a terminal.

```bash
xcode-select --install                                           # skip if already installed
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh   # or: rustup update

git clone https://github.com/Tygovanommen/tandom.git
cd tandom
cargo build --release -p workspaces --bin workspaces             # first build takes a few minutes
scripts/bundle-macos.sh target/release/workspaces dist
cp -R dist/Tandom.app /Applications/
open /Applications/Tandom.app
```

To update later: `git pull`, then the last four commands again.

To try it without installing: `cargo run --release -p workspaces --bin workspaces`.

## Install on Windows

Needs git, Rust (from [rustup.rs](https://rustup.rs)) and the Visual Studio C++ build tools with a
Windows SDK.

```powershell
git clone https://github.com/Tygovanommen/tandom.git
cd tandom
cargo build --release -p workspaces --bin workspaces
.\target\release\workspaces.exe
```

Symlinks for Herd/Valet need Developer Mode on Windows; without it they are skipped with a warning.

## First use

Tandom looks for workspaces in `~/PhpstormProjects`. A workspace is a folder like this:

```
~/PhpstormProjects/acme/        a workspace
  .workspace.json              repos, base branches, branch pattern
  main/backend  main/frontend  your real clones
  LOGIN-42/backend  frontend   a ticket: worktrees on feature/LOGIN-42
```

Workspaces made with the PhpStorm plugin show up right away. Creating a new workspace from inside
Tandom is not built yet; make it with the plugin, or by hand with the layout above.

To use another folder, start the app with `WS_PROJECTS_DIR=/path/to/projects`.

| Key | Action |
|---|---|
| `Cmd/Ctrl+Shift+O` | Search files and text |
| `Cmd/Ctrl+S` | Save |
| `Cmd/Ctrl+W` | Close editor tab |
| `Ctrl+Tab` | Next editor tab |
| `Enter` / `Shift+Enter` | Send to Claude / new line |
| `Cmd/Ctrl+K` | Commit view (changed files, message) |
| `Cmd/Ctrl+Shift+K` | Push… (what goes where, per repo) |
| `Cmd/Ctrl+T` | Update Project… (fetch, then merge or rebase) |
| `F7` / `Shift+F7` | Next / previous change in a diff |

## Good to know

- **Claude edits files without asking by default.** The permission setting starts on
  "Accept edits". Change it under the gear in the Claude panel. In a `main` tab Claude works in
  your real clones.
- **Finish ticket removes the ticket folder.** Uncommitted and untracked files block it, and
  commits stay on the branch in `main/`. Files that git ignores (a locally edited `.env`, a sqlite
  file) are removed with the folder without a warning.
- **The app is unsigned.** A build you make yourself opens normally. A downloaded build will be
  stopped by Gatekeeper or SmartScreen until signing is set up.

## Not there yet

Editing in the diff view, partial (line) commits, git log; New Workspace; a terminal; code intelligence (go to
definition, completion); Vue syntax highlighting beyond HTML; keyboard navigation in the file tree.

## Develop

```bash
cargo test -p ws_core                                  # logic, no GUI
cargo clippy --workspace --all-targets -- -D warnings
scripts/verify-ui.sh                                   # Linux: drives the real UI on a virtual display
```

`crates/core` holds all logic (git, tickets, Claude CLI, search) and has no GUI code.
`crates/app` is the interface. `PLAN.md` has the scope, `docs/GPUI_NOTES.md` the GPUI patterns used.

## Credits and license

File icons from [Symbols](https://github.com/miguelsolorio/vscode-symbols) by Miguel Solorio
(MIT). Folder and interface icons from Lucide (ISC, bundled with gpui-kit). Fonts: Inter and
JetBrains Mono (OFL). Their licences are next to the files in `crates/app/assets/`.

Tandom is MIT licensed. Made by [Netonic](https://netonic.nl).
