Name: linux-broadcast-next
Version: %{app_version}
Release: 2.%{gpu_series}%{?dist}
Summary: Noise removal for PipeWire microphones on NVIDIA RTX GPUs
License: MIT AND LicenseRef-NVIDIA-Proprietary
URL: https://arzvaak.github.io/linux-broadcast/
ExclusiveArch: x86_64
Requires: pipewire
Requires: wireplumber
Requires: gtk4 >= 4.10
Requires: libadwaita >= 1.4

# NVIDIA libraries are private to the worker and distributed as supplied.
%global __provides_exclude_from ^/usr/lib/linux-broadcast-next/.*
%global __requires_exclude_from ^/usr/lib/linux-broadcast-next/nvidia/.*
%global __os_install_post %{nil}
%global debug_package %{nil}
%global _build_id_links none

%description
Process microphone audio with NVIDIA noise removal, echo removal and Studio
Voice. Includes the AFX runtime and models for the %{gpu_series} generation.

%install
mkdir -p "%{buildroot}"
cp -al "$NEXT_PACKAGE_ROOT/usr" "%{buildroot}/"

%files
/usr/lib/linux-broadcast-next/
/usr/share/applications/io.github.arzvaak.LinuxBroadcastNext.desktop
/usr/share/metainfo/io.github.arzvaak.LinuxBroadcastNext.metainfo.xml
/usr/share/icons/hicolor/128x128/apps/io.github.arzvaak.LinuxBroadcastNext.png
%license /usr/share/licenses/linux-broadcast-next/LICENSE
