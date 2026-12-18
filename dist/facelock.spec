Name:           facelock
Version:        0.3.0
Release:        1%{?dist}
Summary:        Face authentication for Linux PAM
License:        MIT OR Apache-2.0
URL:            https://github.com/tyvsmith/facelock
Source0:        %{name}-%{version}.tar.gz
Source1:        facelock-authselect-retirement-guard

%bcond_with bundled_ort

# The only -f manifest in this spec is the %%find_lang language list, and it is
# legitimately empty: po/ ships .pot templates and no translation. Fedora's
# default promotes an empty manifest to a build error, which would make an
# untranslated facelock unbuildable. Downgrading it to a warning is what lets
# the catalog wiring exist before the first translation does.
%global _empty_manifest_terminate_build 0

# The direct bundle contains reviewed, already-stripped upstream ORT bytes.
# Fedora's generic strip hooks rewrite those bytes even when `file` reports
# them stripped, invalidating the pinned library checksum. Rust release
# artifacts are also already stripped. System/COPR builds retain Fedora's
# normal post-processing.
%if %{with bundled_ort}
%global __strip /usr/bin/true
%endif

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  gcc-c++
BuildRequires:  gettext
BuildRequires:  clang-devel
BuildRequires:  pam-devel
BuildRequires:  libv4l-devel
BuildRequires:  wayland-devel
BuildRequires:  libxkbcommon-devel
BuildRequires:  systemd-rpm-macros
BuildRequires:  tpm2-tss-devel
%if %{without bundled_ort}
BuildRequires:  onnxruntime
%endif

Requires:       pam
Requires:       tpm2-tss
%if %{without bundled_ort}
Requires:       onnxruntime
%endif
Requires(pre):  coreutils

%description
Facelock provides Windows Hello-style face authentication for Linux
with layered static-presentation checks, local ONNX inference, and PAM integration.

Features include a persistent daemon with D-Bus activation, a daemonless
one-shot mode, IR camera enforcement enabled by default, frame-variance
checks, and rate limiting. These checks do not guarantee spoof resistance.

After installation, run 'sudo facelock setup'. The wizard downloads face
recognition models and offers face enrollment and PAM configuration.

%prep
%autosetup

%build
cargo build --release --workspace --exclude facelock-gui
cargo build --release -p facelock-cli --features tpm

%install
# Binary
install -Dm755 target/release/facelock %{buildroot}%{_bindir}/facelock

# Polkit agent (optional — only if built)
if [ -f target/release/facelock-polkit-agent ]; then
    install -Dm755 target/release/facelock-polkit-agent %{buildroot}%{_bindir}/facelock-polkit-agent
fi

# PAM module
install -Dm755 target/release/libpam_facelock.so %{buildroot}/%{_libdir}/security/pam_facelock.so

# Configuration
install -Dm644 config/facelock.toml %{buildroot}%{_sysconfdir}/facelock/config.toml

# Quirks database
install -dm755 %{buildroot}%{_datadir}/facelock/quirks.d
install -Dm644 -t %{buildroot}%{_datadir}/facelock/quirks.d/ config/quirks.d/*.toml

# Compiled translation catalogs, both gettext domains. Installs nothing while
# po/ holds only .pot templates, and creates no empty locale root.
#
# %%files is exhaustive, so the catalogs cannot be hand-listed: their language
# subdirectories only exist once a translation lands. %%find_lang generates the
# list instead, per domain — `facelock` (CLI) and `pam_facelock` (PAM module)
# are separate catalogs and stay separate. Both invocations exit 1 while there
# is nothing to find, which is the normal state today, so neither is fatal and
# an empty list file is what %%files consumes.
scripts/install-locale-catalogs.sh %{buildroot}%{_datadir}/locale
%find_lang %{name} || :
%find_lang pam_facelock || :
touch %{name}.lang pam_facelock.lang
cat pam_facelock.lang >> %{name}.lang

# systemd units
install -Dm644 systemd/facelock-daemon.service %{buildroot}%{_unitdir}/facelock-daemon.service

# tmpfiles.d
install -Dm644 dist/facelock.tmpfiles %{buildroot}%{_tmpfilesdir}/facelock.conf

# D-Bus policy and activation
install -Dm644 dbus/org.facelock.Daemon.conf %{buildroot}%{_datadir}/dbus-1/system.d/org.facelock.Daemon.conf
install -Dm644 dbus/org.facelock.Daemon.service %{buildroot}%{_datadir}/dbus-1/system-services/org.facelock.Daemon.service

# The direct release RPM is built with --with bundled_ort from a separately
# fetched, checksum-verified artifact. The default Packit/COPR build must not
# contain this directory and uses Fedora's onnxruntime package instead.
%if %{with bundled_ort}
test -s onnxruntime/lib/libonnxruntime.so
test -s onnxruntime/manifest.json
(cd onnxruntime && sha256sum --check SHA256SUMS)
install -dm755 %{buildroot}%{_libdir}/facelock
install -Dm755 onnxruntime/lib/libonnxruntime.so %{buildroot}%{_libdir}/facelock/libonnxruntime.so.1.20.1
ln -s libonnxruntime.so.1.20.1 %{buildroot}%{_libdir}/facelock/libonnxruntime.so.1

install -dm755 %{buildroot}%{_docdir}/%{name}
install -Dm644 onnxruntime/manifest.json %{buildroot}%{_docdir}/%{name}/onnxruntime-manifest.json
install -Dm644 onnxruntime/SHA256SUMS %{buildroot}%{_docdir}/%{name}/onnxruntime-SHA256SUMS
install -Dm644 onnxruntime/PROVENANCE.md %{buildroot}%{_docdir}/%{name}/onnxruntime-PROVENANCE.md
install -Dm644 onnxruntime/ThirdPartyNotices.txt %{buildroot}%{_docdir}/%{name}/onnxruntime-ThirdPartyNotices.txt
install -Dm644 onnxruntime/VERSION_NUMBER %{buildroot}%{_docdir}/%{name}/onnxruntime-VERSION_NUMBER
install -Dm644 onnxruntime/GIT_COMMIT_ID %{buildroot}%{_docdir}/%{name}/onnxruntime-GIT_COMMIT_ID
install -Dm644 onnxruntime/LICENSE %{buildroot}%{_licensedir}/%{name}/onnxruntime-LICENSE
%endif

# Licenses
install -Dm644 LICENSE-MIT %{buildroot}%{_datadir}/licenses/%{name}/LICENSE-MIT
install -Dm644 LICENSE-APACHE %{buildroot}%{_datadir}/licenses/%{name}/LICENSE-APACHE

%check
%if %{without bundled_ort}
# Prove Fedora's runtime-only package exposes the stable SONAME and can create
# a real session. The model is a checksum-pinned 130-byte upstream ORT fixture.
! rpm -q onnxruntime-devel
base64 --decode test/fixtures/ort-smoke-model.onnx.b64 > %{_builddir}/ort-smoke-model.onnx
echo "71f431c4e9321ec6fbeb158d02ed240459a7dcc98673fa79a4f439ce42efaf10  %{_builddir}/ort-smoke-model.onnx" | sha256sum --check
FACELOCK_ORT_SMOKE_MODEL=%{_builddir}/ort-smoke-model.onnx \
    cargo test -p facelock-face --lib \
        provider::tests::live_runtime_creates_session_from_checksum_pinned_minimal_model \
        -- --ignored --exact
%endif

# Numeric argument 1 is a fresh install and greater than 1 is an upgrade. The
# source-controlled guard makes fresh install a no-op and stops replacement
# while the retired Facelock authselect profile is still selected.
%pre -f %{SOURCE1}

%post
%tmpfiles_create facelock.conf
# ADR 010 retired the facelock group: nothing is group-owned any more, so
# remove a group an older install created. Best-effort.
if getent group facelock >/dev/null 2>&1; then
    groupdel facelock 2>/dev/null || true
fi
# Bus policy may have changed (ADR 010); ask the bus to re-read it.
dbus-send --system --type=method_call --dest=org.freedesktop.DBus \
    /org/freedesktop/DBus org.freedesktop.DBus.ReloadConfig 2>/dev/null || true
%systemd_post facelock-daemon.service

echo ""
echo "facelock installed. Next:"
echo "  sudo facelock setup       (models, configuration, enrollment, and optional PAM)"

%preun
%systemd_preun facelock-daemon.service

# Only on full uninstall ($1 == 0), not upgrade.
# Remove PAM lines that `facelock setup` may have added — otherwise stale
# references to pam_facelock.so survive removal. facelock writes
# `auth sufficient pam_facelock.so`, so with the module gone PAM logs a dlopen
# failure, treats the module as failed and — being `sufficient` — falls through
# to pam_unix: the cost is log noise and an auth stack that reads wrong, not a
# lockout. At `required` (a hand-edit facelock never makes) the same stale line
# would lock the service out, which is why the cleanup still matters.
if [ $1 -eq 0 ]; then
    # Abort rpm removal while the module and cleanup binary are still present
    # if any active reference cannot be classified and removed safely.
    facelock pam remove --all || exit $?
    # Kill facelock polkit agent if running (lets the DE's agent take over)
    pkill -f facelock-polkit-agent 2>/dev/null || true
fi

%postun
%systemd_postun_with_restart facelock-daemon.service
if [ $1 -eq 0 ]; then
    echo ""
    echo "facelock uninstalled. User data preserved at:"
    echo "  /etc/facelock/      (keys, setup state, and any package-manager-retained configuration)"
    echo "  /var/lib/facelock/  (face database, ONNX models)"
    echo "  /var/log/facelock/  (audit logs and snapshots)"
    echo ""
    echo "Retained state cleanup is intentionally not automated."
    echo "Cleanup must stay within the fixed roots above, leave configured external paths untouched, and refuse links or mount crossings."
    echo "Filesystem deletion does not securely erase SSDs, snapshots, or backups."
fi

%files -f %{name}.lang
%license LICENSE-MIT LICENSE-APACHE
%doc config/facelock.toml
%{_bindir}/facelock
%{_bindir}/facelock-polkit-agent
%{_libdir}/security/pam_facelock.so
%if %{with bundled_ort}
%{_libdir}/facelock/
%doc %{_docdir}/%{name}/onnxruntime-manifest.json
%doc %{_docdir}/%{name}/onnxruntime-SHA256SUMS
%doc %{_docdir}/%{name}/onnxruntime-PROVENANCE.md
%doc %{_docdir}/%{name}/onnxruntime-ThirdPartyNotices.txt
%doc %{_docdir}/%{name}/onnxruntime-VERSION_NUMBER
%doc %{_docdir}/%{name}/onnxruntime-GIT_COMMIT_ID
%license %{_licensedir}/%{name}/onnxruntime-LICENSE
%endif
%config(noreplace) %{_sysconfdir}/facelock/config.toml
%{_datadir}/facelock/quirks.d/
%{_unitdir}/facelock-daemon.service
%{_tmpfilesdir}/facelock.conf
%{_datadir}/dbus-1/system.d/org.facelock.Daemon.conf
%{_datadir}/dbus-1/system-services/org.facelock.Daemon.service

%changelog
* Mon Mar 10 2026 Facelock Contributors <facelock@example.com> - 0.1.0-1
- Initial package
- Unified binary for CLI, daemon, and oneshot auth
- PAM module with daemon and oneshot modes
- IR camera anti-spoofing with frame variance checks
- ONNX inference with SCRFD + ArcFace models
- D-Bus activation support
