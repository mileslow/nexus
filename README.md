<p align="center"><img src="assets/icon.png" width="128" height="128" alt="Nexus icon"></p>

# Nexus

A fast agent multiplexer / IDE for macOS and Windows, built with Rust and [GPUI](https://gpui.rs).

Run Claude Code, Codex and plain shells side by side in tiled panes, browse the
project's files next to them, and jump back into any past chat from a
searchable list.

## Features

- **Tiled terminals.** Split right or down, drag dividers to resize, and keep
  several tabs per pane. `⌃1`–`⌃9` select a tab from the left in the focused
  pane. A pane's `+` drops down a choice of what the new
  tab runs: a chat page or a plain terminal; `⇧`-click it for a terminal
  straight away. Drag a tab's right edge to
  make it wider or narrower; a double-click there lets it fit its title
  again. `⌘=` and `⌘-` make everything in every window bigger or smaller,
  text and spacing alike, and `⌘0` puts it back; the size is remembered.
  `⌥⌘=` and `⌥⌘-` zoom just one terminal's or file's text, and `⌥⌘0` puts
  it back; a zoomed tab shows how much, and clicking that resets it. Widths
  and zooms are kept with the layout. Every terminal is listed in the sidebar with a dot
  showing whether it is working, finished while you were elsewhere, or rang
  the bell. `⌘1`–`⌘9` jump straight to one. (Shortcuts are written here as
  on a Mac; [Keys](#keys) lists the Windows ones.)
- **Chats as pages.** A chat opens as a page rather than a terminal, run by
  Claude Code or Codex as its model calls for. The real CLI still runs underneath (`claude -p` with stream-json,
  `codex app-server`), but its work is drawn the way Cursor shows it: messages
  as text, thinking folded into a "Thought for 12s" line, each edit as a card
  with its `+N −M` count and the changed lines in green and red, each command
  folded to a line that opens to what was run and what it printed, to-do
  lists, and permission questions you answer with a click.
  The files changed so far sit above the box you type in. Pages take their
  colors from the theme, on flat brushed-metal plates. `Return` sends and
  `⇧Return` starts a new line. Drop files or pictures on the page, from
  Finder or the file explorer, and each goes into the box as its `@`
  mention, in line with your words where the cursor is, just as the agent
  is sent it; the message shows it the same way once sent.
  Typing `@` in the box lists the chat folder's files, narrowed as you
  type, as in Cursor: `↑`/`↓` move through them, `Return` or `Tab` puts the
  one chosen in the message as its `@` mention, and `Esc` closes the list.
  Typing `/` at the start of the box lists the agent's commands, as its own
  `/` does: every command Claude Code says it has (its built-in ones,
  skills, plugins' and your own), each with what it does, narrowed as you
  type by name or by another of its names (`/cost` finds `/usage`). `↑`/`↓`
  move through them, `Return` runs the one chosen (or, for one that needs
  more, such as `/batch <instruction>`, puts it in the box to finish),
  `Tab` puts it in the box to type more after, and `Esc` closes the list.
  Claude Code runs its commands itself and its answer shows as a reply
  (`/context`, `/usage`); `/clear` starts over as `/new` does. Codex tells
  other programs nothing of its commands and runs none typed in a message,
  so its list holds the ones Nexus can ask it for: `/review` (of the
  changes not yet committed, or of what you type after it) and
  `/compact`. Nexus's own `/model`, `/new` and `/login` (and `/cd` in a
  window on another machine) are in both lists.
  Claude can work your own Chrome, signed in as you are, through the Claude
  in Chrome extension: ask for it in the message ("open it in Chrome").
  Nexus starts Claude Code with `--chrome`, since a chat run without its
  terminal has no Chrome tools otherwise. Not in a window on another
  machine, where your Chrome is out of reach.
  `⌘L` in a file or a terminal puts what is selected there in the box of
  the chat showing (or a new one), as code under the file and lines it came
  from; with nothing selected in a file, it puts in the file's mention.
  Paths and web addresses in a finished reply, plain or as code, are links:
  a click opens the file in the viewer, at its line when one is given
  (`src/main.rs:42`). Control-click on a Mac or right-click a local file
  or web link and choose **Open in Chrome** to view the destination in
  Google Chrome. The same menu works in rendered Markdown and terminal
  output. Ask the agent to open a file ("open the config at
  the retry loop") and it opens it there itself, at the line it picks,
  leaving the keyboard in the message box; a file the chat changed opens
  with its changes marked. Nexus gives Claude Code and Codex a tool for it
  (`open_file`) in chats on this machine; a Codex chat started before this
  version does not have it.
  While the agent works, a stop button sits in
  the box's corner; it, `Esc` and `⌃C` stop the agent. Click one of your
  earlier messages to change it, as in Cursor: `Return` sends the new text in
  its place, and the agent goes back to before the original, forgetting it and
  everything after. If Claude Code changed files since, it asks first whether
  to put them back as they were; Codex keeps the files as they are. A scroll
  bar down the page's right edge shows where you are in the whole chat; drag
  it, or press beside it to jump there. Clicking anywhere in the page, or
  coming back to its window, puts the cursor in the box. A ring in the box's
  corner fills as the chat's context is used up, turning yellow at three
  quarters and red at nine tenths; pointing at it gives the exact tokens used
  and left. Claude Code is asked how full the context is when the chat starts
  and after each turn, so a resumed chat shows it at once. Right-clicking
  the tab swaps the page for the CLI in a terminal on the same chat, and
  **Open as Chat** swaps back.
- **One list of models.** There is no Claude chat or Codex chat to choose
  up front: the model a chat is on decides which agent runs it. Beside the
  ring, the name of that model opens a list of every model, Claude Code's
  and then Codex's, each as its own `/model` lists them (Claude Code keeps
  its older ones under **Older models**). Typing `/model` in the box opens
  the same list, to go through with `↑`/`↓` and pick from with `Return`;
  `/model sonnet` or `/model astra` switches straight to the model the name
  fits best. Another of the same agent's models carries the conversation
  on with it. One of the other agent's, picked before anything is said,
  starts that agent in the chat's place; once the chat has begun, it opens
  a new chat on that model beside it instead, as a conversation cannot
  move between the two. A chat comes back on its model when Nexus starts
  again, and new chats start on the model picked last (Claude Code's own
  default the first time). The other agent's models are asked for in the
  background, without opening a chat or using a model.
- **How hard it thinks.** The foot of the same list sets the chat's level
  of thinking, from the levels the model on it offers (Claude Code's Low to
  Max, Codex's own), and the button shows it after the model's name.
  Claude Code takes a new level from its next reply, Codex from its next
  turn, and the list stays open. The level stays with the chat, goes with
  it to another model that has it (one that doesn't goes back to its own
  default), and new chats on the model it was picked for start with it.
- **Look over a chat's changes.** Click a file the chat changed, or
  **Review** beside the changed files, and it opens in the file viewer with
  the chat's work marked in it, as Cursor shows an agent's: compared with
  the file as it was before the chat, a stripe beside each changed line,
  and the words that changed within a line picked out. Claude Code says
  what each file held before it changed it; Codex's changes are taken back
  out of the file to work that out, and when they cannot be the file is
  compared as usual. A bar at the foot steps through the changes and, past
  the last one, on to the chat's next file in the same tab; its arrows
  also go straight to the file before or after. It keeps up as the agent
  goes on editing.
- **File explorer.** A lazily loaded tree of the open folder. Click a file to
  view it with syntax highlighting in the file viewer; the view reloads when
  the file changes on disk, so you can watch an agent edit it.
- **Agent diffs.** The file view shows what changed since the last commit
  inline: added lines in green, removed lines in red, with a `+N −M` count and
  arrows to step between changes. It updates as the agent keeps editing and
  clears when the work is committed. The `Diff` button hides the removed lines
  and leaves a bar beside the added ones. Files outside a git repository are
  compared with how they looked when you opened them.
- **Git.** The sidebar's Git section, between Files and Chats, is the
  folder's repository as VS Code's Source Control shows it: the branch and
  how many files changed in its header, a box for the commit message, and
  the changed files under Merge Changes, Staged Changes and Changes. Click a
  file to see what changed in it since the last commit. Point at a file for
  buttons to stage it, unstage it, discard its changes or mark its conflicts
  resolved, and at a heading to stage, unstage or discard them all.
  Discarding asks first; a new file is deleted only when it is discarded on
  its own. `⌘Enter` in the message box commits what is staged, or, with
  nothing staged, offers to stage everything and commit that; `Return`
  starts a new line. Once everything is committed the button syncs: it
  pulls, only ever as a fast-forward, then pushes. A branch with no
  upstream yet is published to the repository's remote instead. Commits
  and pushes run with a terminal's environment, so hooks find their tools.
  While the window is in front the section reads the repository every few
  seconds, keeping up with what the agents change and commit. `⌃⇧G` opens
  it with the keyboard in the message box.
- **⌘-click paths.** Hold `⌘` over a path an agent printed (`src/main.rs:42`,
  `Update(app/page.tsx)`, `b/src/lib.rs`, quoted paths with spaces, URLs) and
  click to open it at that line. Paths are resolved against the terminal's
  current directory and only light up if they exist.
- **Chats.** Claude Code and Codex sessions found on this machine, newest
  first, searchable by title or folder. Clicking one resumes it as a page in
  the active pane, or focuses it if it is already open.
- **Pins and bookmarks.** Point at a chat to pin it to the top of the list or
  bookmark it; the bookmark button beside the filters narrows the list to
  bookmarked chats. Right-click an agent's tab to do the same for the chat it
  is running, or to bookmark it and close the tab in one step. A pinned
  chat's tab moves to the far left of its pane, after any pinned before it,
  and carries a pin; tabs stay on their own side of the pinned ones when
  dragged or opened. Marks are remembered and shared by every window.
- **Ask for a chat.** Turn on **Ask** in the chat search box, describe what
  the chat was about ("we discussed drawing the cursor in the browser
  frontend") and press Return. GPT-6-Luna weighs the description against
  a short summary of each chat listed, the 400 most recent, and lists the
  ones that match, best first, each with the reason it was picked; it
  matches on meaning, so the words needn't be the chat's own, and answers
  in seconds. Luna writes those summaries in the background, once a chat
  has been left alone for ten minutes, and again only after it changes; a
  chat without one yet is judged by what was first and last asked in it.
  Chats run by Codex automations are left out. If what you want isn't
  there, **Search deeper** has a Codex agent (medium effort) search the
  chats' full text instead, for details a summary leaves out; that takes
  minutes. Both need the Codex CLI installed and signed in, send the chats'
  text to Codex, and run read-only without leaving a chat of their own
  behind. **This folder** limits a search to this folder's chats; `Esc`
  stops a search.
  Each search is noted in `search-log.jsonl` beside Nexus's saved state
  (`~/Library/Application Support/Nexus` on a Mac): what was asked, what
  was found and why, how long it took, and which chat was opened from the
  list afterwards, to learn from when improving the search.
  The search box wraps a long description onto further rows and grows with
  it, up to six rows, then scrolls. `⇧Return` starts a new line at the same
  indentation, `Tab` indents, and pasted text keeps its line breaks and
  indentation; `↑`/`↓` move through the rows before they move through the
  list.
- **What each tab is about.** `⌘I` covers every pane with a card saying
  what the tab it shows is about: for a chat, a few words on its topic,
  what has been done, and where it was left: still working, waiting on
  you, or finished. A Codex agent (GPT-6-Luna, low effort) writes them from
  the start and the most recent part of each chat, several at a time,
  read-only and without leaving a chat of its own behind. Each takes about
  five seconds, so they are made ahead of time: a chat open in a tab is
  summarized again whenever it settles after moving on (its turn over and
  its log still for ten seconds, at most once a minute), and `⌘I` finds the
  summary ready. Until `⌘I` is first opened, only chats it has summarized
  before are kept up to date. A summary is kept until its chat moves on, so
  a tab left alone is summarized once; a chat still at work shows its last
  summary, marked as updating, until the new one is ready. Plain terminals are not sent
  anywhere: they show their folder and what they run. A pane's other tabs
  can be flipped through in place with `[`/`]` (or the card's arrows), and
  are summarized ahead of time. The arrow keys or `Tab` pick a pane and
  `Return` goes to it, as do `1`–`9` or a click on the pane; `Esc` or `⌘I`
  puts the panes back.
- **Go to a file.** `⌘P` drops a box down over the top of the window, as in
  VS Code: type a few letters of a file's path, in order, and it lists the
  folder's files they fit, best first, with the letters marked. Letters
  that start a word in the name (`fv` for `file_view.rs`) count most, a
  name beats a folder, and a file opened lately rises; a `/` matches across
  folders, and words separated by spaces each have to fit. With nothing
  typed it lists the files opened lately, with the one opened before the
  file showing picked, so `⌘P` `Return` goes back to it. `name:42` opens
  the file at line 42, and `:42` goes to that line of the file showing.
  Ignored files stay out of it inside a git repository, unless they were
  opened lately. Chat search, which `⌘P` used to open, is now `⌘⇧P`.
- **Search the folder.** The box above the file tree (`⌘⇧F`) finds files by
  name as you type, and under them the lines in any file that contain the
  text, as in VS Code: every match marked, a count beside each file and the
  total above them all. A file's lines fold away under its name, and
  **Collapse All** folds them all. `↑`/`↓` and `Enter` open a file, at the
  line when a line was picked. `⌘⇧F` in a file with text selected on one
  line searches for that text. Beside the box, **Aa** matches
  case, **ab** whole words only and **.\*** a regular expression (`⌥⌘C`,
  `⌥⌘W`, `⌥⌘R`); without **Aa**, lowercase searches ignore case. **…** shows
  the files to include and to exclude, as globs separated by commas
  (`src/**`, `*.test.ts`, or just a folder's name). The arrow at the left
  opens a Replace box: the check beside a line or a file replaces there, and
  **Replace All** (`⌥⌘Enter`) replaces everywhere once you say yes; with a
  regular expression, `$1` puts back what a group matched. A file that
  changed since the search is left alone, and the note says so. Ignored
  files stay out of it inside a git repository.
- **Markdown, formatted.** A `.md` file opens as a readable page: headings,
  lists and task boxes, tables, quotes, highlighted code blocks, pictures
  kept beside the file, and links that open in the browser or as a tab. The
  **Preview** button beside the path switches to the source, with its diff;
  `⌘F` and jumping to a line do the same.
- **Diagrams in Markdown and chats.** A ` ```mermaid ` or ` ```dot `
  (Graphviz) block, in a `.md` file or in an agent's reply, is drawn as its
  diagram in the theme's colors once the block is closed. Until then, and
  when it cannot be drawn, it shows as code; a broken one says why under
  it. Selecting and copying it gives its source. Mac only for now.
- **Files shown as they look.** On a Mac, a web page (`.html`), an SVG
  picture, a PDF, a Mermaid (`.mmd`) or Graphviz (`.dot`, `.gv`) diagram, a
  table (`.csv`, `.tsv`) or a Jupyter notebook (`.ipynb`) opens drawn rather
  than as text, and **Preview** switches to the source and back. A web page
  loads its stylesheets, scripts and pictures as it would from a local web
  server started in the workspace folder (or in its own folder, for a page
  outside the workspace): relative addresses and ones from the top
  (`/css/site.css`) alike, but nothing outside that folder and no hidden
  file (`.env`, `.git`). A link to another file opens it as a tab, and one
  to the web in the browser. The page is drawn again when the file, or one
  it uses, changes. Diagrams, tables and notebooks take the theme's colors.
- **Files you can edit.** Clicking in a file's text puts a cursor there,
  and what you type is saved to the file as you go: any text file up to a
  megabyte and 20,000 lines that you may write to. **Edit** beside the path
  shows a `.md` file's source at the part you were reading, and **Preview**
  shows the page again at the same place. `⌘Z` takes a change back. If an
  agent rewrites the file while you type, both sets of changes are kept,
  unless they are to the same words: then the file's stand, and a note says
  your last edit was dropped. In Markdown, Return carries on a list. In
  code it goes as in VS Code: Return keeps the line's indentation and steps
  in after an opening bracket; brackets and quotes close themselves, wrap
  what is selected, and are stepped over when typed again; Tab and `⇧Tab`
  move lines in and out by the file's own step (a tab, or as many spaces as
  it uses); `⌥↑`/`⌥↓` move lines, `⇧⌥↑`/`⇧⌥↓` copy them, `⌘⇧K` deletes
  them, `⌘Enter`/`⌘⇧Enter` start a line below or above, `⌘/` comments lines
  out and back in the language's own way, and `⌘X` with nothing selected
  cuts the line.
- **Go to definition.** Hold `⌘` over a name, a path or an import in a file
  and it is underlined; click to go to it (`F12` does the same at the
  cursor). A path (`src/util.rs:2`, a URL) opens at its line; an import
  (`'./lib'`, `"@/components/button"`, `mod util;`) opens the file it
  brings in; a name goes to where it is defined (a function, type, class,
  constant or variable), first in the same file, nearest above, then in the
  folder's other files of the same language, nearest first. It reads the
  code's shape rather than asking a language server, so where a name is
  defined twice it may pick the wrong one; when it finds nothing, a note
  beside the path says so. Selecting a word marks everywhere else it
  appears in the file, and `⌃G` goes to a line.
- **Text you can copy.** Drag over the text of a file, in the formatted page
  or in the source, to select it. A double-click takes a word, a triple-click
  a line, and dragging on from one goes a word or a line at a time, as in a
  chat's page and its message box; `⇧`-click carries the selection to the
  pointer, and dragging past the top or bottom scrolls. `⌘C` copies it, lists and tables included, and
  `⌘A` selects everything.
- **A file viewer of its own.** Every file opens as a tab in the file
  viewer, between the sidebar and the terminals at full height and a third
  of the width beside the sidebar, never among the terminals: one picked in
  the sidebar or found by search, a path `⌘`-clicked in a terminal or a
  chat, or a file a chat changed. A file already open there comes forward
  instead. Drag the viewer's right edge to make it wider or narrower, and
  double-click the edge to give it a third again; it hides when its last
  file closes. New terminals, chats and splits go among the terminals even
  while a file has the focus, and `⌘]` / `⌘[` step into and out of the
  viewer. A file Nexus cannot show (an archive, a spreadsheet, or a PDF on
  Windows) opens in the program your computer uses for it instead; a compiled program is
  shown in the file manager rather than run. Long lines wrap at the
  viewer's width, as with soft wrap in VS Code: Markdown and text files
  open wrapped and code doesn't, and **Wrap** above the file (or `⌥Z`)
  turns it on or off. Only the view wraps; the file keeps its long lines.
- **Workspaces that remember.** Each folder you open is a workspace with its
  own window. Nexus saves its panes, splits, tabs, open files, sidebar and the
  chats running in its terminals and pages, and rebuilds them when you come
  back: terminals reopen in their old folders and chats are resumed, each as
  a page or in a terminal as you left it. Quit with
  windows open and the next launch reopens them.
- **Home view.** `⌘⇧N` opens a window listing your workspaces, newest first
  and searchable; pick one to enter it, or open a new folder.
- **Other machines over SSH.** Under the workspaces, the home view lists
  the hosts named in `~/.ssh/config` (and the files it includes), each with
  the address it leads to; the ones you have connected to come first,
  newest first. The search box narrows them along with the workspaces, and
  takes a machine that is not listed: type `user@host`, or a whole command
  such as `ssh -i ~/.ssh/dev.pem -p 2222 ubuntu@10.0.0.5`, and press
  `Return`. A name on its own is offered once nothing else matches it.
  Picking a machine opens a window on it: every terminal there, from `⌘T`,
  a pane's `+` or a split, is a connection to that machine, and the sidebar
  lists just those. Logging out closes the tab rather than leaving a shell
  on your own machine behind it. If the connection fails or is lost, what
  `ssh` said stays on screen and `Return` tries again. The window's splits
  and tabs are remembered like a workspace's, and it reconnects when it is
  reopened. The file tree and `⌘`-click on paths stay with your own machine.
- **Chats on the other machine.** In a window on another machine a chat
  runs there: Claude Code or Codex as installed and signed in on that
  machine, started over `ssh` with the PATH its terminals have and drawn as
  the same page. The list of models is that machine's own. A chat starts in
  the home folder there; before its first message, `/cd ~/code/app` moves
  it to another folder, and a new chat starts where the chat beside it is.
  If the machine cannot be reached, or the agent is not installed there,
  the page says which. If the connection is lost the page says so, and
  the next message, or **Restart**, connects again and carries on with the
  same chat. An agent whose connection has gone is stopped there, with
  whatever it was running, rather than left working unseen. Chats are
  remembered with the window and come back with their history, read from
  the other machine. A chat's connection forwards no ports, display or
  keys, whatever the configuration says, unless `-A` is typed with the
  machine. It cannot be asked for a password:
  the machine has to take a key on its own, so connect in a terminal first
  if `ssh` has questions. Files cannot be attached to these chats, the
  files they change cannot be opened here, pictures they name are not
  shown, their links open web pages only, and the list of chats shows
  only this machine's.
- **Signing an agent in.** When an agent says it is not signed in, the
  page offers **Sign in**, and `/login` in the message box does the same at
  any time. The agent's own sign-in (`claude auth login`, `codex login`)
  runs in a terminal beside the chat, on the machine the chat is on; the
  tab closes once it has signed in, and the chat picks the sign-in up.
- **Drag tabs.** Drag a tab along its strip to reorder it, onto another pane
  to move it there, or onto the edge of any pane to split a new pane off that
  side. The terminal keeps running as it moves. Files stay in the file
  viewer, and terminals and chats out of it.
- **Drag files into a chat.** Drag a file or folder from the sidebar onto a
  terminal to type its path there. An agent gets an `@` mention relative to
  its folder, which attaches the file to the chat; a shell gets the quoted
  path. Files dragged in from Finder work too.
- **Find.** `⌘F` searches the current chat, terminal scrollback or open file
  and highlights and counts matches. In a chat, Find covers your messages,
  replies, code blocks, plans and notices. In chats and terminals, `Enter`
  steps from the newest match toward older ones. `⇧Enter` goes the other way
  and `Esc` closes the bar. Lowercase searches ignore case. A capital letter
  makes the search exact.
  **Aa**, **ab** and **.\*** in the bar match case, whole words only or a
  regular expression (`⌥⌘C`, `⌥⌘W`, `⌥⌘R`). In a chat or file, text selected
  on one line is what `⌘F` looks for. In a file you can edit, the arrow at the
  bar's left (or `⌥⌘F`) opens a Replace box: `Enter` there replaces the
  match picked and moves on to the next, and **All** (`⌥⌘Enter`) replaces
  every match as one change, which `⌘Z` takes back.
- **Themes.** Forty-two color themes (thirty-three dark, nine light),
  switched from the palette button in the title bar and applied to every
  window at once: the whole Owlet family (Owlet's code colors and purple on
  sixteen grounds, from Purple and Palenight to Espresso), fourteen of
  Nexus's own (dark Graphite, Obsidian, Sumi, Ember, Moss, Tidal, Plum and
  Fog; light Paper, Porcelain, Newsprint, Dune, Sage and Lilac), and
  well-known ones such as Tokyo Night, Nord, Dracula and both Solarized
  variants.

## Install

### macOS

Download **[Nexus.dmg](https://github.com/mileslow/nexus/releases/latest/download/Nexus.dmg)**,
open it, and drag Nexus into Applications.

Releases are not notarized by Apple, so macOS blocks the first launch of a
copy downloaded with a browser: allow it under System Settings → Privacy &
Security → Open Anyway. Installing from a terminal avoids that, and also
links a `nexus` command onto your `PATH` (`nexus ~/code/app` opens a folder,
in the running app if there is one):

```sh
curl -fsSL https://raw.githubusercontent.com/mileslow/nexus/main/install.sh | sh
```

The `claude` and `codex` commands must be on the `PATH` of your login shell.

### Windows

Download and run **[Nexus-Setup.exe](https://github.com/mileslow/nexus/releases/latest/download/Nexus-Setup.exe)**
(Windows 10 or 11, 64-bit). It installs for your user only, so it never asks
for an administrator, and adds Nexus to the Start menu and **Open with
Nexus** to the folder menu in Explorer.

Releases are not signed with a Windows certificate, so SmartScreen warns on
the first run: choose **More info → Run anyway**.

Terminals run PowerShell (`pwsh` when PowerShell 7 is installed, otherwise
Windows PowerShell); set `NEXUS_SHELL` to use another, such as `cmd.exe` or
Git's `bash.exe`. The `claude` and `codex` commands must work in that shell.
Opening Nexus again, or another folder with it, reuses the copy that is
already running.

## Updates

Nexus checks for a newer release shortly after it starts and every ten minutes
after that, downloads it in the background, and shows **Restart to update** in
the title bar once it is ready. Nothing is replaced until you click it; the
restart brings your windows, layouts and chats back. **Nexus → Check for
Updates…** checks on demand (on Windows it is in the menu at the left of the
title bar). Set `NEXUS_NO_UPDATE_CHECK=1` to turn the automatic check off.

## Build from source

```sh
cargo run --release                 # reopen last time's windows, or the home view
cargo run --release -- ~/code/app   # open a folder as a workspace
scripts/bundle.sh --install         # build Nexus.app and put it in /Applications
```

The Rust toolchain is pinned in `rust-toolchain.toml` (rustup installs it on
first build). On a Mac only the Xcode Command Line Tools are needed: shaders
are compiled at runtime, so full Xcode is not required.

On Windows, build with the MSVC toolchain and the Windows SDK (the "Desktop
development with C++" workload of the Visual Studio Build Tools):

```powershell
cargo run --release                 # same as above
scripts\bundle.ps1                  # build dist\Nexus.exe
scripts\bundle.ps1 -Package         # also build the installer (needs Inno Setup 6)
```

## Publishing a release

```sh
scripts/release.sh patch    # or minor, major, or an exact version like 0.4.2
```

That bumps the version in `Cargo.toml`, commits, tags and pushes. The
[release workflow](.github/workflows/release.yml) then runs the tests and
builds on both systems, and publishes one GitHub release: `Nexus.dmg` and
`Nexus-Setup.exe` to download, plus `Nexus.zip` with `latest.json` and
`Nexus.exe` with `latest-windows.json` for the updater. Installed copies find
it on their next update check. Every push is also built and tested on both
systems by the [CI workflow](.github/workflows/ci.yml).

A release takes about three minutes because it only compiles Nexus itself:
its dependencies come compiled from CI's cache and from the one the
[release cache workflow](.github/workflows/release-cache.yml) builds on main
whenever they change. A release that finds no cache still works, in about
fifteen minutes.

To sign with a Developer ID certificate instead of ad hoc, set
`NEXUS_SIGN_IDENTITY` when running `scripts/bundle.sh`. The icon is drawn in
`assets/icon.svg` and the disk image's backdrop in `assets/dmg-background.svg`;
`scripts/make-icon.sh` rebuilds the images from them, including `Nexus.ico`
for Windows. The Windows installer is described in
`scripts/windows/nexus.iss`. The scripts that draw Mermaid and Graphviz
diagrams are kept compressed in `assets/web/`, whose README says where
each comes from and how to update it.

## Keys

| macOS | Windows | Action |
| --- | --- | --- |
| `⌘⇧N` | `Ctrl+Shift+N` | New window on the home view |
| `⌘O` | `Ctrl+Shift+O` | Open a folder as a workspace |
| `⌘T` | `Ctrl+Shift+T` | New terminal tab |
| `⌘⇧C` | `Alt+Shift+C` | New chat, as a page, on the model picked last |
| `⌘L` | `Ctrl+Shift+L` | Put what is selected in a file or terminal in a chat's box, with the file and lines it is from (with nothing selected in a file, the file's `@` mention) |
| Click a pane's `+` | same | Choose what the new tab runs: a chat page or a terminal; `⇧`-click for a terminal at once |
| `/model` in a chat's box | same | Open the list of models (`↑`/`↓` to move, `Return` to pick, `Esc` to close); `/model <name>` switches straight to the model the name fits |
| `/new` (or `/clear`) in a chat's box | same | Start over: a new chat in the same tab, on the same model and level of thinking; the old one stays under Chats |
| `/login` in a chat's box | same | Sign the chat's agent in, in a terminal beside the chat, on the machine the chat is on |
| `/cd <folder>` in a chat's box | same | In a window on another machine, before the chat's first message: run the chat in that folder there |
| `/` in a chat's box | same | List the agent's commands (`↑`/`↓` to move, `Return` to run, `Tab` to put one in the box, `Esc` to close) |
| `@` in a chat's box | same | Mention a file of the chat's folder (`↑`/`↓` to move, `Return` or `Tab` to pick, `Esc` to close) |
| `⌘=` / `⌘-` / `⌘0` | `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Make everything bigger / smaller / back to normal, in every window (remembered) |
| `⌥⌘=` / `⌥⌘-` / `⌥⌘0` | `Alt+=` / `Alt+-` / `Alt+0` | Zoom just the tab's text in / out / back to normal (terminals and files) |
| Drag a tab's right edge | same | Make the tab wider or narrower; double-click the edge to let it fit its title |
| `⌘D` / `⌘⇧D` | `Ctrl+Shift+D` / `Ctrl+Shift+E` | Split right / down |
| `⌘W` | `Ctrl+Shift+W` | Close tab (closes the pane with its last tab) |
| `⌘Z` | `Ctrl+Shift+Z` | Undo a close: the tab closed last comes back where it was, its pane too. Within 10 seconds it is the same tab, still running; after that it starts again (a terminal in its folder, resuming its chat). A window closed with its close button comes back from another window. In a text box or a file, `⌘Z` undoes your typing first, unless you closed something since typing |
| `⌘]` / `⌘[` | `Alt+→` / `Alt+←` | Next / previous pane, the file viewer first |
| `⌃Tab` / `⌃⇧Tab` | `Ctrl+Tab` / `Ctrl+Shift+Tab` | Next / previous tab |
| `⌃1`–`⌃9` | `Ctrl+1`–`Ctrl+9` | Select a tab by position from the left in the focused pane, including the file viewer. With only one tab, the terminal keeps these keys. |
| `⌘1`–`⌘9` | `Alt+1`–`Alt+9` | Jump to the nth terminal in the sidebar |
| `⌘P` | `Ctrl+Shift+P` | Go to a file by name, as in VS Code (`↑`/`↓` or `⌘P` again to move, `Enter` to open, `Esc` to close); `name:42` opens at line 42, `:42` goes to that line of the file showing |
| `⌘⇧P` | `Alt+Shift+P` | Search chats (`↑`/`↓` to move, `Enter` to open, `Esc` to leave) |
| `⌘I` | `Ctrl+Shift+I` | What each tab is about, on each pane (arrows and `Enter`, `1`–`9`, or a click to go to a pane; `[`/`]` to flip through its tabs; `Esc` to close) |
| `⌘⇧F` | `Alt+Shift+F` | Search the folder's files by name and by text |
| `⌃⇧G` | `Ctrl+Shift+G` | Open the sidebar's Git section with the keyboard in its commit message box (`Esc` to leave) |
| `⌘Enter` in the commit message box | `Ctrl+Enter` | Commit the staged changes; with none staged, offer to stage and commit everything |
| `⌘F` | `Ctrl+Shift+F` | Find in the chat, terminal or file (`Enter` / `⇧Enter` to step, `Esc` to close); with nothing open, search the folder |
| `⌘G` / `⌘⇧G` | `F3` / `Shift+F3` | Next / previous match |
| `⌘B` | `Ctrl+Shift+B` | Toggle the sidebar |
| `⌘H` / `⌘M` | | Hide Nexus / minimize the window |
| `⌘`-click | `Ctrl`-click | Open the path or URL under the pointer; in a file, also the file an import brings in, or where the name is defined |
| `F12` | same | In a file: go to where the name at the cursor is defined |
| `⌃G` | `Ctrl+G` | In a file: go to a line |
| `⌥⌘F` | `Ctrl+H` | In a file you can edit: find and replace |
| `⌥⌘C` / `⌥⌘W` / `⌥⌘R` | `Alt+C` / `Alt+W` / `Alt+R` | In find or the folder search: match case / whole words only / regular expression |
| `⌥⌘Enter` | `Ctrl+Alt+Enter` | In find or the folder search: replace every match |
| `⌘C` / `⌘V` / `⌘K` | `Ctrl+Shift+C` / `Ctrl+Shift+V` / `Ctrl+Shift+K` | Copy selection / paste / clear the terminal |
| `⌘C` / `⌘A` | `Ctrl+C` / `Ctrl+A` | In a file: copy the selected text / select all of it |
| `⌘Z` / `⌘⇧Z` / `⌘X` / `⌘V` | `Ctrl+Z` / `Ctrl+Y` / `Ctrl+X` / `Ctrl+V` | In a file being edited: undo / redo / cut (the line, with nothing selected) / paste |
| `⌥↑` / `⌥↓` | `Alt+↑` / `Alt+↓` | In a file being edited: move the line, or the lines selected, up / down |
| `⇧⌥↑` / `⇧⌥↓` | `Shift+Alt+↑` / `Shift+Alt+↓` | In a file being edited: copy the lines up / down |
| `⌘⇧K` | `Ctrl+Shift+K` | In a file being edited: delete the lines |
| `⌘Enter` / `⌘⇧Enter` | `Ctrl+Enter` / `Ctrl+Shift+Enter` | In a file being edited: start a new line below / above |
| `⌘/` | `Ctrl+/` | In a file being edited: comment the lines out, or back in |
| `Tab` / `⇧Tab` | same | In a file being edited: indent / outdent the lines selected |
| `⌥Z` | `Alt+Z` | In a file: wrap long lines at the width of the view, or stop (Markdown and text files open wrapped) |
| `⇧PageUp` / `⇧PageDown` | same | Scroll back through terminal history |
| `⇧Enter` | same | Insert a newline in an agent prompt |
| `Esc` or `⌃C` | `Esc`, or `Ctrl+C` with nothing selected | In a chat page: stop the agent |
| `⌘↑` / `⌘↓` | `Ctrl+↑` / `Ctrl+↓` | In a chat page: snap the message you sent before / after the top of the view to the top, to step through what you asked; `⌘↓` from the last goes back to the end |
| `⌃⌫` or `⌥⌫` / `⌃⌦` or `⌥⌦` | `Ctrl+Backspace` / `Ctrl+Delete` | In a text box (a chat's message box, a search field): delete the word before / after the cursor |
| `⌘⌫` or `⌃U` | `Ctrl+U` | In a text box: delete to the start of the line |
| `⌥←` / `⌥→` | | In a text box: move a word at a time (`⇧` to select as it goes) |
| Drag, double-click, triple-click | same | In a text box: select from the pointer, the word, or the line; a drag on from a double- or triple-click goes a word or a line at a time, and keeps selecting past the box's edges |
| `⌘Z` / `⌘⇧Z` | `Ctrl+Z` / `Ctrl+Shift+Z` or `Ctrl+Y` | In a text box: undo / redo, a word typed or a run of deleting at a time |
| Right-click a terminal | same | Copy the selected text, split up / right / down / left, or close it; on a file path, show it in Finder (Explorer on Windows) or copy the path |
| Right-click a tab | same | Bookmark or pin the agent chat it runs, open it in a terminal or as a page, close it, or bookmark and close; for a file's tab, show the file in Finder or copy its path |
| Click an agent tab's icon | same | Copy the thread ID of the chat it runs (Claude Code's session ID, or Codex's thread ID); the icon turns to a check for a moment |
| Right-click a file | same | In the sidebar, in search results or above an open file: show it in Finder (Explorer on Windows) or copy its path |
| Drag a tab | same | Reorder it, move it to another pane, or drop on a pane's edge to split |
| Drag a file from the sidebar | same | Type its path into the terminal or chat it is dropped on |
| Drag the lines between Files, Git and Chats | same | Give one list more of the sidebar's height |
| Drag the file viewer's right edge | same | Make the viewer wider or narrower; double-click the edge for its usual third |

On Windows the plain `Ctrl` keys (`Ctrl+C`, `Ctrl+D`, `Ctrl+R`…) go to the
shell or agent in the terminal, which is why the app's own shortcuts add
`Shift`. `Ctrl+V` and `Shift+Insert` also paste.

Option acts as Meta in terminals (`⌥←`/`⌥→` move by word). Dropping files
onto a terminal pastes their paths.

## How it is built

| Module | Role |
| --- | --- |
| `terminal/` | PTY + VT emulation (`alacritty_terminal`), a custom GPUI element that paints the grid, key/mouse encoding, which shell to run, foreground-process detection for each system |
| `links.rs` | Finds file paths and URLs in a line of terminal text |
| `agent/` | Chat pages: running the Claude Code and Codex CLIs headless with the login shell's environment (`process.rs`), reading what each says (`claude.rs`, `codex.rs`) into one transcript (`transcript.rs`), the models both offer as one list for every chat (`models.rs`), drawing it (`view.rs`, `style.rs`), and working out what a file held before the chat changed it (`review.rs`) |
| `sessions.rs` | Discovers Claude Code and Codex chats on disk |
| `session_list.rs` | The searchable chat list |
| `chat_search.rs` | Finding chats by description with a Codex agent |
| `codex_exec.rs` | Asking GPT-6-Luna something through a one-off, read-only Codex agent |
| `tab_summary.rs`, `summary_panel.rs` | Summaries of each tab's chat, kept until the chat moves on, and the cards that show them over the panes |
| `file_tree.rs`, `file_view.rs` | File explorer, and the view of one file (the file viewer is a `Pane` that takes only files) |
| `editor.rs` | The text of a Markdown file being edited: the cursor, what each key changes, undo, and merging with changes made on disk |
| `wrap.rs` | Where the file viewer's long lines break when they wrap at the width of the view |
| `file_search.rs` | Finding files by name and lines by text |
| `markdown.rs` | Reading Markdown and drawing it as a page |
| `diagrams.rs` | Drawing the Mermaid and Graphviz blocks in Markdown as pictures, in a web page that is never shown |
| `rendered.rs` | Files shown as they look: the page made for a diagram, table or notebook, and answering a page's requests for the files of its site |
| `web_view.rs` | The system's web view (WebKit on a Mac) laid over part of a window: placed each frame, and hidden under menus |
| `selection.rs` | Selecting the text of a file with the mouse: what a press or a drag covers, and painting it |
| `diff.rs` | Line diff and the git baseline a file is compared against |
| `git.rs`, `git_panel.rs` | Reading a repository's status and staging, committing and syncing it, and the sidebar's Git section that shows it |
| `layout.rs`, `pane.rs` | The split tree and tabbed panes |
| `workspace.rs` | A workspace window: title bar, sidebar, actions, saving and restoring its layout |
| `home.rs`, `windows.rs` | The home view, and opening windows |
| `app_state.rs` | What is remembered between launches |
| `theme.rs`, `theme_picker.rs` | Color themes |
| `find.rs` | The find bar and text matching |
| `update.rs` | Finding, downloading and installing new releases |
| `platform.rs` | What differs between macOS and Windows: where files live, shortcut spellings, starting and inspecting other programs |
| `chrome.rs` | The window buttons and menu Windows leaves to the app |
| `instance.rs` | One running copy per user on Windows; later copies hand over what they were asked to open |

Performance choices worth knowing about:

- Terminal output is parsed on a dedicated thread per PTY. Wakeups are
  coalesced so a flood of output schedules at most one repaint at a time, and
  the grid is snapshotted under the lock but shaped and painted after it is
  released.
- Every list (files, chats, file lines) is virtualized.
- Chat logs can be hundreds of megabytes each, so only a bounded head and tail
  of each file is read, files are parsed in parallel, and results are cached by
  path, modification time and size in `~/Library/Caches/nexus`
  (`%LOCALAPPDATA%\Nexus\Cache` on Windows).
- Directory listing, file loading and syntax highlighting all run off the UI
  thread; highlighting streams in chunk by chunk.

## Tests

```sh
cargo test
```

Unit tests cover the non-UI logic: path detection, key and mouse encoding,
session-log parsing, chat filtering, reading the Claude Code and Codex
streams into a chat page's transcript, asking each for its models and
finding the model `/model` names, setting and reading back how hard it thinks, working out what a file held before
a chat changed it, line diffing and marking the words that changed, reading
a repository's status and staging, committing, discarding and syncing in real
ones, the pane layout tree and the lines between the sidebar's lists,
saved-state round trips, theme contrast, find matching, file search, reading
Markdown and the diagrams in it, which files a page shown as it looks may
load, reading tables and notebooks, what a text selection covers and copies, moving by word and
undoing a word at a time in a text box, editing text and merging
it with changes made on disk, reducing chat logs to text
for the agent, cutting a long chat down for its summary and reading the
summary back, version comparison,
swapping the app during an update, shell arguments and quoting, starting
an agent on another machine (its script is run through a local `sh`), and the
hand-over between two copies of the app. They run on macOS and Windows.

## Not yet

- A chat page does not draw the CLIs' own settings menus, or their slash
  commands other than `/model`, `/new` and `/login`; **Terminal** opens the same chat in the
  full CLI for those. A chat opened in a terminal runs the CLI's default
  model and level of thinking, not the ones picked on the page.
- A chat on another machine cannot be opened in a terminal, takes no
  attached files, and does not open or review the files it changes. One
  whose tab was closed is not listed anywhere to reopen as a page: carry
  it on in a terminal there with the agent's own `--resume`. An agent
  there stops when its connection is lost, so it does not work on while
  the lid is closed.
- A conversation cannot move between Claude Code and Codex: a model of the
  other agent picked once a chat has begun opens a new chat.
- Files are shown as they look (web pages, SVG, PDFs, diagrams, tables,
  notebooks), and diagrams in Markdown drawn, only on a Mac; on Windows they
  show as text, and a PDF opens in another program.
- Only Markdown files can be edited; other files are shown read-only.
- The Git section stages whole files, not single lines, and has no
  branches, stashes or history. It shows the one repository the window's
  folder is in; a folder that holds several repositories shows none.
- No Linux build.
