# Parallax Quick Start

This quick start gets you from clone to a running Parallax desktop session as quickly as possible.

## Prerequisites

- Rust toolchain with `cargo`
- CMake 3.24+
- Qt 5 or Qt 6 with `Core`, `Gui`, `Qml`, `Quick`, `QuickControls2`, and `Widgets`
- `qmake` on your `PATH`, or a known Qt installation prefix

## 1. Verify the workspace

Run the test suite first:

```bash
cargo test
```

This validates the shared Rust engine, the FCS parser, the backend stub, and the desktop bridge.

## 2. Configure the desktop app

If `qmake` is available on your `PATH`, the desktop CMake project will try to discover Qt automatically:

```bash
cmake -S apps/desktop-qt -B build/desktop-qt
```

If CMake cannot find Qt, point it at the Qt prefix directly:

```bash
cmake -S apps/desktop-qt -B build/desktop-qt -DCMAKE_PREFIX_PATH="$(qmake -query QT_INSTALL_PREFIX)"
```

## 3. Build the desktop

```bash
cmake --build build/desktop-qt
```

The desktop executable will be written to:

```text
build/desktop-qt/flowjoish-desktop
```

## 4. Launch Parallax

```bash
./build/desktop-qt/flowjoish-desktop
```

When the window opens, Parallax loads a built-in demo sample so you can exercise gating immediately.

To work with real data:

- click `Import FCS Files` and choose one or more `.fcs` files, or click `Import FCS Folder` to recursively import every `.fcs` file in an experiment folder
- use the sample list in the left rail to switch between imported samples
- if the sample includes a parsed spillover matrix, use `Apply Parsed Compensation`
- paste an FCS spillover string into `Manual Compensation Override` when you need to replace the parsed matrix; QC will mark the source as an override
- use the channel transform controls to switch between `Linear`, `Signed Log10`, `Asinh (150)`, `Biexponential`, and `Logicle`
- use `Auto`, `Focus`, `Zoom In`, `Zoom Out`, `Pan Tool`, or `View Fields` plus `Set View` to adjust plot extents through replayable view actions
- use `Edit Tool` to drag the selected rectangle, polygon, or histogram range gate while keeping edits in the replayable command log
- use `Export PNG` or `Export PDF` above a plot to capture a high-resolution single-plot figure with interaction controls hidden; PDFs include provenance footers
- use `Export Plot Report PDF` in the left rail to capture the visible plot panels into one provenance-footed report page
- look for an additional histogram panel when the sample has a suitable non-structural channel
- review `Population Stats` in the left rail for counts, frequencies, means, medians, gMFI, P5/P95, and CV
- use `Export Stats CSV` to write the active sample's population stats to disk
- use `Apply Template To Other Samples` to copy the active sample's gate tree onto the other loaded samples
- use `Save Gate Template` or `Load Gate Template` to move a replayable gate tree between compatible samples or sessions
- use the `Active Sample Group` field to label the current sample as a cohort such as `Control`, `Treated`, or `Day 7`
- use the `Sample Metadata` fields to capture treatment, timepoint, donor, replicate, plate, well, control role, operator, cytometer, and panel context; FCS acquisition metadata seeds these fields when available
- use the `Derived Metric` panel to configure a replayable `Positive Fraction`, `Median Signal`, `gMFI Signal`, `Stain Index`, or `Mean Ratio` for the selected population
- review `Cross-Sample Comparison` to compare the selected population across the loaded samples
- review `Cohort Summary` to compare group-level means for the selected population
- use `Export Selected Comparison CSV` to write just that selected population comparison to disk
- use `Export Derived Metric CSV` to write the selected population's per-sample derived-metric table to disk
- use `Export Cohort Summary CSV` to write the grouped cohort summary to disk
- use `Export Batch Stats CSV` to write grouped stats across every loaded sample
- use `Save Workspace As` to persist the current local session
- use `Load Workspace` to reopen a saved session later, as long as the referenced source files are still available
- use `Save Portable Bundle` when you want a `.parallax` directory that includes copied FCS sources, integrity metadata, and can move with the analysis
- use `Load Bundle` to validate and reopen that portable bundle even if the original source folder is unavailable

## 5. Optional backend and CLI checks

Describe the local backend capability surface:

```bash
cargo run -p flowjoish-backend -- describe
```

Run the backend server:

```bash
cargo run -p flowjoish-backend -- serve 127.0.0.1:8787
```

Run the replay demo:

```bash
cargo run -p flowjoish-cli -- demo-replay
```

Inspect an FCS file from the CLI:

```bash
cargo run -p flowjoish-cli -- inspect-fcs /path/to/file.fcs
```

Inspect every chained data set in an FCS file with `$NEXTDATA`:

```bash
cargo run -p flowjoish-cli -- inspect-fcs-datasets /path/to/file.fcs
```

## What You Should See

- A Parallax desktop window with two scatter plots and, for most samples, one histogram panel
- A sample list with the active sample highlighted
- A populations list with `All Events`
- A command log panel
- Analysis settings for compensation and transforms
- Compensation QC with parsed-vs-override source labeling
- Sample metadata editor and sample-list metadata summaries
- Derived metric controls for selected-population formulas
- A population stats panel with channel summaries for the selected population
- Batch template and batch stats export actions when multiple samples are loaded
- Plot view controls for focus and zoom
- Plot figure export buttons
- Portable workspace bundle actions
- Rectangle and polygon gating tools
- Gate refinement controls and edit handles for rectangle, polygon, and range gates that append explicit update commands
- Undo, redo, and reset controls

For a guided first session, continue to the [Tutorial](TUTORIAL.md).
