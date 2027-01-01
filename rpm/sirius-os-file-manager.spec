%global debug_package %{nil}

# Replaced by scripts/build-srpm.sh. The source tarball keeps the raw Cargo
# version (which may contain a pre-release hyphen); RPM Version must not.
%global _vela_source_version @VELA_VERSION@
%global _vela_rpm_version %(echo %{_vela_source_version} | tr '-' '.')

Name:           sirius-os-file-manager
Version:        %{_vela_rpm_version}
Release:        1%{?dist}
Summary:        Native file manager for Sirius
License:        MIT
URL:            https://github.com/jonathonp3/sirius-os-file-manager
BuildArch:      x86_64

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  binutils
BuildRequires:  pkgconf-pkg-config
BuildRequires:  gtk4-devel
BuildRequires:  libadwaita-devel
BuildRequires:  sqlite-devel

Requires:       gtk4
Requires:       libadwaita
Requires:       gvfs
Requires:       libsecret
Recommends:     gvfs-fuse
Recommends:     gvfs-smb
Recommends:     gvfs-mtp
Recommends:     gvfs-gphoto2
Recommends:     gvfs-afc
Recommends:     poppler-utils
Recommends:     antiword
Recommends:     unzip
Recommends:     zip
Recommends:     xdg-utils
Suggests:       gvfs-nfs

Source0:        sirius-os-file-manager-%{_vela_source_version}.tar.gz
Source1:        sirius-os-file-manager-%{_vela_source_version}-vendor.tar.xz

%description
Vela is the native file manager for Sirius. It is a Rust GTK4 and
libadwaita application with async GVfs browsing, tabs, list and icon views,
recursive content search, labels, queued file operations, and network-location
support through GIO.

The package includes the vela application, desktop entry, scalable and 256px
icons, AppStream metadata, license, and README.

%prep
%setup -q -n sirius-os-file-manager-%{_vela_source_version}
tar -xJf %{SOURCE1}
mkdir -p .cargo
cat > .cargo/config.toml <<'EOF'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
EOF

%build
export CARGO_NET_OFFLINE=true
cargo build --release --locked --offline

%install
install -Dpm0755 target/release/vela %{buildroot}%{_bindir}/vela

install -Dpm0644 packaging/org.siriusos.Vela.desktop \
  %{buildroot}%{_datadir}/applications/org.siriusos.Vela.desktop
install -Dpm0644 packaging/org.siriusos.Vela.svg \
  %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/org.siriusos.Vela.svg
install -Dpm0644 packaging/org.siriusos.Vela.png \
  %{buildroot}%{_datadir}/icons/hicolor/256x256/apps/org.siriusos.Vela.png
install -Dpm0644 packaging/org.siriusos.Vela.metainfo.xml \
  %{buildroot}%{_datadir}/metainfo/org.siriusos.Vela.metainfo.xml
install -Dpm0644 packaging/org.freedesktop.FileManager1.service \
  %{buildroot}%{_datadir}/dbus-1/services/org.freedesktop.FileManager1.service

%post
update-desktop-database -q %{_datadir}/applications 2>/dev/null || :
gtk-update-icon-cache -q %{_datadir}/icons/hicolor 2>/dev/null || :
appstreamcli refresh-cache --force 2>/dev/null || :

%postun
update-desktop-database -q %{_datadir}/applications 2>/dev/null || :
gtk-update-icon-cache -q %{_datadir}/icons/hicolor 2>/dev/null || :
appstreamcli refresh-cache --force 2>/dev/null || :

%files
%{_bindir}/vela
%{_datadir}/applications/org.siriusos.Vela.desktop
%{_datadir}/icons/hicolor/scalable/apps/org.siriusos.Vela.svg
%{_datadir}/icons/hicolor/256x256/apps/org.siriusos.Vela.png
%{_datadir}/metainfo/org.siriusos.Vela.metainfo.xml
%{_datadir}/dbus-1/services/org.freedesktop.FileManager1.service
%license LICENSE
%doc README.md docs

%changelog
* Fri Jan 02 2027 Jonathon P <jonathon@sirius-os> - 0.1.71-1
- Add live agent support with a local control socket and MCP stdio server.
- Expose current view, selection, tabs, bookmarks, navigation, reveal, and
  read-only filename/content search across Vela’s open windows.
- Open the search index read-only and keep agent searches out of the visible
  search view; preserve all existing file operations.

* Thu Jan 01 2027 Jonathon P <jonathon@sirius-os> - 0.1.70-1
- Watch the visible folder and refresh automatically after external file
  changes, preserving selection and scroll and pausing during editing.

* Thu Jan 01 2027 Jonathon P <jonathon@sirius-os> - 0.1.69-1
- Ask for confirmation before moving or copying files and folders dropped
  onto a folder row.

* Thu Jan 01 2027 Jonathon P <jonathon@sirius-os> - 0.1.68-1
- Add drag-and-drop of files and folders onto folder rows in the list and icon
  views.
- Move internal drags by default, copy with Ctrl-drag, and copy external drops.

* Fri Jan 01 2027 Jonathon P <jonathon@sirius-os> - 0.1.67-1
- Restore the folder selection when navigating Back or Up.

* Wed Dec 30 2026 Jonathon P <jonathon@sirius-os> - 0.1.66-1
- Remove the Ant and Space-light bundled overlays; keep the Sweet variants
  and Space-dark.

* Wed Dec 30 2026 Jonathon P <jonathon@sirius-os> - 0.1.65-1
- Add bundled Space-light and Space-dark libadwaita color overlays to automatic
  theme matching.

* Wed Dec 30 2026 Jonathon P <jonathon@sirius-os> - 0.1.64-1
- Add bundled Ant, Ant-Nebula, and Ant-Bloody libadwaita color overlays to
  automatic theme matching.

* Wed Dec 30 2026 Jonathon P <jonathon@sirius-os> - 0.1.63-1
- Add automatic Sweet libadwaita color overlays matched to the GNOME GTK theme
  and light/dark mode, with bundled variants, theme-directory overrides, live
  reload, and the existing manual CSS theme picker.

* Tue Dec 29 2026 Jonathon P <jonathon@sirius-os> - 0.1.62-1
- Fix double-click and other actions in older windows by keeping per-window
  AppState alive instead of replacing a single global state.
- Route gestures, context menus, zoom binds, and FileManager1 requests to the
  correct window.
- Quit only when the last main window closes.

* Tue Dec 29 2026 Jonathon P <jonathon@sirius-os> - 0.1.61-1
- Add org.freedesktop.FileManager1 support so Firefox’s Show in Folder opens
  Vela with the requested file selected.
- Accept file/folder URI arguments from desktop launches.
- Select and scroll to the extracted folder after Extract Here.

* Tue Dec 29 2026 Jonathon P <jonathon@sirius-os> - 0.1.60-1
- Fix double-click activation in the list and icon views by preventing the
  empty-space click gesture from consuming row clicks.

* Tue Dec 29 2026 Jonathon P <jonathon@sirius-os> - 0.1.59-1
- Add right-click Extract Here for TAR archives, including .tar.xz, and ZIP
  archives.

* Mon Dec 28 2026 Jonathon P <jonathon@sirius-os> - 0.1.58-1
- Quit Vela when the main window closes so the process does not linger in the
  background and block AppImage/Gearlever updates.

* Mon Dec 28 2026 Jonathon P <jonathon@sirius-os> - 0.1.57-1
- Use the Sirius display brand in the About dialog and package metadata.

* Mon Dec 28 2026 Jonathon P <jonathon@sirius-os> - 0.1.56-1
- Initial COPR RPM alongside the existing AppImage channel.
- Build with vendored Cargo dependencies for offline builds.
