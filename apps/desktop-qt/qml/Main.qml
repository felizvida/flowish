import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15
import Flowjoish 1.0

ApplicationWindow {
    id: window
    width: 1460
    height: 920
    visible: true
    title: "Parallax"
    color: "#efe7d7"

    // Controls take ~180 px of each plot card; this leaves ~260 px for the plot.
    property int plotCardMinimumHeight: 440
    property var plotA: desktopController.plots.length > 0 ? desktopController.plots[0] : ({})
    property var plotB: desktopController.plots.length > 1 ? desktopController.plots[1] : ({})
    property var plotC: desktopController.plots.length > 2 ? desktopController.plots[2] : ({})
    property string activeGateTool: "rectangle"
    property string derivedMetricDraftKind: "positive_fraction"
    property string derivedMetricDraftChannel: ""
    property string derivedMetricDraftNumeratorChannel: ""
    property string derivedMetricDraftDenominatorChannel: ""
    property string derivedMetricDraftNegativePopulation: "__all__"
    property string derivedMetricDraftThreshold: "1.00"
    property bool figureExportInProgress: false
    property bool showPlotViewEditors: false

    function sampleMetadataSummary(metadata) {
        var parts = []
        if (metadata) {
            if (metadata.treatment)
                parts.push(metadata.treatment)
            if (metadata.timepoint)
                parts.push(metadata.timepoint)
            if (metadata.donor)
                parts.push("Donor " + metadata.donor)
            if (metadata.panel)
                parts.push(metadata.panel)
        }
        return parts.length > 0 ? parts.join(" • ") : "Metadata: not set"
    }

    function transformIndex(kind) {
        if (kind === "signed_log10")
            return 1
        if (kind === "asinh")
            return 2
        if (kind === "biexponential")
            return 3
        if (kind === "logicle")
            return 4
        return 0
    }

    function transformKindAt(index) {
        if (index === 1)
            return "signed_log10"
        if (index === 2)
            return "asinh"
        if (index === 3)
            return "biexponential"
        if (index === 4)
            return "logicle"
        return "linear"
    }

    function plotAxisLabel(plot) {
        if ((plot.kind || "") === "histogram")
            return (plot.x_channel || "Channel") + " histogram"
        return (plot.x_channel || "x") + " vs " + (plot.y_channel || "y")
    }

    function plotHelperText(plot) {
        if (window.activeGateTool === "pan")
            return "Drag to pan the current replayable plot view."
        if (window.activeGateTool === "edit")
            return (plot.kind || "") === "histogram"
                    ? "Select a range population, then drag its min/max handles or body to append a replayable edit."
                    : "Select a rectangle or polygon population, then drag its handles or body to append a replayable edit."
        if ((plot.kind || "") === "histogram")
            return "Drag horizontally, enter exact min/max thresholds, or use Low Gate / High Gate for midpoint shortcuts."
        return window.activeGateTool === "rectangle"
                ? "Drag to author a rectangle gate on this projection"
                : "Click to place polygon vertices, then right-click to finish"
    }

    function plotRangeBoundText(plot, axisName, boundName) {
        if (boundName === undefined) {
            boundName = axisName
            axisName = "x_range"
        }
        const range = plot[axisName] || {}
        const numeric = Number(range[boundName])
        return isFinite(numeric) ? numeric.toFixed(2) : ""
    }

    function commitPlotViewRange(plot, xMinText, xMaxText, yMinText, yMaxText) {
        return desktopController.setPlotViewRange(
                    plot.id || "",
                    Number(xMinText),
                    Number(xMaxText),
                    Number(yMinText),
                    Number(yMaxText))
    }

    function commitNumericHistogramRange(plot, minText, maxText) {
        return desktopController.createHistogramRangeGateForPlot(
                    plot.id || "",
                    Number(minText),
                    Number(maxText))
    }

    function selectedPopulationObject() {
        for (let i = 0; i < desktopController.populations.length; ++i) {
            const population = desktopController.populations[i]
            if (population.key === desktopController.selectedPopulationKey)
                return population
        }
        return ({})
    }

    function selectedGateGeometry() {
        return window.selectedPopulationObject().gate_geometry || ({})
    }

    function selectedGateNumber(fieldName) {
        const numeric = Number(window.selectedGateGeometry()[fieldName])
        return isFinite(numeric) ? numeric.toFixed(2) : ""
    }

    function selectedGateVerticesText() {
        const vertices = window.selectedGateGeometry().vertices || []
        let rows = []
        for (let i = 0; i < vertices.length; ++i) {
            const vertex = vertices[i] || {}
            const x = Number(vertex.x)
            const y = Number(vertex.y)
            if (isFinite(x) && isFinite(y))
                rows.push(x.toFixed(2) + "," + y.toFixed(2))
        }
        return rows.join("\n")
    }

    function safeFileStem(value) {
        const text = String(value || "parallax-figure").trim().replace(/[^A-Za-z0-9._-]+/g, "_")
        return text.length > 0 ? text : "parallax-figure"
    }

    function exportPlotCard(card, plot, format) {
        const normalizedFormat = format === "pdf" ? "pdf" : "png"
        const stem = window.safeFileStem(plot.title || plot.id || "parallax-plot")
        const suggested = stem + "." + normalizedFormat
        const path = normalizedFormat === "pdf"
                     ? desktopController.chooseFigurePdfExportPath(suggested)
                     : desktopController.chooseFigureExportPath(suggested)
        if (path === "")
            return

        window.figureExportInProgress = true
        Qt.callLater(function () {
            const targetWidth = Math.max(1800, Math.round(card.width * 3))
            const targetHeight = Math.max(1200, Math.round(card.height * 3))
            card.grabToImage(function (result) {
                let ok = false
                if (normalizedFormat === "pdf") {
                    const capturePath = desktopController.temporaryFigureCapturePath(stem + ".png")
                    if (result.saveToFile(capturePath)) {
                        ok = desktopController.exportFigurePdfFromImage(
                                    capturePath,
                                    path,
                                    plot.title || plot.id || "Parallax figure")
                    } else {
                        desktopController.reportFigureExportFailure("Failed to capture figure for " + path)
                    }
                } else {
                    ok = result.saveToFile(path)
                }
                window.figureExportInProgress = false
                if (!ok && normalizedFormat !== "pdf")
                    desktopController.reportFigureExportFailure("Failed to save figure to " + path)
            }, Qt.size(targetWidth, targetHeight))
        })
    }

    function exportPlotReportPdf() {
        const sampleName = desktopController.sample.display_name || "Parallax"
        const path = desktopController.chooseFigureReportPdfExportPath(
                    window.safeFileStem(sampleName) + "-plot-report.pdf")
        if (path === "")
            return

        const entries = [
                    { "card": plotACard, "plot": plotA, "suffix": "plot-a" },
                    { "card": plotBCard, "plot": plotB, "suffix": "plot-b" },
                    { "card": plotCCard, "plot": plotC, "suffix": "plot-c" }
                ]
        const capturePaths = []

        function fail(message) {
            desktopController.discardTemporaryFigureCaptures(capturePaths)
            window.figureExportInProgress = false
            desktopController.reportFigureExportFailure(message)
        }

        function captureAt(index) {
            if (index >= entries.length) {
                desktopController.exportFigureReportPdfFromImages(
                            capturePaths,
                            path,
                            sampleName + " plot report")
                window.figureExportInProgress = false
                return
            }

            const entry = entries[index]
            const stem = window.safeFileStem((entry.plot.title || entry.plot.id || entry.suffix) + "-" + entry.suffix)
            const capturePath = desktopController.temporaryFigureCapturePath(stem + ".png")
            const targetWidth = Math.max(1800, Math.round(entry.card.width * 3))
            const targetHeight = Math.max(1200, Math.round(entry.card.height * 3))
            entry.card.grabToImage(function (result) {
                if (!result.saveToFile(capturePath)) {
                    fail("Failed to capture plot report image for " + path)
                    return
                }
                capturePaths.push(capturePath)
                captureAt(index + 1)
            }, Qt.size(targetWidth, targetHeight))
        }

        window.figureExportInProgress = true
        Qt.callLater(function () {
            captureAt(0)
        })
    }

    function compensationOverrideExample() {
        const channels = desktopController.sample.channels || []
        if (channels.length >= 2)
            return "2," + channels[0] + "," + channels[1] + ",1,0,0,1"
        return "2,FITC-A,PE-A,1,0,0,1"
    }

    function formatPercent(value) {
        const numeric = Number(value)
        if (!isFinite(numeric))
            return "0.0%"
        return (numeric * 100).toFixed(1) + "%"
    }

    function formatSignedPercent(value) {
        const numeric = Number(value)
        if (!isFinite(numeric))
            return "n/a"
        const scaled = numeric * 100
        const prefix = scaled > 0.0001 ? "+" : ""
        return prefix + scaled.toFixed(1) + "%"
    }

    function formatPercentOrNA(value) {
        const numeric = Number(value)
        if (!isFinite(numeric))
            return "n/a"
        return (numeric * 100).toFixed(1) + "%"
    }

    function formatStatValue(value) {
        if (value === null || value === undefined || value === "")
            return "n/a"
        const numeric = Number(value)
        if (!isFinite(numeric))
            return "n/a"
        return numeric.toFixed(2)
    }

    function listIndex(values, value) {
        for (let index = 0; index < values.length; ++index) {
            if (values[index] === value)
                return index
        }
        return values.length > 0 ? 0 : -1
    }

    function metricChannels() {
        return desktopController.sample.channels || []
    }

    function fallbackChannel(channels, preferredIndex) {
        if (channels.length === 0)
            return ""
        const index = Math.min(Math.max(preferredIndex, 0), channels.length - 1)
        return channels[index]
    }

    function fallbackNegativePopulationKey() {
        const populations = desktopController.populations || []
        for (let i = 0; i < populations.length; ++i) {
            if (populations[i].key !== desktopController.selectedPopulationKey)
                return populations[i].key
        }
        return "__all__"
    }

    function populationIndex(populations, key) {
        for (let i = 0; i < populations.length; ++i) {
            if (populations[i].key === key)
                return i
        }
        return populations.length > 0 ? 0 : -1
    }

    function syncDerivedMetricDraft() {
        const metric = desktopController.derivedMetric || {}
        const channels = window.metricChannels()
        window.derivedMetricDraftKind = metric.kind || "positive_fraction"
        window.derivedMetricDraftChannel = metric.channel || window.fallbackChannel(channels, 0)
        window.derivedMetricDraftNumeratorChannel =
                metric.numerator_channel || window.fallbackChannel(channels, 0)
        window.derivedMetricDraftDenominatorChannel =
                metric.denominator_channel || window.fallbackChannel(channels, channels.length > 1 ? 1 : 0)
        window.derivedMetricDraftNegativePopulation =
                metric.negative_population || window.fallbackNegativePopulationKey()
        const threshold = Number(metric.threshold)
        window.derivedMetricDraftThreshold = isFinite(threshold) ? threshold.toFixed(2) : "1.00"
    }

    function derivedMetricKindIndex(kind) {
        if (kind === "median_signal")
            return 1
        if (kind === "geometric_mean_signal")
            return 2
        if (kind === "stain_index")
            return 3
        if (kind === "mean_ratio")
            return 4
        return 0
    }

    function formatDerivedMetricValue(value, kind) {
        const numeric = Number(value)
        if (!isFinite(numeric))
            return "n/a"
        if (kind === "positive_fraction")
            return window.formatPercent(numeric)
        return numeric.toFixed(3)
    }

    function formatSignedDerivedMetricValue(value, kind) {
        const numeric = Number(value)
        if (!isFinite(numeric))
            return "n/a"
        if (kind === "positive_fraction")
            return window.formatSignedPercent(numeric)
        const prefix = numeric > 0.0001 ? "+" : ""
        return prefix + numeric.toFixed(3)
    }

    function derivedMetricLabel() {
        return desktopController.derivedMetric.label || "Derived metric"
    }

    Component.onCompleted: window.syncDerivedMetricDraft()

    Connections {
        target: desktopController

        function onSnapshotChanged() {
            window.syncDerivedMetricDraft()
        }
    }

    Rectangle {
        anchors.fill: parent
        gradient: Gradient {
            GradientStop { position: 0.0; color: "#faf7f0" }
            GradientStop { position: 1.0; color: "#e4d6bc" }
        }
    }

    ColumnLayout {
        anchors.fill: parent
        anchors.margins: 24
        spacing: 18

        Rectangle {
            Layout.fillWidth: true
            radius: 24
            color: "#17342a"
            border.width: 1
            border.color: "#345246"
            implicitHeight: 168

            ColumnLayout {
                anchors.fill: parent
                anchors.margins: 24
                spacing: 10

                Text {
                    text: "Parallax"
                    color: "#f3efe5"
                    font.pixelSize: 34
                    font.weight: Font.DemiBold
                }

                Text {
                    text: "A local-first cytometry workstation backed by a stateful Rust analysis session"
                    color: "#c9ddd1"
                    font.pixelSize: 18
                }

                RowLayout {
                    spacing: 14

                    Rectangle {
                        radius: 999
                        color: "#29463b"
                        implicitHeight: 34
                        implicitWidth: statusLabel.width + 26

                        Text {
                            id: statusLabel
                            anchors.centerIn: parent
                            text: "Status: " + desktopController.status
                            color: "#f7f3ea"
                            font.pixelSize: 14
                            font.weight: Font.Medium
                        }
                    }

                    Text {
                        text: "Sample " + (desktopController.sample.display_name || "Demo Sample")
                        color: "#d6e6dc"
                        font.pixelSize: 14
                    }

                    Text {
                        text: "Events " + (desktopController.sample.event_count || 0)
                        color: "#d6e6dc"
                        font.pixelSize: 14
                    }

                    Text {
                        text: "Commands " + desktopController.commandCount
                        color: "#d6e6dc"
                        font.pixelSize: 14
                    }

                    Text {
                        text: "Log " + desktopController.commandLogHash
                        color: "#9cb7a9"
                        font.family: "Menlo"
                        font.pixelSize: 13
                    }

                    Text {
                        text: "Exec " + desktopController.executionHash
                        color: "#9cb7a9"
                        font.family: "Menlo"
                        font.pixelSize: 13
                    }
                }
            }
        }

        RowLayout {
            Layout.fillWidth: true
            Layout.fillHeight: true
            spacing: 18

            Rectangle {
                Layout.preferredWidth: 320
                Layout.fillHeight: true
                radius: 22
                color: "#fffaf1"
                border.width: 1
                border.color: "#dcc8a0"

                ScrollView {
                    anchors.fill: parent
                    anchors.margins: 20
                    // Without clipping, scrolled sidebar content paints over
                    // the masthead above it.
                    clip: true

                    Column {
                        width: parent.width
                        spacing: 18

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Samples"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Button {
                                text: "Import FCS Files"
                                onClicked: desktopController.importFcsFiles()
                            }

                            Button {
                                text: "Import FCS Folder"
                                onClicked: desktopController.importFcsFolder()
                            }

                            Row {
                                spacing: 10

                                Button {
                                    text: "Load Workspace"
                                    onClicked: desktopController.loadWorkspace()
                                }

                                Button {
                                    text: "Save Workspace As"
                                    onClicked: desktopController.saveWorkspaceAs()
                                }
                            }

                            Row {
                                spacing: 10

                                Button {
                                    text: "Load Bundle"
                                    onClicked: desktopController.loadWorkspaceBundle()
                                }

                                Button {
                                    text: "Save Portable Bundle"
                                    onClicked: desktopController.saveWorkspaceBundleAs()
                                }
                            }

                            Button {
                                text: "Export Stats CSV"
                                onClicked: desktopController.exportStatsCsv()
                            }

                            Button {
                                text: "Apply Template To Other Samples"
                                enabled: desktopController.samples.length > 1
                                onClicked: desktopController.applyActiveTemplateToOtherSamples()
                            }

                            Row {
                                spacing: 10

                                Button {
                                    text: "Save Gate Template"
                                    enabled: desktopController.commandCount > 0
                                    onClicked: desktopController.saveActiveGateTemplateAs()
                                }

                                Button {
                                    text: "Load Gate Template"
                                    onClicked: desktopController.loadGateTemplate()
                                }
                            }

                            Button {
                                text: "Export Batch Stats CSV"
                                enabled: desktopController.samples.length > 1
                                onClicked: desktopController.exportBatchStatsCsv()
                            }

                            Button {
                                text: "Export Selected Comparison CSV"
                                enabled: desktopController.samples.length > 1
                                onClicked: desktopController.exportSelectedPopulationComparisonCsv()
                            }

                            Button {
                                text: "Export Cohort Summary CSV"
                                enabled: desktopController.samples.length > 1
                                onClicked: desktopController.exportSelectedPopulationGroupSummaryCsv()
                            }

                            Button {
                                text: "Export Derived Metric CSV"
                                onClicked: desktopController.exportSelectedPopulationDerivedMetricCsv()
                            }

                            Button {
                                text: "Export Plot Report PDF"
                                enabled: !window.figureExportInProgress
                                onClicked: window.exportPlotReportPdf()
                            }

                            Text {
                                width: parent.width
                                text: desktopController.samples.length > 1
                                      ? "Switch between imported samples without leaving the local Rust session."
                                      : "Import one or more FCS files to replace the demo sample with a multi-sample session."
                                color: "#6d5941"
                                font.pixelSize: 13
                                wrapMode: Text.WordWrap
                            }

                            Text {
                                width: parent.width
                                text: desktopController.samples.length > 1
                                      ? "Batch actions use the active sample's current gate log as a template for the other loaded samples. Named gate templates can also be saved, loaded onto the active sample after validation, and then applied across the batch."
                                      : "Save a named gate template from the active sample, or load one onto the active sample after validation. Batch workflows appear after you load more than one sample."
                                color: "#6d5941"
                                font.pixelSize: 13
                                wrapMode: Text.WordWrap
                            }

                            Rectangle {
                                id: gateTemplateReadinessCard
                                width: parent.width
                                height: gateTemplateReadinessContent.implicitHeight + 20
                                radius: 14
                                visible: desktopController.samples.length > 1
                                property var readiness: desktopController.gateTemplateReadiness || ({})
                                property string readinessStatus: readiness.status || "empty"
                                color: readinessStatus === "ready" ? "#e7f0eb"
                                      : readinessStatus === "partial" ? "#f6efe1" : "#f7ede8"
                                border.width: 1
                                border.color: readinessStatus === "ready" ? "#9fbea9"
                                              : readinessStatus === "partial" ? "#d3c2a0" : "#d49b82"

                                Column {
                                    id: gateTemplateReadinessContent
                                    anchors.fill: parent
                                    anchors.margins: 10
                                    spacing: 5

                                    Text {
                                        width: parent.width
                                        text: "Gate Template Readiness: "
                                              + (gateTemplateReadinessCard.readinessStatus === "ready" ? "Ready"
                                                 : gateTemplateReadinessCard.readinessStatus === "partial" ? "Partial"
                                                 : gateTemplateReadinessCard.readinessStatus === "blocked" ? "Blocked"
                                                 : "No template yet")
                                        color: "#2e2216"
                                        font.pixelSize: 14
                                        font.weight: Font.DemiBold
                                        wrapMode: Text.WordWrap
                                    }

                                    Text {
                                        width: parent.width
                                        text: (gateTemplateReadinessCard.readiness.command_count || 0)
                                              + " gate command(s) from "
                                              + (gateTemplateReadinessCard.readiness.source_display_name || "active sample")
                                              + " • "
                                              + (gateTemplateReadinessCard.readiness.compatible_target_count || 0)
                                              + " of "
                                              + (gateTemplateReadinessCard.readiness.target_sample_count || 0)
                                              + " target sample(s) compatible"
                                        color: "#6d5941"
                                        font.pixelSize: 12
                                        wrapMode: Text.WordWrap
                                    }

                                    Text {
                                        width: parent.width
                                        text: gateTemplateReadinessCard.readiness.message || ""
                                        color: gateTemplateReadinessCard.readinessStatus === "ready" ? "#4f695c" : "#8b4f3d"
                                        font.pixelSize: 12
                                        wrapMode: Text.WordWrap
                                    }
                                }
                            }

                            Text {
                                width: parent.width
                                text: desktopController.workspacePath === ""
                                      ? "Workspace: not saved yet"
                                      : "Workspace: " + desktopController.workspacePath
                                color: "#8a7354"
                                font.pixelSize: 12
                                wrapMode: Text.WordWrap
                            }

                            Text {
                                text: "Active Sample Group"
                                color: "#2e2216"
                                font.pixelSize: 15
                                font.weight: Font.Medium
                            }

                            Row {
                                width: parent.width
                                spacing: 8

                                TextField {
                                    id: activeSampleGroupField
                                    width: parent.width - 128
                                    text: desktopController.sample.group_label || "Ungrouped"
                                    placeholderText: "Ungrouped"
                                    selectByMouse: true
                                    onEditingFinished: desktopController.setActiveSampleGroupLabel(text)
                                }

                                Button {
                                    text: "Apply"
                                    onClicked: desktopController.setActiveSampleGroupLabel(activeSampleGroupField.text)
                                }
                            }

                            Column {
                                id: sampleMetadataEditor
                                width: parent.width
                                spacing: 8
                                property var metadata: desktopController.sample.metadata || ({})

                                Text {
                                    text: "Sample Metadata"
                                    color: "#2e2216"
                                    font.pixelSize: 15
                                    font.weight: Font.Medium
                                }

                                Text {
                                    width: parent.width
                                    text: "Capture assay context for batch review, exports, and portable analysis packages."
                                    color: "#6d5941"
                                    font.pixelSize: 12
                                    wrapMode: Text.WordWrap
                                }

                                GridLayout {
                                    width: parent.width
                                    columns: 2
                                    columnSpacing: 8
                                    rowSpacing: 8

                                    TextField {
                                        id: metadataTreatmentField
                                        Layout.fillWidth: true
                                        text: sampleMetadataEditor.metadata.treatment || ""
                                        placeholderText: "Treatment"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: metadataTimepointField
                                        Layout.fillWidth: true
                                        text: sampleMetadataEditor.metadata.timepoint || ""
                                        placeholderText: "Timepoint"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: metadataDonorField
                                        Layout.fillWidth: true
                                        text: sampleMetadataEditor.metadata.donor || ""
                                        placeholderText: "Donor"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: metadataReplicateField
                                        Layout.fillWidth: true
                                        text: sampleMetadataEditor.metadata.replicate || ""
                                        placeholderText: "Replicate"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: metadataPlateField
                                        Layout.fillWidth: true
                                        text: sampleMetadataEditor.metadata.plate || ""
                                        placeholderText: "Plate"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: metadataWellField
                                        Layout.fillWidth: true
                                        text: sampleMetadataEditor.metadata.well || ""
                                        placeholderText: "Well"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: metadataControlRoleField
                                        Layout.fillWidth: true
                                        text: sampleMetadataEditor.metadata.control_role || ""
                                        placeholderText: "Control role"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: metadataOperatorField
                                        Layout.fillWidth: true
                                        text: sampleMetadataEditor.metadata["operator"] || ""
                                        placeholderText: "Operator"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: metadataCytometerField
                                        Layout.fillWidth: true
                                        text: sampleMetadataEditor.metadata.cytometer || ""
                                        placeholderText: "Cytometer"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: metadataPanelField
                                        Layout.fillWidth: true
                                        text: sampleMetadataEditor.metadata.panel || ""
                                        placeholderText: "Panel"
                                        selectByMouse: true
                                    }
                                }

                                Button {
                                    text: "Apply Metadata"
                                    onClicked: desktopController.setActiveSampleMetadata(
                                                   metadataTreatmentField.text,
                                                   metadataTimepointField.text,
                                                   metadataDonorField.text,
                                                   metadataReplicateField.text,
                                                   metadataPlateField.text,
                                                   metadataWellField.text,
                                                   metadataControlRoleField.text,
                                                   metadataOperatorField.text,
                                                   metadataCytometerField.text,
                                                   metadataPanelField.text)
                                }
                            }

                            Repeater {
                                model: desktopController.samples

                                delegate: Rectangle {
                                    width: parent.width
                                    radius: 14
                                    color: modelData.id === desktopController.selectedSampleId
                                           ? "#dfe8e2"
                                           : "#f6efe1"
                                    border.width: 1
                                    border.color: modelData.id === desktopController.selectedSampleId
                                                  ? "#6f8a7b"
                                                  : "#dcc8a0"
                                    implicitHeight: 108

                                    MouseArea {
                                        anchors.fill: parent
                                        onClicked: desktopController.selectedSampleId = modelData.id
                                    }

                                    Column {
                                        anchors.fill: parent
                                        anchors.margins: 12
                                        spacing: 4

                                        Text {
                                            text: modelData.display_name
                                            color: "#2e2216"
                                            font.pixelSize: 16
                                            font.weight: Font.DemiBold
                                        }

                                        Text {
                                            text: (modelData.event_count || 0) + " events • "
                                                  + (modelData.channel_count || 0) + " channels"
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                        }

                                        Text {
                                            text: "Group: " + (modelData.group_label || "Ungrouped")
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                        }

                                        Text {
                                            width: parent.width
                                            text: window.sampleMetadataSummary(modelData.metadata || ({}))
                                            color: "#6d5941"
                                            font.pixelSize: 12
                                            elide: Text.ElideRight
                                        }

                                        Text {
                                            width: parent.width
                                            text: modelData.source_path || modelData.id
                                            color: "#8a7354"
                                            font.pixelSize: 12
                                            elide: Text.ElideLeft
                                        }
                                    }
                                }
                            }
                        }

                        Column {
                            id: gateRefinementSection
                            width: parent.width
                            spacing: 10

                            property var selectedGate: window.selectedGateGeometry()

                            Text {
                                text: "Gate Refinement"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Text {
                                width: parent.width
                                text: gateRefinementSection.selectedGate.kind
                                      ? "Append a replayable edit for " + desktopController.selectedPopulationKey
                                      : "Select a rectangle, range, or polygon population to edit exact gate geometry."
                                color: "#6d5941"
                                font.pixelSize: 13
                                wrapMode: Text.WordWrap
                            }

                            GridLayout {
                                width: parent.width
                                columns: 2
                                columnSpacing: 8
                                rowSpacing: 8
                                visible: gateRefinementSection.selectedGate.kind === "rectangle"

                                Text {
                                    text: "x min"
                                    color: "#6d5941"
                                    font.pixelSize: 13
                                }

                                TextField {
                                    id: refineRectXMinField
                                    Layout.fillWidth: true
                                    text: window.selectedGateNumber("x_min")
                                    selectByMouse: true
                                }

                                Text {
                                    text: "x max"
                                    color: "#6d5941"
                                    font.pixelSize: 13
                                }

                                TextField {
                                    id: refineRectXMaxField
                                    Layout.fillWidth: true
                                    text: window.selectedGateNumber("x_max")
                                    selectByMouse: true
                                }

                                Text {
                                    text: "y min"
                                    color: "#6d5941"
                                    font.pixelSize: 13
                                }

                                TextField {
                                    id: refineRectYMinField
                                    Layout.fillWidth: true
                                    text: window.selectedGateNumber("y_min")
                                    selectByMouse: true
                                }

                                Text {
                                    text: "y max"
                                    color: "#6d5941"
                                    font.pixelSize: 13
                                }

                                TextField {
                                    id: refineRectYMaxField
                                    Layout.fillWidth: true
                                    text: window.selectedGateNumber("y_max")
                                    selectByMouse: true
                                }
                            }

                            GridLayout {
                                width: parent.width
                                columns: 2
                                columnSpacing: 8
                                rowSpacing: 8
                                visible: gateRefinementSection.selectedGate.kind === "range"

                                Text {
                                    text: "min"
                                    color: "#6d5941"
                                    font.pixelSize: 13
                                }

                                TextField {
                                    id: refineRangeMinField
                                    Layout.fillWidth: true
                                    text: window.selectedGateNumber("min")
                                    selectByMouse: true
                                }

                                Text {
                                    text: "max"
                                    color: "#6d5941"
                                    font.pixelSize: 13
                                }

                                TextField {
                                    id: refineRangeMaxField
                                    Layout.fillWidth: true
                                    text: window.selectedGateNumber("max")
                                    selectByMouse: true
                                }
                            }

                            TextArea {
                                id: refinePolygonVerticesField
                                width: parent.width
                                height: 96
                                visible: gateRefinementSection.selectedGate.kind === "polygon"
                                text: window.selectedGateVerticesText()
                                selectByMouse: true
                                wrapMode: TextEdit.NoWrap
                                placeholderText: "One x,y vertex per line"
                            }

                            Button {
                                text: "Append Gate Edit"
                                enabled: gateRefinementSection.selectedGate.kind === "rectangle"
                                         || gateRefinementSection.selectedGate.kind === "range"
                                         || gateRefinementSection.selectedGate.kind === "polygon"
                                onClicked: {
                                    if (gateRefinementSection.selectedGate.kind === "rectangle") {
                                        desktopController.updateRectangleGate(
                                                    desktopController.selectedPopulationKey,
                                                    Number(refineRectXMinField.text),
                                                    Number(refineRectXMaxField.text),
                                                    Number(refineRectYMinField.text),
                                                    Number(refineRectYMaxField.text))
                                    } else if (gateRefinementSection.selectedGate.kind === "range") {
                                        desktopController.updateRangeGate(
                                                    desktopController.selectedPopulationKey,
                                                    Number(refineRangeMinField.text),
                                                    Number(refineRangeMaxField.text))
                                    } else if (gateRefinementSection.selectedGate.kind === "polygon") {
                                        desktopController.updatePolygonGateFromText(
                                                    desktopController.selectedPopulationKey,
                                                    refinePolygonVerticesField.text)
                                    }
                                }
                            }
                        }

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Assay Workflows"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Text {
                                width: parent.width
                                text: "Channel-aware workflow suggestions are advisory only. Nothing runs until you draw gates, apply presets, or export results."
                                color: "#6d5941"
                                font.pixelSize: 13
                                wrapMode: Text.WordWrap
                            }

                            Repeater {
                                model: desktopController.sample.assay_workflows || []

                                delegate: Rectangle {
                                    id: assayWorkflowCard
                                    width: parent.width
                                    height: assayWorkflowColumn.implicitHeight + 20
                                    radius: 14
                                    property string workflowStatus: modelData.status || "missing"
                                    color: workflowStatus === "compatible" ? "#e7f0eb"
                                          : workflowStatus === "partial" ? "#f6efe1" : "#f7ede8"
                                    border.width: 1
                                    border.color: workflowStatus === "compatible" ? "#9fbea9"
                                                  : workflowStatus === "partial" ? "#d3c2a0" : "#d49b82"

                                    Column {
                                        id: assayWorkflowColumn
                                        anchors.fill: parent
                                        anchors.margins: 10
                                        spacing: 5

                                        Text {
                                            width: parent.width
                                            text: modelData.name + "  •  "
                                                  + (assayWorkflowCard.workflowStatus === "compatible" ? "Compatible"
                                                     : assayWorkflowCard.workflowStatus === "partial" ? "Partial match"
                                                     : "Missing markers")
                                            color: "#2e2216"
                                            font.pixelSize: 14
                                            font.weight: Font.DemiBold
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            width: parent.width
                                            text: modelData.summary || ""
                                            color: "#6d5941"
                                            font.pixelSize: 12
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            width: parent.width
                                            visible: (modelData.matched_channels || []).length > 0
                                            text: "Matched: " + (modelData.matched_channels || []).join(", ")
                                            color: "#4f695c"
                                            font.pixelSize: 12
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            width: parent.width
                                            visible: (modelData.missing_markers || []).length > 0
                                            text: "Missing: " + (modelData.missing_markers || []).join(", ")
                                            color: "#8b4f3d"
                                            font.pixelSize: 12
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            width: parent.width
                                            visible: (modelData.suggested_steps || []).length > 0
                                            text: "Next: " + (modelData.suggested_steps || [])[0]
                                            color: "#6d5941"
                                            font.pixelSize: 12
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            width: parent.width
                                            text: "Outputs: " + (modelData.recommended_outputs || []).join(" • ")
                                            color: "#6d5941"
                                            font.pixelSize: 12
                                            wrapMode: Text.WordWrap
                                        }
                                    }
                                }
                            }
                        }

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Derived Metric"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Text {
                                width: parent.width
                                text: window.derivedMetricLabel()
                                      + " is evaluated on the selected population for every loaded sample."
                                color: "#6d5941"
                                font.pixelSize: 13
                                wrapMode: Text.WordWrap
                            }

                            ComboBox {
                                width: parent.width
                                model: [
                                    "Positive Fraction",
                                    "Median Signal",
                                    "gMFI Signal",
                                    "Stain Index",
                                    "Mean Ratio"
                                ]
                                currentIndex: window.derivedMetricKindIndex(window.derivedMetricDraftKind)
                                onActivated: {
                                    window.derivedMetricDraftKind = currentIndex === 4
                                            ? "mean_ratio"
                                            : currentIndex === 3
                                              ? "stain_index"
                                            : currentIndex === 2
                                              ? "geometric_mean_signal"
                                              : currentIndex === 1
                                                ? "median_signal"
                                              : "positive_fraction"
                                }
                            }

                            Column {
                                width: parent.width
                                spacing: 8
                                visible: window.derivedMetricDraftKind === "positive_fraction"

                                ComboBox {
                                    width: parent.width
                                    model: desktopController.sample.channels || []
                                    currentIndex: window.listIndex(model, window.derivedMetricDraftChannel)
                                    onActivated: window.derivedMetricDraftChannel = model[currentIndex] || ""
                                }

                                TextField {
                                    id: derivedMetricThresholdField
                                    width: parent.width
                                    text: window.derivedMetricDraftThreshold
                                    placeholderText: "Threshold"
                                    selectByMouse: true
                                    onTextEdited: window.derivedMetricDraftThreshold = text
                                }

                                Button {
                                    text: "Apply Positive Fraction"
                                    enabled: window.derivedMetricDraftChannel !== ""
                                    onClicked: desktopController.setDerivedMetricPositiveFraction(
                                                   window.derivedMetricDraftChannel,
                                                   Number(derivedMetricThresholdField.text))
                                }
                            }

                            Column {
                                width: parent.width
                                spacing: 8
                                visible: window.derivedMetricDraftKind === "mean_ratio"

                                ComboBox {
                                    width: parent.width
                                    model: desktopController.sample.channels || []
                                    currentIndex: window.listIndex(model, window.derivedMetricDraftNumeratorChannel)
                                    onActivated: window.derivedMetricDraftNumeratorChannel = model[currentIndex] || ""
                                }

                                ComboBox {
                                    width: parent.width
                                    model: desktopController.sample.channels || []
                                    currentIndex: window.listIndex(model, window.derivedMetricDraftDenominatorChannel)
                                    onActivated: window.derivedMetricDraftDenominatorChannel = model[currentIndex] || ""
                                }

                                Button {
                                    text: "Apply Mean Ratio"
                                    enabled: window.derivedMetricDraftNumeratorChannel !== ""
                                             && window.derivedMetricDraftDenominatorChannel !== ""
                                    onClicked: desktopController.setDerivedMetricMeanRatio(
                                                   window.derivedMetricDraftNumeratorChannel,
                                                   window.derivedMetricDraftDenominatorChannel)
                                }
                            }

                            Column {
                                width: parent.width
                                spacing: 8
                                visible: window.derivedMetricDraftKind === "median_signal"

                                ComboBox {
                                    width: parent.width
                                    model: desktopController.sample.channels || []
                                    currentIndex: window.listIndex(model, window.derivedMetricDraftChannel)
                                    onActivated: window.derivedMetricDraftChannel = model[currentIndex] || ""
                                }

                                Button {
                                    text: "Apply Median Signal"
                                    enabled: window.derivedMetricDraftChannel !== ""
                                    onClicked: desktopController.setDerivedMetricMedianSignal(
                                                   window.derivedMetricDraftChannel)
                                }
                            }

                            Column {
                                width: parent.width
                                spacing: 8
                                visible: window.derivedMetricDraftKind === "geometric_mean_signal"

                                ComboBox {
                                    width: parent.width
                                    model: desktopController.sample.channels || []
                                    currentIndex: window.listIndex(model, window.derivedMetricDraftChannel)
                                    onActivated: window.derivedMetricDraftChannel = model[currentIndex] || ""
                                }

                                Text {
                                    width: parent.width
                                    text: "Requires strictly positive values in the selected population."
                                    color: "#7c6a53"
                                    font.pixelSize: 12
                                    wrapMode: Text.WordWrap
                                }

                                Button {
                                    text: "Apply gMFI Signal"
                                    enabled: window.derivedMetricDraftChannel !== ""
                                    onClicked: desktopController.setDerivedMetricGeometricMeanSignal(
                                                   window.derivedMetricDraftChannel)
                                }
                            }

                            Column {
                                width: parent.width
                                spacing: 8
                                visible: window.derivedMetricDraftKind === "stain_index"

                                ComboBox {
                                    width: parent.width
                                    model: desktopController.sample.channels || []
                                    currentIndex: window.listIndex(model, window.derivedMetricDraftChannel)
                                    onActivated: window.derivedMetricDraftChannel = model[currentIndex] || ""
                                }

                                ComboBox {
                                    width: parent.width
                                    model: desktopController.populations || []
                                    textRole: "population_id"
                                    currentIndex: window.populationIndex(
                                                      model,
                                                      window.derivedMetricDraftNegativePopulation)
                                    onActivated: {
                                        const population = model[currentIndex] || ({})
                                        window.derivedMetricDraftNegativePopulation =
                                                population.key || "__all__"
                                    }
                                }

                                Text {
                                    width: parent.width
                                    text: "Uses the selected population as positive and the chosen population as negative/background."
                                    color: "#7c6a53"
                                    font.pixelSize: 12
                                    wrapMode: Text.WordWrap
                                }

                                Button {
                                    text: "Apply Stain Index"
                                    enabled: window.derivedMetricDraftChannel !== ""
                                             && window.derivedMetricDraftNegativePopulation !== ""
                                    onClicked: desktopController.setDerivedMetricStainIndex(
                                                   window.derivedMetricDraftChannel,
                                                   window.derivedMetricDraftNegativePopulation)
                                }
                            }
                        }

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Analysis Settings"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            CheckBox {
                                text: desktopController.sample.compensation_override_active
                                      ? "Apply Compensation Override"
                                      : desktopController.sample.compensation_available
                                      ? "Apply Parsed Compensation"
                                      : "No Compensation Matrix In Sample"
                                enabled: desktopController.sample.compensation_available || false
                                checked: desktopController.sample.compensation_enabled || false
                                onClicked: desktopController.setCompensationEnabled(checked)
                            }

                            Text {
                                width: parent.width
                                text: desktopController.sample.compensation_source_key
                                      ? "Source: " + desktopController.sample.compensation_source_key
                                        + (desktopController.sample.compensation_override_active ? " (manual override)" : " (parsed from FCS)")
                                      : "Transforms and compensation are replayed before every gate redraw."
                                color: "#6d5941"
                                font.pixelSize: 13
                                wrapMode: Text.WordWrap
                            }

                            Rectangle {
                                id: compensationQcCard
                                width: parent.width
                                height: compensationQcColumn.implicitHeight + 20
                                radius: 14
                                property var qc: desktopController.sample.compensation_qc || ({})
                                color: qc.status === "ready" ? "#e7f0eb"
                                      : qc.status === "warning" ? "#f7ede8" : "#f7f4ed"
                                border.width: 1
                                border.color: qc.status === "ready" ? "#9fbea9"
                                              : qc.status === "warning" ? "#d49b82" : "#d3c2a0"

                                Column {
                                    id: compensationQcColumn
                                    anchors.fill: parent
                                    anchors.margins: 10
                                    spacing: 5

                                    Text {
                                        width: parent.width
                                        text: "Compensation QC: "
                                              + (compensationQcCard.qc.status === "ready" ? "Applied"
                                                 : compensationQcCard.qc.status === "available" ? "Available"
                                                 : compensationQcCard.qc.status === "warning" ? "Needs review"
                                                 : "Not available")
                                        color: "#2e2216"
                                        font.pixelSize: 14
                                        font.weight: Font.DemiBold
                                        wrapMode: Text.WordWrap
                                    }

                                    Text {
                                        width: parent.width
                                        text: compensationQcCard.qc.message || ""
                                        color: "#6d5941"
                                        font.pixelSize: 12
                                        wrapMode: Text.WordWrap
                                    }

                                    Text {
                                        width: parent.width
                                        visible: compensationQcCard.qc.available || false
                                        text: "Matrix "
                                              + Number(compensationQcCard.qc.dimension || 0).toFixed(0)
                                              + "x"
                                              + Number(compensationQcCard.qc.dimension || 0).toFixed(0)
                                              + " • matched "
                                              + ((compensationQcCard.qc.matched_channels || []).length)
                                              + " channel(s)"
                                              + " • max spillover "
                                              + window.formatStatValue(compensationQcCard.qc.off_diagonal_abs_max)
                                        color: "#6d5941"
                                        font.pixelSize: 12
                                        wrapMode: Text.WordWrap
                                    }

                                    Repeater {
                                        model: compensationQcCard.qc.warnings || []

                                        delegate: Text {
                                            width: compensationQcColumn.width
                                            text: "• " + modelData
                                            color: "#8b4f3d"
                                            font.pixelSize: 12
                                            wrapMode: Text.WordWrap
                                        }
                                    }
                                }
                            }

                            Column {
                                width: parent.width
                                spacing: 6

                                Text {
                                    width: parent.width
                                    text: "Manual Compensation Override"
                                    color: "#2e2216"
                                    font.pixelSize: 14
                                    font.weight: Font.DemiBold
                                }

                                Text {
                                    width: parent.width
                                    text: "Paste an FCS spillover string: dimension, channels, then row-major matrix values. Overrides are replayable and QC-checked before use."
                                    color: "#6d5941"
                                    font.pixelSize: 12
                                    wrapMode: Text.WordWrap
                                }

                                TextArea {
                                    id: compensationOverrideField
                                    width: parent.width
                                    height: 84
                                    wrapMode: TextEdit.Wrap
                                    selectByMouse: true
                                    placeholderText: window.compensationOverrideExample()
                                }

                                Row {
                                    spacing: 8

                                    Button {
                                        text: "Apply Override"
                                        enabled: compensationOverrideField.text.trim().length > 0
                                        onClicked: desktopController.setCompensationOverrideFromText(
                                                       compensationOverrideField.text)
                                    }

                                    Button {
                                        text: "Clear Override"
                                        enabled: desktopController.sample.compensation_override_active || false
                                        onClicked: desktopController.clearCompensationOverride()
                                    }
                                }
                            }

                            Repeater {
                                model: desktopController.sample.channel_transforms || []

                                delegate: Row {
                                    width: parent.width
                                    spacing: 10

                                    Text {
                                        width: 120
                                        text: modelData.channel
                                        color: "#2e2216"
                                        font.pixelSize: 13
                                        elide: Text.ElideRight
                                    }

                                    ComboBox {
                                        model: [
                                            "Linear",
                                            "Signed Log10",
                                            "Asinh (150)",
                                            "Biexponential",
                                            "Logicle"
                                        ]
                                        currentIndex: window.transformIndex(modelData.kind || "linear")
                                        onActivated: desktopController.setChannelTransform(
                                                         modelData.channel,
                                                         window.transformKindAt(currentIndex))
                                    }
                                }
                            }
                        }

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Cross-Sample Comparison"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Text {
                                width: parent.width
                                text: desktopController.samples.length > 1
                                      ? "Comparing "
                                        + (desktopController.selectedPopulationComparison.population_id
                                           || desktopController.selectedPopulationStats.population_id
                                           || "All Events")
                                        + " across "
                                        + (desktopController.selectedPopulationComparison.available_sample_count || 0)
                                        + " of "
                                        + desktopController.samples.length
                                        + " loaded samples."
                                      : "Load more than one sample to compare the selected population side by side."
                                color: "#6d5941"
                                font.pixelSize: 13
                                wrapMode: Text.WordWrap
                            }

                            Column {
                                width: parent.width
                                spacing: 8
                                visible: desktopController.samples.length > 1

                                Text {
                                    text: "Batch Assay Readiness"
                                    color: "#2e2216"
                                    font.pixelSize: 15
                                    font.weight: Font.Medium
                                }

                                Repeater {
                                    model: desktopController.assayWorkflowReadiness || []

                                    delegate: Rectangle {
                                        id: assayReadinessCard
                                        width: parent.width
                                        height: assayReadinessContent.implicitHeight + 20
                                        radius: 12
                                        property string readinessStatus: modelData.status || "missing"
                                        color: readinessStatus === "compatible" ? "#e7f0eb"
                                              : readinessStatus === "partial" ? "#f6efe1" : "#f7ede8"
                                        border.width: 1
                                        border.color: readinessStatus === "compatible" ? "#9fbea9"
                                                      : readinessStatus === "partial" ? "#d3c2a0" : "#d49b82"

                                        Column {
                                            id: assayReadinessContent
                                            anchors.fill: parent
                                            anchors.margins: 10
                                            spacing: 4

                                            Text {
                                                width: parent.width
                                                text: modelData.name + "  •  "
                                                      + (assayReadinessCard.readinessStatus === "compatible" ? "Ready across batch"
                                                         : assayReadinessCard.readinessStatus === "partial" ? "Mixed compatibility"
                                                         : "Missing across batch")
                                                color: "#2e2216"
                                                font.pixelSize: 13
                                                font.weight: Font.DemiBold
                                                wrapMode: Text.WordWrap
                                            }

                                            Text {
                                                width: parent.width
                                                text: (modelData.compatible_sample_count || 0)
                                                      + " compatible, "
                                                      + (modelData.partial_sample_count || 0)
                                                      + " partial, "
                                                      + (modelData.missing_sample_count || 0)
                                                      + " missing of "
                                                      + (modelData.sample_count || 0)
                                                      + " samples"
                                                color: "#6d5941"
                                                font.pixelSize: 12
                                                wrapMode: Text.WordWrap
                                            }

                                            Text {
                                                width: parent.width
                                                visible: assayReadinessCard.readinessStatus !== "compatible"
                                                text: "Review sample channel mismatches before applying a gate template or exporting cohort summaries."
                                                color: "#8b4f3d"
                                                font.pixelSize: 12
                                                wrapMode: Text.WordWrap
                                            }
                                        }
                                    }
                                }
                            }

                            Repeater {
                                model: desktopController.selectedPopulationComparison.samples || []

                                delegate: Rectangle {
                                    width: parent.width
                                    radius: 12
                                    color: modelData.is_active_sample ? "#e7f0eb"
                                          : modelData.status === "available" ? "#f7f4ed" : "#f7ede8"
                                    border.width: 1
                                    border.color: modelData.is_active_sample ? "#9fbea9"
                                                : modelData.status === "available" ? "#d8ccb7" : "#dfb9a4"
                                    implicitHeight: comparisonCardContent.implicitHeight + 24

                                    Column {
                                        id: comparisonCardContent
                                        anchors.fill: parent
                                        anchors.margins: 12
                                        spacing: 4

                                        Text {
                                            text: modelData.display_name
                                                  + (modelData.is_active_sample ? "  •  Active baseline" : "")
                                            color: "#2e2216"
                                            font.pixelSize: 15
                                            font.weight: Font.Medium
                                        }

                                        Text {
                                            text: "Group: " + (modelData.group_label || "Ungrouped")
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                        }

                                        Text {
                                            visible: modelData.status === "available"
                                            text: "Events " + (modelData.matched_events || 0)
                                                  + " of " + (modelData.parent_events || 0)
                                                  + "  •  All " + window.formatPercent(modelData.frequency_of_all)
                                                  + "  •  Parent " + window.formatPercent(modelData.frequency_of_parent)
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            visible: modelData.status === "available" && !modelData.is_active_sample
                                            text: "Delta vs active: all "
                                                  + window.formatSignedPercent(modelData.delta_frequency_of_all)
                                                  + "  •  parent "
                                                  + window.formatSignedPercent(modelData.delta_frequency_of_parent)
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            visible: modelData.status === "available"
                                                     && modelData.derived_metric_status === "available"
                                            text: window.derivedMetricLabel() + "  •  "
                                                  + window.formatDerivedMetricValue(
                                                      modelData.derived_metric_value,
                                                      desktopController.derivedMetric.kind)
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            visible: modelData.status === "available"
                                                     && modelData.derived_metric_status === "available"
                                                     && !modelData.is_active_sample
                                            text: "Derived delta vs active: "
                                                  + window.formatSignedDerivedMetricValue(
                                                      modelData.derived_metric_delta_value,
                                                      desktopController.derivedMetric.kind)
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            visible: modelData.status === "available"
                                                     && modelData.derived_metric_status !== "available"
                                                     && (modelData.derived_metric_message || "") !== ""
                                            text: modelData.derived_metric_message
                                            color: "#7a5947"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            visible: modelData.status !== "available"
                                            text: "This population is not present in the current gate history for this sample yet."
                                            color: "#7a5947"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }
                                    }
                                }
                            }
                        }

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Cohort Summary"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Text {
                                width: parent.width
                                text: desktopController.samples.length > 1
                                      ? "Group labels turn the selected-population comparison into condition-aware cohort summaries."
                                      : "Load more than one sample to summarize groups."
                                color: "#6d5941"
                                font.pixelSize: 13
                                wrapMode: Text.WordWrap
                            }

                            Repeater {
                                model: desktopController.selectedPopulationComparison.group_summaries || []

                                delegate: Rectangle {
                                    width: parent.width
                                    radius: 12
                                    color: modelData.is_active_group ? "#eef3f0" : "#f7f4ed"
                                    border.width: 1
                                    border.color: modelData.is_active_group ? "#bfd0c5" : "#d8ccb7"
                                    implicitHeight: cohortCardContent.implicitHeight + 24

                                    Column {
                                        id: cohortCardContent
                                        anchors.fill: parent
                                        anchors.margins: 12
                                        spacing: 4

                                        Text {
                                            text: modelData.group_label
                                                  + (modelData.is_active_group ? "  •  Active cohort" : "")
                                            color: "#2e2216"
                                            font.pixelSize: 15
                                            font.weight: Font.Medium
                                        }

                                        Text {
                                            text: (modelData.available_sample_count || 0)
                                                  + " of " + (modelData.sample_count || 0)
                                                  + " samples available"
                                                  + ((modelData.missing_sample_count || 0) > 0
                                                     ? "  •  " + modelData.missing_sample_count + " missing"
                                                     : "")
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            text: (modelData.available_sample_count || 0) > 0
                                                  ? "Derived metric coverage "
                                                    + (modelData.derived_metric_available_sample_count || 0)
                                                    + " of " + (modelData.available_sample_count || 0)
                                                    + " comparable samples"
                                                    + ((modelData.derived_metric_unavailable_sample_count || 0) > 0
                                                       ? "  •  "
                                                         + modelData.derived_metric_unavailable_sample_count
                                                         + " unavailable"
                                                       : "")
                                                  : "Derived metric coverage n/a until this cohort has the selected population"
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            text: "Mean of all " + window.formatPercentOrNA(modelData.mean_frequency_of_all)
                                                  + "  •  Mean of parent " + window.formatPercentOrNA(modelData.mean_frequency_of_parent)
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            text: window.derivedMetricLabel() + " mean "
                                                  + window.formatDerivedMetricValue(
                                                      modelData.mean_derived_metric_value,
                                                      desktopController.derivedMetric.kind)
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            visible: !modelData.is_active_group
                                            text: "Delta vs active cohort: all "
                                                  + window.formatSignedPercent(modelData.delta_mean_frequency_of_all)
                                                  + "  •  parent "
                                                  + window.formatSignedPercent(modelData.delta_mean_frequency_of_parent)
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }

                                        Text {
                                            visible: !modelData.is_active_group
                                            text: "Derived delta vs active cohort: "
                                                  + window.formatSignedDerivedMetricValue(
                                                      modelData.delta_mean_derived_metric_value,
                                                      desktopController.derivedMetric.kind)
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                            wrapMode: Text.WordWrap
                                        }
                                    }
                                }
                            }
                        }

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Command Presets"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Button {
                                text: desktopController.hasPopulation("lymphocytes")
                                      ? "Lymphocyte Gate Added"
                                      : "Add Lymphocyte Gate"
                                enabled: !desktopController.hasPopulation("lymphocytes")
                                         && desktopController.canApplyPreset("lymphocytes")
                                onClicked: desktopController.applyPresetCommand("lymphocytes")
                            }

                            Button {
                                text: desktopController.hasPopulation("cd3_cd4")
                                      ? "CD3/CD4 Gate Added"
                                      : "Add CD3/CD4 Gate"
                                enabled: !desktopController.hasPopulation("cd3_cd4")
                                         && desktopController.hasPopulation("lymphocytes")
                                         && desktopController.canApplyPreset("cd3_cd4")
                                onClicked: desktopController.applyPresetCommand("cd3_cd4")
                            }

                            Button {
                                text: "Reset Session"
                                onClicked: desktopController.resetSession()
                            }

                            Flow {
                                width: parent.width
                                spacing: 10

                                Button {
                                    text: "Rectangle Tool"
                                    checkable: true
                                    checked: window.activeGateTool === "rectangle"
                                    onClicked: window.activeGateTool = "rectangle"
                                }

                                Button {
                                    text: "Polygon Tool"
                                    checkable: true
                                    checked: window.activeGateTool === "polygon"
                                    onClicked: window.activeGateTool = "polygon"
                                }

                                Button {
                                    text: "Pan Tool"
                                    checkable: true
                                    checked: window.activeGateTool === "pan"
                                    onClicked: window.activeGateTool = "pan"
                                }

                                Button {
                                    text: "Edit Tool"
                                    checkable: true
                                    checked: window.activeGateTool === "edit"
                                    onClicked: window.activeGateTool = "edit"
                                }
                            }

                            Row {
                                spacing: 10

                                Button {
                                    text: "Undo"
                                    enabled: desktopController.canUndo
                                    onClicked: desktopController.undo()
                                }

                                Button {
                                    text: "Redo"
                                    enabled: desktopController.canRedo
                                    onClicked: desktopController.redo()
                                }
                            }

                            Text {
                                width: parent.width
                                text: window.activeGateTool === "pan"
                                      ? "Drag any plot to pan the current replayable view. Use Auto or Focus to return to computed extents."
                                      : window.activeGateTool === "edit"
                                      ? "Select a rectangle, polygon, or histogram range population, then drag its visible handles or body to append a deterministic gate-update command."
                                      : window.activeGateTool === "rectangle"
                                      ? "Drag on scatter plots for rectangle gates, drag across histograms for range gates, enter exact histogram min/max thresholds, use Quadrants for four-way scatter splits, or use Low Gate / High Gate for midpoint histogram gates. Every gate is appended to the Rust command log and becomes a child of the currently selected population."
                                      : "Click to place polygon vertices on either plot, then right-click to commit. Right-click with fewer than three vertices clears the draft."
                                color: "#6d5941"
                                font.pixelSize: 13
                                wrapMode: Text.WordWrap
                            }

                            Text {
                                width: parent.width
                                text: desktopController.sample.source_path
                                      ? "Active file: " + desktopController.sample.source_path
                                      : "Active file: bundled desktop demo sample"
                                color: "#8a7354"
                                font.pixelSize: 12
                                wrapMode: Text.WordWrap
                            }

                            Text {
                                width: parent.width
                                property var acquisition: desktopController.sample.acquisition || ({})
                                visible: acquisition.cytometer || acquisition.date || acquisition.operator || acquisition.well_id
                                text: "Acquisition: "
                                      + (acquisition.cytometer || "instrument not recorded")
                                      + (acquisition.date ? " • " + acquisition.date : "")
                                      + (acquisition.operator ? " • operator " + acquisition.operator : "")
                                      + (acquisition.well_id ? " • well " + acquisition.well_id : "")
                                color: "#8a7354"
                                font.pixelSize: 12
                                wrapMode: Text.WordWrap
                            }
                        }

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Analysis History"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Repeater {
                                model: desktopController.analysisActions

                                delegate: Rectangle {
                                    width: parent.width
                                    radius: 12
                                    color: "#eef3f0"
                                    border.width: 1
                                    border.color: "#bfd0c5"
                                    implicitHeight: 58

                                    Column {
                                        anchors.fill: parent
                                        anchors.margins: 12
                                        spacing: 4

                                        Text {
                                            text: modelData.sequence + ". " + modelData.kind
                                            color: "#214034"
                                            font.pixelSize: 15
                                            font.weight: Font.Medium
                                        }

                                        Text {
                                            text: modelData.summary || ""
                                            color: "#51685c"
                                            font.pixelSize: 13
                                        }
                                    }
                                }
                            }
                        }

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Populations"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Repeater {
                                model: desktopController.populations

                                delegate: Rectangle {
                                    width: parent.width
                                    radius: 14
                                    color: modelData.key === desktopController.selectedPopulationKey
                                           ? "#e5d3ac"
                                           : "#f6efe1"
                                    border.width: 1
                                    border.color: modelData.key === desktopController.selectedPopulationKey
                                                  ? "#9a7b3f"
                                                  : "#dcc8a0"
                                    implicitHeight: 62

                                    MouseArea {
                                        anchors.fill: parent
                                        onClicked: desktopController.selectedPopulationKey = modelData.key
                                    }

                                    Column {
                                        anchors.fill: parent
                                        anchors.margins: 12
                                        spacing: 4

                                        Text {
                                            text: modelData.population_id
                                            color: "#2e2216"
                                            font.pixelSize: 16
                                            font.weight: Font.DemiBold
                                        }

                                        Text {
                                            text: "Matched events: " + modelData.matched_events
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                        }
                                    }
                                }
                            }
                        }

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Population Stats"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Rectangle {
                                width: parent.width
                                radius: 14
                                color: "#eef3f0"
                                border.width: 1
                                border.color: "#bfd0c5"
                                implicitHeight: 110

                                Column {
                                    anchors.fill: parent
                                    anchors.margins: 12
                                    spacing: 6

                                    Text {
                                        text: desktopController.selectedPopulationStats.population_id || "All Events"
                                        color: "#214034"
                                        font.pixelSize: 16
                                        font.weight: Font.DemiBold
                                    }

                                    Text {
                                        text: "Events " + (desktopController.selectedPopulationStats.matched_events || 0)
                                              + " of " + (desktopController.selectedPopulationStats.parent_events || 0)
                                        color: "#51685c"
                                        font.pixelSize: 13
                                    }

                                    Text {
                                        text: "Of all events " + window.formatPercent(
                                                  desktopController.selectedPopulationStats.frequency_of_all)
                                        color: "#51685c"
                                        font.pixelSize: 13
                                    }

                                    Text {
                                        text: "Of parent " + window.formatPercent(
                                                  desktopController.selectedPopulationStats.frequency_of_parent)
                                        color: "#51685c"
                                        font.pixelSize: 13
                                    }
                                }
                            }

                            Repeater {
                                model: desktopController.selectedPopulationStats.channel_stats || []

                                delegate: Rectangle {
                                    width: parent.width
                                    radius: 12
                                    color: "#f7f4ed"
                                    border.width: 1
                                    border.color: "#d8ccb7"
                                    implicitHeight: 82

                                    Column {
                                        anchors.fill: parent
                                        anchors.margins: 12
                                        spacing: 4

                                        Text {
                                            text: modelData.channel || ""
                                            color: "#2e2216"
                                            font.pixelSize: 15
                                            font.weight: Font.Medium
                                        }

                                        Text {
                                            text: "Mean " + window.formatStatValue(modelData.mean)
                                                  + "  •  Median " + window.formatStatValue(modelData.median)
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                        }

                                        Text {
                                            text: "gMFI " + window.formatStatValue(modelData.geometric_mean)
                                                  + "  •  P5/P95 " + window.formatStatValue(modelData.p5)
                                                  + " / " + window.formatStatValue(modelData.p95)
                                                  + "  •  CV " + window.formatStatValue(modelData.cv)
                                            color: "#7c6a53"
                                            font.pixelSize: 12
                                        }
                                    }
                                }
                            }
                        }

                        Column {
                            width: parent.width
                            spacing: 10

                            Text {
                                text: "Command Log"
                                color: "#2e2216"
                                font.pixelSize: 22
                                font.weight: Font.DemiBold
                            }

                            Repeater {
                                model: desktopController.commands

                                delegate: Rectangle {
                                    width: parent.width
                                    radius: 12
                                    color: "#f6efe1"
                                    border.width: 1
                                    border.color: "#dcc8a0"
                                    implicitHeight: 58

                                    Column {
                                        anchors.fill: parent
                                        anchors.margins: 12
                                        spacing: 4

                                        Text {
                                            text: modelData.sequence + ". " + modelData.kind
                                            color: "#2e2216"
                                            font.pixelSize: 15
                                            font.weight: Font.Medium
                                        }

                                        Text {
                                            text: modelData.population_id
                                            color: "#6d5941"
                                            font.pixelSize: 13
                                        }
                                    }
                                }
                            }
                        }

                        Rectangle {
                            width: parent.width
                            radius: 14
                            color: desktopController.lastError === "" ? "#edf4ee" : "#f8ddd3"
                            border.width: 1
                            border.color: desktopController.lastError === "" ? "#b8d2bb" : "#dd8a70"
                            implicitHeight: 92

                            Column {
                                anchors.fill: parent
                                anchors.margins: 14
                                spacing: 6

                                Text {
                                    text: "Bridge Feedback"
                                    color: "#2e2216"
                                    font.pixelSize: 17
                                    font.weight: Font.DemiBold
                                }

                                Text {
                                    width: parent.width
                                    text: desktopController.lastError === ""
                                          ? "Rust session is ready for explicit user-driven commands."
                                          : desktopController.lastError
                                    color: "#594836"
                                    font.pixelSize: 14
                                    wrapMode: Text.WordWrap
                                }
                            }
                        }
                    }
                }
            }

            // The three plot cards keep a usable minimum height; when the window
            // is too short for all of them the column scrolls instead of
            // collapsing the plots into thin strips. The Flickable is not
            // interactive so mouse drags always reach the plot items (gate
            // drawing, editing, panning); the wheel and scrollbar scroll it.
            Item {
                Layout.fillWidth: true
                Layout.fillHeight: true

                Flickable {
                    id: plotScroll
                    anchors.fill: parent
                    clip: true
                    interactive: false
                    contentWidth: width
                    contentHeight: plotColumn.height
                    boundsBehavior: Flickable.StopAtBounds

                    ScrollBar.vertical: ScrollBar {
                        policy: plotScroll.contentHeight > plotScroll.height + 1
                                ? ScrollBar.AlwaysOn
                                : ScrollBar.AlwaysOff
                    }

                    ColumnLayout {
                        id: plotColumn
                        width: plotScroll.width
                        height: Math.max(plotScroll.height, implicitHeight)
                        spacing: 18

                        Rectangle {
                            id: plotACard
                            Layout.fillWidth: true
                            Layout.preferredHeight: 1
                            Layout.minimumHeight: window.plotCardMinimumHeight
                            Layout.fillHeight: true
                            radius: 22
                            color: "#fffaf1"
                            border.width: 1
                            border.color: "#dcc8a0"

                            ColumnLayout {
                                anchors.fill: parent
                                anchors.margins: 18
                                spacing: 10

                                RowLayout {
                                    Layout.fillWidth: true

                                    Text {
                                        text: plotA.title || "Plot A"
                                        color: "#2e2216"
                                        font.pixelSize: 22
                                        font.weight: Font.DemiBold
                                    }

                                    Item { Layout.fillWidth: true }

                                    Text {
                                        text: "Highlighted " + (plotA.highlight_count || 0)
                                        color: "#6d5941"
                                        font.pixelSize: 14
                                    }
                                }

                                Text {
                                    text: window.plotAxisLabel(plotA)
                                    color: "#6d5941"
                                    font.pixelSize: 14
                                }

                                // Flow (not RowLayout) so the buttons wrap instead of forcing the
                                // card wider than the plot column on narrower windows.
                                Flow {
                                    Layout.fillWidth: true
                                    visible: !window.figureExportInProgress
                                    spacing: 8

                                    Button {
                                        text: "Auto"
                                        onClicked: desktopController.resetPlotView(plotA.id || "")
                                    }

                                    Button {
                                        text: "Focus"
                                        onClicked: desktopController.focusPlotOnSelectedPopulation(plotA.id || "")
                                    }

                                    Button {
                                        text: "Quadrants"
                                        enabled: (plotA.kind || "scatter") !== "histogram"
                                        onClicked: desktopController.createQuadrantGatesForPlot(plotA.id || "")
                                    }

                                    Button {
                                        text: "Low Gate"
                                        enabled: (plotA.kind || "") === "histogram"
                                        onClicked: desktopController.createHistogramLowGateForPlot(plotA.id || "")
                                    }

                                    Button {
                                        text: "High Gate"
                                        enabled: (plotA.kind || "") === "histogram"
                                        onClicked: desktopController.createHistogramHighGateForPlot(plotA.id || "")
                                    }

                                    Button {
                                        text: "Zoom In"
                                        onClicked: desktopController.scalePlotView(plotA.id || "", 0.7)
                                    }

                                    Button {
                                        text: "Zoom Out"
                                        onClicked: desktopController.scalePlotView(plotA.id || "", 1.4)
                                    }

                                    Button {
                                        text: "View Fields"
                                        checkable: true
                                        checked: window.showPlotViewEditors
                                        onClicked: window.showPlotViewEditors = checked
                                    }

                                    Button {
                                        text: "Export PNG"
                                        enabled: !window.figureExportInProgress
                                        onClicked: window.exportPlotCard(plotACard, plotA, "png")
                                    }

                                    Button {
                                        text: "Export PDF"
                                        enabled: !window.figureExportInProgress
                                        onClicked: window.exportPlotCard(plotACard, plotA, "pdf")
                                    }
                                }

                                Text {
                                    visible: !window.figureExportInProgress
                                    text: "View: " + (plotA.view_summary || "Auto extents")
                                    color: "#8b6a3c"
                                    font.pixelSize: 13
                                }

                                RowLayout {
                                    Layout.fillWidth: true
                                    visible: window.showPlotViewEditors && !window.figureExportInProgress
                                    spacing: 8

                                    Text {
                                        text: "View"
                                        color: "#6d5941"
                                        font.pixelSize: 13
                                    }

                                    TextField {
                                        id: plotAViewXMinField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotA, "x_range", "min")
                                        placeholderText: "x min"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotAViewXMaxField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotA, "x_range", "max")
                                        placeholderText: "x max"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotAViewYMinField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotA, "y_range", "min")
                                        placeholderText: "y min"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotAViewYMaxField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotA, "y_range", "max")
                                        placeholderText: "y max"
                                        selectByMouse: true
                                    }

                                    Button {
                                        text: "Set View"
                                        onClicked: window.commitPlotViewRange(
                                                       plotA,
                                                       plotAViewXMinField.text,
                                                       plotAViewXMaxField.text,
                                                       plotAViewYMinField.text,
                                                       plotAViewYMaxField.text)
                                    }

                                    Item { Layout.fillWidth: true }
                                }

                                Text {
                                    visible: !window.figureExportInProgress
                                    text: window.plotHelperText(plotA)
                                    color: "#8b6a3c"
                                    font.pixelSize: 13
                                }

                                RowLayout {
                                    Layout.fillWidth: true
                                    visible: (plotA.kind || "") === "histogram"
                                             && !window.figureExportInProgress
                                    spacing: 8

                                    Text {
                                        text: "Exact range"
                                        color: "#6d5941"
                                        font.pixelSize: 13
                                    }

                                    TextField {
                                        id: plotARangeMinField
                                        Layout.preferredWidth: 100
                                        text: window.plotRangeBoundText(plotA, "min")
                                        placeholderText: "Min"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotARangeMaxField
                                        Layout.preferredWidth: 100
                                        text: window.plotRangeBoundText(plotA, "max")
                                        placeholderText: "Max"
                                        selectByMouse: true
                                    }

                                    Button {
                                        text: "Apply Range"
                                        onClicked: window.commitNumericHistogramRange(
                                                       plotA,
                                                       plotARangeMinField.text,
                                                       plotARangeMaxField.text)
                                    }

                                    Item { Layout.fillWidth: true }
                                }

                                Rectangle {
                                    Layout.fillWidth: true
                                    Layout.fillHeight: true
                                    radius: 18
                                    color: "#f2eadc"
                                    border.width: 1
                                    border.color: "#d3c2a0"

                                    ScatterPlotItem {
                                        anchors.fill: parent
                                        anchors.margins: 10
                                        visible: (plotA.kind || "scatter") !== "histogram"
                                        pointColumns: plotA.point_columns || ({})
                                        highlightPointColumns: plotA.highlight_point_columns || ({})
                                        densityGrid: plotA.density_grid || ({})
                                        gateOverlays: plotA.gate_overlays || []
                                        selectedPopulationKey: desktopController.selectedPopulationKey
                                        xMin: plotA.x_range ? plotA.x_range.min : 0
                                        xMax: plotA.x_range ? plotA.x_range.max : 1
                                        yMin: plotA.y_range ? plotA.y_range.min : 0
                                        yMax: plotA.y_range ? plotA.y_range.max : 1
                                        interactionMode: window.activeGateTool
                                        onRectangleGateDrawn: function (xMin, xMax, yMin, yMax) {
                                            desktopController.createRectangleGateForPlot(
                                                        plotA.id || "",
                                                        xMin,
                                                        xMax,
                                                        yMin,
                                                        yMax)
                                        }
                                        onRectangleGateEdited: function (populationId, xMin, xMax, yMin, yMax) {
                                            desktopController.updateRectangleGate(
                                                        populationId,
                                                        xMin,
                                                        xMax,
                                                        yMin,
                                                        yMax)
                                        }
                                        onPolygonGateDrawn: function (vertices) {
                                            desktopController.createPolygonGateForPlot(
                                                        plotA.id || "",
                                                        vertices)
                                        }
                                        onPolygonGateEdited: function (populationId, vertices) {
                                            desktopController.updatePolygonGate(
                                                        populationId,
                                                        vertices)
                                        }
                                        onPlotPanned: function (xDelta, yDelta) {
                                            desktopController.panPlotView(
                                                        plotA.id || "",
                                                        xDelta,
                                                        yDelta)
                                        }
                                    }

                                    HistogramPlotItem {
                                        anchors.fill: parent
                                        anchors.margins: 10
                                        visible: (plotA.kind || "") === "histogram"
                                        allBins: plotA.all_bins || []
                                        highlightBins: plotA.highlight_bins || []
                                        rangeOverlays: plotA.range_overlays || []
                                        selectedPopulationKey: desktopController.selectedPopulationKey
                                        xMin: plotA.x_range ? plotA.x_range.min : 0
                                        xMax: plotA.x_range ? plotA.x_range.max : 1
                                        yMin: plotA.y_range ? plotA.y_range.min : 0
                                        yMax: plotA.y_range ? plotA.y_range.max : 1
                                        interactionMode: window.activeGateTool
                                        onRangeGateDrawn: function (min, max) {
                                            desktopController.createHistogramRangeGateForPlot(
                                                        plotA.id || "",
                                                        min,
                                                        max)
                                        }
                                        onRangeGateEdited: function (populationId, min, max) {
                                            desktopController.updateRangeGate(
                                                        populationId,
                                                        min,
                                                        max)
                                        }
                                        onPlotPanned: function (xDelta) {
                                            desktopController.panPlotView(
                                                        plotA.id || "",
                                                        xDelta,
                                                        0)
                                        }
                                    }
                                }
                            }
                        }

                        Rectangle {
                            id: plotBCard
                            Layout.fillWidth: true
                            Layout.preferredHeight: 1
                            Layout.minimumHeight: window.plotCardMinimumHeight
                            Layout.fillHeight: true
                            radius: 22
                            color: "#fffaf1"
                            border.width: 1
                            border.color: "#dcc8a0"

                            ColumnLayout {
                                anchors.fill: parent
                                anchors.margins: 18
                                spacing: 10

                                RowLayout {
                                    Layout.fillWidth: true

                                    Text {
                                        text: plotB.title || "Plot B"
                                        color: "#2e2216"
                                        font.pixelSize: 22
                                        font.weight: Font.DemiBold
                                    }

                                    Item { Layout.fillWidth: true }

                                    Text {
                                        text: "Highlighted " + (plotB.highlight_count || 0)
                                        color: "#6d5941"
                                        font.pixelSize: 14
                                    }
                                }

                                Text {
                                    text: window.plotAxisLabel(plotB)
                                    color: "#6d5941"
                                    font.pixelSize: 14
                                }

                                // Flow (not RowLayout) so the buttons wrap instead of forcing the
                                // card wider than the plot column on narrower windows.
                                Flow {
                                    Layout.fillWidth: true
                                    visible: !window.figureExportInProgress
                                    spacing: 8

                                    Button {
                                        text: "Auto"
                                        onClicked: desktopController.resetPlotView(plotB.id || "")
                                    }

                                    Button {
                                        text: "Focus"
                                        onClicked: desktopController.focusPlotOnSelectedPopulation(plotB.id || "")
                                    }

                                    Button {
                                        text: "Quadrants"
                                        enabled: (plotB.kind || "scatter") !== "histogram"
                                        onClicked: desktopController.createQuadrantGatesForPlot(plotB.id || "")
                                    }

                                    Button {
                                        text: "Low Gate"
                                        enabled: (plotB.kind || "") === "histogram"
                                        onClicked: desktopController.createHistogramLowGateForPlot(plotB.id || "")
                                    }

                                    Button {
                                        text: "High Gate"
                                        enabled: (plotB.kind || "") === "histogram"
                                        onClicked: desktopController.createHistogramHighGateForPlot(plotB.id || "")
                                    }

                                    Button {
                                        text: "Zoom In"
                                        onClicked: desktopController.scalePlotView(plotB.id || "", 0.7)
                                    }

                                    Button {
                                        text: "Zoom Out"
                                        onClicked: desktopController.scalePlotView(plotB.id || "", 1.4)
                                    }

                                    Button {
                                        text: "View Fields"
                                        checkable: true
                                        checked: window.showPlotViewEditors
                                        onClicked: window.showPlotViewEditors = checked
                                    }

                                    Button {
                                        text: "Export PNG"
                                        enabled: !window.figureExportInProgress
                                        onClicked: window.exportPlotCard(plotBCard, plotB, "png")
                                    }

                                    Button {
                                        text: "Export PDF"
                                        enabled: !window.figureExportInProgress
                                        onClicked: window.exportPlotCard(plotBCard, plotB, "pdf")
                                    }
                                }

                                Text {
                                    visible: !window.figureExportInProgress
                                    text: "View: " + (plotB.view_summary || "Auto extents")
                                    color: "#8b6a3c"
                                    font.pixelSize: 13
                                }

                                RowLayout {
                                    Layout.fillWidth: true
                                    visible: window.showPlotViewEditors && !window.figureExportInProgress
                                    spacing: 8

                                    Text {
                                        text: "View"
                                        color: "#6d5941"
                                        font.pixelSize: 13
                                    }

                                    TextField {
                                        id: plotBViewXMinField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotB, "x_range", "min")
                                        placeholderText: "x min"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotBViewXMaxField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotB, "x_range", "max")
                                        placeholderText: "x max"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotBViewYMinField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotB, "y_range", "min")
                                        placeholderText: "y min"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotBViewYMaxField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotB, "y_range", "max")
                                        placeholderText: "y max"
                                        selectByMouse: true
                                    }

                                    Button {
                                        text: "Set View"
                                        onClicked: window.commitPlotViewRange(
                                                       plotB,
                                                       plotBViewXMinField.text,
                                                       plotBViewXMaxField.text,
                                                       plotBViewYMinField.text,
                                                       plotBViewYMaxField.text)
                                    }

                                    Item { Layout.fillWidth: true }
                                }

                                Text {
                                    visible: !window.figureExportInProgress
                                    text: window.plotHelperText(plotB)
                                    color: "#8b6a3c"
                                    font.pixelSize: 13
                                }

                                RowLayout {
                                    Layout.fillWidth: true
                                    visible: (plotB.kind || "") === "histogram"
                                             && !window.figureExportInProgress
                                    spacing: 8

                                    Text {
                                        text: "Exact range"
                                        color: "#6d5941"
                                        font.pixelSize: 13
                                    }

                                    TextField {
                                        id: plotBRangeMinField
                                        Layout.preferredWidth: 100
                                        text: window.plotRangeBoundText(plotB, "min")
                                        placeholderText: "Min"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotBRangeMaxField
                                        Layout.preferredWidth: 100
                                        text: window.plotRangeBoundText(plotB, "max")
                                        placeholderText: "Max"
                                        selectByMouse: true
                                    }

                                    Button {
                                        text: "Apply Range"
                                        onClicked: window.commitNumericHistogramRange(
                                                       plotB,
                                                       plotBRangeMinField.text,
                                                       plotBRangeMaxField.text)
                                    }

                                    Item { Layout.fillWidth: true }
                                }

                                Rectangle {
                                    Layout.fillWidth: true
                                    Layout.fillHeight: true
                                    radius: 18
                                    color: "#f2eadc"
                                    border.width: 1
                                    border.color: "#d3c2a0"

                                    ScatterPlotItem {
                                        anchors.fill: parent
                                        anchors.margins: 10
                                        visible: (plotB.kind || "scatter") !== "histogram"
                                        pointColumns: plotB.point_columns || ({})
                                        highlightPointColumns: plotB.highlight_point_columns || ({})
                                        densityGrid: plotB.density_grid || ({})
                                        gateOverlays: plotB.gate_overlays || []
                                        selectedPopulationKey: desktopController.selectedPopulationKey
                                        xMin: plotB.x_range ? plotB.x_range.min : 0
                                        xMax: plotB.x_range ? plotB.x_range.max : 1
                                        yMin: plotB.y_range ? plotB.y_range.min : 0
                                        yMax: plotB.y_range ? plotB.y_range.max : 1
                                        interactionMode: window.activeGateTool
                                        onRectangleGateDrawn: function (xMin, xMax, yMin, yMax) {
                                            desktopController.createRectangleGateForPlot(
                                                        plotB.id || "",
                                                        xMin,
                                                        xMax,
                                                        yMin,
                                                        yMax)
                                        }
                                        onRectangleGateEdited: function (populationId, xMin, xMax, yMin, yMax) {
                                            desktopController.updateRectangleGate(
                                                        populationId,
                                                        xMin,
                                                        xMax,
                                                        yMin,
                                                        yMax)
                                        }
                                        onPolygonGateDrawn: function (vertices) {
                                            desktopController.createPolygonGateForPlot(
                                                        plotB.id || "",
                                                        vertices)
                                        }
                                        onPolygonGateEdited: function (populationId, vertices) {
                                            desktopController.updatePolygonGate(
                                                        populationId,
                                                        vertices)
                                        }
                                        onPlotPanned: function (xDelta, yDelta) {
                                            desktopController.panPlotView(
                                                        plotB.id || "",
                                                        xDelta,
                                                        yDelta)
                                        }
                                    }

                                    HistogramPlotItem {
                                        anchors.fill: parent
                                        anchors.margins: 10
                                        visible: (plotB.kind || "") === "histogram"
                                        allBins: plotB.all_bins || []
                                        highlightBins: plotB.highlight_bins || []
                                        rangeOverlays: plotB.range_overlays || []
                                        selectedPopulationKey: desktopController.selectedPopulationKey
                                        xMin: plotB.x_range ? plotB.x_range.min : 0
                                        xMax: plotB.x_range ? plotB.x_range.max : 1
                                        yMin: plotB.y_range ? plotB.y_range.min : 0
                                        yMax: plotB.y_range ? plotB.y_range.max : 1
                                        interactionMode: window.activeGateTool
                                        onRangeGateDrawn: function (min, max) {
                                            desktopController.createHistogramRangeGateForPlot(
                                                        plotB.id || "",
                                                        min,
                                                        max)
                                        }
                                        onRangeGateEdited: function (populationId, min, max) {
                                            desktopController.updateRangeGate(
                                                        populationId,
                                                        min,
                                                        max)
                                        }
                                        onPlotPanned: function (xDelta) {
                                            desktopController.panPlotView(
                                                        plotB.id || "",
                                                        xDelta,
                                                        0)
                                        }
                                    }
                                }
                            }
                        }

                        Rectangle {
                            id: plotCCard
                            Layout.fillWidth: true
                            Layout.preferredHeight: 1
                            Layout.minimumHeight: window.plotCardMinimumHeight
                            Layout.fillHeight: true
                            visible: !!(plotC.id || "")
                            radius: 22
                            color: "#fffaf1"
                            border.width: 1
                            border.color: "#dcc8a0"

                            ColumnLayout {
                                anchors.fill: parent
                                anchors.margins: 18
                                spacing: 10

                                RowLayout {
                                    Layout.fillWidth: true

                                    Text {
                                        text: plotC.title || "Plot C"
                                        color: "#2e2216"
                                        font.pixelSize: 22
                                        font.weight: Font.DemiBold
                                    }

                                    Item { Layout.fillWidth: true }

                                    Text {
                                        text: "Highlighted " + (plotC.highlight_count || 0)
                                        color: "#6d5941"
                                        font.pixelSize: 14
                                    }
                                }

                                Text {
                                    text: window.plotAxisLabel(plotC)
                                    color: "#6d5941"
                                    font.pixelSize: 14
                                }

                                // Flow (not RowLayout) so the buttons wrap instead of forcing the
                                // card wider than the plot column on narrower windows.
                                Flow {
                                    Layout.fillWidth: true
                                    visible: !window.figureExportInProgress
                                    spacing: 8

                                    Button {
                                        text: "Auto"
                                        onClicked: desktopController.resetPlotView(plotC.id || "")
                                    }

                                    Button {
                                        text: "Focus"
                                        onClicked: desktopController.focusPlotOnSelectedPopulation(plotC.id || "")
                                    }

                                    Button {
                                        text: "Quadrants"
                                        enabled: (plotC.kind || "scatter") !== "histogram"
                                        onClicked: desktopController.createQuadrantGatesForPlot(plotC.id || "")
                                    }

                                    Button {
                                        text: "Low Gate"
                                        enabled: (plotC.kind || "") === "histogram"
                                        onClicked: desktopController.createHistogramLowGateForPlot(plotC.id || "")
                                    }

                                    Button {
                                        text: "High Gate"
                                        enabled: (plotC.kind || "") === "histogram"
                                        onClicked: desktopController.createHistogramHighGateForPlot(plotC.id || "")
                                    }

                                    Button {
                                        text: "Zoom In"
                                        onClicked: desktopController.scalePlotView(plotC.id || "", 0.7)
                                    }

                                    Button {
                                        text: "Zoom Out"
                                        onClicked: desktopController.scalePlotView(plotC.id || "", 1.4)
                                    }

                                    Button {
                                        text: "View Fields"
                                        checkable: true
                                        checked: window.showPlotViewEditors
                                        onClicked: window.showPlotViewEditors = checked
                                    }

                                    Button {
                                        text: "Export PNG"
                                        enabled: !window.figureExportInProgress
                                        onClicked: window.exportPlotCard(plotCCard, plotC, "png")
                                    }

                                    Button {
                                        text: "Export PDF"
                                        enabled: !window.figureExportInProgress
                                        onClicked: window.exportPlotCard(plotCCard, plotC, "pdf")
                                    }
                                }

                                Text {
                                    visible: !window.figureExportInProgress
                                    text: "View: " + (plotC.view_summary || "Auto extents")
                                    color: "#8b6a3c"
                                    font.pixelSize: 13
                                }

                                RowLayout {
                                    Layout.fillWidth: true
                                    visible: window.showPlotViewEditors && !window.figureExportInProgress
                                    spacing: 8

                                    Text {
                                        text: "View"
                                        color: "#6d5941"
                                        font.pixelSize: 13
                                    }

                                    TextField {
                                        id: plotCViewXMinField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotC, "x_range", "min")
                                        placeholderText: "x min"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotCViewXMaxField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotC, "x_range", "max")
                                        placeholderText: "x max"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotCViewYMinField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotC, "y_range", "min")
                                        placeholderText: "y min"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotCViewYMaxField
                                        Layout.preferredWidth: 82
                                        text: window.plotRangeBoundText(plotC, "y_range", "max")
                                        placeholderText: "y max"
                                        selectByMouse: true
                                    }

                                    Button {
                                        text: "Set View"
                                        onClicked: window.commitPlotViewRange(
                                                       plotC,
                                                       plotCViewXMinField.text,
                                                       plotCViewXMaxField.text,
                                                       plotCViewYMinField.text,
                                                       plotCViewYMaxField.text)
                                    }

                                    Item { Layout.fillWidth: true }
                                }

                                Text {
                                    visible: !window.figureExportInProgress
                                    text: window.plotHelperText(plotC)
                                    color: "#8b6a3c"
                                    font.pixelSize: 13
                                }

                                RowLayout {
                                    Layout.fillWidth: true
                                    visible: (plotC.kind || "") === "histogram"
                                             && !window.figureExportInProgress
                                    spacing: 8

                                    Text {
                                        text: "Exact range"
                                        color: "#6d5941"
                                        font.pixelSize: 13
                                    }

                                    TextField {
                                        id: plotCRangeMinField
                                        Layout.preferredWidth: 100
                                        text: window.plotRangeBoundText(plotC, "min")
                                        placeholderText: "Min"
                                        selectByMouse: true
                                    }

                                    TextField {
                                        id: plotCRangeMaxField
                                        Layout.preferredWidth: 100
                                        text: window.plotRangeBoundText(plotC, "max")
                                        placeholderText: "Max"
                                        selectByMouse: true
                                    }

                                    Button {
                                        text: "Apply Range"
                                        onClicked: window.commitNumericHistogramRange(
                                                       plotC,
                                                       plotCRangeMinField.text,
                                                       plotCRangeMaxField.text)
                                    }

                                    Item { Layout.fillWidth: true }
                                }

                                Rectangle {
                                    Layout.fillWidth: true
                                    Layout.fillHeight: true
                                    radius: 18
                                    color: "#f2eadc"
                                    border.width: 1
                                    border.color: "#d3c2a0"

                                    ScatterPlotItem {
                                        anchors.fill: parent
                                        anchors.margins: 10
                                        visible: (plotC.kind || "scatter") !== "histogram"
                                        pointColumns: plotC.point_columns || ({})
                                        highlightPointColumns: plotC.highlight_point_columns || ({})
                                        densityGrid: plotC.density_grid || ({})
                                        gateOverlays: plotC.gate_overlays || []
                                        selectedPopulationKey: desktopController.selectedPopulationKey
                                        xMin: plotC.x_range ? plotC.x_range.min : 0
                                        xMax: plotC.x_range ? plotC.x_range.max : 1
                                        yMin: plotC.y_range ? plotC.y_range.min : 0
                                        yMax: plotC.y_range ? plotC.y_range.max : 1
                                        interactionMode: window.activeGateTool
                                        onRectangleGateDrawn: function (xMin, xMax, yMin, yMax) {
                                            desktopController.createRectangleGateForPlot(
                                                        plotC.id || "",
                                                        xMin,
                                                        xMax,
                                                        yMin,
                                                        yMax)
                                        }
                                        onRectangleGateEdited: function (populationId, xMin, xMax, yMin, yMax) {
                                            desktopController.updateRectangleGate(
                                                        populationId,
                                                        xMin,
                                                        xMax,
                                                        yMin,
                                                        yMax)
                                        }
                                        onPolygonGateDrawn: function (vertices) {
                                            desktopController.createPolygonGateForPlot(
                                                        plotC.id || "",
                                                        vertices)
                                        }
                                        onPolygonGateEdited: function (populationId, vertices) {
                                            desktopController.updatePolygonGate(
                                                        populationId,
                                                        vertices)
                                        }
                                        onPlotPanned: function (xDelta, yDelta) {
                                            desktopController.panPlotView(
                                                        plotC.id || "",
                                                        xDelta,
                                                        yDelta)
                                        }
                                    }

                                    HistogramPlotItem {
                                        anchors.fill: parent
                                        anchors.margins: 10
                                        visible: (plotC.kind || "") === "histogram"
                                        allBins: plotC.all_bins || []
                                        highlightBins: plotC.highlight_bins || []
                                        rangeOverlays: plotC.range_overlays || []
                                        selectedPopulationKey: desktopController.selectedPopulationKey
                                        xMin: plotC.x_range ? plotC.x_range.min : 0
                                        xMax: plotC.x_range ? plotC.x_range.max : 1
                                        yMin: plotC.y_range ? plotC.y_range.min : 0
                                        yMax: plotC.y_range ? plotC.y_range.max : 1
                                        interactionMode: window.activeGateTool
                                        onRangeGateDrawn: function (min, max) {
                                            desktopController.createHistogramRangeGateForPlot(
                                                        plotC.id || "",
                                                        min,
                                                        max)
                                        }
                                        onRangeGateEdited: function (populationId, min, max) {
                                            desktopController.updateRangeGate(
                                                        populationId,
                                                        min,
                                                        max)
                                        }
                                        onPlotPanned: function (xDelta) {
                                            desktopController.panPlotView(
                                                        plotC.id || "",
                                                        xDelta,
                                                        0)
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                MouseArea {
                    anchors.fill: parent
                    acceptedButtons: Qt.NoButton
                    onWheel: function (wheel) {
                        const maxY = Math.max(0, plotScroll.contentHeight - plotScroll.height)
                        const step = wheel.pixelDelta.y !== 0 ? wheel.pixelDelta.y : wheel.angleDelta.y / 2
                        plotScroll.contentY = Math.max(0, Math.min(maxY, plotScroll.contentY - step))
                        wheel.accepted = maxY > 0
                    }
                }
            }
        }
    }
}
