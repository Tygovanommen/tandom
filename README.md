<p align="center">
  <img src="docs/logo/icon.svg" width="96" alt="Tandom icon">
</p>

<h1 align="center">Tandom</h1>

<p align="center">
  <b>One window for all your projects. Backend and frontend side by side. A worktree is a tab, and Claude sits next to your code.</b>
</p>

<p align="center">
  <a href="https://github.com/Tygovanommen/tandom/releases/latest">Download</a> ·
  <a href="#build-from-source">Build from source</a> ·
  <a href="#first-use">First use</a> ·
  <a href="LICENSE">MIT license</a>
</p>

![Tandom with the file tree, editor and Claude panel](docs/screenshot.png)

Working on several tickets that each touch a backend and a frontend repo usually means stashing,
switching branches, or juggling a pile of editor windows. Tandom gives every project a workspace,
every task its own [git worktree](https://git-scm.com/docs/git-worktree) of each
repo, and one Claude panel that can read and change all of them.

It is a small native app written in Rust with [GPUI](https://gpui.rs). It is not a full IDE: it has
a simple editor for quick changes, and opens a repo in PhpStorm or Zed for heavy work.

> [!NOTE]
> Tandom is made for macOS; it also builds on Linux, without a packaged release. When something
> goes wrong, *Settings → About → Copy diagnostics* puts your version, system and the end of the
> log on the clipboard: paste it into an [issue](https://github.com/Tygovanommen/tandom/issues).

## Features

- **Workspaces in one window.** A coloured badge in the left rail for each workspace you open
  in a session; the others are a click away in the workspace switcher. Click a badge to switch;
  open files and Claude sessions stay as you left them. Right-click a badge to change its colour,
  edit the workspace or close it.
- **Several repos per workspace.** One file tree, one search and one Claude conversation across
  backend and frontend. Add or remove repos later with *Edit workspace…* in the workspace
  switcher.
- **Worktrees.** *New worktree* creates a git worktree in every repo you tick, on
  `feature/<name>`, and copies `.env`, `vendor/` and `node_modules/` from your main checkout.
  Give a repo a setup command in *Edit workspace…* (`composer install && php artisan migrate`)
  and it runs in that repo's terminal of each new worktree. *Finish* removes them again and
  refuses while there is uncommitted work. Name it after a ticket (`LOGIN-42`) and the issue
  tracker link below finds its page.
- **From worktree to pull request.** The worktree menu has *Create pull request…* (one title and
  description for every repo; branches that are not pushed yet are pushed first) and *Update from
  base branch…* (merge or rebase the branch each repo started from). The title bar shows the
  worktree's pull requests with their checks and review, and the worktree menu shows them for every
  worktree, so a merged one is easy to spot before *Finish*. It uses your
  git accounts (below). Set an issue tracker link in *Edit workspace…*
  (`https://acme.atlassian.net/browse/{ticket}`) and the worktree menu opens the ticket's page,
  and new pull requests link to it.
- **Review and merge.** A pull request opens in a tab: its description, comments and threads (reply,
  resolve), the changed files with comments on their lines, and its checks with their logs. Approve
  or request changes, pick reviewers, assignees and labels, turn it into a draft or back, close it.
  *Merge…* takes the pull requests of a worktree in the order you choose, with the methods the repo
  allows, or lets the host merge one when its checks pass; after the last one it offers *Finish*.
  Threads, failed logs and a whole review go to Claude with one click. *Open pull requests…* in the
  worktree menu lists what waits for your review in every repo, and opens one in a worktree of its
  own. For GitHub, GitLab and Bitbucket (labels and assignees not on Bitbucket).
- **Clone a repository.** Paste any git URL (HTTPS, `git@host:…`, `ssh://user@host:port/…`) or pick
  one of your repos on GitHub, GitLab or Bitbucket, including GitHub Enterprise and self-hosted
  GitLab. Click the account name to switch to another account or add one.
- **Git accounts.** *Settings → Git accounts* signs you in to GitHub and GitLab in the browser, and
  to Bitbucket with an API token. The accounts are those of the `gh` and `glab` CLIs and of git's
  credential helper, so the terminal has them too and Tandom stores no tokens.
- **Git, PhpStorm style.** A VCS widget with the branch and incoming/outgoing commits, a branches
  popup, a Commit view with side-by-side or unified diffs, and a Git Log with the commit graph.
  See [Git in detail](#git-in-detail) below.
- **Search.** Double `Shift` (or `Cmd/Ctrl+Shift+O`) finds files by name and text across all repos
  of the worktree. In the file tree, just start typing a name to jump to it.
- **Autosave and local history.** Files save themselves, as in PhpStorm: 15 seconds after you
  stop typing, when you click into the terminal or the Claude panel, when you leave the window or
  close the tab, and before a commit or another git action. Every save is kept for a week:
  right-click a file or its tab and choose *Local History* to compare an earlier version with the
  file as it is now, and *Revert to this version*. Changes another program makes to an open file
  (Claude, git) are kept there too. When a file changes on disk while you have unsaved text in
  it, a bar offers *Merge both*, *Load from disk* or *Keep mine*.
- **Terminal.** A real terminal along the bottom of the window: your login shell, colours, `vim`,
  `htop`, `npm run dev`, Ctrl+C. Opening it starts one tab per repo, already in that repo's folder
  and named after it, so you never have to `cd`; `+` opens another shell in the repo of the tab
  you're on. The tabs keep running while you look at another worktree.
- **Claude starts your dev server.** Claude can run `npm run dev` in a terminal tab of its own,
  which you see and can stop, and it goes on after its turn. It can stop and restart it too, and
  asks first, unless the session has full access. Codex can do this only with full access: it has
  no way to ask.
- **Quit without losing work.** While an agent works or a command runs in a terminal, Quit and the
  restart after an update say what they would stop and ask first. Text you had not sent, its
  attachments and queued prompts are back when Tandom starts; queued ones wait for you to go on.
- **Go on when the usage limit resets.** When a turn fails on Claude's 5-hour or weekly limit, a bar
  above the input offers to continue at the time it resets. Click it and the session picks up by
  itself, then sends its queue. Tandom has to stay open for that; a Mac that slept goes on once it
  wakes.
- **Markdown preview with Run buttons.** A `.md` file opens as a preview (switch to Editor or Split
  at the top right). Code blocks tagged `bash`, `sh`, `zsh`, `shell` or `console` get a **Run**
  button that types them into the terminal of the repo the file is in (a new tab for that repo when
  its shell is busy), so README install steps are one click.
- **Run scripts from `package.json` and `composer.json`.** Such a file opens with a row of its
  scripts above the editor: click one and `npm run dev` (or pnpm, yarn or bun, going by
  `packageManager` or the lock file) or `composer run-script test` is typed into that repo's
  terminal. Hover a script to see what it runs. Composer's own events (`post-update-cmd`) are
  left out.
- **Claude panel, with Claude or Codex.** Runs the [Claude Code CLI](https://code.claude.com) or
  OpenAI's [Codex CLI](https://github.com/openai/codex) you already have. Several sessions per
  worktree, history, model, effort and permission pickers per session, file and image attachments,
  a queue for prompts sent while it works (edit them in place, or send one now), and settings for
  the default provider, login or API key, and sounds. On a bigger job the task list Claude keeps
  for itself shows as a card above the input: what is done, what runs now and what is left.
- **Earlier sessions.** The clock in the tab strip (or `/resume`) lists every session of the worktree
  by day, with its first and its latest prompt. Type to search both; the arrow keys and Enter open one.
- **See what every action did.** Tool calls stay folded; click one to read the whole command, edit or
  subagent prompt and its full output. On a file, the arrow opens the details and the row the file.
- **`@` a file, `/` a skill.** Type `@` in the Claude input to browse the worktree, or a part of a
  name to find a file or folder; its path goes into the prompt. `Tab` goes into a folder. Claude's
  subagents are in the list too (`@agent-Explore`). A prompt that starts with `/` lists
  everything your Claude Code offers, as it describes them: your own skills and commands, the
  repo's, those of plugins (`/design:ux-copy`) and the built-in ones (`/compact`, `/code-review`).
  `/clear` starts the tab over and `/resume` opens the earlier sessions. Up and Down choose,
  `Enter` or `Tab` picks, `Esc` closes the list. The `/` list and the subagents are for Claude
  Code; Codex has no such commands.
- **Keep the CLIs current.** *Settings → AI agents* shows the version of each CLI and where it
  is, and whether a newer one is out. **Update** types the CLI's own update command
  (`claude update`, or npm's or Homebrew's for Codex) into a terminal tab, so you see what it
  does; sessions that are open use the new version from their next prompt. A Codex that came
  with the ChatGPT app updates with that app. *Copy diagnostics* includes both versions.
- **Show Claude what you see.** *Add this page to Claude* in the ⋯ menu of a browser tab attaches
  a screenshot of the page and a report with its address, console messages and failed requests;
  the ⋯ menu of the terminal attaches the selected text, or the last 300 lines of output. Both only fill the input, so you
  can add more and say what to do with it before you send.
- **Browser extensions.** *Settings → Extensions* has add-ons for the browser tabs:
  Bitwarden, 1Password and Proton Pass. An installed one has its icon next to the address bar; you can turn it off or remove it
  (macOS 15.4+).
- **Works with the PhpStorm plugin.** Same folders and the same `.workspace.json` as
  [Worktree Workspaces](https://github.com/Tygovanommen/worktree-workspaces), so you can use both
  on the same projects.

<details id="git-in-detail">
<summary><b>Git in detail</b></summary>

- **VCS widget.** Next to the worktree in the title bar: the branch (or "2 branches") with a blue ↙
  and a green ↗ when there are commits to pull or to push.
- **Branches popup.** Search with a Fetch button, Update Project, Commit, Push, New Branch,
  Checkout Tag or Revision, then per repo the Local and Remote branches as a tree (`feature/` is a
  folder, remote branches sit under `origin`). Rows show the tracked branch and the commits to pull
  and push; favourites have a star (`main` and `master` start starred).
- **Branch actions.** Checkout, New Branch from, Checkout and Rebase onto current, Compare with
  current, Show Diff with Working Tree, Rebase current onto, Merge into current, Update, Push…,
  Pull into current using rebase or merge, Rename… and Delete.
- **Update Project** (`Cmd/Ctrl+T`) fetches and fast-forwards without asking; only when a branch
  and its remote both have new commits does it ask merge or rebase (the last choice is preselected).
- **Commit part of a file.** A file's diff from the Commit view has a check box at every change;
  untick one and it stays out of the commit (the file then shows *partly*). Click a change to
  select it and **Revert change** (or the » between the two sides) puts just that one back.
- **Commit view** next to *Files* in the left panel: changed files per repo with check boxes,
  message, Amend, Commit and Commit and Push, Rollback. A changed file opens as a side-by-side or
  unified diff with syntax colours; `F7` / `Shift+F7` step through changes. Side by side, your
  version is an editor: type in it and the changes follow; it is saved a moment after you stop
  typing (or with `⌘S`).
- **Git Log.** Right-click in the tree, under *Git*: *Show Git Log* (repo) or *Show Git History*
  (file or folder). It has the commit graph (lanes, merges, branch and tag labels), All branches /
  Current branch, and a filter. A commit shows its changed files as a folder tree; click a file for
  its diff. A commit's menu has Copy Revision Number, Checkout Revision, New Branch from Here,
  Compare with Local, Cherry-Pick, Revert Commit, Undo Commit, Reset Current Branch to Here and,
  for a file, Get This Revision.
- **Resolve conflicts.** A merge, rebase, cherry-pick or revert that stops on conflicts opens the
  Conflicts dialog: per file Accept Yours, Accept Theirs or Merge…, which opens a merge tab with
  your version, the result and theirs side by side. Changes only one side made are in the result
  already; take a side of a conflict with → or ←, leave it out with ✕, or type in the result.
  Then Commit Merge (or Continue Rebase); Abort puts everything back. The Commit view shows what is
  in progress until it is done.
- **Nothing is ever forced.** Merges and rebases do not start with uncommitted changes (so Abort
  loses nothing), branch delete refuses unmerged branches, and Rollback asks first and names the
  files it deletes.

</details>

## Download

Every [release](https://github.com/Tygovanommen/tandom/releases) has `Tandom-macos-arm64.dmg`,
for Macs with Apple silicon.

Open the disk image and drag Tandom to Applications. The app is not notarized by Apple, so macOS
blocks the first start of a downloaded copy: right-click Tandom in Applications and choose
**Open**, or run `xattr -dr com.apple.quarantine /Applications/Tandom.app` once.

**Updates.** Tandom looks for a newer release at start and every few hours (Settings → Check for
updates, or *Tandom → Check for Updates…* in the menu bar). A new version shows a notification:
**Update** downloads it, **Restart** puts it in place and starts it. Every release is signed, and the app
installs only a download whose signature matches the key built into it.

## Requirements

- git
- For the Claude panel, at least one of:
  - the [Claude Code CLI](https://code.claude.com), logged in once by running `claude` in a terminal;
  - the [Codex CLI](https://github.com/openai/codex) (`npm install -g @openai/codex`, or the copy
    inside the ChatGPT app, which Tandom finds by itself), logged in once with `codex login`.
- Optional: the [`gh`](https://cli.github.com) or [`glab`](https://gitlab.com/gitlab-org/cli) CLI
  to browse your repositories in the clone dialog, and for pull requests. Tandom signs in to them for you.

## Build from source

You need a current stable Rust ([rustup.rs](https://rustup.rs)).

### macOS

Also needs the Xcode command line tools (`xcode-select --install`).

```bash
git clone https://github.com/Tygovanommen/tandom.git
cd tandom
cargo build --release -p tandom --bin tandom             # first build takes a few minutes
scripts/bundle-macos.sh target/release/tandom dist
cp -R dist/Tandom.app /Applications/
open /Applications/Tandom.app
```

To update later: `git pull`, then the last four commands again. To try it without installing:
`cargo run --release -p tandom --bin tandom`.

### Linux

Builds and runs, but there is no packaged release. The system packages are listed in
[docs/GPUI_NOTES.md](docs/GPUI_NOTES.md#linux-system-packages).

## First use

Tandom looks for workspaces in `~/PhpstormProjects`. To use another folder, change it in Settings
or start the app with `TANDOM_PROJECTS_DIR=/path/to/projects`. With no workspace open, a welcome
screen offers the ways to start and checks that git and Claude Code or Codex are installed and
signed in. A workspace is a folder like this:

```
~/PhpstormProjects/acme/       a workspace
  .workspace.json              repos, base branches, branch pattern
  main/backend  main/frontend  your real clones
  LOGIN-42/backend  frontend   a worktree: one per repo, on feature/LOGIN-42
```

Workspaces made with the PhpStorm plugin show up right away. To add one in Tandom, click **+** at
the bottom of the left rail (or *New workspace…* in the workspace menu). Give it a name and add its
repos; for each repo paste a git URL to clone, or pick a folder with a clone you already have.
Names are filled in from the URL or folder (`shop-api` gives workspace `shop`, repo `api`), so
usually you only paste. Tandom then:

- creates `~/PhpstormProjects/<name>/` with `main/` and a `.workspace.json`;
- clones each URL into `main/<repo>`, or **moves** an existing clone there (its worktrees keep
  working, and a link at its old place points to the new one);
- puts a workspace with a single repo in `main/` itself (adding a second repo later moves it to
  `main/<repo>`, as long as no worktree has a checkout of it);
- opens the new workspace's `main`.

It refuses a name that is taken and folders it must not move (a worktree, a link, a clone inside
another workspace). If a clone fails, everything it did is undone.

To work in a folder without making a workspace, click the folder button under **+** (or *Open
folder…* in the workspace menu or the File menu) and pick any folder. The file tree, editor,
terminal, git and Claude all work. A folder that is a git checkout can have worktrees too: they
go in `~/.tandom/worktrees/<folder>-<hash>/`, never inside the folder itself, and Update
from base, Create pull request and Finish work as in a workspace. A folder with a `.workspace.json`
opens as that workspace, and a worktree folder of a known workspace opens that worktree. Opened folders
stay listed until you close them from the rail (right-click the badge > Close); closing one leaves
its worktrees on disk.

## Keyboard shortcuts

| Key | Action |
|---|---|
| Double `Shift`, `Cmd/Ctrl+Shift+O` | Search files and text |
| `Cmd/Ctrl+N` | New file (in the folder of the open file) |
| `Cmd+Shift+B` | New browser tab (macOS) |
| `Cmd/Ctrl+S` | Save |
| `Cmd/Ctrl+W` | Close editor tab |
| `Ctrl+Tab` | Next editor tab |
| `Alt+F12` or `` Ctrl+` `` | Open, focus or hide the terminal |
| `Cmd+C` / `Cmd+V` in the terminal | Copy the selection / paste (`Ctrl+Shift+C` / `Ctrl+Shift+V` on Linux) |
| `Cmd+T` / `Cmd+W` in the terminal | New / close terminal tab (`Ctrl+Shift+T` / `Ctrl+Shift+W` on Linux) |
| `Enter` / `Shift+Enter` | Send to Claude / new line |
| `@` / `/` in the Claude input | Pick a file / a skill or command |
| `Cmd/Ctrl+K` | Commit view (changed files, message) |
| `Cmd/Ctrl+Shift+K` | Push… (what goes where, per repo) |
| `Cmd/Ctrl+T` | Update Project… (fetch, then merge or rebase) |
| `Cmd/Ctrl+Enter` in a pull request | Send the comment |
| `F7` / `Shift+F7` | Next / previous change in a diff |

## Good to know

- **Claude edits files without asking by default.** The permission setting starts on "Accept
  edits", and an empty session says so. Change the default in Settings (the gear at the bottom
  left), or per session with the shield button under the input. "Full access" runs every tool without asking, shell commands
  included; the button turns red while a session uses it. In a `main` tab Claude works in your
  real clones.
- **Finish removes the worktree folder.** Uncommitted and untracked files block it, and
  commits stay on the branch in `main/`. Files that git ignores (a locally edited `.env`, a sqlite
  file) are removed with the folder; the Finish dialog lists the ones that differ from `main/`
  first.
- **The app is unsigned.** A build you make yourself opens normally. A downloaded build is stopped
  by Gatekeeper until signing is set up (see [Download](#download)).

## Development

```bash
cargo test -p tandom_core                                  # logic, no GUI
cargo clippy --workspace --all-targets -- -D warnings
scripts/verify-ui.sh                                   # Linux: drives the real UI on a virtual display
scripts/pulls-demo.sh                                  # demo projects with pull requests on a pretend GitHub
```

- `crates/core` holds all logic (git, worktrees, Claude and Codex CLIs, search) and has no GUI code.
- `crates/app` is the interface, built on [gpui-kit](https://github.com/longbridge/gpui-kit).
- `docs/GPUI_NOTES.md` collects the GPUI patterns and pitfalls the app relies on.

### Releasing

```bash
scripts/release.sh 1.0.0    # sets the version, commits, tags v1.0.0 and offers to push
```

It runs clippy and all tests first, and stops when one fails.

Pushing the tag makes CI (`.github/workflows/build.yml`) build the macOS disk image and
publish it as a GitHub release, where the in-app updater finds it. When CI can not run, build
the macOS disk image from the tag yourself and publish it by hand; the updater looks for an asset
named exactly `Tandom-macos-arm64.dmg`:

```bash
git archive v1.0.0 | tar -x -C /tmp/rel && cd /tmp/rel
scripts/build-dmg.sh       # builds dist/Tandom-macos-arm64.dmg, without your home folder in the app
gh release create v1.0.0 dist/Tandom-macos-arm64.dmg --title "Tandom 1.0.0" --generate-notes
```

## Contributing

Bug reports and pull requests are welcome. For anything bigger than a small fix, please open an
issue first to talk about the approach. Before sending a pull request, make sure `cargo test -p
tandom_core` and `cargo clippy --workspace --all-targets -- -D warnings` pass.

## Credits and license

File icons from [Symbols](https://github.com/miguelsolorio/vscode-symbols) by Miguel Solorio (MIT).
Folder and interface icons from [Lucide](https://lucide.dev) (ISC, bundled with gpui-kit). Fonts:
[Inter](https://rsms.me/inter/) and [JetBrains Mono](https://www.jetbrains.com/lp/mono/) (OFL).
Their licences are next to the files in `crates/app/assets/`.

Tandom is released under the [MIT license](LICENSE).
