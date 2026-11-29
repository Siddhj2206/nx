# One writer for the state directory: the builder, as `nx`

nx 1.0 resolved, downloaded and unpacked in the CLI, as whoever ran it.
`/var/lib/nx` belonged to the `nx` user but had a default ACL for group
`wheel` and setgid directories, so every administrator wrote generations
and store entries as themselves, and the background services wrote theirs
as root. That cost:

- nxd accepted files owned by root, `nx`, the caller and any member of
  `wheel`, which it found by reading `/etc/group` and asking NSS (`getent`,
  `id -G`), cached per request.
- A package's directory modes cut the ACL mask, so an administrator
  couldn't delete a generation root built: gc renamed it to `.trash-*` for
  root's next gc, and every listing had to skip dot names.
- The lock file could belong to someone else, so the state lock fell back
  to opening it read-only.
- Root's `nx sync`, `nx refresh` and `nx upgrade` parsed caches and
  lockfiles any administrator could write, through libsolv and librpm.

nx 1.1 has one writer. Every command that changes state runs in
`nx-build@.service` (socket-activated, `Accept=yes`, `User=nx`, the timers'
sandbox with only `/var/lib/nx` writable and no capabilities). The CLI
sends its arguments and how its terminal draws over `/run/nx-build.sock`,
and prints what the builder streams back; the builder asks polkit about
the caller (`org.nx.build`, owned by `unix-user:nx` so `nx` may ask about
other users' processes), runs the command's own code with an output that
writes to the socket, and activates through nxd like any client. The
timers run as `nx` too. On the first boot of 1.1, `nx select` gives a 1.0
state directory to `nx`. nxd accepts files owned by root and `nx` only.

## Considered

- **Keep building in the CLI, and only run the timers as `nx`.** It moves
  the root-built generations problem to `nx`-built ones that
  administrators can't delete, and keeps the ACL, the wheel lookup and the
  trash.
- **Build as root in nxd.** nxd would then parse repo metadata and
  packages from the network as root, which root's copy and the sandbox
  were built to avoid.
- **A setuid helper.** A setuid binary inherits the caller's environment
  and is harder to sandbox than a unit; socket activation gives a fresh,
  sandboxed process per command for free.
- **Run reads in the builder too.** They need no privilege, and running
  them in the CLI keeps `search`, `info` and `list` instant and working
  when the builder is down.

## Consequences

- Anything the builder needs from the caller has to be sent: a manifest
  file `nx apply` names is read by the client, since the builder can't
  read homes. Environment variables don't travel.
- `NX_STATE_DIR` runs the command in the CLI, against that directory, as
  before; so do machines without `nx-build.socket`.
- Reads in the CLI keep their own metadata cache in `~/.cache/nx`: the
  shared one is the builder's.
- nxd and `nx select` still replace `current` as root. The adoption at
  boot ignores root's files and acts only on ACLs, setgid, root's
  directories and other users' entries, so it runs once.
- Interrupting the CLI doesn't stop the command: the builder finishes
  under the state lock, and its output goes to nowhere.
