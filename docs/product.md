# nx: product

What nx 1.1 does and shows, command by command. [design.md](design.md) is
how and why it works; nx 0.x, the Go front end to a Nix profile, is tag
`v0.2.0`, and its output is what 1.x keeps.

nx installs packages on a Fedora bootc system, live, without rebuilding the
image or rebooting. It covers the everyday half of package management:
`dnf` for the image itself and Flatpak for desktop apps stay as they are.

## Principles

- **Two tiers, one ABI per process.** Packages that plug into the system
  (`-devel` packages, libraries, compilers, services) are Fedora RPMs for the
  booted image, overlaid onto `/usr`. Standalone tools come from nixpkgs,
  sealed with their own libraries. `nx add` picks the tier; `--host` and
  `--tool` override it.
- **The image is the anchor.** Host packages are resolved against the
  booted image and resolved again for every new one. nx never writes the
  image and never upgrades what the image ships.
- **One nixpkgs for every tool.** The tool tier follows one pinned nixpkgs
  release; `nx upgrade` (or the weekly timer) moves it.
- **Reads are local.** `list`, `why`, `generations` and `status` read files.
  `search` and `info` use cached repo metadata and wait on the network only
  for a repo with nothing cached, or with `--refresh`. They mention
  metadata only once it is more than a day old.
- **Every change is a generation.** `add`, `remove`, `upgrade`, `apply` and
  `repo` refresh repo metadata past its expiry (one `repomd.xml` each), build
  a new generation and make it live; `rollback` goes back to an
  earlier one.
- **One builder makes every change.** A command that changes packages runs
  in `nx-build@.service`, as the `nx` user, and streams its output back;
  polkit lets an administrator at the machine in without a password. Reads
  and dry runs run in the CLI, as you.
- **Results on stdout, progress on stderr.** `nx list | grep x` sees only
  results. Colour turns off for pipes, `NO_COLOR` and `TERM=dumb`.

## Commands

| Command | Does |
|---|---|
| `add <pkg>…` | Adds packages, live. Takes names, commands (`rg`), provides (`pkgconfig(xkbcommon)`) and files; `name@repo` pins the repo. Typos get "did you mean". A package the image must ship (kernel, drivers) gets a hint instead. `--host`/`--tool` pick the tier; `--override` and `--without` settle a command two packages provide; `--allow-scriptlets` installs despite scriptlets nx can't translate. |
| `remove <pkg>…` | Removes packages and the dependencies only they needed; stops and disables their units first |
| `upgrade` | Host packages to newer builds for the image, and the nixpkgs pin to its current release (`--host` or `--tool` for one tier) |
| `outdated` | What `upgrade` would move, in both tiers, from cached metadata and the newest catalog: no network |
| `try <pkg> [-- cmd]` | Runs a nixpkgs tool once without installing it |
| `which <command>` | Which packages, in either tier, would give you a command |
| `list` (`ls`) | Installed packages: host packages with their versions and what pulled them in, then tools with their release and commands |
| `search <term>…` | Fedora, added repos and the nixpkgs catalog, each result marked with its source; 25 per source |
| `info <pkg>` | One package: version, tier and why, repo or release, license, size, commands |
| `why <name\|path>` | Who provides a package, command or file, why it is there, and the generation that added it |
| `generations` | Every generation, what it changed, and the current one |
| `rollback [N]` | Makes the previous generation (or `N`) current again |
| `apply [file]` | Makes the system match a manifest: a new machine copies `manifest.toml` and runs it |
| `repo add\|list\|remove` | Third-party RPM repos: `copr:owner/project`, a `.repo` file's URL, or a base URL with `--key`. Keys are pinned by content |
| `status` | The images nx resolves against (booted, staged, rollback), each one's generation, and the tool tier's release |
| `doctor` | Checks that what nx set up is what the system runs: nxd, the merge, `PATH` order, leaked Nix variables, background failures. Exits 1 on a failure |
| `sync` | Builds a generation for every deployed image; the staged-image hook, boot and the refresh timer run it |
| `gc` | Removes generations nothing deployed needs, and the packages only they used |

`add`, `remove`, `upgrade`, `rollback`, `apply` and `gc` take `--dry-run`;
`list`, `search`, `info`, `status` and `outdated` take `--json`. Exit codes:
0 success, 1 failure, 2 misuse, 130 interrupted.

In the background, as `nx`, `nx-sync` builds generations for a staged image and
`nx-refresh.timer` refreshes repo metadata every 6 hours; `nx-upgrade.timer` moves
the nixpkgs pin weekly. What they couldn't do (a failed sync, a package
left out of an image's generation) reaches the desktop as a notification.

## Output

Every line is indented two spaces and starts with one symbol for its kind:

```
› step     ↑ upgraded   + added    - removed   ↓ fetched
⚙ built    ✓ done       ! warning  ✗ error
```

Results go to stdout; steps, warnings and errors to stderr. On a terminal,
steps (`›`, `↓`, `⚙ building`) share one status line on stderr that each
replaces, so only results, warnings and errors stay on screen; piped, in the
journal or with `-v`, every step prints on its own line.

A change is a table of what it added, upgraded and removed: one row per
package the manifest names, the dependencies it pulled in counted on its
row, then one summary line. Dependencies whose own entry didn't change are
grouped under it ("↑ 12 packages  for wayland-devel"). `-v` lists every
package and adds generation numbers:

```
  + wayland-devel  1.26.0-3.fc45  with 1 dependency
  + ripgrep        15.2.0         nixpkgs
  ✓ 3 packages added · 190 KiB in 2.1s · the staged image too
```

A dry run ends `2 packages to add · 190 KiB to download · dry run,
nothing changed`. Other deployed images get one mention on that line
unless they fail; a failure is a warning block of its own.

Listings group and count the same way: `nx list` has a *Host* and a
*Tools* section with one set of columns, `nx gc` one line per kind
(`- 58 generations: 29 for this image, 29 for the rollback image`) and
the space it frees, `nx generations` the booted image's generations with
the others on one line each (`--all` lists them), `nx search` one line
per result, exact names first across both sources. Times are relative
("2 h ago", "yesterday"); `-v` gives the date.

Detail views (`info`, `why`) have a bold name, a dim version, then rows
with dim keys padded to 11:

```
  ripgrep 15.2.0

  Query       rg
  Tier        tool · nixpkgs, sealed beside the image
  Release     nixpkgs-26.11pre1124565.19cfded70b91
  Why         you added it · a standalone tool
  Generation  65 · added in 63
```

`nx info` adds *Installed* (version, the generation that added it), a
tool's size and closure, and a host package's scriptlets that nx doesn't
run, said in words and then in full.

An error is a block: a headline that says what failed, the reasons one
per line, and the commands that fix it. Library errors carry data; the CLI
words them. A long list of reasons is cut, with `-v` for the rest:

```
  ✗ mold has scriptlets nx can't translate, and nx never runs them
    %post makes ld.mold the system linker
    %postun changes which program is the system linker

    Put it in your image   RUN dnf install -y mold
    Read the scripts       nx info mold
    Or skip them, if safe  nx add mold --allow-scriptlets mold=3f0c2a9e1b7d4c55
```

Nix's own messages are reworded or dropped:

- An evaluation trace shrinks to its innermost error ("unrar-7.3.2 has an
  unfree license (unfreeRedistributable)").
- A download retry, which Nix logs at error level with the URL, becomes
  `! retrying ripgrep · <reason>`.
- "error (ignored)" messages are dropped, since Nix recovered by itself.
- Lines that aren't JSON are passed through unchanged, so a format change in a
  newer Nix shows Nix's own words instead of nothing.

## Speed

nx 1.0.1 on the reference machine (Neptuno 45, 6 host packages, 25 tools,
warm caches):

| Command | Time |
|---|---|
| `list` | 12 ms |
| `generations` | 13 ms |
| `why rg` | 70 ms |
| `status` | 170 ms |
| `info ripgrep` | 1.5 s |
| `add --dry-run wayland-devel` | 1.8 s |
| `search ripgrep` | 2.0 s |

`search`, `info` and a resolve load the image's rpmdb and every repo into
libsolv from `.solv` caches; that load is most of their time.

## Gone in 1.1

1.1 removed the prefix backend and `nx shell` (ADR-0011), unfree tools and
extra Nix caches (ADR-0010), and `nx migrate`.
