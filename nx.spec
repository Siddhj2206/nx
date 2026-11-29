# nx as an RPM (ADR-0012). Packit builds it for each tag in the COPR, for
# every Fedora release in support and rawhide, against the release's own
# libsolv and librpm. The tree is dev/install-tree's, the release tarball's.
#
# The release profile strips the binaries: no debuginfo to extract.
%global debug_package %{nil}

# Not `nx`: Fedora's nx-libs (NX remote desktop) provides `nx` and
# obsoletes `nx < 3.5.0-19`, so dnf would replace a package of that name.
# Only the package is renamed: no Fedora package ships nx's files.
Name:           nx-bootc
Version:        1.1.1
Release:        1%{?dist}
Summary:        Package manager for Fedora bootc systems

License:        MIT
URL:            https://github.com/Siddhj2206/nx
Source0:        %{url}/archive/v%{version}/nx-%{version}.tar.gz

# Neptuno's architectures; CI checks both.
ExclusiveArch:  x86_64 aarch64

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  libsolv-devel
BuildRequires:  rpm-devel
BuildRequires:  systemd-rpm-macros

# libsolv and librpm come in by soname; these are what nx drives.
Requires:       systemd
Requires:       polkit
# The tool tier; without Nix the host tier still works.
Recommends:     nix

%description
nx installs Fedora RPMs onto a bootc system's /usr without a reboot,
merged as a systemd-sysext extension that follows the image, and nixpkgs
tools beside them through the Nix daemon. One manifest, generations to roll
back to, and a root daemon that only activates what the CLI built.

%prep
%autosetup -n nx-%{version}

%build
# COPR builds with the network on (.packit.yaml): Cargo.lock pins the crates.
cargo build --release --locked

%install
dev/install-tree target/release %{buildroot}
# %%license installs it under the package's name.
rm -r %{buildroot}%{_datadir}/licenses/nx

%post
%systemd_post nxd.socket nx-build.socket nx-select.service nx-sync.service nx-refresh.timer nx-upgrade.timer
%systemd_user_post nx-notify.path nx-notify.service

%preun
%systemd_preun nxd.socket nx-build.socket nx-select.service nx-sync.service nx-refresh.timer nx-upgrade.timer
%systemd_user_preun nx-notify.path nx-notify.service

%postun
%systemd_postun nxd.socket nx-build.socket nx-select.service nx-sync.service nx-refresh.timer nx-upgrade.timer

%files
%license LICENSE
%{_bindir}/nx
%{_bindir}/nxd
%dir %{_libexecdir}/nx
%{_libexecdir}/nx/nx-shim
%{_unitdir}/nxd.socket
%{_unitdir}/nxd@.service
%{_unitdir}/nx-build.socket
%{_unitdir}/nx-build@.service
%{_unitdir}/nx-select.service
%{_unitdir}/nx-sync.service
%{_unitdir}/nx-refresh.service
%{_unitdir}/nx-refresh.timer
%{_unitdir}/nx-upgrade.service
%{_unitdir}/nx-upgrade.timer
%{_presetdir}/90-nx.preset
%{_userunitdir}/nx-notify.path
%{_userunitdir}/nx-notify.service
%{_userpresetdir}/90-nx.preset
%{_sysusersdir}/nx.conf
%{_tmpfilesdir}/nx.conf
%{_datadir}/polkit-1/actions/org.nx.policy
%{_datadir}/polkit-1/rules.d/50-nx.rules
%config(noreplace) %{_sysconfdir}/profile.d/nx.sh
%{_datadir}/fish/vendor_conf.d/nx.fish
%{_environmentdir}/60-nx.conf
%{bash_completions_dir}/nx
%{fish_completions_dir}/nx.fish
%{zsh_completions_dir}/_nx
%{_mandir}/man1/nx.1*
%{_mandir}/man1/nx-*.1*

%changelog
* Thu Nov 26 2026 Siddhant Jain - 1.0.1-1
- See CHANGELOG.md in the source
