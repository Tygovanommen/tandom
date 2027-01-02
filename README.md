<p align="center">
  <img src="docs/logo/icon.svg" width="96" alt="Tandom icon">
</p>

<h1 align="center">Tandom</h1>

<p align="center">
  <b>Work on several tickets at once, across backend and frontend, with Claude next to your code.</b>
</p>

<p align="center">
  <a href="https://github.com/Tygovanommen/tandom/releases/latest">Download for macOS</a> ·
  <a href="#getting-started">Getting started</a> ·
  <a href="#build-from-source">Build from source</a>
</p>

![One prompt to Claude changes backend and frontend while a second ticket keeps running; then the diff and the pull request](docs/demo.gif)

One ticket often touches two repos. Working on three tickets then means stashing, switching
branches and juggling a pile of editor windows.

In Tandom a project is a **workspace** that holds all its repos, and a ticket is a **worktree**: its
own checkout of each repo, on its own branch. You switch between them in one window, and your files,
terminals and Claude sessions stay as you left them.

Tandom is a small native app, written in Rust with [GPUI](https://gpui.rs). It has an editor for
quick changes, but it is not a full IDE; heavy work stays in the one you have.

## From ticket to merge

**Start.** Create a worktree named `LOGIN-42` and Tandom checks out `feature/LOGIN-42` in every repo
you pick. It copies your `.env`, `vendor/` and `node_modules/`, and can run a setup command per repo,
so the project is ready to run. Type any name, or pick one of your open Jira issues. Give worktrees their own ports and database, and you can run several
of them at the same time.

**Build.** Ask Claude for a change and it works in backend and frontend in the same conversation. It
runs the agent CLI you already have, with your own login: [Claude Code](https://code.claude.com),
[Codex](https://github.com/openai/codex), [GitHub Copilot](https://github.com/features/copilot/cli/),
[Kimi Code](https://github.com/MoonshotAI/kimi-code), [Antigravity](https://antigravity.google/docs/cli), or
DeepSeek in Claude Code with an API key. The terminal opens a tab in each repo, and a browser tab lets you,
and Claude, see the result. Point at an element on the page to ask about exactly that. ⇧⌘L fills in the form on the page with test data that fits each field, always of John or Jane Doe so nobody takes it for a real customer (the password is always `Tandom-Test-123!`), without AI; press it again for other data. Claude can do the same when it tries out a form. Claude records a short video of a change you can see, and your pull request on GitHub or GitLab gets it (a setting turns that off). A new
browser tab lists the pages you opened in the project before, so its site and CMS are one click away. *Undo* on a turn puts its files back, in every repo at once.

**Ask.** For questions that are not about a project, press ⇧⌘N or click the chat box with the question mark in the title bar. The chat
opens over your work, and goes on when you close it. It knows what you have open in Tandom and can open or
make workspaces and worktrees for you, but it only looks in a project when you mention one.

**Talk.** On a Mac you can dictate a prompt: click the microphone next to Send, or press ⇧⌘D. The text appears while you talk, also
when you mix languages. Your voice is turned into text on your own Mac. When you stop, Claude takes out the "uh"s and fixes misheard words;
one click shows what you really said, and nothing is sent until you send it.

**Review.** Go through the changes side by side, leave out what does not belong, and commit. A
branches popup, a log and a three-way merge are built in. *Checks* runs the tests of each repo, looks at
the page in the browser tab, and can add the results to your pull requests. Cmd+click a name to go to its
definition, or press ⌥F7 for its usages. ⌘E lists the files you had open last, in all repos. *Show Git Blame* in
the editor's right-click menu tells who changed each line; click one to see its commit in the log. Drag files onto a folder in the file tree to move them, or drag them in
from Finder to copy them. Pictures, PDFs and videos (mp4, m4v, mov, webm) open in a tab.
A changed picture shows its old and new version next to each other.
Mermaid diagrams are drawn in answers, Markdown previews and pull requests; click one to see it large.

**Ship.** Open the pull requests for all repos in one go, on GitHub, GitLab or Bitbucket. Follow
checks, answer comments and merge without leaving the window. *Finish* then removes the worktree.

![A pull request in Tandom with a failing check, a review comment and the Claude conversation](docs/screenshot.png)

## Getting started

### 1. Install

You need a Mac with Apple silicon, git, and
at least one of the agents above for the Claude panel (`DEEPSEEK_API_KEY` in your shell profile for DeepSeek). Pull requests on GitHub and GitLab also need the [`gh`](https://cli.github.com) or
[`glab`](https://gitlab.com/gitlab-org/cli) CLI; Tandom signs in to them for you.

Download `Tandom-macos-arm64.dmg` from the
[latest release](https://github.com/Tygovanommen/tandom/releases/latest) and drag Tandom to
Applications. The app is not notarized by Apple, so macOS blocks the first start. Allow it once with:

```bash
xattr -dr com.apple.quarantine /Applications/Tandom.app
```

After that Tandom tells you when there is an update. *Update* downloads it, installs it and restarts
Tandom; it asks first while an agent or a command still runs. Every update is
checked against the signing key built into the app.

### 2. Add a workspace

Click **+** at the bottom of the left rail, give the workspace a name, and paste a git URL for each
repo or pick a clone you already have.

> [!IMPORTANT]
> A clone you pick is **moved** into the workspace folder, not copied. To leave a folder where it is,
> use *Open folder…* instead.

Settings shows the folder your workspaces live in, usually `~/Projects`, and lets you change it. On
disk a workspace is made of plain folders:

```
~/Projects/acme/
  .workspace.json              repos, base branches, branch pattern
  main/backend  main/frontend  your clones
  LOGIN-42/backend  frontend   a worktree, on feature/LOGIN-42
```

### 3. Create a worktree

Choose *New worktree*, name it after your ticket, and start working.

A worktree starts with the ports and the database of `main`. To run worktrees next to each other,
click *Run worktrees side by side…* in that dialog, or *Change…* under *Worktree settings* in *Edit workspace*. Tandom reads
your repos and proposes which settings in `.env` to change. Nothing changes until you save, and
`main` itself is never changed. Per repo you choose the database: share the one of `main`, a new
empty one, or a copy. This works with MySQL, MariaDB, PostgreSQL and SQLite on your own computer,
also when they run in Docker.

## Good to know

- **Pick a theme.** *Settings → Appearance* has six dark themes and three light ones. *System* follows your
  computer, with the dark and the light one you picked last.
- **Claude edits files without asking by default.** Change that in Settings, or per session with the
  shield button under the input. *Full access* also runs every command without asking. In the `main`
  tab, Claude works in your real clones.
- **Give Claude helpers.** *Settings → AI agents → Helpers* makes agents with one job, such as a tester or a
  reviewer: write one yourself, let Claude write it, or start with an example. Choose per helper when it is asked: only when you
  call it with `@`, when it helps, or after every code change, and turn it on or off per workspace. They are ordinary Claude Code
  subagents in `~/.claude/agents`. Claude is told to ask them, which is not a guarantee, and each one uses some of your limit.
- **Write down how you work.** *Settings → AI agents → Skills* makes Claude Code skills the same way: fixed ways of working that Claude
  follows when they fit, or that you call with `/`. They live in `~/.claude/skills`. One that is off in a workspace is not used there by Claude.
- **Allow something once and for all.** *Always allow* on a question from Claude keeps the rule Claude Code itself suggests, such as
  `Bash(php artisan test:*)`, for that workspace only. *Settings → AI agents → Permissions* lists them, to remove or add one. A rule that
  allows every command is refused: that is *Full access*.
- **The permission mode also counts for Tandom's own tools.** A session that only plans can look at your
  browser tabs, terminals and file tree, but can not click, type, open files or run anything there.
- **Undo covers files, not everything.** Commits, a database and files that git ignores stay as they
  are. A turn can be undone for a week, also after a restart of Tandom, and also when quitting or
  closing the session cut it off. Files that changed after that are left out. Files you edited in Tandom
  yourself while the agent worked are left out, unless the agent changed them too.
- **Agents keep working when you lock your Mac.** It stays awake while one works, and goes to sleep as
  usual once it is done or needs you. Closing the lid still puts it to sleep. Turn this off in
  *Settings → AI agents*.
- **Jira is optional.** Install it in *Settings → Extensions*. It then has its own page there, where
  you sign in to Jira Cloud with your email address and an API token; *New worktree* then has *Pick
  from Jira…*. That list starts with your open issues. Filter it by person, project, sprint or your
  own JQL, or type to search all of Jira. The issue's description and acceptance criteria are then ready
  in Claude's input, for you to edit and send. The Jira page can turn that off, and sets how the worktree
  is named, whether the issue moves to in progress, and whether it moves to in review when you open the
  pull requests. Git's credential helper keeps the token (the
  Keychain on a Mac).
- **Dictation needs one download** of 574 MB, which Tandom offers the first time. *Settings → Dictation* removes it again, and has the
  microphone with a test, your languages, and names it should know. Cleaning up sends the text, never the sound, to Claude; a switch
  there turns that off.
- **Checks never start by themselves**, because a test suite can empty a database. The command is
  guessed; change it in the Checks tab, or as `check` per repo in `.workspace.json`.
- **Finish deletes the worktree's folder.** It refuses while there is uncommitted work, and your
  commits stay on the branch. Files that git ignores, such as a changed `.env`, go with the folder;
  the dialog lists the ones that differ from `main/` first. It also deletes the database Tandom made
  for the worktree, unless you untick that. It never touches a database Tandom did not make.
- **An agent can manage worktrees for you.** Ask it to open or close a workspace, or to create, show or
  finish a worktree. It never force-finishes: work that is not committed stays, and it can not close
  anything where an agent or command still runs. Unless the session has *Full access*, it asks you
  before all of these except showing one. A Codex session in a sandbox can only list and show them.
- **Something wrong?** *Settings → About → Copy diagnostics* copies your version, system and the end
  of the log. Paste it into an [issue](https://github.com/Tygovanommen/tandom/issues).

## Build from source

You need a current stable Rust ([rustup.rs](https://rustup.rs)).

### macOS

Also needs the Xcode command line tools (`xcode-select --install`) and CMake (`brew install cmake`).

```bash
git clone https://github.com/Tygovanommen/tandom.git
cd tandom
cargo build --release -p tandom --bin tandom             # first build takes a few minutes
scripts/bundle-macos.sh target/release/tandom dist
cp -R dist/Tandom.app /Applications/
open /Applications/Tandom.app
```

To update later: `git pull`, then the last four commands again. To try it without installing:
`cargo run --release -p tandom --bin tandom`. Dictation needs a real app: `scripts/dev-macos.sh`.

### Linux

Builds and runs, but there is no packaged release. The system packages are listed in
[docs/GPUI_NOTES.md](docs/GPUI_NOTES.md#linux-system-packages).

## Contributing

Bug reports and pull requests are welcome. For anything bigger than a small fix, please open an
issue first to talk about the approach.

`crates/core` holds all logic (git, worktrees, the CLIs, search) and has no GUI code; `crates/whisper` turns speech
into text for dictation (macOS only); `crates/app` is
the interface, built on [gpui-kit](https://github.com/longbridge/gpui-kit). Read
[docs/GPUI_NOTES.md](docs/GPUI_NOTES.md) before changing the interface. These must pass:

```bash
cargo test -p tandom_core
cargo clippy --workspace --all-targets -- -D warnings
```

`scripts/verify-ui.sh` drives the real interface on a virtual display (Linux), and
`scripts/pulls-demo.sh` sets up demo projects with pull requests on a pretend GitHub. Making a release
is described in [docs/RELEASING.md](docs/RELEASING.md).

## Credits and license

File icons from [Symbols](https://github.com/miguelsolorio/vscode-symbols) by Miguel Solorio (MIT).
Folder and interface icons from [Lucide](https://lucide.dev) (ISC, bundled with gpui-kit). Fonts:
[Inter](https://rsms.me/inter/) and [JetBrains Mono](https://www.jetbrains.com/lp/mono/) (OFL).
Icons of the coding agents from [Lobe Icons](https://github.com/lobehub/lobe-icons) (MIT). Jira's logo from
[Atlaskit](https://www.npmjs.com/package/@atlaskit/logo) (Apache 2.0). Dictation uses
[whisper.cpp](https://github.com/ggml-org/whisper.cpp), and downloads OpenAI's [Whisper](https://github.com/openai/whisper) and
[Silero VAD](https://github.com/snakers4/silero-vad) (all MIT). Their
licences are next to the files in `crates/app/assets/`. The packaged app holds these and the licences of
all libraries: *Settings → About → Third-party licences*.

Tandom is an independent project. It is not affiliated with, endorsed by or sponsored by Anthropic,
OpenAI, DeepSeek, Moonshot AI, Google, JetBrains, GitHub, GitLab, Atlassian, Bitwarden, 1Password or Proton. Their names and logos are
trademarks of their owners, and only show which product is meant.

Tandom is released under the [MIT license](LICENSE).
