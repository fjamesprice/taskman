# Phase 0 spikes 4 and 5

Code: `spikes\xaml-island\` (build and run commands in its README). Screenshots: `spikes\xaml-island\shots\`.

Test machine: Windows 11 25H2 build 26200, i5-13600K, D3D11 default adapter NVIDIA GeForce RTX 5060 Ti, one 1920x1080 display at 100% scaling, DWM refresh rate 10000000/41709 = 239.76 Hz. WinUI 2 framework resolved at runtime: `Microsoft.UI.Xaml.2.8_8.2511.26001.0_x64__8wekyb3d8bbwe`.

## Summary

| Spike | Result |
|---|---|
| 4: XAML island + WinUI 2 NavigationView from Rust | Works with caveats. Everything works except package identity from an unsigned sparse package, which Windows refuses on this build. WinUI 2 was loaded with the Dynamic Dependencies API instead. |
| 5: Direct2D surface inside the XAML tree | Works. 239.8 fps (the display rate), draw p99 2.5 ms for a maximized window. Flyout and ContentDialog render above it. |

Recommendation: keep WinUI 2 via XAML Islands. No reason found to fall back to WinUI 3. The packaging line in the plan has to change, see "Decision for the plan" at the end.

## Spike A (item 4): XAML Islands + WinUI 2

### What works

Screenshots `grid.png` and `textpage.png` show the WinUI 2 NavigationView with its real styling: hamburger button, pane title, selection pill on the selected item, FontIcon icons, an InfoBadge ("3") on Startup apps, Settings in the footer. `textpage.png` also shows a WinUI 2 Expander and ProgressBar. The app follows the system dark theme.

The working sequence, all from Rust:

1. `RoInitialize(RO_INIT_SINGLETHREADED)`.
2. Dynamic dependency on `Microsoft.UI.Xaml.2.8_8wekyb3d8bbwe` (see below).
3. Custom Application: activate `Microsoft.UI.Xaml.XamlTypeInfo.XamlControlsXamlMetaDataProvider`, then `IApplicationFactory::CreateInstance(outer, &inner)` with a hand-written outer COM object. The outer answers IUnknown, IInspectable and IXamlMetadataProvider itself, forwards the three provider methods to the WinUI provider, and forwards every other QueryInterface to the non-delegating inner object. With `--log-lookups` the log shows XAML calling it 85 times at startup, for example `GetXamlTypeByFullName(Microsoft.UI.Xaml.Controls.XamlControlsResources) -> found=true`.
4. `WindowsXamlManager::InitializeForCurrentThread()`.
5. `Application.Resources.MergedDictionaries.Append(XamlControlsResources)`.
6. Win32 top-level window, `DesktopWindowXamlSource`, `IDesktopWindowXamlSourceNative::AttachToWindow`, island HWND resized on WM_SIZE, `IDesktopWindowXamlSourceNative2::PreTranslateMessage` in the message loop.
7. `XamlReader::Load` of `src\shell.xaml` (a `muxc:NavigationView` with 7 NavigationViewItems, plus InfoBar, Expander, ProgressBar), set as the island content.
8. `FindName` by x:Name, `NavigationView.SelectionChanged` handled in Rust (updates a TextBlock and switches between the D2D page and a plain XAML page), `SetSelectedItem` from Rust, `Button.Click` handled in Rust.

Startup timing from the log: `WindowsXamlManager::InitializeForCurrentThread` takes about 500 ms (11 ms to 512 ms), merging XamlControlsResources 5 ms, `XamlReader::Load` and setting content 13 ms. First frame of the D2D grid at about 600 ms.

### What was required

Bindings. The `windows` crate stops at 0.62.2 (the rest of windows-rs is at 0.100.0, but `windows` itself is no longer published), and 0.62.2 contains neither `Windows.UI.Xaml` nor `Windows.Win32.System.WinRT.Xaml` (IDesktopWindowXamlSourceNative). `spikes\xaml-island\gen` runs `windows-bindgen` 0.66.0 (the release that matches windows-core 0.62) over its bundled `Windows.winmd` and `Windows.Win32.winmd` plus `Microsoft.UI.Xaml.winmd` copied from the framework package. It filters about 45 types and uses `--reference windows,skip-root,...` for every other namespace, so the generated XAML methods take and return `windows` crate types (for example `ElementCompositionPreview::SetElementChildVisual` takes `windows::UI::Composition::Visual`). Methods whose parameter types fall outside the filter are skipped automatically. The output is a 3.1 MB `src\bindings.rs`. Pinned: `windows` =0.62.2, `windows-core` =0.62.2, `windows-collections` =0.3.2, `windows-future` =0.3.2, `windows-numerics` =0.3.1, `windows-bindgen` =0.66.0.

Aggregation. windows-rs `#[implement]` has no aggregation support: its generated QueryInterface returns E_NOINTERFACE for any IID not in the list, so it can't forward to the inner Application. The outer is about 200 lines of raw vtable code in `src\xamlapp.rs`. That is a one-time cost; nothing else in the shell needs aggregation unless we subclass XAML controls.

### Problems hit

Package identity from an unsigned sparse package. Three separate blocks on this build:

1. `Add-AppxPackage -Path TaskmanSpike.XamlIsland.msix -ExternalLocation <target\release> -AllowUnsigned` fails with 0x80073D2B. AppXDeployment event 796: "Windows cannot install package TaskmanSpike.XamlIsland because an unsigned package cannot include Executable activations." Removing the `<Applications>` element gives 0x80073D2B again with event 791: "not a valid unsigned package".
2. Registering the loose layout instead (`Add-AppxPackage -Register AppxManifest.xml -ExternalLocation ...`) fails with 0x80073D2D "publisher CN=TaskmanSpike, OID.2.25.311729368913984317654407730594956997722=1 is not in the unsigned namespace". With a plain `CN=TaskmanSpike` publisher it fails with 0x80073CFF "you need either a Windows developer license or a sideloading-enabled system". Developer Mode is off on this machine (`AppModelUnlock` has no values).
3. An exe whose embedded manifest has `<msix publisher="CN=TaskmanSpike, OID.2.25.311729368913984317654407730594956997722=1" .../>` does not start at all: "side-by-side configuration is incorrect", SideBySide event "The msix publisher must be valid according to MSIX packaging rules." I tried variants: `OID.2.25.1=1` and `OID.1.2.3=1` load, the real OID with its 39-digit arc fails with or without the space, quoted, or lowercase `oid.`. So the SxS parser rejects the exact publisher that unsigned packages require.

The sparse route therefore needs either a trusted signature (a code-signing certificate, or a test certificate in the trusted store for development) or Developer Mode. Per the instructions I stopped there: no certificate was installed and Developer Mode was not changed. The manifests and `pkg\register.ps1` are kept for when one of those is available.

Fix that worked: Dynamic Dependencies. The unpackaged exe calls `TryCreatePackageDependency(NULL, "Microsoft.UI.Xaml.2.8_8wekyb3d8bbwe", 8.2501.31001.0, X64, PackageDependencyLifetimeKind_Process, ...)` and `AddPackageDependency` (kernelbase, Windows 11). After that, `RoActivateInstance` finds the `Microsoft.UI.Xaml.*` classes through the process package graph; no reg-free WinRT manifest entries were needed.

Theme resources for an unpackaged process. With the dependency added, `XamlControlsResources` failed: 0x80004005 "Cannot locate resource from 'ms-appx://Microsoft.UI.Xaml.2.8/Microsoft.UI.Xaml/Themes/21h1_themeresources.xaml'." MRT in an unpackaged process reads only `<exe dir>\resources.pri`, and WinUI 2 embeds its theme XAML in the framework's `resources.pri` (10.6 MB). Copying that file next to the exe fixed it. The spike does the copy at startup, using `GetPackagePathByFullName` on the resolved framework and comparing file sizes.

### Caveats of the dynamic-dependency route

- The copied `resources.pri` has to match the framework version that `AddPackageDependency` resolves, and the framework is serviced through the Store. The spike re-copies it at startup, which needs a writable exe folder. An installed product would need the installer, or a build-time PRI merge with makepri, to handle this. Not tested: merging our own PRI resources with the framework's, and WinUI assets that are loose files rather than PRI entries (`Microsoft.UI.Xaml\Assets\NoiseAsset_256x256.png`, used by acrylic).
- The Microsoft.UI.Xaml.2.8 framework has to be installed. It is here (Store apps pull it in); on a clean machine the installer would add the Microsoft-signed framework package, which needs no Developer Mode.
- The process has no package identity, so identity-only APIs are unavailable. Nothing in the spike needed one.
- Needs Windows 11 (the Mdd API is in kernelbase from build 22000). The plan targets 25H2 anyway.

## Spike B (item 5): Direct2D inside the XAML tree

Result: works.

Chain: `D3D11CreateDevice` (BGRA support) -> `ID2D1Factory1::CreateDevice` -> `ICompositorInterop::CreateGraphicsDevice` on the island's own compositor (`ElementCompositionPreview::GetElementVisual(GridHost).Compositor()`) -> `CreateDrawingSurface` (B8G8R8A8, premultiplied, sized in physical pixels from `XamlRoot.RasterizationScale`) -> `CompositionSurfaceBrush` -> `SpriteVisual` -> `ElementCompositionPreview::SetElementChildVisual(GridHost)`. On every `CompositionTarget::Rendering` callback the scroll offset advances by 240 DIP/s and the visible rows of a 500-row, 8-column grid are redrawn: header, alternating row shading, DirectWrite text with left- and right-aligned formats, heat-map tint on CPU (changing values) and the other resource columns. Each cell's text is formatted with `format!` per frame.

### Frame times

"Interval" is the time between Rendering callbacks; "draw" is BeginDraw to EndDraw on the UI thread. Each report covers 600 frames after skipping the first 60.

| Case | Surface | Interval avg / p99 / max (ms) | Draw avg / p99 / max (ms) |
|---|---|---|---|
| Normal window | 863x632 px | 4.17 / 4.29 / 5.68 | 1.44 / 1.84 / 2.53 |
| Normal window, run 2 | 863x632 px | 4.17 / 4.31 / 4.51 | 1.38 / 1.61 / 1.74 |
| Maximized | 1699x960 px | 4.17 / 4.29 / 4.98 | 2.19 / 2.43 / 2.51 |
| Flyout open | 863x632 px | 4.18 / 4.30 / 13.77 | 1.43 / 1.76 / 2.22 |
| ContentDialog open | 863x632 px | 4.18 / 4.44 / 8.59 | 1.47 / 1.87 / 2.59 |
| Slow outlier run, maximized | 1699x960 px | 6.18 / 7.12 / 8.48 | 5.42 / 6.15 / 7.65 |

No frame over 25 ms in any report. The single max values of 13.77 ms and 8.59 ms are the frames where the flyout and dialog opened. The outlier run (second report of one run, 162 fps) did not reproduce on two reruns and I didn't find the cause; even there the worst draw is under half of a 16.7 ms frame.

Limits of the measurement: the display runs at 240 Hz, so 60 fps is met with a wide margin, but nothing was measured on a 60 Hz display, an integrated GPU, or at 150%/200% scaling. The interval is UI-thread cadence and the draw time is CPU-side; GPU completion and DWM presentation were not measured. The drawing code is naive (no glyph or layout caching), so there is headroom.

### Flyout and dialog over the D2D visual

`flyout.png`: a XAML Flyout containing a WinUI 2 InfoBar, opened with `FlyoutBase::ShowAt`, draws above the grid. `dialog.png`: a ContentDialog (with `XamlRoot` set, required in islands) draws above the grid and its smoke layer dims it. This confirms the design reason for drawing into the XAML tree instead of a child HWND.

### Not covered

WM_DPICHANGED handling, D3D device-lost recovery, theme-aware colors in the grid (it is always light, which shows in the dark-theme screenshots), keyboard focus into the island (PreTranslateMessage is wired but Tab navigation was not tested), and the light Win32 title bar above dark content.

## Decision for the plan

- Shell: keep system XAML + WinUI 2 via XAML Islands. Every piece the plan relies on works from Rust: custom Application with metadata provider, XamlControlsResources, `XamlReader::Load` with `muxc:` controls, x:Name lookup, Rust event handlers, and D2D content in the same tree with popups above it.
- Packaging: the "sparse MSIX package" line under "What cannot be identical" and in phase 8 assumes an unsigned sparse package can work for development. On build 26200 it can't. Pick one:
  1. Unpackaged exe + Dynamic Dependencies + `resources.pri` copied from the framework (what the spike runs today). No signing, no Developer Mode; needs the PRI handling described above.
  2. Sparse package signed with a real code-signing certificate for release, with Developer Mode and loose-layout registration for development. Gives package identity, and MRT should then read the framework PRI through the package graph, though that part is untested.
- Bindings: decide in phase 1 setup whether to stay on `windows` 0.62.2 + generated XAML bindings (what the spike does) or move fully to windows-bindgen 0.100 and generate every binding, since `windows` itself is no longer updated.

## Left on the system

No package is registered (every registration attempt failed, and `Get-AppxPackage TaskmanSpike*` is empty). No certificate was installed and no system setting was changed. The dynamic dependency has process lifetime and goes away when the exe exits. No spike process is running. The only files written outside `spikes\` are test copies of the exe in the session's temp scratchpad. Inside the spike folder, `target\release\resources.pri` is the framework PRI copy made at startup.
