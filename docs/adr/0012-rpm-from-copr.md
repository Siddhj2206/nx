# nx is an RPM from COPR, built by Packit

> Amends [ADR-0005](0005-static-release-tarballs.md) (and ADR-0006's note on it).

Since ADR-0006, nx is not one static binary: it links the image's glibc,
libsolv and librpm, and a tag builds one tarball per Fedora release and
architecture in `fedora:<release>`. Neptuno unpacks the tarball for its
release in `20-overlay.sh`, pinned by `SHA256SUMS`. That is an RPM in all
but name, without what an RPM gives: dependencies by soname (a libsolv or
librpm bump that breaks nx fails the image build instead of the first
`nx add`), files the rpmdb owns, preset handling, and a build for each
Fedora release, rawhide included, that nobody has to add to a matrix.

nx 1.1 ships `nx.spec` and `.packit.yaml`. The package is `nx-bootc`, not
`nx`: Fedora's `nx-libs` (the NX remote desktop libraries) provides `nx`
and obsoletes `nx < 3.5.0-19`, so `dnf install nx` picks it, and the first
`dnf upgrade` after installing a package named `nx` replaces it. No Fedora
package ships nx's files, so the command, the binaries and the COPR
project keep the name. Packit builds every published
release in the COPR `siddhj2206/nx` for every Fedora release in support
and rawhide, on x86_64 and aarch64. The RPM holds the tree
`dev/install-tree` makes (the tarball's: binaries, units and presets,
sysusers, tmpfiles, polkit, shell snippets, completions, man pages);
libsolv and librpm come in by soname, `systemd` and `polkit` are required,
and Nix is `Recommends:` (without it the host tier still works). Neptuno
installs `nx` from the COPR at a pinned version in `base.toml`
(`nx-1.1.0-1.fc45`), and Renovate bumps it.

## Considered

- **Keep the tarballs.** They work, but each Fedora release is a new
  matrix entry, nothing checks that the image's libsolv is the one nx was
  built against, and the image build owns files no package does.
- **Vendored crates in the SRPM** instead of the build's network. Offline
  builds are what Fedora proper needs; a COPR allows the network, and
  `--locked` pins the same crates. Revisit if nx goes into Fedora.
- **Fedora's Rust packaging (`%cargo_*`, crates as RPMs).** Most of nx's
  crates aren't packaged; that is the Fedora-proper route, not the COPR's.

## Consequences

- Until Neptuno installs from the COPR, `release.yml` keeps building the
  tarballs: switching is a Neptuno change (its `base.toml` pin and
  `20-overlay.sh`), and the tarball, `dev/dist` and `release.yml`'s matrix
  go in the release after it. `release.yml` keeps publishing the GitHub
  release either way: that is what triggers Packit.
- A release is a tag, the GitHub release, then the COPR build; Neptuno's
  next image picks it up when Renovate bumps the pin.
- The COPR's rawhide chroot builds every release against rawhide's
  libraries: with the weekly canary (`rawhide.yml`), a soname bump shows
  up before Neptuno rebases.
- `dev/release` bumps `nx.spec`'s `Version` with the workspace's.

**Revisit when:** nx is proposed for Fedora proper (vendored or packaged
crates), or Neptuno stops being the only image.
