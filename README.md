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
- **Clone a repository.** *Clone repository…* (rail, workspace menu, File menu) works like
  PhpStorm's Get from Version Control: paste any git URL (HTTPS, `git@host:…`,
  `ssh://user@host:port/…`) and Test it, or pick one of your repos on GitHub or GitLab, also
  GitHub Enterprise and self-hosted GitLab. The account comes from the `gh` or `glab` CLI, so
  Tandom stores no tokens. The clone becomes a new workspace or is added to one with several repos.
- **Tickets as worktrees.** *New ticket* creates a worktree in every repo you tick, on
  `feature/<ticket>`, and copies `.env`, `vendor/` and `node_modules/` from your main checkout.
  *Finish ticket* removes them again and refuses while there is uncommitted work.
- **Git state at a glance.** Branch and changes per repo in the status bar and the ticket menu;
  changed files are coloured in the tree.
- **Git like PhpStorm.** Next to the ticket in the title bar: PhpStorm's VCS widget, the branch
  (or "2 branches") with a blue ↙ and a green ↗ when there are commits to pull or to push. It
  opens the branches popup as PhpStorm 2026 has it: search with a Fetch button (the popup stays
  open), Update Project, Commit, Push, New Branch, Checkout Tag or Revision, then per repo the
  Local and Remote nodes, which fold like folders (Local names the checked-out branch; Remote
  is folded every time the popup opens), with the branches as a tree (`feature/` is a folder,
  remote branches sit under `origin`). Rows show the tracked branch and the commits to pull and
  push; the checked-out branch is in bold accent with the tag icon, favourites have a star
  (click the icon; `main` and `master` start starred). A branch's submenu has Checkout, New
  Branch from, Checkout and Rebase onto current, Compare with current, Show Diff with Working
  Tree, Rebase current onto, Merge into current, Update, Push…, Pull into current using rebase or
  merge (remote branches), Rename… and Delete. Update Project (Cmd+T) fetches and fast-forwards
  without asking; only when a branch and its remote both have new commits does it ask merge or
  rebase (the last choice is preselected).
  The left panel has a *Commit* view next to *Project*: changed files per repo with check boxes,
  message, Amend, Commit and Commit and Push, Rollback. A changed file opens as a side-by-side
  or unified diff with syntax colours (green added, red deleted, blue modified), F7 / Shift+F7
  to step through changes, Rollback and Open in editor. Nothing is ever forced: merges and
  rebases do not start with uncommitted changes and are undone on a conflict, branch delete
  refuses unmerged branches, and Rollback asks first and names the files it deletes.
- **Search.** `Cmd/Ctrl+Shift+O` finds files by name and text across all repos of the ticket.
- **Terminal.** A real terminal under the files and the editor: your login shell, colours,
  `vim`, `htop`, `npm run dev`, Ctrl+C. Several tabs per ticket; they keep running while you
  look at another ticket.
- **Markdown preview with Run buttons.** A `.md` file opens as a preview (switch to Editor or
  Split at the top right). Code blocks tagged `bash`, `sh`, `zsh`, `shell` or `console` get a
  **Run** button that types them into a new terminal tab in the file's folder, so README
  install steps are one click.
- **Claude panel.** Runs the Claude Code CLI you already have. Several sessions per ticket,
  history, model, effort and permission pickers per session, attach or paste files and images,
  stop, and settings for login or API key, defaults and sounds.
- **Works with the PhpStorm plugin.** Same folders and the same `.workspace.json` as
  [Worktree Workspaces](https://github.com/Tygovanommen/worktree-workspaces), so you can use both
  on the same projects.

## Download

Every release on the [Releases page](https://github.com/Tygovanommen/tandom/releases) has
`Tandom-macos-arm64.dmg` (Apple silicon), `Tandom-macos-x64.dmg` (Intel) and
`Tandom-windows-x64.exe`. Open the disk image and drag Tandom to Applications.

The app is not notarized by Apple, so macOS refuses the first start of a copy downloaded with a
browser: right-click Tandom in Applications and choose **Open**, or run
`xattr -dr com.apple.quarantine /Applications/Tandom.app` once.

**Updates.** Tandom looks for a newer release at start and every few hours (Settings → Check for
updates; also *Tandom → Check for Updates…* in the menu bar). A new version shows a notification:
**Update** downloads it, **Restart** puts it in place and starts it. While the repository is
private this needs the [GitHub CLI](https://cli.github.com) logged in (`gh auth login`) with
access to it.

### Releasing (maintainers)

```bash
scripts/release.sh 0.2.0    # sets the version, commits, tags v0.2.0 and offers to push
```

Pushing the tag makes CI build all three files and publish them as the GitHub release.

## Build on macOS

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

## Build on Windows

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

Workspaces made with the PhpStorm plugin show up right away. To add one in Tandom, click **+** at
the bottom of the left rail (or *New workspace…* in the workspace menu or the All workspaces
list). Give it a name and add its repos; for each repo paste a git URL to clone, or pick a folder
with a clone you already have. Names are filled in from the URL or folder (`shop-api` gives
workspace `shop`, repo `api`), so usually you only paste. Tandom then:

- creates `~/PhpstormProjects/<name>/` with `main/` and a `.workspace.json`;
- clones each URL into `main/<repo>`, or **moves** an existing clone there (its worktrees keep
  working, and a link at its old place points to the new one);
- puts a workspace with a single repo in `main/` itself (it can not take a second repo later);
- opens the new workspace's `main`.

It refuses a name that is taken and folders it must not move (a worktree, a link, a clone inside
another workspace). If a clone fails, everything it did is undone.

To work in a folder without making a workspace, click the folder button under **+** (or *Open
folder…* in the workspace menu, the All workspaces list or the File menu) and pick any folder.
It opens on its own: the file tree, editor, terminal, git and Claude all work, but there are no
tickets. A folder with a `.workspace.json` opens as that workspace, also outside the projects
folder, and a ticket folder of a known workspace opens that ticket. Opened folders stay listed
with your workspaces until you close them from the rail (right-click the badge > Close); nothing
on disk changes.

To use another projects folder, start the app with `WS_PROJECTS_DIR=/path/to/projects`.

| Key | Action |
|---|---|
| `Cmd/Ctrl+Shift+O` | Search files and text |
| `Cmd/Ctrl+S` | Save |
| `Cmd/Ctrl+W` | Close editor tab |
| `Ctrl+Tab` | Next editor tab |
| `Alt+F12` or `` Ctrl+` `` | Open, focus or hide the terminal |
| `Cmd+C` / `Cmd+V` in the terminal | Copy the selection / paste (`Ctrl+Shift+C` / `Ctrl+Shift+V` on Windows and Linux) |
| `Cmd+T` / `Cmd+W` in the terminal | New / close terminal tab (`Ctrl+Shift+T` / `Ctrl+Shift+W` on Windows and Linux) |
| `Enter` / `Shift+Enter` | Send to Claude / new line |
| `Cmd/Ctrl+K` | Commit view (changed files, message) |
| `Cmd/Ctrl+Shift+K` | Push… (what goes where, per repo) |
| `Cmd/Ctrl+T` | Update Project… (fetch, then merge or rebase) |
| `F7` / `Shift+F7` | Next / previous change in a diff |

## Good to know

- **Claude edits files without asking by default.** The permission setting starts on
  "Accept edits". Change the default under the gear in the Claude panel, or per session with the
  shield button under the input (next to the model and effort). "Full access" runs every tool
  without asking, shell commands included; the button turns red while a session uses it. In a
  `main` tab Claude works in your real clones.
- **Finish ticket removes the ticket folder.** Uncommitted and untracked files block it, and
  commits stay on the branch in `main/`. Files that git ignores (a locally edited `.env`, a sqlite
  file) are removed with the folder without a warning.
- **The app is unsigned.** A build you make yourself opens normally. A downloaded build will be
  stopped by Gatekeeper or SmartScreen until signing is set up.

## Not there yet

Editing in the diff view, partial (line) commits, git log; adding a repo to an existing workspace; code intelligence (go to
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
