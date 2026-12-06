Name: assetcraft
Version: %{assetcraft_version}
Release: 1
Summary: Organize and preview creative assets
License: Apache-2.0
URL: https://github.com/Carbocode/AssetCraft
Requires: /usr/bin/gio
Requires: /usr/bin/mv
Requires: vulkan-loader
Requires: libxkbcommon
Requires: libxkbcommon-x11
Requires: libwayland-client.so.0()(64bit)
Requires: libX11.so.6()(64bit)
Requires: libXcursor.so.1()(64bit)
Requires: libXi.so.6()(64bit)
Requires: libXrandr.so.2()(64bit)

%description
AssetCraft desktop app and command-line tools for managing creative assets.

%install
cp -a "%{assetcraft_payload}/." "%{buildroot}/"
mkdir -p "%{buildroot}%{_datadir}/licenses"
mv "%{buildroot}%{_datadir}/doc/assetcraft" "%{buildroot}%{_datadir}/licenses/assetcraft"

%files
%{_bindir}/assetcraft-cli
%{_bindir}/assetcraft-desktop
%{_datadir}/applications/assetcraft.desktop
%{_datadir}/icons/hicolor/512x512/apps/assetcraft.png
%dir %{_datadir}/licenses/assetcraft
%license %{_datadir}/licenses/assetcraft/LICENSE
%license %{_datadir}/licenses/assetcraft/NOTICE
%license %{_datadir}/licenses/assetcraft/ATTRIBUTION.md
