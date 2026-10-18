# Plan: Task Manager rewritten in Rust

Goal: a Rust program that looks, behaves and reports numbers the same way as `Taskmgr.exe` 10.0.26100.8972 (Windows 11 25H2), based on the findings in `TASKMGR_RE.md`.

"Exactly" here means three testable things:

1. Numeric parity: every column and graph agrees with the real Task Manager sampled at the same moment, within a stated tolerance.
2. Visual parity: screenshots match the real app at 100/150/200% scaling, in light, dark and high contrast, closely enough that a side-by-side diff shows only anti-aliasing noise.
3. Behavioral parity: every command (End task, Efficiency mode, Restart, priority, affinity, dumps, service control, startup enable/disable, and so on) has the same effect on the system, checked by querying the system afterwards.

On top of those three, the clone must be better than the original in two ways:

4. Performance: lower CPU time per refresh, lower memory, faster startup to first painted frame, and no UI stalls, each measured against the real Task Manager on the same machine by `tm-parity perf` (added in phase 1). A regression against the original fails the build.
5. Fewer bugs: bugs found in the original are fixed in the clone (see "Ground rules").

The plan builds a test harness for all of these before writing UI code, because without it "exact" and "better" can't be measured.

## Ground rules

- Exact copy. Any open question about appearance, behavior or numbers is settled the same way: do whatever it takes to make the clone exactly like the original. Don't stop to ask; pick the option closest to the original, note it in the relevant phase notes, and continue.
- No paid certificate. Nothing in the plan may depend on buying a code-signing certificate. Where signing would help, use an unsigned or free route.
- Fix bugs along the way, in the clone and in the original. Every bug of the original that the clone fixes, and that changes something visible, goes in the "Known bugs in the original" table below with the original behavior, the fix, and how `tm-parity` accounts for it (an expected difference instead of a parity failure). A fix must not change anything else: same layout, same strings, same units and formatting.
- Not every oddity is a bug. Conventions the user would expect to stay the same are kept: binary units labelled "MB" and "Mbps", heat-map levels, column widths, error dialogs. A behavior counts as a bug when the number shown is wrong for what its label says, or when the app crashes, hangs, leaks or loses data.

## Known bugs in the original

Found during phase 0. Each one gets confirmed against the real app with the parity harness in phase 1 before it is fixed.

| Bug | Original behavior | Clone behavior | Source |
|---|---|---|---|
| Disk rate at the 500 ms refresh rate (to confirm: the harness could not switch the XAML UI to 500 ms) | Byte delta is divided by elapsed time rounded to whole seconds, minimum 1, so at 500 ms the Disk column shows half the real rate | Divide by the actual elapsed time | `taskmgr-exe.md` Q2 |
| Network rate per refresh (to confirm; needs a network load test) | SRUM data arrives once per second whatever the refresh rate; the rate is bytes since the last SRUM-carrying cycle divided by that cycle's rounded seconds, so at 1 s a cycle with zero or two callbacks shows the old value or double | Divide by the time between SRUM snapshots | `taskmgr-exe.md` Q3, section 11 |
| "System interrupts" CPU leaves out DPC time (observed in code) | `CalculateTotalDpcIsrTimeTicks` returns only the interrupt-time delta | DPC + interrupt time, clamped to elapsed time | `datalayer-cpu.md` |
| "System interrupts" shows 0% CPU when feature 57159351 is off (confirmed: 0% on every tick in all three runs while the clone measured 0.6-1.0%) | No PID 1 entry is created, so the row has no CPU value, and the CPU header total leaves out DPC/ISR time | Always compute the row from PCW DPC + interrupt time; the header total includes it | `taskmgr-exe.md` Q1, section 12 |
| System process disk at 500 ms and 4 s (inferred, to confirm) | PID 4 gets `physical disk bytes/s - file-system bytes of the interval`, which mixes per-second and per-interval units, so System's Disk value is too high at 500 ms and usually 0 at 4 s | Both terms per second over the same interval | `taskmgr-exe.md` 2.3 |
| Live system theme change (observed in phase 2) | Switching Windows between light and dark while Task Manager runs leaves it half-switched: light command bar over a dark grid and title bar, and the reverse after switching back | Every part (XAML, grid, charts, caption, DWM dark attribute) follows WM_SETTINGCHANGE "ImmersiveColorSet" | `taskmgr-exe.md` 13 |
| Blurry after a display scale change (observed in phase 2) | The manifest declares only `<dpiAware>true</dpiAware>` (system DPI aware) and the process sets no other awareness, so on a monitor whose scale differs from the sign-in scale, or after changing the scale, Windows bitmap-stretches the window: blurred text, frames scaled from the 100 % ones | Per-monitor V2: renders natively at every scale and follows WM_DPICHANGED | Screenshot parity is only compared at the sign-in scale |
| `taskmgr /startup` while Task Manager is open (observed in phase 2) | The second instance sends 0x4D3 with WPARAM 3; the running one switches its list to Startup apps but leaves the navigation selection and the command bar (title and buttons) on the previous page | The navigation selection, command bar and content all switch to Startup apps | Not covered by tm-parity (shell behavior) |
| Header focus leftovers (observed in phase 3 and its follow-up) | A header item that loses the focus to a press keeps its white border, with its label 1 px in, until the list is rebuilt; an item that had the focus before shows the border again when pressed, on its drag ghost too | Only the focused item is drawn boxed or filled | Not covered by tm-parity (screenshots) |
| Cell names in UI Automation (observed in the phase 3 follow-up) | Narrator re-reads the focused group row on every refresh (each refresh resets every group row's name with two name-change events), reads each focused cell twice, and a row keeps its cell name after the focus leaves it (a child row read later as "Name, Discord") | The name changes only when the focus moves between a row and its cells, with one event | Not covered by tm-parity (Narrator speech recap) |
| CPU utility weight of System interrupts when 57159351 is on (inferred; can't be checked on this machine) | The PID 1 term in the utility sum is a per-processor average while process terms are summed over processors | Scale the PID 1 term by the logical processor count | `datalayer-cpu.md`, phase 1 section |

Dropped after the harness runs: "Details rows in UI Automation" (phase 3 read the Details list with the .NET UI Automation client, which skips the list's proxy; native UI Automation shows the original's rows, the same ListItems the clone has), handle growth (fresh instances held 1,254-1,291 handles with no growth over three 60 s runs; the 13-day instance's 13,899 handles were not reproduced), the Details older-layout column mask (the stored old-layout mask showed the correct eight default columns), and Memory "In use"/"Available" from different sources (the two sources agreed exactly in the sample checked, so the difference is not visible at the displayed precision).

## What cannot be identical

These differences are structural. The plan works around them but can't remove them.

- Silent elevation. The real manifest has `asInvoker` plus `autoElevate=true`. Windows only honors `autoElevate` for Microsoft-signed binaries in protected locations. The clone starts unelevated. Like the original, it shows "Run as administrator" / "Administrator mode" in the pane only with feature 46471475 and Administrator Protection on (phase 3); otherwise there is no in-app way to elevate in either.
- Ctrl+Shift+Esc and Ctrl+Alt+Del launch `Taskmgr.exe`. The clone can take these over the same way Process Explorer does, through the `Image File Execution Options\taskmgr.exe\Debugger` registry value. The real binary reads that value too (the string `Debugger` is in it), so this path is supported.
- WinUI 2 framework access. Task Manager attaches the inbox `Microsoft.UI.Xaml.CBS` framework package with an internal API (`AddDependencyToProcessPackageGraph`). The clone attaches the same CBS package through the public Dynamic Dependencies API from an unpackaged exe (phase 2; works on build 26200), and falls back to the Store `Microsoft.UI.Xaml.2.8` framework where CBS is missing. A sparse MSIX package would need a paid certificate, so it is ruled out. Same controls and visuals, different loading mechanism.
- Undocumented APIs. Several data sources are internal (PCW queries in `api-ms-win-core-pcw`, `srumapi.dll` real-time stats, `NtSystemDebugControl` for live kernel dumps, `WinStation*`). They work today but can change in any Windows update. Each one sits behind a trait with a documented fallback (PDH, ETW or public APIs) so a break shows up as a test failure, not a crash.
- Microsoft's assets. The icons, PNGs, compiled XAML and string tables are Microsoft's copyrighted material. Using them locally for reference is fine. If the clone is ever distributed, it needs its own icon set and its own string files. The plan keeps all UI text and assets in one resource crate so they can be swapped out.

## Architecture

The real app is a hybrid: a XAML Islands shell (navigation, command bars, dialogs, settings) around content drawn by the old DirectUI engine (the process grid, the performance graphs). The clone keeps the same split, because it's the cheapest way to match both halves visually:

- Shell: system XAML (`Windows.UI.Xaml`) hosted in a Win32 window with `DesktopWindowXamlSource`, plus WinUI 2 controls (NavigationView, Expander, InfoBadge, ItemsRepeater). XAML is written as `.xaml` source files, embedded with `include_str!`, loaded at runtime with `XamlReader::Load`, and wired to Rust by `x:Name`. Rust has no XAML compiler, so `x:Bind` isn't available. View models implement `INotifyPropertyChanged` with `windows-rs` `#[implement]`, and bindings use `{Binding}`.
- Content: the grid and the charts are drawn with Direct2D/DirectWrite into composition surfaces (`ICompositionDrawingSurfaceInterop`) placed in the XAML tree with `ElementCompositionPreview::SetElementChildVisual`. The real app hosts a separate DirectUI HWND (`DataGridNativeHWNDHost`) instead. Drawing into the XAML tree avoids the airspace problem, where flyouts and dialogs disappear behind a child HWND; the real app needs extra workarounds for that (`FilterControlGlassWindow`). The pixels are the same either way.

### Cargo workspace

| Crate | Replaces in the original | Contents |
|---|---|---|
| `tm-sys` | ntdll/pcw/srum/winsta imports | Raw FFI for undocumented APIs (`#[link(kind = "raw-dylib")]`), struct layouts (`SYSTEM_PROCESS_INFORMATION`, `DISK_PERFORMANCE`, PCW buffers), with layout tests |
| `tm-data` | `Wdc*Monitor`, `CRUM*Helper`, `AdapterUtilization`, TaskManagerDataLayer.dll | Collectors, sampling scheduler, 60-sample history rings, CPU/disk/network/GPU/NPU math |
| `tm-model` | `Entities`, `DataUnits`, aggregation managers, `TmListSorter` | Process tree, Apps / Background / Windows processes grouping, Edge and WebView2 grouping, filter, sort, column catalog |
| `tm-actions` | `TmEndTaskHandler`, `EcoMode`, affinity, dumps, service and startup control | Every command, each returning a typed result the UI turns into the same error dialogs |
| `tm-settings` | `PersistentSettings`, `RunTimeSettings` | `settings.json` with the same schema (serde), defaults, policy checks (`DisableTaskMgr`) |
| `tm-res` | `.mui`, `.mun`, `.pri` | Strings, icons, XAML sources, theme brushes |
| `tm-grid` | `WdcListView`, `TmScrollViewer`, `TmRow*`, `TmColHeader*` | Virtualized tree grid in Direct2D, heat-map cell shading, column resize/reorder/sort, keyboard, UI Automation Grid/Table providers |
| `tm-charts` | `WdcChart` + `CHARTV.dll`, `Atm*View`, `CpuHeatMap` | Line/area charts, per-core grid, memory composition bar, sidebar sparklines |
| `tm-shell` | `XamlHost`, `XamlApp`, `WindowManager`, `FocusManager`, page and dialog view models | Island hosting, navigation, command bars, filter box, dialogs, Settings page |
| `tm-app` | `wWinMain`, `SingleInstance`, `TmSysTrayIcon`, `TmPowerSettings` | Entry point, argument parsing, single instance, tray icon, accelerators, power and occlusion throttling |
| `tm-parity` | (new) | Test harness: reads the real Task Manager over UI Automation, screenshot diffing, action checks |

Crates: `windows` (pinned once at setup), `serde`/`serde_json`, `thiserror`, `tracing`, and `uiautomation` for the harness. No GUI framework crates.

## Data sources to reproduce

From `TASKMGR_RE.md` and the phase 0 notes in `re\phase0-notes\`. "Known" means the formula was read from decompiled code. Phase 0 closed every "To confirm" row; what's left are the smaller unknowns listed at the end of each notes file, which the parity harness should settle.

| Metric | Source in the original | Status | Notes |
|---|---|---|---|
| Process list | `NtQuerySystemInformation(5)`, which on build 26200 also returns the 0x170-byte `SYSTEM_PROCESS_INFORMATION_EXTENSION` after the thread records | Known | `datalayer.md` §1 |
| Per-process CPU, feature 59416109 off (this machine) | TaskManagerDataLayer `CpuDataSource`: `CpuUtilization = (Δ(kernel+user) / Δt) / logical CPUs x 100`, 100 ns units; Taskmgr.exe copies it, it does not compute CPU itself | Known | `datalayer-cpu.md`, `taskmgr-exe.md` Q1 |
| Per-process CPU, feature 59416109 on | DataLayer `RUMHelpers::CPU::ComputeUtilization`: share of total CPU time from `SystemProcessorPerformanceInformation` | Known | `datalayer-cpu.md` "New path" |
| Details "CPU utility" and Cycle columns | `CpuUtility` (scaled by PCW "% Processor Utility"); `CALC_PROCESSOR_CYCLE` from cycle deltas over TSC | Known | `taskmgr-exe.md` Q1 |
| System CPU (Performance page) | PCW "Processor Information" `_Total`: Utilization = 100 - counter 0 idle %, Speed = Δcounter 33 / Δcounter 34; tray uses counters 26/27 | Known | `taskmgr-exe.md` Q1, `pcw.md` |
| Suspended status | First thread's WaitReason | Known | |
| Per-process disk | SPI extension `BytesRead + BytesWritten` delta over elapsed time rounded to whole seconds (minimum 1), in MiB/s. "FileSystem Disk Activity" only adjusts the System process | Known | `taskmgr-exe.md` Q2 |
| Per-process network | SRUM real-time stats (`SruRegisterRealTimeStats`), fields 3/4 bytes, 6 PID; Mbps = bytes per rounded second x 8 / 2^20 | Known | `taskmgr-exe.md` Q3 |
| Disk graphs | `IOCTL_DISK_PERFORMANCE`; active time = (1 - idle delta / time delta) x 100 | Known | |
| Network graphs | `GetIfEntry2`, `GetAdaptersAddresses`, NSI, WLAN API; 60-slot history | Known source | |
| Memory | SPI classes 182, 79, 109 and 2, SMBIOS type 17; no Memory PCW set (only the Hyper-V dynamic memory set on VMs) | Known | `datalayer.md` §4 |
| Per-process memory | Processes: private working set in MiB, 0 for suspended UWP; Details: same in KB | Known | `taskmgr-exe.md` Q4 |
| GPU | PDH "GPU Engine" / "GPU Local Adapter Memory", or DXCore; `D3DKMTQueryAdapterInfo` | Known source | |
| NPU | Max engine % over NPU adapters (minimum 1%), dedicated and shared memory in KB | Known | `taskmgr-exe.md` Q9 |
| Power usage / trend | clamp(logical x cpu + disk x 0.1 + (gpu + npu) x 0.1, 0, 100); thresholds 10/30/60/90 | Known (trend divisor open) | `taskmgr-exe.md` Q9 |
| App history | SRUM via `srumapi.dll`, classes 0 network, 1 CPU, 2 notifications | Known (CPU field units open) | `taskmgr-exe.md` Q9 |
| Startup apps and impact | Run keys, Startup folders, packaged startup tasks, `StartupApproved`; impact from `%WINDIR%\system32\WDI\LogFiles\StartupInfo\<SID>_StartupInfo<n>.xml`: High if CPU > 1000 ms or disk > 3 MB, Low if CPU < 300 ms and disk < 0.292 MB | Known | `taskmgr-exe.md` Q9 |
| Grouping (Apps / Background / Windows processes) | DataLayer Semantic aggregation policy plus Taskmgr's `TmSpecialProcesses` path tables and critical-process test | Known | `datalayer.md` §2, `taskmgr-exe.md` Q5 |
| Users | WTS APIs | Known | |
| Services | SCM plus `SubscribeServiceChangeNotifications` | Known | |
| Refresh rate | 500 ms / 1 s / 4 s / paused | Known | |

WIL feature flags decide several of these paths (59416109 CPU path, 57159351 PID 1 "System interrupts" entry, 56966776 NPU column set, 62425389 aggregation precedence). Their state differs between machines and changes with servicing, so `tm-data` reads them at startup with `RtlQueryFeatureConfiguration` and picks the same path the real app would.

## Phases

Estimates assume one experienced Windows and Rust developer, full time. They are rough; phase 0 will tighten them.

### Phase 0: finish the reverse engineering and de-risk (3-4 weeks)

1. Decompile `TaskManagerDataLayer.dll` (PDB already downloaded): process snapshot, CPU utility math, aggregation (`AncestryAggregationManager`, `SemanticAggregationManager`).
2. Close the open questions in `TASKMGR_RE.md`: disk column source, SRUM network callback, End task window path, numeric entry-point arguments, Home page and `IsRejuvenatedViewEnabled` gating.
3. Write the column catalog: every `TmCol*` id, its header string, units, formatting (decimal places, KB/MB/GB thresholds, "0%" vs blank), heat-map thresholds and default visibility per tab. Source: decompiled `GetColumnEnumString`/formatting code plus screenshots.
4. Spike, the riskiest item in the whole plan: a Rust exe hosting a XAML island that loads a `NavigationView` from WinUI 2 via `XamlReader::Load`, with a custom `Application` that merges `XamlControlsResources` and an `IXamlMetadataProvider`, running from a sparse MSIX package (done: sparse packaging failed, Dynamic Dependencies worked). If this fails, the fallback is WinUI 3 (Windows App SDK) for the shell, which looks nearly the same; decide before phase 2.
5. Spike: Direct2D drawing into a composition surface inside the island, at 60 fps scrolling with 500 rows.

Exit: no "To confirm" rows left in the table above, both spikes working.

Status (2026-10-15): done. Results:

- Items 1-2: `re\phase0-notes\datalayer.md`, `datalayer-cpu.md`, `taskmgr-exe.md`, `pcw.md`. The data source table above is updated.
- Item 3: `re\phase0-notes\columns.md` and `columns.json`, 110 columns across six tabs, generated from the binary's default settings tables by `re\scripts\columns\gen_columns.py` so it can be regenerated after a Task Manager update. Section 6 of `columns.md` lists ten details that need a screenshot check.
- Items 4-5: `spikes\SPIKES.md`, code in `spikes\xaml-island\`. WinUI 2 `NavigationView` in a XAML island from Rust works; the Direct2D grid inside the island draws in 1.4-2.2 ms per frame (4.17 ms average, 4.29 ms p99 frame interval on a 240 Hz display), and flyouts and dialogs draw above it. Decision: keep WinUI 2, no WinUI 3 fallback.

Changes to later phases that came out of phase 0:

- Packaging: an unsigned sparse package can't give the exe identity on build 26200 (0x80073D2B, and the loader rejects the unsigned-publisher OID). The spike runs unpackaged and loads WinUI 2.8 with the Dynamic Dependencies API, copying the framework's `resources.pri` next to the exe. A sparse package needs a real code-signing certificate, which the ground rules exclude, so the clone ships unpackaged.
- Bindings: `windows` 0.62.2 has no `Windows.UI.Xaml`; the spike generates them with windows-bindgen 0.66.0 (`spikes\xaml-island\gen\`). The custom `Application` is a hand-written COM aggregate because `#[implement]` can't forward unknown interfaces.
- Parity harness: on a machine where the user is a split-token admin, Taskmgr.exe auto-elevates, and an unelevated UI Automation client sees only its HWNDs. `tm-parity` must run elevated.
- First parity check: with feature 57159351 off, the "System interrupts" row probably shows 0% CPU (inferred).

### Phase 1: data layer and parity harness (6-8 weeks)

1. `tm-sys` bindings with struct layout tests against known offsets.
2. `tm-data` collectors for every row of the table, on a background sampling thread driven by the refresh rate, publishing immutable snapshots.
3. `tm-model` tree, grouping and filtering.
4. A `tmcli` binary that prints the Processes, Details and Performance numbers as JSON.
5. `tm-parity numbers`: runs elevated (Task Manager auto-elevates, and an unelevated UI Automation client can't see its grid), starts the real Task Manager, reads its grid over UI Automation (its DirectUI rows expose Grid/Table patterns), runs `tmcli` at the same refresh tick, and reports per-cell differences. Differences listed in "Known bugs in the original" are reported separately as expected.
6. Confirm or drop each "to confirm" row in "Known bugs in the original" with the harness, and add any new bugs it finds.
7. `tm-parity perf`: measures CPU time per refresh, private working set, handle and thread counts, and startup time to first painted frame, for the real Task Manager and the clone on the same machine and refresh rate. Record the original's numbers as the baseline the clone must beat.

Exit: parity report within tolerance (for example CPU within 1 point per process, memory exact to the displayed unit) for all Processes and Details columns on two machines (one Intel hybrid, one AMD; one with a discrete GPU), with every remaining difference either fixed or listed as a known bug of the original; `tmcli` beats the original's data collection cost in `tm-parity perf`.

Status (2026-10-16, closed at the user's request; exit criterion partly met, see below). Read this first when picking up phase 1 or phase 2.

- Done: git repo (commits per work item). Cargo workspace with `tm-sys`, `tm-settings`, `tm-data`, `tm-model`, `tmcli`, `tm-parity`; `windows` pinned to =0.62.2 for the whole workspace. Rust is in `%USERPROFILE%\.cargo\bin`; build with `cargo build --release`.
- Items 1-4 are written and run unelevated: `target\release\tmcli.exe` prints Processes, Details and Performance JSON (`tmcli --help`). Collection costs about 7 ms of wall time per sample (`phases_us` in the JSON shows where); the running Task Manager spends 45-70 ms of CPU per tick.
- Item 5 (`tm-parity`) ran once elevated (`parity-out\20261016-005513`). Findings went into `taskmgr-exe.md` section 12 and the clone; on that capture, re-rendered with the current code, Processes Name is 426/427, Status 427/427, Memory 426/427, CPU/Disk/Network within tolerance except Task Manager's own row. That run had two harness faults, both fixed: the Details/column masks were above 2^53 so Task Manager ignored the whole patched settings.json (4 s run captured nothing, extra columns absent), and Details was read through the slow MSAA proxy (now `LVM_GETITEMTEXTW`). `tm-parity compare <dir>` re-renders old captures with current code without elevation.
- Perf baseline from that run (1 s, 60 s window): Task Manager 57.2 ms CPU per refresh, 93 MB private working set, 1,268 handles, 47 threads, window after ~600 ms, populated grid after ~840 ms. tmcli 14.5 ms, 9.1 MB, 582 handles, 8 threads, first full snapshot after ~290 ms.
- Second and third elevated runs (`parity-out\20261016-030129`, `parity-out\20261016-033743`): fixed a BOM in the patched settings.json that made Task Manager ignore it, an expand-all that opened the window's System menu, and a restore hole on error paths (the user's original settings.json was restored from the first run's backup). Details (8 default columns) and the extra Processes columns (Type, Publisher, PID, Process name) now match offline except a handful of documented cells (`taskmgr-exe.md` 12.1). The harness can't change the XAML UI's refresh rate, so the 4 s capture with all 56 Details columns and the 500 ms disk check were not made.
- Parity on the last 1 s capture, re-rendered offline with the current code (426 Processes rows): Name 425, PID 394/394, Process name 426, Publisher 424, Type 422, Status 426, Memory 410 exact + 11 within tolerance, CPU 402 + 21, Disk 409 + 13, Network 424 + 2; header totals match; window/service child rows 164/165.
- Perf baseline (1 s refresh, 60 s, Processes page, three runs): Task Manager 57.2 / 80.3 / 103.8 ms CPU per refresh, 93-96 MB private working set, 1,268-1,277 handles, 47 threads, window after 431-722 ms and a populated grid after 682-972 ms. tmcli 14.0-14.5 ms CPU per refresh, 9.1-10.8 MB, 582-756 handles, 8-9 threads, first full snapshot after ~290 ms. tmcli has no UI, so this compares data collection only.
- Phase 1 is being closed at the user's request so phase 2 (a working app) can start. Open: Details with all 56 columns, the 500 ms disk check and network load test (both need a way to set the XAML UI's update speed, probably through the Settings page over UI Automation), the second machine.
- Not implemented: Operating system context and Enterprise context columns, NPU (no NPU here), Edge tab titles from the work-unit API, Edge/WebView2 work-unit grouping (62425389 off here).
- Notes corrections from this phase are in a "Phase 1" section at the end of `pcw.md`, `datalayer.md`, `datalayer-cpu.md` and `taskmgr-exe.md`.
- REA/Ghidra times out on Taskmgr.exe (330 s limit). Use the persistent headless project instead: `re\scripts\decompile.sh OUT.txt <name or 0xaddr>...` (project in `re\ghidra-project`, gitignored; rebuild with the command in `re\ghidra-project\import.log`'s header: `analyzeHeadless ... -import Taskmgr.exe -preScript ApplySymbols.java re\Taskmgr.exe.symbols.txt`). TaskManagerDataLayer.dll still decompiles in REA.
- Pending, not blocking: the second machine (AMD, or Intel hybrid with a discrete GPU) for the two-machine part of the exit criterion.

### Phase 2: shell (4-6 weeks)

Window with Mica and the custom title bar, NavigationView with the nine entries and footer items (Run as administrator / Administrator mode), command bars per page, filter box with the search hotkey, empty-list states, theme switching (system/light/dark) and high contrast, persisted window position and size. XAML sources are re-authored from the string tables in `re\xbf-string-tables.txt` and screenshots.

Exit: screenshot diff of every page's shell area within threshold at three DPI settings and three themes.

Status (2026-10-16): closed. What was left open moves to phase 3 (list at the end of this section).

- Build: `cargo build --release`; run `target\release\taskman.exe` (unpackaged; copies the WinUI framework's `resources.pri` next to itself on first run). Log: `target\release\taskman.log` (`STARTUP first_frame_ms=... populated_ms=...`). Clone-only flags: `--exit-after S`, `--log PATH`, `--settings PATH`. Screenshots: `re\scripts\shot-clone.sh OUT.png [WAIT]` (clone), `re\scripts\shot-window.ps1 -Process Taskmgr -Out ...` (real app; works unelevated), `re\scripts\set-theme.ps1 -Light|-Dark` (switches the system app theme and broadcasts it).
- New crates: `tm-xaml` (Windows.UI.Xaml + WinUI 2 + island interop bindings generated by windows-bindgen 0.66.0 in build.rs into OUT_DIR; add types to its FILTER list when a method is missing, the skipped-method list is in OUT_DIR\skipped.txt), `tm-res` (en-US string table generated by `strings\gen.py` from the XAML and MUI string dumps, XAML sources with `@{Key}` placeholders), `tm-shell` (window, island, XAML app aggregate, Dynamic Dependencies, view-model property bag for `{Binding}`, theme, Direct2D grid and Performance page, data pump), `tm-app` (`taskman.exe`: arguments as in `taskmgr-exe.md` 7, single instance with its own mutex and the 0x4D3 activation message).
- Work item 1 (crates) done. Work item 2 (window) mostly done: custom title bar with XAML caption buttons (hit-tested as HTMIN/HTMAX/HTCLOSE so snap layouts work), filter box with Ctrl+F placed by the original's formula, NavigationView with the seven pages and the Run as administrator / Administrator mode footer, Settings page, per-page command bars (glyphs and strings from the XBF tables), empty-list state, theme following (system/light/dark, high contrast), FullPosition persisted in `%LOCALAPPDATA%\taskman\settings.json`. Decision: no Mica, because the original sets no backdrop (`taskmgr-exe.md` 13).
- Work item 3 (live data) done: tm-data's Sampler plus a model thread that builds the views and posts WM_APP+1; Settings > Real time update speed (High/Normal/Low/Paused) drives the sampler. The original has no View > Update speed menu in the XAML UI; the setting lives on the Settings page, so the clone does the same. F5 refreshes now (original accelerator table).
- WinUI framework: the clone attaches `Microsoft.UI.Xaml.CBS` (the inbox framework the real Task Manager uses) through Dynamic Dependencies and copies its 2.1 MB resources.pri; the Store 2.8 framework is the fallback (`TM_WINUI_STORE=1` forces it). With the 10.6 MB 2.8 PRI, MRT spent ~450 ms of the UI thread walking its index at XAML start-up (found with the built-in sampler, `TM_PROFILE_STARTUP=<file>` plus `re\scripts\symbolize.py`). Rebuilding a trimmed 2.8 PRI with makepri was tried (`crates\tm-shell\pri\make-trimmed-pri.ps1`) and abandoned: any PRI whose primary map is named Microsoft.UI.Xaml.2.8 but differs from the framework's own makes XAML start-up fail fast (0xC0000421).
- Title bar hit-testing uses glass child windows like the original; subclassing the island's windows broke its UI Automation tree. XAML elements are reachable over UI Automation by their x:Name (`re\scripts\uia.ps1` drives the clone that way; synthetic input is blocked while an elevated window such as the real Task Manager is in the foreground).
- The first snapshot needs ~150-190 ms: static process info is queried on 4 threads and the GPU query is opened at the second sample. Views are built on the sampler thread; icons load on the system thread pool.
- Measurements (work item 6): `tm-parity perf-clone --rate normal --seconds 60` (`parity-out\clone-perf-3` before the fixes, `clone-perf-4` and `clone-perf-5` at closing), table under "Phase 2 measurements" below. The clone beats the baseline on every number.

- Work items 4 and 5 done as a first pass: Processes (tree with Apps / Background / Windows processes, group and process rows with window and service children, expand/collapse by chevron, double-click, arrow keys and View > Expand all / Collapse all, Group by type, header totals, heat map, efficiency-mode leaf, process icons) and Details (default eight columns) drawn with Direct2D; Performance page with CPU, Memory, each disk, each connected adapter and each GPU, 60-second charts and summary values. Geometry of the title bar, command bar, grid header and rows matches the real app's screenshot to the pixel at 100 % (`re\scripts\compare-real.py`).
- Verified end to end: launch from `target\release`, every page navigable (UI Automation), filter box and "No filter results" state, Settings > Real time update speed (persists `RefreshRate`), live light/dark switching, FullPosition saved and restored, exit code 0.
- Scaling (2026-10-16, `re\scripts\set-scale.ps1`, restored to 100 % afterwards): at 200 % on the second monitor every shell element sits at exactly twice its 100 % position, and drag, resize from each edge, maximize, double-click and the caption hit codes work. The real app can't be compared at another scale without signing in at that scale: it is system-DPI aware, so after a scale change it is bitmap-stretched (Known bugs table); at 150 % its stretched shell matched the clone's layout to within 1 px.
- High contrast (2026-10-16, `re\scripts\set-contrast.ps1 -On/-Off`, restored afterwards): compared with the real app in a dark contrast theme (both inactive) the title bar, caption buttons and command bar match pixel for pixel and the navigation pane differs in 19 corner pixels. Needed: caption-colored title band and pane surround with the system's boxed aliased caption glyphs drawn as XAML paths, the original's HighContrastAdjustment = None, a flat filter box and no outline on the disabled Efficiency mode button, the pane fill inset and HCPaneBorder position, activation state handled through a posted event (WM_ACTIVATE was lost when it arrived while the shell was borrowed), and the filter box no longer taking focus from XAML's automatic focus restore. The active state's colors come from a classic window's caption, and the hover/pressed colors (Highlight) are assumed. Details in `taskmgr-exe.md` 13.
- Real input (2026-10-16, `re\scripts\drive.ps1`, which now moves the pointer with injected mouse input because `SetCursorPos` alone produces no pointer events for a XAML island): title-bar drag, all eight resize edges and corners including the top band above the filter box, minimize/maximize/restore/close and their hover and pressed states, snap layouts on maximize hover, double-click on the title bar, row hover, selection, chevron, double-click, arrow keys (Left on a child row moves to its parent), Ctrl+F, Escape in the filter box, F5 (one extra sample per press), right-click system menu by mouse and keyboard. Alt+Space can't be pressed on the test machine (PowerToys Run holds the hotkey); posting SC_KEYMENU opens the menu, which is the path DefWindowProc takes for the key.
- Known visible differences (phase 3 and later): Details is drawn by the same engine as Processes rather than looking like the original's ListView; group header text style and child-row indent are guesses (the reference screenshot has grouping off); no sort indicator, sorting, column resizing or column chooser;  the Settings page uses stock cards instead of EntityItem/SettingsExpander; App history, Startup apps, Users and Services have command bars but empty content; End task, Efficiency mode and Properties are not wired (phase 6), and Run new task opens the shell's Run dialog until phase 6 adds the original's.
- Bugs reported by the user with real mouse input (2026-10-16), all fixed and checked with real input:
  1. Fixed: the window couldn't be dragged by the title bar. The glass windows are layered and never had a layered attribute, so Windows skipped them in hit-testing; the original sets alpha 1 (`CreateGlassWindows`). The filter rectangle they are laid out around was also read before XAML layout ran, so the left glass ended at the old box position.
  2. Fixed: caption buttons didn't respond (same cause as 1).
  3. Fixed: process rows couldn't be clicked. The hit-test canvas inside the ScrollViewer had an explicit width smaller than the viewport and was centred, so it sat 240 px right of the drawn rows; it is now top-left aligned and at least as wide as the viewport (rows highlight across the whole width).
  4. Fixed: title-bar right-click opens the system menu. The original lets DefWindowProc do it from the forwarded WM_NCRBUTTONUP, which works there because its caption is drawn by the system; here DefWindowProc sees client area, so `window::show_system_menu` opens it with the items enabled the way DefWindowProc enables them. The original's `SetPreferredAppModeForTaskManager` (uxtheme 135: System -> default, Light -> force light, Dark -> force dark) and the dark-mode window property 0xA91E (uxtheme 133) are now set too; they decide the menu's colors (light under System, as in the original). Grid row menus stay in phase 3.
  5. Fixed: the navigation pane opened and closed with an animation. The original's NavigationControl.xbf has its own SplitView style whose display-mode states set values without transitions; Styles.xaml now has the SDK's generic SplitView style minus the transitions.
  6. Fixed: the open pane was 320 wide. NavigationControl.xbf sets OpenPaneLength 240, CompactModeThresholdWidth 540 and ExpandedModeThresholdWidth 800 and leaves PaneDisplayMode at Auto; the clone had forced Left mode. The overlay pane in Compact mode now uses WinUI's default (opaque) brush instead of the clone's transparent override, and the pane items sit where the real app's do (PaneContentGrid margin 0,4,0,0, measured at 1029 px with the pane open).
- Matched against the real app (2026-10-16, 1029 px pane open and the 860 px pane-closed reference): title bar, filter box, command bar and navigation pane differ by no pixel above 24 levels, caption buttons by 4 anti-aliased pixels. Changes this needed: the filter box's maximum width is min(window width / 3, 600) DIPs as in `XamlHost::ResizeWindow` (it was a fixed 290), its left edge is placed at the rounded centring position, it uses ControlElevationBorderBrush, a 12 px search glyph and an ellipsized placeholder; the minimize glyph moved 1 px; the minimum window size is the original's 516 x 328 DIPs (WM_GETMINMAXINFO, there was none); the start page's list takes the initial focus (the filter box had it, which the original's doesn't); the caption buttons start in the inactive state when the window opens behind another one. Findings are in `taskmgr-exe.md` 13.
- Filter box glass (added with the fixes above): like the original's `FilterControlGlassWindow`, a glass window covers the filter box while the box doesn't have focus. Hovering it sets the box's PointerOver state, resting shows its tooltip, a click focuses the box and a drag of more than 5 px moves the window. It hides while the box has focus so the caret, selection and clear button get the mouse.
- Moved to phase 3:
  1. Shell comparison of the other pages (Performance, App history, Startup apps, Users, Details, Services, Settings) and of the light theme against the real app. This session only had one launch of the real app: it auto-elevated, so synthetic input and UI Automation can't reach it, and a single-instance app that an unelevated session can't close gets no second launch. Only its Processes page (dark, 1029 px, pane open), the 860 px reference and the contrast theme were compared. Light can't be taken from a live switch (the original half-switches, Known bugs table); it needs a launch in light. Next time: launch it unelevated if `CreateProcess` with `__COMPAT_LAYER=RunAsInvoker` works (`ShellExecute` still elevates), or set its start page in `%LOCALAPPDATA%\Microsoft\Windows\TaskManager\settings.json` before each launch and ask for it to be closed in between.
  2. Minimal display mode (window narrower than 540 DIPs, minimum 516): the hamburger overlaps the page title as in WinUI's default layout; the original positions separate islands there (`UpdateWindowCompositionMeasures`) and wasn't observed at that width.
  3. Contrast-theme details not observed: hover and pressed colors of the caption buttons (Highlight assumed), the active title's opacity (0xE4 assumed), the restore glyph (drawn like the maximize one), and the pane in Compact mode.
  4. Alt+Space: not testable on this machine (PowerToys Run takes it); the SC_KEYMENU path works.
  5. uxtheme ordinals 141 and 142 (a counter and window property 0xA922 that belong to the original's system-drawn caption) are not called; no visible effect found.
  6. The grid items under "Known visible differences" above, plus the grid header's contrast-theme outline (a 2 px line under the command bar in the real app).

#### Phase 2 measurements

Same machine, 1 s refresh, 60 s window after 10 s warm-up on the maximized Processes page, five cold starts. Task Manager numbers are the phase 1 baseline (three runs, elevated); the clone ran unelevated, so it opens fewer processes for static information than an elevated run would.

| Metric | Task Manager | Clone |
|---|---|---|
| Window visible after launch | 431-722 ms | 351-392 ms (353-362 before the closing fixes) |
| First painted frame / populated grid | 682-972 ms (grid) | 430-484 ms / 432-486 ms (426-434 / 428-436 before) |
| CPU per refresh | 57.2 / 80.3 / 103.8 ms | 18.6 / 19.9 ms, 65.0 / 64.3 Mcycles (17.9 ms, 63.8 Mcycles before) |
| Private working set | 93-96 MB | 47.0-47.2 MB average, 48.8-49.1 MB peak |
| Handles | 1,268-1,277 | 1,076-1,084 average |
| Threads | 47 | 43-45 average (28 belong to the NVIDIA driver, for XAML's own D3D device) |

Closing runs: `parity-out\clone-perf-4` and `clone-perf-5`. The CPU-time figure moves with the 15.6 ms accounting granularity; the cycle count is unchanged within 2 %. First frame is about 5-10 ms later than before, most likely from parsing the larger Styles.xaml (the SplitView template).

### Phase 3: grid, Processes and Details (6-8 weeks)

`tm-grid` with virtualization, group headers (Apps / Background processes / Windows processes), expand/collapse, column chooser, resize/reorder/sort, heat-map shading, status icons (suspended, efficiency mode leaf), right-click menus, keyboard navigation, UI Automation providers. Processes and Details pages on top of it.

Exit: numeric parity (from phase 1) shown on screen; visual diff of both pages; Narrator reads rows the same way.

Also carries the phase 2 leftovers listed at the end of the phase 2 status (other pages' shell comparison, light theme, Minimal mode, unobserved contrast-theme states).

Status (2026-10-17): the work items are done except the ones listed under "Still differs" below; the exit criterion is met for the visual diff and Narrator on the Processes list, and for numeric parity as of phase 1 (the numbers were not re-run this phase). Findings are in `taskmgr-exe.md` sections 13 and 14.

How this was checked: the session ran elevated, so the real Task Manager could be launched, closed, screenshotted and driven with synthetic input (`re\scripts\drive.ps1`) and UI Automation (`uia.ps1`), with the clone beside it on the second monitor, both at the same window size and the clone started with `--settings` pointing at a copy of the real app's settings.json (same columns, widths, sort). New scripts: `re\scripts\shell-diff.py` (per-region pixel diff of two same-size screenshots: title bar, pane, command bar, content; threshold 24 levels), `uia-shell.ps1` (control-view dump of the shell), `uia-tree.ps1 -Parent`. `drive.ps1` now injects a real pointer move (it used to call SetCursorPos first, which left XAML without pointer-move events, so no hover could be tested) and has a `wheel` step. The real app's settings.json was backed up and restored, and the system theme, contrast and scale were restored afterwards.

1. Shell, every page, dark and light (title bar, filter box, pane, command bar, empty-list state). Command bars now match the original on all seven pages in both themes (0 differing pixels), the title bar to 4-6 anti-aliased pixels on the maximize glyph, the pane to 0. Fixed:
   - Secondary commands: each page's "..." overflow holds the original's commands at every width (Processes View with the E8A9 icon, Performance Copy and Resource Monitor, App history Open app, Startup apps and Users Open file location and Search online, Details Properties, Services Go to details and Search online), with the original's separators. The title column is a fixed 208 DIPs (the 0.87* split was a guess), measured from the overflow thresholds (Services keeps Open Services from an 800 px frame, Users keeps Manage user accounts from 715; the clone switches at 799 and 715).
   - No search box on Performance and Settings; the box's clear glyph shows whenever it holds text.
   - Run as administrator / Administrator mode: the original shows them only with feature 46471475 and Administrator Protection on (`get_IsRunAsAdminMenuVisible`), so neither shows here; the clone now follows that rule (the "What cannot be identical" note is corrected).
   - Navigation pane: footer 4 px higher (pane content margin 0,4,0,4); item AutomationIds `<Tag>Item`, NavigationView "NavigationMenu", filter box named "Search box".
   - Focus: the page's list takes the focus after every navigation, as in the original (it used to only at start-up).
   - Empty-list state: list and header hidden, the block centred under the command bar with the original's text size and spacing, on every list page (it showed only on Processes and Details, at the top, with the header still drawn).
   - Command bar divider on y 102 with the window colour on y 103, as in the original (one pixel lower before; visible in light and contrast themes).
   - Settings page: fixed title band, no content card, cards and expanders at the measured geometry, defaults of "Show history for all processes" and "Abort if insufficient memory" (checked) and "Include nonessential pages" (disabled until Capture Hypervisor pages). Content differs from the original only in card details (chevron size, checkbox values from separate settings files).
   - Light theme: title text and caption glyphs pure black when active and the measured greys when inactive (0 px difference inactive, 6 active).
2. Minimal mode and contrast theme (the assumptions in the phase 2 leftovers are replaced by observations, `taskmgr-exe.md` 13 and 14):
   - Minimal mode below 540 DIPs: the navigation toggle sits in the title bar, the icon moves to x 57, the title text goes, a search button stands in for the box and expands it at x 85-342, the page uses the full width. Collapsed title bar 4 px different, expanded search 6, the overlay pane matches.
   - Contrast theme (High Contrast Black with a gold caption, active, hovered, pressed, maximized): hot caption buttons get a 1 px HighlightText border outside the box (Highlight for hover and press confirmed); maximized geometry and the restore glyph as observed (the glyph was a guess before), the filter box keeps its outline, grid separators and header line in WindowText. Active title bar 6 px different (window corner), hover and press 6, maximized caption buttons identical, Compact pane 41 px at its bottom edge.
3. Grid, with real input in both apps:
   - Expanded rows: child indent 24 (was 22), children scrolled into view on expand as the original does; the chevron is U+E970/U+E96E at 12 px with grayscale antialiasing in the measured colours.
   - Hover and selection: the original's layered model (selection, row hover and a "group hover" over the whole expanded item, each white 15/255 in dark or black 9/255 in light, under the heat tint) and its row focus rectangle; every sampled colour now within 1 level.
   - Column separators blend over heat cells (#3D3D3D at 142/255) and include one after the last column.
   - Column resize and drag-reorder give the same widths and order as the original; header hover matches; plain header clicks don't box the header in either app.
   - Menus (row menu, column menu, Resource values submenus): 24 px items, the 12 px menu font, rounded corners and the theme border colour, measured on the original's menus with MN_GETHMENU; light mode uses the same owner-drawn menus (`ImmersiveStart::Menu`) as the original. Dark and light row menus are now identical to the original's apart from what is behind them. NPU columns grayed without an NPU.
   - Keyboard: Up from a group's first row stops on the group header before boxing the column header; Home/End land on process rows.
   - Group names take the root's window title (the original's settled names); immersive brokers with a window stay background processes (ShellHost).
   - Details (dark and light, `re\shots` not added; screenshots in the session scratchpad): 25 px rows from 24 px image cells with centred icons, list 1 px in, header labels in the list's text colour through the original's NM_CUSTOMDRAW handling (they were grey in dark), header focus rectangle, HDF_CHECKBOX on Name (4 px label offset), the inset painted with the list background. Remaining Details pixel differences are live values.
   - Select columns: Name left out, 44 px rows, six visible, description above the list, the Details list visible around the dialog; matches the original to 1 px at the button bar. The check boxes draw check marks in both themes (the dash is gone; it was not reproduced this session).
   - Processes UI Automation: the original's ancestry (`NativeHWNDHost` "TaskManagerMain" > TmWindow > Page "Tables" > View, the DirectUI levels raw-only), every row exposed with children of collapsed items offscreen (604 against the original's 602 at the same moment), the scroll-bar pane, Selection/ScrollItem/TableItem patterns, Grid on the selected item, layout panes out of the control view, desktop flag only for the interactive session's processes (2 of about 300 ids still differ in flags).
4. Narrator (run on both Processes lists, speech read back from Narrator's speech recap through UI Automation): both read "Task Manager window, Apps group, Enter Table Processes, N by 6", rows as "<name>, k of n, collapsed|expanded, selected" and child rows as "<name>, k of n, selected". Before the fix the clone counted the row-details pane as a sibling ("Discord, 2 of 7"). The original repeats some announcements (several focus events per keystroke); the clone says each once.
5. Measurements below.

Still differs (carried to the phases named; the follow-up below works through this list):
- Details accessibility: fixed in the follow-up (item 1).
- Keyboard cell navigation: fixed in the follow-up (item 2).
- Ties in the sort: worked out in the follow-up (item 3); the starting order can't be reproduced.
- Header drag feedback: fixed in the follow-up (item 4).
- Packaged-app icons: fixed in the follow-up (item 5).
- Group automation ids use the first member's PID instead of the original's aggregator number (0xFFFFFFFF000000nn, creation order in the data layer).
- Contrast theme: the active title text is #202020 in the original against the clone's CaptionText at 0xE4; the hovered close box differs by a few pixels at the window edge.
- Settings page: expander chevron size, the column of the combo boxes in some rows by 1 px; the page is phase 7.
- Two Apps rows differ between the apps when compared side by side because each Task Manager treats only itself as an app (the other's Task Manager is an immersive broker), which is expected.

Follow-up (2026-10-17, second elevated session), working through the list above. Checked the same way as above, plus two new tools: `tm-parity uia <process> (--class|--id|--name) ...` prints an element's ancestry and subtree with every property and pattern through native UI Automation, and `tm-parity keys <process> right,tab,...` presses keys and prints the UIA focus events and the focused element after each. The .NET client (`uia.ps1`, `uia-tree.ps1`) skips the proxies of hosted Win32 controls, so it showed neither the Details rows nor the scroll-bar parts; phase 3's accessibility comparison was redone natively. `re\scripts\xrefs.sh` and `find-operand.sh` (Ghidra) list references to an address and instructions with a given operand.

1. Details accessibility: the tree now matches the original element for element: `Pane "Task Manager"` (NativeHWNDHost, window text "TaskManagerMain"; the name is a Dynamic Annotation, `IAccPropServices::SetHwndPropStr` with string 32420, as in `WdcMonitor::Create`) > `Pane "" TmWindow` (the DirectUIHWND) > `Pane "Tables" processestab_tables` > `DataGrid "Process details" cpuList WdcListView` (the SysListView32 with an override provider; its proxy keeps Selection, Scroll, Grid, MultipleView, Table and the Header, ScrollBar and ListItem children), rectangles equal, rows single-selection (the original's style 0x5020004D: LVS_SINGLESEL and LVS_SHAREIMAGELISTS added; sharing also ends a double destroy of the image list). The original's rows are exposed, so the Known-bugs row was wrong and is dropped. Narrator (speech recap) reads both the same: "Task Manager window, Enter Table Process details, N by 8, AggregatorHost.exe, selected", then one phrase per row. Fixed on the way: Narrator read every Details row two or three times because each refresh cleared and re-set the selection (selection and focus events every second); the states now change only when the selected row moves. Reactivation gave the focus to the navigation item after a visit to Details (only the Processes grid reported focus); the list reports it now. The Win32 chain is NativeHWNDHost > DirectUIHWND > SysListView32: the original has a CtrlNotifySink between the last two, but UI Automation asks a window's direct parent for its override provider, and with the sink the list's own focus events came from a second, bare "Process details list" element.
   The native comparison also showed differences in the Processes tree, now fixed: the host's name ("Task Manager"), help texts (View, Column header, Row details, each column's tooltip on its header item, the efficiency-mode icon's), the header and its items being control-only elements, Value only on the Name cell and on group headers ("Apps (15)"), GridItem.Row the displayed row index (was 0), the efficiency-mode leaf as a `Pane "Efficiency mode" TmStatusIcon` after the Status cell, a "clipped" pane on every row, the grid element spanning the scroll bar, rectangles 1 px right (the original's host starts at x 58 of the frame, the clone's GridHost at 57; the header focus box moved with it, drawn over the separator as in the original), and the scroll bar: the SCROLLBAR window now sits in the DirectUIHWND and the `CCVScrollBar` element overrides its proxy, so it is a ScrollBar with RangeValue and its four parts as in the original (it was an empty Pane). The Processes host is layered with a window region covering only the scroll bars. With the Apps group compared element by element, the remaining differences are the self row (each app lists itself) and the order of ties (item 3).
   Grouping found on the way: a process whose AUMID is carried by a listed window is an App (`SetProcessItemGroup`, the count kept by `IncrementWindowAUMIDCount` from the window property `{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3} 5`, `CallerIdentity::GetWeakWindowAppId`): NarratorQuickStart was a background process in the clone. Immersive processes take the Start menu cache's name whatever their token (`ImmersiveIdentityResolver::GetPropertyStore` -> `CLSID_StartMenuCacheAndAppResolver` -> `PKEY_Tile_LongDisplayName`, `PKEY_ItemNameDisplay`; the isolation word that could skip it is only set for the old Edge's processes): SearchHost is "Search" and NarratorQuickStart "Narrator" as in the original (the clone skipped AppContainer processes). Left: the original names the suspended CHXSmartScreen member "CHXSmartScreen.exe" (its FileDescription, i.e. the desktop path), which the code read so far doesn't explain; the clone says "Windows Defender SmartScreen".
2. Keyboard navigation in the Processes grid, recorded on the original with `tm-parity keys` (UIA focus sampled every 25 ms plus name-change events) and screenshots after each key, then matched:
   - Cells: Right on a collapsed item expands it; the next Right focuses the Status cell (Name is skipped going right), then each cell up to the last, where Right stops. Left walks back to the Name cell; Left from Name acts on the row (collapse, else up to the parent, which then has its Name cell focused). Up/Down/Home/End/PgUp/PgDn and clicks leave the cells; leaving the list for the XAML content does too. The UIA focus stays on the TreeItem and its Name becomes "<header label>, <cell text>" ("Status, ", "Memory, 161.9 MB", "Name, General | ... (6)"); Narrator reads "Status,, 2 of 15, expanded, selected" in both apps (the original twice per key, Known bugs). The focused cell gets a 1 px white rectangle on its columns, separator included, along the row slot's top and bottom pixel rows, and the row has no rectangle meanwhile.
   - Row focus geometry, measured: a top-level item's focus rectangle and fills run from x 51 to 870 of the frame (1 px in from the list's edge to 2 px past the last column), a child item's from its indent (x 81 at depth 1) to x 869; nothing is drawn past them, and the pointer past the last column hovers nothing and a click there keeps the selection (the clone filled and hit-tested the whole width). A selected expanded item takes the selection layer and the rectangle over all its rows. While the list has the focus on a row, the selected item is drawn as a box 2 px taller than its slot (rectangle on the slot's top and 2 px past its bottom) with its content, heat tint included, 1 px lower and the Name column 1 px right, drawn over the next row's first pixel row; without the focus the fill sits on the slot. Every rectangle edge now matches the original's pixel for pixel in six captured states.
   - UIA: header items report keyboard focus and raise focus events while the header has it (Narrator: "Name Sorted (ascending). Press Enter to change sorting., header item" on activation, as in the original); element rectangles follow the original's layout (item 1 px in and 818 wide, Row details 30 px in, a 16 px icon column, the Name cell as wide as its text, Status less 48 px, other cells less their separator); expanding or collapsing from the keyboard raises the ExpandCollapse change ("expanded").
   - Tab order, both directions, as in the original on Processes and Details: navigation toggle, the selected navigation item, Settings, the search box (two stops; the original's second is its focus proxy button, UIA reports the box again; the clone has an invisible read-only stand-in), the command bar's primary commands as one stop (Tab enters at the first, Shift+Tab at the last), "More app bar", the list's header (the sorted column's header item; on Details the SysHeader32), the selected row, and round. The clone's single island orders the title bar first, so the moves across those groups are redirected in a GettingFocus handler and at the island's TakeFocusRequested; the search box's automation id is "TextBox" as in the original. Fixed on the way: keys for the lists' windows went through XAML's PreTranslateMessage, which took Tab away from them; the grid's ScrollViewer took the focus back after a Tab out (its GotFocus comes asynchronously); events raised during XAML calls were dropped until the next message.
   - Left: from "More app bar" Shift+Tab enters the primary commands at Efficiency mode in the clone and at End task in the original, because the original disables Efficiency mode for the selected group row (the commands' enabled state is phase 6).
3. Sort ties (decompiled `TmListSorter`: `LVSetSort` 0x140184b64, `SortEntries` 0x140052574, `LVSetSortDirty` 0x140051d7c, `_SortDirty` 0x1400517ec, `MergeSublists` 0x140051f00, `_SortAll` 0x140052b28): each view keeps one LIST_ENTRY list across refreshes. A header click sorts the whole list with `SortEntries`, a bottom-up merge that moves an entry before another only when `CompareWorker` says strictly less, with no secondary key, so it is stable. Each refresh re-sorts only the entries whose sort-column cell carries the changed flag 0x10000 (`SortEntries` with MatchType 1) and merges them with the unchanged ones in `MergeSublists`, which compares the two runs at their current list positions; `_SortAll` is the same stable merge. Ties therefore never trade places: their order is the order the rows were linked in. Group members are linked in the order the data layer lists them (`InsertChildNodesInDUIView` <- `AggregatorDetailsSnapshot::GetChildrenFromAggregatorList`), and that order is not fixed: on three fresh launches the original listed the six Discord processes in three different orders, each a rotation of one cycle (38972, 33880, 30016, 27856, 37708), so the starting order can't be reproduced. The clone now has the same mechanism: ties keep the previous displayed order across refreshes and sorts (sort by CPU, back by Name, and equal names stay in their CPU order, checked), rows seen for the first time join at the end, and the Name tie-break the clone used is gone; its starting order is its data order (group root, then creation time).

4. Header drag and header focus, recorded on a freshly started original beside the clone: 13 pointer steps right and back, 14 steps left past Name and past the last column, a 5 px then 6 px threshold test, header row 106 of every frame compared pixel by pixel, and `dragprobe.py` grabbing the header row as fast as it can for the timing.
   - The drag starts once the pointer is more than 4 px from the press (SM_CXDRAG). The ghost then moves with the pointer from where the drag began: a 6 px jump leaves it in its slot, 5 px and then 6 moves it 1 px. It never goes left of the first place after Name and has no limit on the right.
   - The drop place is the column whose undragged rectangle the pointer is over. CPU slides over as soon as the pointer enters CPU's rectangle, while the ghost's centre is still left of CPU's, and slides back when the pointer leaves it although CPU is elsewhere by then. Left of Name it is the first place, past the last column the last. The other items slide with a quadratic ease in and out over 335 ms: the original's 23 samples of a 176 px slide give 14 % at 91 ms, 48 % at 162, 85 % at 245 and arrival at about 350 ms; the clone gives 14 % at 87, 48 % at 166, 80 % at 229 and arrival at about 320. Before the fix the clone drew no frame between pointer events and stopped one frame short of the end.
   - The ghost is the focus fill (white 15/255 in dark) with no border, over everything: the separators under it go from #2D2D2D to #3A3A3A, its own separator moves with it, and the empty slot has none. All header fills (hover, focus, ghost) are such layers over the separators, and a boxed item's separator moves 1 px in with its content.
   - A press on a header item gives it the header focus, shown by the fill alone; the arrow keys move a boxed focus on from there (Right after a press on Status boxes CPU), and after a drop the focus stays on the moved column. The clone kept the focus on the sorted column, and lost the list's focus to the XAML island when the pointer capture ended.
   - Result: all 15 frames of the rightward drag and all 14 of the leftward one agree on row 106 except for the original's leftover border on Name (Known bugs, which also leaves the Name label 1 px in); the other labels are identical apart from live totals. The white border on the ghost in the earlier captures was the same leftover: it shows only on an item that had the focus before.
   - Not checked: light and contrast themes. The light fill is the hover's #F5F5F5 as a layer (inferred); in a contrast theme the fills stay opaque and the separators are drawn over them.

5. Process icons (decompiled `WdcApplicationsMonitor::ResolveImageIcon` 0x1400273b4, `_HandleIconRequest` 0x14002320c, `RuntimeIconFactory::GetShortcutIcon` 0x14001c990, `LoadImageFileAsIcon` 0x140076128, `TmGetLocalizedLogoPath` 0x140027798, `MrtProcessMRTFilePath` 0x140026158, `ScaleWICBitmapSource` 0x140076974). The original has two sources, and the clone now uses both:
   - Rows with the immersive flag 0x100000 (immersive processes such as CalculatorApp, and package groups: Terminal, Calculator, Firefox, Narrator) show the package logo: `System.Tile.SmallLogoPath` from the Start menu cache's property store, resolved by the MRT resource manager of the package (a clone of the default context with the thread's UI language and contrast "standard", so contrast themes get the standard logo too), loaded with WIC as straight-alpha BGRA and fitted into 16 px (`floor(scale x 16 + 0.5)`) with the Fant scaler. For Terminal that is `Images\Square44x44Logo.scale-100.png`, the file that best matched the original's pixels among the package's logo files before the code was read.
   - Other rows show the icon of the best Start menu shortcut for the image path (`IAppResolver_8::GetBestShortcutAndAppIDForAppPath`, slot 0x48) from the system small image list, else the file's own icon. WindowsTerminal.exe gets the package logo this way (its shortcut is the Terminal app entry), its OpenConsole.exe children keep the console icon although they carry the same AUMID.
   - A group row shows its root's icon (the clone took the first member's, which made Terminal a console host), and the original leaves out the pixels that an icon's AND mask marks transparent (Discord's edge pixels at 51/255 alpha), which WIC's `CreateBitmapFromHICON` keeps.
   - Checked on the Apps list (17 rows, expanded Terminal and Calculator included) and 24 background rows: every icon within 1 level of the original's. The Details page still shows file icons, which is what its separate monitor uses (not compared this session).

Measurements (`tm-parity perf-clone --rate normal --seconds 60`; same method as the phase 2 table; Task Manager column is the phase 1 baseline). This session ran elevated, so the clone was measured both ways: `parity-out\clone-perf-8` unelevated (comparable with the earlier columns, launched through Explorer at medium integrity) and `clone-perf-7` elevated (the clone then opens every process, so more handles and CPU).

| Metric | Task Manager | Clone, phase 3 close (unelevated) | Clone, phase 3 close (elevated) | Clone, phase 3 mid | Clone, phase 2 close |
|---|---|---|---|---|---|
| Window visible after launch | 431-722 ms | 349-400 ms | 401-444 ms | 348-379 ms | 351-392 ms |
| First painted frame / populated grid | 682-972 ms (grid) | 446-506 / 448-509 ms | 507-547 / 510-550 ms | 427-461 / 429-463 ms | 430-484 / 432-486 ms |
| CPU per refresh | 57.2 / 80.3 / 103.8 ms | 19.4 ms, 72.6 Mcycles | 23.9 ms, 79.4 Mcycles | 19.9 ms, 72.3 Mcycles | 18.6 / 19.9 ms, 65.0 / 64.3 Mcycles |
| Private working set | 93-96 MB | 47.3 MB average, 49.4 MB peak | 48.2 MB, 50.4 MB peak | 47.7 MB, 49.5 MB peak | 47.0-47.2 MB, 48.8-49.1 MB peak |
| Handles | 1,268-1,277 | 1,057 average | 1,240 average | 1,081 | 1,076-1,084 |
| Threads | 47 | 44 average | 43 average | 44 | 43-45 |

The clone still beats the baseline on every number. First frame is 20-45 ms later than in mid-phase 3, most likely from the larger XAML at start-up (Styles.xaml now carries the Settings and Expander styles, Shell.xaml the Minimal-mode button); cycles per refresh are unchanged. The elevated run's slowest window (444 ms) is above the original's fastest (431 ms); the original was itself measured elevated, so the elevated comparison is the closer one for that number and is the one to watch.

### Phase 4: Performance page (5-7 weeks)

Sidebar with sparklines, CPU (overall / logical processors / NUMA nodes, kernel times), Memory (composition bar and details), each Disk, each network adapter and Wi-Fi, each GPU (engine selectors, shared and dedicated memory), NPU. Copy report, open Resource Monitor, summary view (`TmSmallView`).

Exit: graph shapes match recorded traces from the real app under a scripted load (CPU burner, disk writer, network download).

### Phase 5: App history, Startup apps, Users, Services (4-5 weeks)

Including enable/disable startup items through `StartupApproved`, impact ratings, user disconnect/logoff/message, service start/stop/restart and "Open services".

### Phase 6: actions and dialogs (4-6 weeks)

End task (window close first, then termination, with the same confirmation and error dialogs), Restart, Efficiency mode (save priority class, set IDLE_PRIORITY_CLASS, set `ProcessPowerThrottling` execution speed; restore on disable; deny list), priority, affinity dialog with processor groups, create dump file, live kernel dump, analyze wait chain, open file location, search online, properties, go to details/service, run new task (with "create with administrative privileges"), UAC virtualization toggle.

Exit: `tm-parity actions` runs each command against test processes in a VM, on both the real app (automated via UI Automation) and the clone, and compares the resulting system state.

### Phase 7: settings, startup behavior, tray (2-3 weeks)

`settings.json` with the same schema (written to its own folder by default, with an option to share the real one), Settings page (default start page, update speed, always on top, minimize on use, hide when minimized, show history for all processes, full account name, efficiency mode dialog, live kernel dump options, reset), command-line arguments, single instance (named mutex and the `0x4D3` activation message, with its own GUID), tray icon with CPU meter, low-memory mode, policy check, IFEO "replace Task Manager" toggle.

### Phase 8: accessibility, localization, packaging (4-6 weeks)

Full keyboard and Narrator pass, text scaling, RTL layout, localized string files, unpackaged installer that installs the `Microsoft.UI.Xaml.2.8` framework package if it's missing and keeps the copied `resources.pri` in step with the framework version, crash reporting. No paid code signing; the installer and exe ship unsigned.

Exit: `tm-parity perf` shows the full app beating the original on every measured number.

### Total

Roughly 38-53 weeks for one person. Phases 2-5 can run in parallel with more people once phase 1 is done, since they share only `tm-model` and `tm-shell` interfaces.

## Risks

| Risk | Effect | Mitigation |
|---|---|---|
| XAML Islands + WinUI 2 from Rust doesn't work cleanly | Shell can't match visually | Retired in phase 0: the spike works (`spikes\SPIKES.md`). Remaining risk is the hand-generated `Windows.UI.Xaml` bindings and the `resources.pri` copy |
| Undocumented API changes in a Windows update | Wrong or missing numbers | Trait per source with a public-API fallback; parity tests in CI on Insider builds |
| Per-process CPU in the new path depends on logic inside TaskManagerDataLayer.dll | Numbers differ under load | Decompile it in phase 0 before committing to formulas |
| Real Task Manager changes during the project (it updates monthly) | The target moves | Pin the reference build (hash in `TASKMGR_RE.md`); re-diff symbols and XBF string tables on each update with the scripts in `re\` |
| Pixel-level visual parity costs more than expected | Phases 3-4 grow | Agree on diff thresholds in phase 0 and stop polishing at the threshold |

## Before starting

- Rust is installed in `%USERPROFILE%\.cargo\bin` but isn't on PATH in this shell; add it.
- Visual Studio 2022 and Windows SDK 10.0.22621 are installed, which covers `makepri`, `makeappx` and `signtool`.
- Phase 0 work items 1-3 can start right away with the PDBs and scripts already in `re\`.
