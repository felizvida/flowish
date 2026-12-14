# Changelog

## Unreleased

### Scientific correctness

- Fixed compensation orientation. `$SPILLOVER`/`$SPILL` matrices are row-major with row *i* describing detector *i*'s spill into other detectors, so compensation is now `observed · S⁻¹` (flowCore `exprs %*% solve(spill)`, FlowKit) instead of the transposed `S⁻¹ · observed`. With FL1 spilling 20% into FL2, an event at FL1 = 110, FL2 = 70 now compensates to FL1 = 110, FL2 = 48 (previously FL1 = 96, FL2 = 70). The golden values in `scientific_correctness.rs` were regenerated from an independent numpy calculation, and a three-channel asymmetric round-trip test was added.
- The FCS parser now linearizes log-amplified integer channels: when `$PnE = f1,f2` with `f1 > 0`, stored channel numbers become `10^(f1 · channel / $PnR) · f2` (with `f2 = 0` treated as `1`), matching flowCore's default and FlowKit. Previously these channels came through as raw 0–1023 channel numbers. `$PnE` is ignored for floating-point data, and `$PnG` is still reported but not applied.
- `inspect-fcs-json` now emits an `event_digest` (preview events, per-channel means/minimums/maximums, log-amplified channel indices), and the real-world corpus runner cross-checks decoded values against a new independent reference decoder (`scripts/fcs_reference_decoder.py`) instead of only comparing header metadata.
- Gates are now bound to the transform each axis was drawn in (the Gating-ML 2.0 / FlowKit model). Gate commands record `x_transform`/`y_transform` (`transform` for range gates); replay evaluates them on compensated linear data passed through those transforms, so changing a channel's display transform no longer silently changes which events an existing gate selects. Plot overlays re-express bound gates in the current display space (polygons get a densified `outline` that follows the curved boundary). Gate edits made under a new transform re-bind the gate to it. Gate templates bind legacy gates to the source sample's transforms before they are saved or applied.
- Channels recorded with log amplifiers (`$PnE` with `f1 > 0` on integer data, e.g. FACSCalibur fluorescence channels) now open on a `Signed Log10` display axis instead of linear, matching CellQuest and FlowJo. Other channels still open linear; the default is derived from the FCS file, adds no analysis action, and is overridden by any explicit transform choice.
- Population statistics, CSV exports, comparisons and derived metrics are now computed on compensated linear values instead of display-transformed values, so means, medians, geometric means, percentiles and CVs are on the instrument scale (as in FlowJo and flowCore).

### Compatibility notes

- Command logs and workspaces from earlier versions still load unchanged: gates without recorded transforms keep the old behaviour (evaluated in the sample's current transform), and their command hashes are unchanged because absent transforms are not serialized.
- Reported statistics for any channel with a non-linear transform change from transformed units to linear units.
- Analyses of samples with compensation enabled, or of integer FCS files with log-amplified channels, will produce different (corrected) values than v0.4.0.
- Workspaces saved with v0.4.0 that include log-amplified integer samples will refuse to load because the parsed-sample fingerprint changes; the error now explains that the source file is unchanged and the sample should be re-imported and re-gated. Gates drawn on raw channel numbers would not select the intended events on linearized data.
- Workspaces that use compensation still load (the fingerprint covers the uncompensated sample), but gates drawn on compensated channels were placed on the transposed values and should be reviewed.

## v0.4.0 - 2026-05-21

### Highlights

- Added replayable plot panning for scatter and histogram panels through the Qt/QML `Pan Tool`
- Stored pan gestures in the Rust view-action log so workspaces can replay manual navigation context
- Added replayable manual x/y plot range entry through per-plot `View` fields and `Set View`
- Added append-only gate refinement commands for rectangle, range, and polygon populations
- Added an explicit `Edit Tool` with draggable rectangle handles and histogram range handles that append replayable gate-update commands
- Added draggable polygon vertex and body editing through the same replayable `update_polygon_gate` command path
- Added per-plot PDF figure export using the same high-resolution control-hidden capture path as PNG export
- Added single-page plot report PDF export that captures the visible plot panels with controls hidden
- Added provenance footers to PDF figure and plot-report exports with sample, population, command-log hash, execution hash, workspace, and generation time
- Added FCS parser support for non-byte-aligned packed integer event payloads, including event-byte-padded and global-bit-stream layouts
- Added FCS parser support for fixed-width ASCII event payloads, including ASCII files that omit `$BYTEORD`
- Added tolerant FCS metadata keyword lookup for lowercase or no-dollar standard keywords
- Added FCS DATA offset reconciliation that falls back to valid `$BEGINDATA`/`$ENDDATA` TEXT offsets when header offsets are stale or too short
- Added explicit `$NEXTDATA` detection and CLI reporting so follow-on FCS data-set offsets are visible during inspection
- Added chained FCS data-set parsing via `$NEXTDATA` plus `inspect-fcs-datasets` CLI commands for multi-data-set inspection
- Added desktop import fan-out for chained FCS `$NEXTDATA` files, with workspace persistence of each sample's source data-set index
- Added recursive desktop FCS folder import with deterministic path ordering
- Added portable-bundle source deduplication so samples from the same FCS file share one copied source while retaining per-data-set provenance
- Added typed FCS acquisition/provenance metadata parsing and CLI reporting for file, date/time, cytometer, sample, operator, plate, and well fields
- Surfaced parsed FCS acquisition metadata in desktop snapshots and portable workspace integrity hashes
- Added typed FCS channel scale metadata parsing for `$PnE` amplification and `$PnG` gain, with CLI JSON reporting
- Added per-channel gMFI, P5/P95 percentiles, and coefficient-of-variation statistics to population stats, exports, and the desktop stats panel
- Added a replayable median-signal derived metric for marker-intensity workflows, with comparison, cohort, workspace, and CSV export support
- Added a replayable gMFI-signal derived metric with explicit undefined status for non-positive matched values
- Added a replayable stain-index derived metric that compares the selected positive population against a chosen negative/background population
- Added named gate-template save/load so replayable gate trees can move between compatible samples or sessions after validation
- Added structured sample metadata for treatment, timepoint, donor, replicate, plate, well, control role, operator, cytometer, and panel, with workspace persistence and CSV export columns
- Hardened FCS compensation parsing so spillover matrices reject non-finite values instead of propagating invalid scientific inputs
- Added stale-binary detection to the real-world FCS corpus runner so parser changes are validated against current sources

## v0.1.2 - 2026-03-20

Licensing and delivery-policy update.

### Highlights

- Declared the repository under Apache License 2.0
- Added license documentation to the README
- Updated the service delivery skill to remember Apache-2.0 as the default license for future public releases unless the user specifies otherwise

## v0.1.1 - 2026-03-20

Polish patch release for GitHub delivery and CI reliability.

### Highlights

- Fixed the Qt desktop CI build for Ninja-based GitHub runners by declaring the Rust bridge archive as a generated byproduct
- Updated GitHub Actions checkout steps to the current major release
- Published a cleaner release-ready metadata surface on GitHub

## v0.1.0 - 2026-03-20

Initial public release of Parallax.

### Highlights

- Shared Rust engine for deterministic gating and replay
- Native Qt/QML desktop shell
- Rectangle and polygon gating directly from the plot surface
- Command-log undo and redo
- FCS inspection CLI
- Rust backend capability surface for parity groundwork

### Documentation

- Added a quick start, user guide, and tutorial
- Added deployment, operations, and release documentation
- Added GitHub community health files and issue templates
