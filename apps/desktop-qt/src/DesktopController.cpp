#include "DesktopController.h"
#include "DesktopFigureExport.h"
#include "DesktopImportDiscovery.h"
#include "DesktopPayloadPolicy.h"

#include <QColor>
#include <QDir>
#include <QDateTime>
#include <QFile>
#include <QFileDialog>
#include <QFileInfo>
#include <QFont>
#include <QImage>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QJsonParseError>
#include <QList>
#include <QMarginsF>
#include <QPageLayout>
#include <QPageSize>
#include <QPainter>
#include <QPrinter>
#include <QSet>
#include <QTimer>
#include <QUuid>
#include <QtGlobal>
#include <QStringList>
#include <algorithm>
#include <cmath>

extern "C" {
void *flowjoish_desktop_session_new();
char *flowjoish_desktop_session_snapshot_json(void *session);
char *flowjoish_desktop_session_dispatch_json(void *session, const char *commandJson);
char *flowjoish_desktop_session_reset(void *session);
char *flowjoish_desktop_session_undo(void *session);
char *flowjoish_desktop_session_redo(void *session);
char *flowjoish_desktop_session_import_fcs_json(void *session, const char *filePathsJson);
char *flowjoish_desktop_session_select_sample(void *session, const char *sampleId);
char *flowjoish_desktop_session_save_workspace(void *session, const char *workspacePath);
char *flowjoish_desktop_session_load_workspace(void *session, const char *workspacePath);
char *flowjoish_desktop_session_save_workspace_bundle(void *session, const char *bundlePath);
char *flowjoish_desktop_session_load_workspace_bundle(void *session, const char *bundlePath);
char *flowjoish_desktop_session_export_stats_csv(void *session, const char *exportPath);
char *flowjoish_desktop_session_apply_active_template_to_other_samples(void *session);
char *flowjoish_desktop_session_save_active_gate_template(
    void *session,
    const char *templatePath);
char *flowjoish_desktop_session_load_gate_template(
    void *session,
    const char *templatePath);
char *flowjoish_desktop_session_export_batch_stats_csv(void *session, const char *exportPath);
char *flowjoish_desktop_session_population_comparison_json(void *session, const char *populationKey);
char *flowjoish_desktop_session_export_population_comparison_csv(
    void *session,
    const char *populationKey,
    const char *exportPath);
char *flowjoish_desktop_session_export_population_group_summary_csv(
    void *session,
    const char *populationKey,
    const char *exportPath);
char *flowjoish_desktop_session_set_derived_metric_json(
    void *session,
    const char *metricJson);
char *flowjoish_desktop_session_export_population_derived_metric_csv(
    void *session,
    const char *populationKey,
    const char *exportPath);
char *flowjoish_desktop_session_set_sample_group_label(
    void *session,
    const char *sampleId,
    const char *groupLabel);
char *flowjoish_desktop_session_set_sample_metadata_json(
    void *session,
    const char *sampleId,
    const char *metadataJson);
void flowjoish_desktop_session_free(void *session);
void flowjoish_string_free(char *ptr);
}

namespace {

QString takeRustString(char *raw) {
    if (raw == nullptr) {
        return QString();
    }

    const QString text = QString::fromUtf8(raw);
    flowjoish_string_free(raw);
    return text;
}

int pointColumnCount(const QVariantMap &columns) {
    return columns.value(QStringLiteral("event_indices")).toList().size();
}

QString safeFileStem(const QString &value) {
    QString stem;
    for (const QChar character : value.trimmed()) {
        if (character.isLetterOrNumber() || character == '_' || character == '-' || character == '.') {
            stem.append(character);
        } else if (!stem.endsWith('_')) {
            stem.append('_');
        }
    }
    while (stem.startsWith('.')) {
        stem.remove(0, 1);
    }
    while (stem.endsWith('.') || stem.endsWith('_')) {
        stem.chop(1);
    }
    return stem.isEmpty() ? QStringLiteral("parallax-figure") : stem;
}

bool isTemporaryFigureCapture(const QString &path) {
    const QFileInfo captureInfo(path);
    return captureInfo.absoluteDir() == QDir::temp()
        && captureInfo.fileName().startsWith(QStringLiteral("parallax-figure-"));
}

void removeTemporaryFigureCapture(const QString &path) {
    if (isTemporaryFigureCapture(path)) {
        QFile::remove(path);
    }
}

QStringList figureCapturePathsFromVariants(const QVariantList &values) {
    QStringList paths;
    paths.reserve(values.size());
    for (const QVariant &value : values) {
        const QString path = value.toString().trimmed();
        if (!path.isEmpty()) {
            paths.append(path);
        }
    }
    return paths;
}

void removeTemporaryFigureCaptures(const QStringList &paths) {
    for (const QString &path : paths) {
        removeTemporaryFigureCapture(path);
    }
}

qreal drawPdfProvenanceFooter(
    QPainter &painter,
    const QRectF &pageRect,
    const QStringList &lines) {
    if (lines.isEmpty()) {
        return 0.0;
    }

    QFont footerFont = painter.font();
    footerFont.setPointSize(8);
    footerFont.setBold(false);
    painter.setFont(footerFont);
    painter.setPen(QColor(QStringLiteral("#5e6b63")));

    const qreal padding = 10.0;
    const qreal lineHeight = painter.fontMetrics().height() * 1.25;
    const qreal footerHeight = (lineHeight * lines.size()) + (padding * 2.0);
    const QRectF footerRect(
        pageRect.left(),
        pageRect.bottom() - footerHeight,
        pageRect.width(),
        footerHeight);

    painter.drawLine(
        QPointF(footerRect.left(), footerRect.top()),
        QPointF(footerRect.right(), footerRect.top()));

    qreal y = footerRect.top() + padding;
    for (const QString &line : lines) {
        painter.drawText(
            QRectF(footerRect.left(), y, footerRect.width(), lineHeight),
            Qt::AlignLeft | Qt::AlignVCenter,
            line);
        y += lineHeight;
    }

    return footerHeight;
}

QVariantMap pointColumnsFromPointMaps(const QVariantList &points) {
    QVariantList eventIndices;
    QVariantList xValues;
    QVariantList yValues;
    eventIndices.reserve(points.size());
    xValues.reserve(points.size());
    yValues.reserve(points.size());

    for (const QVariant &pointValue : points) {
        const QVariantMap point = pointValue.toMap();
        eventIndices.push_back(point.value(QStringLiteral("event_index")));
        xValues.push_back(point.value(QStringLiteral("x")));
        yValues.push_back(point.value(QStringLiteral("y")));
    }

    return QVariantMap{
        {QStringLiteral("event_indices"), eventIndices},
        {QStringLiteral("x_values"), xValues},
        {QStringLiteral("y_values"), yValues},
    };
}

QVariantMap filterPointColumns(
    const QVariantMap &columns,
    const QSet<int> &selectedEventIndices) {
    const QVariantList eventIndices = columns.value(QStringLiteral("event_indices")).toList();
    const QVariantList xValues = columns.value(QStringLiteral("x_values")).toList();
    const QVariantList yValues = columns.value(QStringLiteral("y_values")).toList();
    const int count = std::min({eventIndices.size(), xValues.size(), yValues.size()});

    QVariantList filteredEventIndices;
    QVariantList filteredXValues;
    QVariantList filteredYValues;
    filteredEventIndices.reserve(count);
    filteredXValues.reserve(count);
    filteredYValues.reserve(count);

    for (int index = 0; index < count; ++index) {
        if (!selectedEventIndices.contains(eventIndices.at(index).toInt())) {
            continue;
        }
        filteredEventIndices.push_back(eventIndices.at(index));
        filteredXValues.push_back(xValues.at(index));
        filteredYValues.push_back(yValues.at(index));
    }

    return QVariantMap{
        {QStringLiteral("event_indices"), filteredEventIndices},
        {QStringLiteral("x_values"), filteredXValues},
        {QStringLiteral("y_values"), filteredYValues},
    };
}

}  // namespace

DesktopController::DesktopController(QObject *parent) : QObject(parent) {
    session_ = flowjoish_desktop_session_new();
    if (session_ == nullptr) {
        status_ = "error";
        setLastError("Failed to create Rust desktop session");
        emit snapshotChanged();
        return;
    }

    applyRustPayload(takeRustString(flowjoish_desktop_session_snapshot_json(session_)), true);
}

DesktopController::~DesktopController() {
    if (session_ != nullptr) {
        flowjoish_desktop_session_free(session_);
        session_ = nullptr;
    }
}

QString DesktopController::status() const {
    return status_;
}

int DesktopController::commandCount() const {
    return commandCount_;
}

bool DesktopController::canUndo() const {
    return canUndo_;
}

bool DesktopController::canRedo() const {
    return canRedo_;
}

QString DesktopController::commandLogHash() const {
    return commandLogHash_;
}

QString DesktopController::executionHash() const {
    return executionHash_;
}

QString DesktopController::workspacePath() const {
    return workspacePath_;
}

QVariantMap DesktopController::sample() const {
    return sample_;
}

QVariantList DesktopController::samples() const {
    return samples_;
}

QVariantList DesktopController::assayWorkflowReadiness() const {
    return assayWorkflowReadiness_;
}

QVariantMap DesktopController::gateTemplateReadiness() const {
    return gateTemplateReadiness_;
}

QVariantList DesktopController::analysisActions() const {
    return analysisActions_;
}

QVariantList DesktopController::populations() const {
    return populations_;
}

QVariantList DesktopController::commands() const {
    return commands_;
}

QVariantList DesktopController::plots() const {
    return plots_;
}

QVariantMap DesktopController::derivedMetric() const {
    return derivedMetric_;
}

QVariantMap DesktopController::selectedPopulationStats() const {
    return selectedPopulationStats_;
}

QVariantMap DesktopController::selectedPopulationComparison() const {
    return selectedPopulationComparison_;
}

QString DesktopController::selectedSampleId() const {
    return selectedSampleId_;
}

QString DesktopController::selectedPopulationKey() const {
    return selectedPopulationKey_;
}

QString DesktopController::lastError() const {
    return lastError_;
}

void DesktopController::setSelectedSampleId(const QString &sampleId) {
    if (sampleId.isEmpty() || sampleId == selectedSampleId_) {
        return;
    }

    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return;
    }

    const QByteArray utf8 = sampleId.toUtf8();
    applyRustPayload(
        takeRustString(flowjoish_desktop_session_select_sample(session_, utf8.constData())),
        true);
}

void DesktopController::setSelectedPopulationKey(const QString &populationKey) {
    if (populationKey == selectedPopulationKey_) {
        return;
    }

    selectedPopulationKey_ = populationKey;
    rebuildDerivedState();
    emit selectedPopulationKeyChanged();
    emit snapshotChanged();
}

bool DesktopController::dispatchCommandJson(const QString &commandJson) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QByteArray utf8 = commandJson.toUtf8();
    return applyRustPayload(
        takeRustString(flowjoish_desktop_session_dispatch_json(session_, utf8.constData())));
}

void DesktopController::applyPresetCommand(const QString &presetId) {
    const QString commandJson = buildPresetCommandJson(presetId);
    if (commandJson.isEmpty()) {
        setLastError(
            QStringLiteral("Preset '%1' is not compatible with the active sample").arg(presetId));
        return;
    }

    dispatchCommandJson(commandJson);
}

bool DesktopController::canApplyPreset(const QString &presetId) const {
    return presetIsAvailable(presetId);
}

void DesktopController::importFcsFiles() {
    const QStringList paths = QFileDialog::getOpenFileNames(
        nullptr,
        tr("Import FCS Files"),
        QString(),
        tr("Flow Cytometry Standard Files (*.fcs);;All Files (*)"));
    if (!paths.isEmpty()) {
        loadSampleFiles(paths);
    }
}

void DesktopController::importFcsFolder() {
    const QString folderPath = QFileDialog::getExistingDirectory(
        nullptr,
        tr("Import FCS Folder"),
        QString());
    if (!folderPath.isEmpty()) {
        loadSampleFolder(folderPath);
    }
}

bool DesktopController::loadSampleFiles(const QStringList &paths) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    QJsonArray filePaths;
    for (const QString &path : paths) {
        const QString trimmed = path.trimmed();
        if (!trimmed.isEmpty()) {
            filePaths.push_back(trimmed);
        }
    }

    if (filePaths.isEmpty()) {
        setLastError("No FCS files were selected for import");
        return false;
    }

    const QByteArray payload =
        QJsonDocument(filePaths).toJson(QJsonDocument::Compact);
    const bool imported = applyRustPayload(
        takeRustString(
            flowjoish_desktop_session_import_fcs_json(session_, payload.constData())),
        true);
    if (imported) {
        setWorkspacePath(QString());
    }
    return imported;
}

bool DesktopController::loadSampleFolder(const QString &folderPath) {
    const QStringList paths = discoverFcsFilesInFolder(folderPath);
    if (paths.isEmpty()) {
        setLastError("No FCS files were found in the selected folder");
        return false;
    }
    return loadSampleFiles(paths);
}

void DesktopController::saveWorkspaceAs() {
    const QString path = QFileDialog::getSaveFileName(
        nullptr,
        tr("Save Workspace"),
        workspacePath_,
        tr("Parallax Workspace (*.parallax.json);;JSON Files (*.json)"));
    if (!path.isEmpty()) {
        saveWorkspaceToFile(path);
    }
}

void DesktopController::saveWorkspaceBundleAs() {
    const QString suggested = workspacePath_.isEmpty()
        ? QStringLiteral("parallax-workspace.parallax")
        : workspacePath_ + QStringLiteral(".portable.parallax");
    const QString path = QFileDialog::getSaveFileName(
        nullptr,
        tr("Save Portable Workspace Bundle"),
        suggested,
        tr("Parallax Bundle (*.parallax);;All Files (*)"));
    if (!path.isEmpty()) {
        saveWorkspaceBundleToPath(path);
    }
}

void DesktopController::exportStatsCsv() {
    const QString suggestedName =
        sample_.value("display_name").toString().isEmpty()
            ? QStringLiteral("parallax-stats.csv")
            : sample_.value("display_name").toString() + QStringLiteral("-stats.csv");
    const QString path = QFileDialog::getSaveFileName(
        nullptr,
        tr("Export Population Stats"),
        suggestedName,
        tr("CSV Files (*.csv);;All Files (*)"));
    if (!path.isEmpty()) {
        exportStatsCsvToFile(path);
    }
}

void DesktopController::applyActiveTemplateToOtherSamples() {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return;
    }

    applyRustPayload(
        takeRustString(
            flowjoish_desktop_session_apply_active_template_to_other_samples(session_)),
        true);
}

void DesktopController::saveActiveGateTemplateAs() {
    const QString suggestedName =
        sample_.value("display_name").toString().isEmpty()
            ? QStringLiteral("parallax-gate-template.parallax-template.json")
            : sample_.value("display_name").toString()
                + QStringLiteral("-gate-template.parallax-template.json");
    const QString path = QFileDialog::getSaveFileName(
        nullptr,
        tr("Save Gate Template"),
        suggestedName,
        tr("Parallax Gate Template (*.parallax-template.json);;JSON Files (*.json);;All Files (*)"));
    if (!path.isEmpty()) {
        saveActiveGateTemplateToFile(path);
    }
}

bool DesktopController::saveActiveGateTemplateToFile(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmedPath = path.trimmed();
    if (trimmedPath.isEmpty()) {
        setLastError("Gate template path cannot be empty");
        return false;
    }

    const QByteArray pathUtf8 = trimmedPath.toUtf8();
    return applyRustPayload(
        takeRustString(flowjoish_desktop_session_save_active_gate_template(
            session_,
            pathUtf8.constData())),
        true);
}

void DesktopController::loadGateTemplate() {
    const QString path = QFileDialog::getOpenFileName(
        nullptr,
        tr("Load Gate Template"),
        QString(),
        tr("Parallax Gate Template (*.parallax-template.json);;JSON Files (*.json);;All Files (*)"));
    if (!path.isEmpty()) {
        loadGateTemplateFile(path);
    }
}

bool DesktopController::loadGateTemplateFile(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmedPath = path.trimmed();
    if (trimmedPath.isEmpty()) {
        setLastError("Gate template path cannot be empty");
        return false;
    }

    const QByteArray pathUtf8 = trimmedPath.toUtf8();
    return applyRustPayload(
        takeRustString(flowjoish_desktop_session_load_gate_template(
            session_,
            pathUtf8.constData())),
        true);
}

void DesktopController::exportBatchStatsCsv() {
    const QString path = QFileDialog::getSaveFileName(
        nullptr,
        tr("Export Batch Population Stats"),
        QStringLiteral("parallax-batch-stats.csv"),
        tr("CSV Files (*.csv);;All Files (*)"));
    if (!path.isEmpty()) {
        exportBatchStatsCsvToFile(path);
    }
}

void DesktopController::exportSelectedPopulationComparisonCsv() {
    const QString populationId =
        selectedPopulationComparison_.value("population_id").toString();
    const QString suggestedName = populationId.isEmpty()
        ? QStringLiteral("parallax-population-comparison.csv")
        : populationId + QStringLiteral("-comparison.csv");
    const QString path = QFileDialog::getSaveFileName(
        nullptr,
        tr("Export Population Comparison"),
        suggestedName,
        tr("CSV Files (*.csv);;All Files (*)"));
    if (!path.isEmpty()) {
        exportSelectedPopulationComparisonCsvToFile(path);
    }
}

void DesktopController::exportSelectedPopulationGroupSummaryCsv() {
    const QString populationId =
        selectedPopulationComparison_.value("population_id").toString();
    const QString suggestedName = populationId.isEmpty()
        ? QStringLiteral("parallax-cohort-summary.csv")
        : populationId + QStringLiteral("-cohort-summary.csv");
    const QString path = QFileDialog::getSaveFileName(
        nullptr,
        tr("Export Cohort Summary"),
        suggestedName,
        tr("CSV Files (*.csv);;All Files (*)"));
    if (!path.isEmpty()) {
        exportSelectedPopulationGroupSummaryCsvToFile(path);
    }
}

void DesktopController::exportSelectedPopulationDerivedMetricCsv() {
    const QString populationId =
        selectedPopulationComparison_.value("population_id").toString();
    const QString suggestedName = populationId.isEmpty()
        ? QStringLiteral("parallax-derived-metric.csv")
        : populationId + QStringLiteral("-derived-metric.csv");
    const QString path = QFileDialog::getSaveFileName(
        nullptr,
        tr("Export Derived Metric"),
        suggestedName,
        tr("CSV Files (*.csv);;All Files (*)"));
    if (!path.isEmpty()) {
        exportSelectedPopulationDerivedMetricCsvToFile(path);
    }
}

bool DesktopController::saveWorkspaceToFile(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmed = path.trimmed();
    if (trimmed.isEmpty()) {
        setLastError("Workspace path cannot be empty");
        return false;
    }

    const QByteArray utf8 = trimmed.toUtf8();
    const bool saved = applyRustPayload(
        takeRustString(
            flowjoish_desktop_session_save_workspace(session_, utf8.constData())),
        true);
    if (saved) {
        setWorkspacePath(trimmed);
    }
    return saved;
}

bool DesktopController::saveWorkspaceBundleToPath(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmed = path.trimmed();
    if (trimmed.isEmpty()) {
        setLastError("Workspace bundle path cannot be empty");
        return false;
    }

    const QByteArray utf8 = trimmed.toUtf8();
    const bool saved = applyRustPayload(
        takeRustString(flowjoish_desktop_session_save_workspace_bundle(
            session_,
            utf8.constData())),
        true);
    if (saved) {
        setWorkspacePath(trimmed);
    }
    return saved;
}

bool DesktopController::exportStatsCsvToFile(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmed = path.trimmed();
    if (trimmed.isEmpty()) {
        setLastError("Stats export path cannot be empty");
        return false;
    }

    const QByteArray utf8 = trimmed.toUtf8();
    return applyRustPayload(
        takeRustString(
            flowjoish_desktop_session_export_stats_csv(session_, utf8.constData())),
        true);
}

bool DesktopController::exportBatchStatsCsvToFile(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmed = path.trimmed();
    if (trimmed.isEmpty()) {
        setLastError("Batch stats export path cannot be empty");
        return false;
    }

    const QByteArray utf8 = trimmed.toUtf8();
    return applyRustPayload(
        takeRustString(
            flowjoish_desktop_session_export_batch_stats_csv(session_, utf8.constData())),
        true);
}

bool DesktopController::exportSelectedPopulationComparisonCsvToFile(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmed = path.trimmed();
    if (trimmed.isEmpty()) {
        setLastError("Population comparison export path cannot be empty");
        return false;
    }

    const QByteArray populationKeyUtf8 =
        (selectedPopulationKey_.isEmpty() ? QStringLiteral("__all__") : selectedPopulationKey_)
            .toUtf8();
    const QByteArray pathUtf8 = trimmed.toUtf8();
    return applyRustPayload(
        takeRustString(flowjoish_desktop_session_export_population_comparison_csv(
            session_,
            populationKeyUtf8.constData(),
            pathUtf8.constData())),
        true);
}

bool DesktopController::exportSelectedPopulationGroupSummaryCsvToFile(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmed = path.trimmed();
    if (trimmed.isEmpty()) {
        setLastError("Population group summary export path cannot be empty");
        return false;
    }

    const QByteArray populationKeyUtf8 =
        (selectedPopulationKey_.isEmpty() ? QStringLiteral("__all__") : selectedPopulationKey_)
            .toUtf8();
    const QByteArray pathUtf8 = trimmed.toUtf8();
    return applyRustPayload(
        takeRustString(flowjoish_desktop_session_export_population_group_summary_csv(
            session_,
            populationKeyUtf8.constData(),
            pathUtf8.constData())),
        true);
}

bool DesktopController::exportSelectedPopulationDerivedMetricCsvToFile(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmed = path.trimmed();
    if (trimmed.isEmpty()) {
        setLastError("Population derived metric export path cannot be empty");
        return false;
    }

    const QByteArray populationKeyUtf8 =
        (selectedPopulationKey_.isEmpty() ? QStringLiteral("__all__") : selectedPopulationKey_)
            .toUtf8();
    const QByteArray pathUtf8 = trimmed.toUtf8();
    return applyRustPayload(
        takeRustString(flowjoish_desktop_session_export_population_derived_metric_csv(
            session_,
            populationKeyUtf8.constData(),
            pathUtf8.constData())),
        true);
}

bool DesktopController::setActiveSampleGroupLabel(const QString &groupLabel) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString sampleId = activeSampleId();
    if (sampleId.isEmpty()) {
        setLastError("No active sample is available");
        return false;
    }

    const QByteArray sampleIdUtf8 = sampleId.toUtf8();
    const QByteArray groupLabelUtf8 = groupLabel.toUtf8();
    return applyRustPayload(
        takeRustString(flowjoish_desktop_session_set_sample_group_label(
            session_,
            sampleIdUtf8.constData(),
            groupLabelUtf8.constData())),
        true);
}

bool DesktopController::setActiveSampleMetadata(
    const QString &treatment,
    const QString &timepoint,
    const QString &donor,
    const QString &replicate,
    const QString &plate,
    const QString &well,
    const QString &controlRole,
    const QString &operatorName,
    const QString &cytometer,
    const QString &panel) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString sampleId = activeSampleId();
    if (sampleId.isEmpty()) {
        setLastError("No active sample is available");
        return false;
    }

    QJsonObject metadata;
    metadata.insert("treatment", treatment.trimmed());
    metadata.insert("timepoint", timepoint.trimmed());
    metadata.insert("donor", donor.trimmed());
    metadata.insert("replicate", replicate.trimmed());
    metadata.insert("plate", plate.trimmed());
    metadata.insert("well", well.trimmed());
    metadata.insert("control_role", controlRole.trimmed());
    metadata.insert("operator", operatorName.trimmed());
    metadata.insert("cytometer", cytometer.trimmed());
    metadata.insert("panel", panel.trimmed());

    const QByteArray sampleIdUtf8 = sampleId.toUtf8();
    const QByteArray metadataUtf8 =
        QJsonDocument(metadata).toJson(QJsonDocument::Compact);
    return applyRustPayload(
        takeRustString(flowjoish_desktop_session_set_sample_metadata_json(
            session_,
            sampleIdUtf8.constData(),
            metadataUtf8.constData())),
        true);
}

bool DesktopController::setDerivedMetricPositiveFraction(
    const QString &channel,
    double threshold) {
    const QString trimmedChannel = channel.trimmed();
    if (trimmedChannel.isEmpty()) {
        setLastError("Derived metric channel cannot be empty");
        return false;
    }
    if (!std::isfinite(threshold)) {
        setLastError("Derived metric threshold must be a finite number");
        return false;
    }

    QJsonObject metric;
    metric.insert("kind", "positive_fraction");
    metric.insert("channel", trimmedChannel);
    metric.insert("threshold", threshold);
    return setDerivedMetric(metric);
}

bool DesktopController::setDerivedMetricMedianSignal(const QString &channel) {
    const QString trimmedChannel = channel.trimmed();
    if (trimmedChannel.isEmpty()) {
        setLastError("Derived metric channel cannot be empty");
        return false;
    }

    QJsonObject metric;
    metric.insert("kind", "median_signal");
    metric.insert("channel", trimmedChannel);
    return setDerivedMetric(metric);
}

bool DesktopController::setDerivedMetricGeometricMeanSignal(const QString &channel) {
    const QString trimmedChannel = channel.trimmed();
    if (trimmedChannel.isEmpty()) {
        setLastError("Derived metric channel cannot be empty");
        return false;
    }

    QJsonObject metric;
    metric.insert("kind", "geometric_mean_signal");
    metric.insert("channel", trimmedChannel);
    return setDerivedMetric(metric);
}

bool DesktopController::setDerivedMetricStainIndex(
    const QString &channel,
    const QString &negativePopulationKey) {
    const QString trimmedChannel = channel.trimmed();
    const QString trimmedNegativePopulation = negativePopulationKey.trimmed();
    if (trimmedChannel.isEmpty()) {
        setLastError("Derived metric channel cannot be empty");
        return false;
    }
    if (trimmedNegativePopulation.isEmpty()) {
        setLastError("Derived metric negative/background population cannot be empty");
        return false;
    }

    QJsonObject metric;
    metric.insert("kind", "stain_index");
    metric.insert("channel", trimmedChannel);
    metric.insert("negative_population", trimmedNegativePopulation);
    return setDerivedMetric(metric);
}

bool DesktopController::setDerivedMetricMeanRatio(
    const QString &numeratorChannel,
    const QString &denominatorChannel) {
    const QString trimmedNumerator = numeratorChannel.trimmed();
    const QString trimmedDenominator = denominatorChannel.trimmed();
    if (trimmedNumerator.isEmpty()) {
        setLastError("Derived metric numerator channel cannot be empty");
        return false;
    }
    if (trimmedDenominator.isEmpty()) {
        setLastError("Derived metric denominator channel cannot be empty");
        return false;
    }

    QJsonObject metric;
    metric.insert("kind", "mean_ratio");
    metric.insert("numerator_channel", trimmedNumerator);
    metric.insert("denominator_channel", trimmedDenominator);
    return setDerivedMetric(metric);
}

void DesktopController::loadWorkspace() {
    const QString path = QFileDialog::getOpenFileName(
        nullptr,
        tr("Load Workspace"),
        workspacePath_,
        tr("Parallax Workspace (*.parallax.json);;JSON Files (*.json);;All Files (*)"));
    if (!path.isEmpty()) {
        loadWorkspaceFile(path);
    }
}

void DesktopController::loadWorkspaceBundle() {
    const QString path = QFileDialog::getExistingDirectory(
        nullptr,
        tr("Load Portable Workspace Bundle"),
        workspacePath_);
    if (!path.isEmpty()) {
        loadWorkspaceBundlePath(path);
    }
}

bool DesktopController::loadWorkspaceFile(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmed = path.trimmed();
    if (trimmed.isEmpty()) {
        setLastError("Workspace path cannot be empty");
        return false;
    }

    const QByteArray utf8 = trimmed.toUtf8();
    const bool loaded = applyRustPayload(
        takeRustString(
            flowjoish_desktop_session_load_workspace(session_, utf8.constData())),
        true);
    if (loaded) {
        setWorkspacePath(trimmed);
    }
    return loaded;
}

bool DesktopController::loadWorkspaceBundlePath(const QString &path) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QString trimmed = path.trimmed();
    if (trimmed.isEmpty()) {
        setLastError("Workspace bundle path cannot be empty");
        return false;
    }

    const QByteArray utf8 = trimmed.toUtf8();
    const bool loaded = applyRustPayload(
        takeRustString(flowjoish_desktop_session_load_workspace_bundle(
            session_,
            utf8.constData())),
        true);
    if (loaded) {
        setWorkspacePath(trimmed);
    }
    return loaded;
}

void DesktopController::setCompensationEnabled(bool enabled) {
    QJsonObject command;
    const QString sampleId = activeSampleId();
    command.insert(
        "kind",
        QStringLiteral("set_compensation_enabled"));
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("enabled", enabled);
    dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

void DesktopController::setCompensationOverrideFromText(const QString &matrixText) {
    const QString trimmed = matrixText.trimmed();
    if (trimmed.isEmpty()) {
        setLastError("Compensation override cannot be empty");
        return;
    }

    QJsonObject command;
    const QString sampleId = activeSampleId();
    command.insert("kind", "set_compensation_override");
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("matrix_text", trimmed);
    dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

void DesktopController::clearCompensationOverride() {
    QJsonObject command;
    const QString sampleId = activeSampleId();
    command.insert("kind", "clear_compensation_override");
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

void DesktopController::setChannelTransform(const QString &channel, const QString &kind) {
    if (channel.trimmed().isEmpty()) {
        setLastError("Transform channel cannot be empty");
        return;
    }

    QJsonObject transform;
    if (kind == "linear") {
        transform.insert("kind", "linear");
    } else if (kind == "signed_log10") {
        transform.insert("kind", "signed_log10");
    } else if (kind == "asinh") {
        transform.insert("kind", "asinh");
        transform.insert("cofactor", 150.0);
    } else if (kind == "biexponential") {
        transform.insert("kind", "biexponential");
        transform.insert("width_basis", 120.0);
        transform.insert("positive_decades", 4.5);
        transform.insert("negative_decades", 1.0);
    } else if (kind == "logicle") {
        transform.insert("kind", "logicle");
        transform.insert("decades", 4.5);
        transform.insert("linear_width", 12.0);
    } else {
        setLastError(QStringLiteral("Unknown transform '%1'").arg(kind));
        return;
    }

    QJsonObject command;
    const QString sampleId = activeSampleId();
    command.insert("kind", "set_channel_transform");
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("channel", channel);
    command.insert("transform", transform);
    dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

QString DesktopController::chooseFigureExportPath(const QString &suggestedName) {
    QString candidate = suggestedName.trimmed();
    if (candidate.isEmpty()) {
        candidate = QStringLiteral("parallax-figure.png");
    }
    if (!candidate.endsWith(QStringLiteral(".png"), Qt::CaseInsensitive)) {
        candidate.append(QStringLiteral(".png"));
    }

    return QFileDialog::getSaveFileName(
        nullptr,
        tr("Export Publication Figure"),
        candidate,
        tr("PNG Images (*.png);;All Files (*)"));
}

QString DesktopController::chooseFigurePdfExportPath(const QString &suggestedName) {
    QString candidate = suggestedName.trimmed();
    if (candidate.isEmpty()) {
        candidate = QStringLiteral("parallax-figure.pdf");
    }
    if (!candidate.endsWith(QStringLiteral(".pdf"), Qt::CaseInsensitive)) {
        candidate.append(QStringLiteral(".pdf"));
    }

    return QFileDialog::getSaveFileName(
        nullptr,
        tr("Export Publication Figure PDF"),
        candidate,
        tr("PDF Documents (*.pdf);;All Files (*)"));
}

QString DesktopController::chooseFigureReportPdfExportPath(const QString &suggestedName) {
    QString candidate = suggestedName.trimmed();
    if (candidate.isEmpty()) {
        candidate = QStringLiteral("parallax-plot-report.pdf");
    }
    if (!candidate.endsWith(QStringLiteral(".pdf"), Qt::CaseInsensitive)) {
        candidate.append(QStringLiteral(".pdf"));
    }

    return QFileDialog::getSaveFileName(
        nullptr,
        tr("Export Plot Report PDF"),
        candidate,
        tr("PDF Documents (*.pdf);;All Files (*)"));
}

QString DesktopController::temporaryFigureCapturePath(const QString &suggestedName) {
    const QString baseName = QFileInfo(suggestedName).completeBaseName();
    const QString uniqueId = QUuid::createUuid().toString(QUuid::WithoutBraces);
    return QDir::temp().filePath(
        QStringLiteral("parallax-figure-%1-%2.png").arg(safeFileStem(baseName), uniqueId));
}

bool DesktopController::exportFigurePdfFromImage(
    const QString &imagePath,
    const QString &pdfPath,
    const QString &title) {
    QImage image(imagePath);
    removeTemporaryFigureCapture(imagePath);

    if (image.isNull()) {
        setLastError(QStringLiteral("Failed to read captured figure image for PDF export"));
        return false;
    }
    if (pdfPath.trimmed().isEmpty()) {
        setLastError(QStringLiteral("PDF export path cannot be empty"));
        return false;
    }

    QPrinter printer(QPrinter::HighResolution);
    printer.setOutputFormat(QPrinter::PdfFormat);
    printer.setOutputFileName(pdfPath);
    const QPageLayout::Orientation orientation =
        image.width() >= image.height() ? QPageLayout::Landscape : QPageLayout::Portrait;
    printer.setPageLayout(QPageLayout(
        QPageSize(QPageSize::Letter),
        orientation,
        QMarginsF(24.0, 24.0, 24.0, 24.0),
        QPageLayout::Point));
    printer.setDocName(title.trimmed().isEmpty() ? QStringLiteral("Parallax Figure") : title.trimmed());

    QPainter painter(&printer);
    if (!painter.isActive()) {
        setLastError(QStringLiteral("Failed to start PDF writer for figure export"));
        return false;
    }

    const QRectF pageRect = printer.pageRect(QPrinter::DevicePixel);
    const qreal footerHeight = drawPdfProvenanceFooter(painter, pageRect, figureProvenanceLines());
    const QRectF figureRect(
        pageRect.left(),
        pageRect.top(),
        pageRect.width(),
        std::max<qreal>(1.0, pageRect.height() - footerHeight - 16.0));
    const QRectF targetRect = fitFigureIntoSlot(image.size(), figureRect);
    painter.drawImage(targetRect, image);
    painter.end();
    return true;
}

bool DesktopController::exportFigureReportPdfFromImages(
    const QVariantList &imagePaths,
    const QString &pdfPath,
    const QString &title) {
    const QStringList capturePaths = figureCapturePathsFromVariants(imagePaths);
    if (pdfPath.trimmed().isEmpty()) {
        removeTemporaryFigureCaptures(capturePaths);
        setLastError(QStringLiteral("Report PDF export path cannot be empty"));
        return false;
    }
    if (capturePaths.isEmpty()) {
        setLastError(QStringLiteral("No captured figures were provided for report export"));
        return false;
    }

    QList<QImage> images;
    images.reserve(capturePaths.size());
    for (const QString &imagePath : capturePaths) {
        QImage image(imagePath);
        removeTemporaryFigureCapture(imagePath);
        if (image.isNull()) {
            setLastError(QStringLiteral("Failed to read captured figure image for report export"));
            return false;
        }
        images.append(image);
    }

    QPrinter printer(QPrinter::HighResolution);
    printer.setOutputFormat(QPrinter::PdfFormat);
    printer.setOutputFileName(pdfPath);
    printer.setPageLayout(QPageLayout(
        QPageSize(QPageSize::Letter),
        QPageLayout::Landscape,
        QMarginsF(24.0, 24.0, 24.0, 24.0),
        QPageLayout::Point));
    printer.setDocName(title.trimmed().isEmpty() ? QStringLiteral("Parallax Plot Report") : title.trimmed());

    QPainter painter(&printer);
    if (!painter.isActive()) {
        setLastError(QStringLiteral("Failed to start PDF writer for report export"));
        return false;
    }

    const QRectF pageRect = printer.pageRect(QPrinter::DevicePixel);
    const qreal gap = std::max<qreal>(24.0, pageRect.height() * 0.018);
    const qreal footerHeight = drawPdfProvenanceFooter(painter, pageRect, figureProvenanceLines());
    qreal y = pageRect.top();

    const QString reportTitle = title.trimmed().isEmpty() ? QStringLiteral("Parallax Plot Report") : title.trimmed();
    QFont titleFont = painter.font();
    titleFont.setPointSize(16);
    titleFont.setBold(true);
    painter.setFont(titleFont);
    painter.setPen(QColor(QStringLiteral("#2e2216")));
    const qreal titleHeight = painter.fontMetrics().height() * 1.4;
    painter.drawText(
        QRectF(pageRect.left(), y, pageRect.width(), titleHeight),
        Qt::AlignLeft | Qt::AlignVCenter,
        reportTitle);
    y += titleHeight + gap;

    QList<QSizeF> imageSizes;
    imageSizes.reserve(images.size());
    for (const QImage &image : images) {
        imageSizes.append(image.size());
    }

    const QRectF contentRect(
        pageRect.left(),
        y,
        pageRect.width(),
        std::max<qreal>(1.0, pageRect.height() - (y - pageRect.top()) - footerHeight - gap));
    const QList<QRectF> targetRects = stackFigureReportRects(imageSizes, contentRect, gap);
    for (int i = 0; i < targetRects.size(); ++i) {
        painter.drawImage(targetRects.at(i), images.at(i));
    }

    painter.end();
    return true;
}

void DesktopController::discardTemporaryFigureCaptures(const QVariantList &imagePaths) {
    removeTemporaryFigureCaptures(figureCapturePathsFromVariants(imagePaths));
}

void DesktopController::reportFigureExportFailure(const QString &message) {
    setLastError(message.trimmed().isEmpty()
                     ? QStringLiteral("Failed to export figure")
                     : message.trimmed());
}

void DesktopController::resetPlotView(const QString &plotId) {
    if (plotId.trimmed().isEmpty()) {
        setLastError("Plot id cannot be empty");
        return;
    }

    QJsonObject command;
    const QString sampleId = activeSampleId();
    command.insert("kind", "reset_plot_view");
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("plot_id", plotId);
    dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

void DesktopController::focusPlotOnSelectedPopulation(const QString &plotId) {
    if (plotId.trimmed().isEmpty()) {
        setLastError("Plot id cannot be empty");
        return;
    }

    QJsonObject command;
    const QString sampleId = activeSampleId();
    command.insert("kind", "focus_plot_population");
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("plot_id", plotId);
    command.insert(
        "population_id",
        selectedPopulationKey_.isEmpty() ? QStringLiteral("__all__") : selectedPopulationKey_);
    command.insert("padding_fraction", 0.08);
    dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

void DesktopController::scalePlotView(const QString &plotId, double factor) {
    if (plotId.trimmed().isEmpty()) {
        setLastError("Plot id cannot be empty");
        return;
    }
    if (!std::isfinite(factor) || factor <= 0.0) {
        setLastError("Plot scale factor must be a positive finite number");
        return;
    }

    QJsonObject command;
    const QString sampleId = activeSampleId();
    command.insert("kind", "scale_plot_view");
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("plot_id", plotId);
    command.insert("factor", factor);
    dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

void DesktopController::panPlotView(const QString &plotId, double xDelta, double yDelta) {
    if (plotId.trimmed().isEmpty()) {
        setLastError("Plot id cannot be empty");
        return;
    }
    if (!std::isfinite(xDelta) || !std::isfinite(yDelta)) {
        setLastError("Plot pan deltas must be finite numbers");
        return;
    }
    if (qFuzzyIsNull(xDelta) && qFuzzyIsNull(yDelta)) {
        return;
    }

    QJsonObject command;
    const QString sampleId = activeSampleId();
    command.insert("kind", "pan_plot_view");
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("plot_id", plotId);
    command.insert("x_delta", xDelta);
    command.insert("y_delta", yDelta);
    dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

void DesktopController::setPlotViewRange(
    const QString &plotId,
    double xMin,
    double xMax,
    double yMin,
    double yMax) {
    if (plotId.trimmed().isEmpty()) {
        setLastError("Plot id cannot be empty");
        return;
    }
    const bool allFinite = std::isfinite(xMin) && std::isfinite(xMax) && std::isfinite(yMin)
        && std::isfinite(yMax);
    if (!allFinite || qFuzzyCompare(xMin, xMax) || qFuzzyCompare(yMin, yMax)) {
        setLastError("Plot range bounds must be finite and distinct on both axes");
        return;
    }

    QJsonObject command;
    const QString sampleId = activeSampleId();
    command.insert("kind", "set_plot_view_range");
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("plot_id", plotId);
    command.insert("x_min", xMin);
    command.insert("x_max", xMax);
    command.insert("y_min", yMin);
    command.insert("y_max", yMax);
    dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

void DesktopController::resetSession() {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return;
    }

    applyRustPayload(takeRustString(flowjoish_desktop_session_reset(session_)), true);
}

void DesktopController::undo() {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return;
    }

    applyRustPayload(takeRustString(flowjoish_desktop_session_undo(session_)), true);
}

void DesktopController::redo() {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return;
    }

    applyRustPayload(takeRustString(flowjoish_desktop_session_redo(session_)), true);
}

bool DesktopController::hasPopulation(const QString &populationKey) const {
    for (const QVariant &value : populations_) {
        const QVariantMap population = value.toMap();
        if (population.value("key").toString() == populationKey) {
            return true;
        }
    }
    return false;
}

bool DesktopController::createRectangleGateForPlot(
    const QString &plotId,
    double xMin,
    double xMax,
    double yMin,
    double yMax) {
    const QVariantMap plot = plotDefinition(plotId);
    if (plot.isEmpty()) {
        setLastError(QStringLiteral("Unknown plot '%1'").arg(plotId));
        return false;
    }

    const bool allFinite = std::isfinite(xMin) && std::isfinite(xMax) && std::isfinite(yMin)
        && std::isfinite(yMax);
    if (!allFinite || qFuzzyCompare(xMin, xMax) || qFuzzyCompare(yMin, yMax)) {
        setLastError("Gate drag was too small to create a deterministic rectangle");
        return false;
    }

    const QString populationId = nextInteractivePopulationId(plotId);
    QJsonObject command;
    command.insert("kind", "rectangle_gate");
    const QString sampleId = snapshot_.value("sample").toMap().value("id").toString();
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("population_id", populationId);
    if (selectedPopulationKey_ == "__all__") {
        command.insert("parent_population", QJsonValue());
    } else {
        command.insert("parent_population", selectedPopulationKey_);
    }
    command.insert("x_channel", plot.value("x_channel").toString());
    command.insert("y_channel", plot.value("y_channel").toString());
    command.insert("x_min", qMin(xMin, xMax));
    command.insert("x_max", qMax(xMin, xMax));
    command.insert("y_min", qMin(yMin, yMax));
    command.insert("y_max", qMax(yMin, yMax));

    return commitInteractiveCommand(command, populationId);
}

bool DesktopController::createPolygonGateForPlot(
    const QString &plotId,
    const QVariantList &vertices) {
    const QVariantMap plot = plotDefinition(plotId);
    if (plot.isEmpty()) {
        setLastError(QStringLiteral("Unknown plot '%1'").arg(plotId));
        return false;
    }

    if (vertices.size() < 3) {
        setLastError("Polygon gates require at least three vertices");
        return false;
    }

    QJsonArray jsonVertices;
    for (const QVariant &value : vertices) {
        const QVariantMap vertex = value.toMap();
        const double x = vertex.value("x").toDouble();
        const double y = vertex.value("y").toDouble();
        if (!std::isfinite(x) || !std::isfinite(y)) {
            setLastError("Polygon gate vertices must stay finite");
            return false;
        }
        jsonVertices.push_back(QJsonObject{{"x", x}, {"y", y}});
    }

    const QString populationId = nextInteractivePopulationId(plotId);
    QJsonObject command;
    command.insert("kind", "polygon_gate");
    const QString sampleId = snapshot_.value("sample").toMap().value("id").toString();
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("population_id", populationId);
    if (selectedPopulationKey_ == "__all__") {
        command.insert("parent_population", QJsonValue());
    } else {
        command.insert("parent_population", selectedPopulationKey_);
    }
    command.insert("x_channel", plot.value("x_channel").toString());
    command.insert("y_channel", plot.value("y_channel").toString());
    command.insert("vertices", jsonVertices);

    return commitInteractiveCommand(command, populationId);
}

bool DesktopController::createQuadrantGatesForPlot(const QString &plotId) {
    const QVariantMap plot = plotDefinition(plotId);
    if (plot.isEmpty()) {
        setLastError(QStringLiteral("Unknown plot '%1'").arg(plotId));
        return false;
    }
    if (plot.value("kind").toString() == QStringLiteral("histogram")) {
        setLastError("Quadrant gates require a two-parameter scatter plot");
        return false;
    }

    const QString xChannel = plot.value("x_channel").toString();
    const QString yChannel = plot.value("y_channel").toString();
    if (xChannel.trimmed().isEmpty() || yChannel.trimmed().isEmpty()) {
        setLastError("Quadrant gates require named x and y channels");
        return false;
    }

    const QVariantMap xRange = plot.value("x_range").toMap();
    const QVariantMap yRange = plot.value("y_range").toMap();
    const double xMin = qMin(xRange.value("min").toDouble(), xRange.value("max").toDouble());
    const double xMax = qMax(xRange.value("min").toDouble(), xRange.value("max").toDouble());
    const double yMin = qMin(yRange.value("min").toDouble(), yRange.value("max").toDouble());
    const double yMax = qMax(yRange.value("min").toDouble(), yRange.value("max").toDouble());
    const bool allFinite = std::isfinite(xMin) && std::isfinite(xMax) && std::isfinite(yMin)
        && std::isfinite(yMax);
    if (!allFinite || qFuzzyIsNull(xMax - xMin) || qFuzzyIsNull(yMax - yMin)) {
        setLastError("Quadrant gates require a finite, non-degenerate plot view");
        return false;
    }

    const QString basePopulationId =
        nextInteractivePopulationId(plotId) + QStringLiteral("_quadrants");
    QJsonObject command;
    command.insert("kind", "quadrant_gate");
    const QString sampleId = activeSampleId();
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("base_population_id", basePopulationId);
    if (selectedPopulationKey_ == "__all__") {
        command.insert("parent_population", QJsonValue());
    } else {
        command.insert("parent_population", selectedPopulationKey_);
    }
    command.insert("x_channel", xChannel);
    command.insert("y_channel", yChannel);
    command.insert("x_min", xMin);
    command.insert("x_threshold", xMin + ((xMax - xMin) / 2.0));
    command.insert("x_max", xMax);
    command.insert("y_min", yMin);
    command.insert("y_threshold", yMin + ((yMax - yMin) / 2.0));
    command.insert("y_max", yMax);

    return dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

bool DesktopController::createHistogramLowGateForPlot(const QString &plotId) {
    return createHistogramHalfRangeGateForPlot(plotId, false);
}

bool DesktopController::createHistogramHighGateForPlot(const QString &plotId) {
    return createHistogramHalfRangeGateForPlot(plotId, true);
}

bool DesktopController::createHistogramHalfRangeGateForPlot(
    const QString &plotId,
    bool high) {
    const QVariantMap plot = plotDefinition(plotId);
    const QString gateLabel = high ? QStringLiteral("High gates") : QStringLiteral("Low gates");
    if (plot.isEmpty()) {
        setLastError(QStringLiteral("Unknown plot '%1'").arg(plotId));
        return false;
    }
    if (plot.value("kind").toString() != QStringLiteral("histogram")) {
        setLastError(QStringLiteral("%1 require a histogram plot").arg(gateLabel));
        return false;
    }

    const QString channel = plot.value("x_channel").toString();
    if (channel.trimmed().isEmpty()) {
        setLastError(QStringLiteral("%1 require a named histogram channel").arg(gateLabel));
        return false;
    }

    const QVariantMap xRange = plot.value("x_range").toMap();
    const double xMin = qMin(xRange.value("min").toDouble(), xRange.value("max").toDouble());
    const double xMax = qMax(xRange.value("min").toDouble(), xRange.value("max").toDouble());
    if (!std::isfinite(xMin) || !std::isfinite(xMax) || qFuzzyIsNull(xMax - xMin)) {
        setLastError(
            QStringLiteral("%1 require a finite, non-degenerate histogram range").arg(gateLabel));
        return false;
    }

    const double midpoint = xMin + ((xMax - xMin) / 2.0);
    return commitHistogramRangeGateForPlot(
        plotId,
        high ? midpoint : xMin,
        high ? xMax : midpoint,
        high ? QStringLiteral("_high") : QStringLiteral("_low"));
}

bool DesktopController::createHistogramRangeGateForPlot(
    const QString &plotId,
    double min,
    double max) {
    return commitHistogramRangeGateForPlot(plotId, min, max, QStringLiteral("_range"));
}

bool DesktopController::updateRectangleGate(
    const QString &populationId,
    double xMin,
    double xMax,
    double yMin,
    double yMax) {
    const QString trimmedPopulationId = populationId.trimmed();
    if (trimmedPopulationId.isEmpty() || trimmedPopulationId == "__all__") {
        setLastError("Select an existing rectangle population before refining it");
        return false;
    }
    const bool allFinite = std::isfinite(xMin) && std::isfinite(xMax) && std::isfinite(yMin)
        && std::isfinite(yMax);
    if (!allFinite || qFuzzyCompare(xMin, xMax) || qFuzzyCompare(yMin, yMax)) {
        setLastError("Rectangle gate bounds must be finite and distinct");
        return false;
    }

    QJsonObject command;
    command.insert("kind", "update_rectangle_gate");
    const QString sampleId = activeSampleId();
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("population_id", trimmedPopulationId);
    command.insert("x_min", qMin(xMin, xMax));
    command.insert("x_max", qMax(xMin, xMax));
    command.insert("y_min", qMin(yMin, yMax));
    command.insert("y_max", qMax(yMin, yMax));

    return dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

bool DesktopController::updateRangeGate(const QString &populationId, double min, double max) {
    const QString trimmedPopulationId = populationId.trimmed();
    if (trimmedPopulationId.isEmpty() || trimmedPopulationId == "__all__") {
        setLastError("Select an existing range population before refining it");
        return false;
    }
    if (!std::isfinite(min) || !std::isfinite(max) || qFuzzyIsNull(max - min)) {
        setLastError("Range gate thresholds must be finite and distinct");
        return false;
    }

    QJsonObject command;
    command.insert("kind", "update_range_gate");
    const QString sampleId = activeSampleId();
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("population_id", trimmedPopulationId);
    command.insert("min", qMin(min, max));
    command.insert("max", qMax(min, max));

    return dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

bool DesktopController::updatePolygonGate(
    const QString &populationId,
    const QVariantList &vertices) {
    const QString trimmedPopulationId = populationId.trimmed();
    if (trimmedPopulationId.isEmpty() || trimmedPopulationId == "__all__") {
        setLastError("Select an existing polygon population before refining it");
        return false;
    }

    QJsonArray jsonVertices;
    for (const QVariant &value : vertices) {
        const QVariantMap vertex = value.toMap();
        bool okX = false;
        bool okY = false;
        const double x = vertex.value("x").toDouble(&okX);
        const double y = vertex.value("y").toDouble(&okY);
        if (!okX || !okY || !std::isfinite(x) || !std::isfinite(y)) {
            setLastError("Polygon gate vertices must stay finite");
            return false;
        }
        jsonVertices.push_back(QJsonObject{{"x", x}, {"y", y}});
    }

    return dispatchPolygonGateUpdate(trimmedPopulationId, jsonVertices);
}

bool DesktopController::updatePolygonGateFromText(
    const QString &populationId,
    const QString &verticesText) {
    const QString trimmedPopulationId = populationId.trimmed();
    if (trimmedPopulationId.isEmpty() || trimmedPopulationId == "__all__") {
        setLastError("Select an existing polygon population before refining it");
        return false;
    }

    QString normalized = verticesText;
    normalized.replace(';', '\n');
    QJsonArray vertices;
    for (const QString &line : normalized.split('\n', Qt::SkipEmptyParts)) {
        const QString trimmedLine = line.trimmed();
        if (trimmedLine.isEmpty()) {
            continue;
        }
        const QStringList parts = trimmedLine.contains(',')
            ? trimmedLine.split(',', Qt::SkipEmptyParts)
            : trimmedLine.split(' ', Qt::SkipEmptyParts);
        if (parts.size() != 2) {
            setLastError("Polygon vertices must use one 'x,y' pair per line");
            return false;
        }
        bool okX = false;
        bool okY = false;
        const double x = parts.at(0).trimmed().toDouble(&okX);
        const double y = parts.at(1).trimmed().toDouble(&okY);
        if (!okX || !okY || !std::isfinite(x) || !std::isfinite(y)) {
            setLastError("Polygon gate vertices must stay finite");
            return false;
        }
        vertices.push_back(QJsonObject{{"x", x}, {"y", y}});
    }

    return dispatchPolygonGateUpdate(trimmedPopulationId, vertices);
}

bool DesktopController::dispatchPolygonGateUpdate(
    const QString &populationId,
    const QJsonArray &vertices) {
    if (vertices.size() < 3) {
        setLastError("Polygon gates require at least three vertices");
        return false;
    }

    QJsonObject command;
    command.insert("kind", "update_polygon_gate");
    const QString sampleId = activeSampleId();
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("population_id", populationId);
    command.insert("vertices", vertices);

    return dispatchCommandJson(QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact)));
}

bool DesktopController::commitHistogramRangeGateForPlot(
    const QString &plotId,
    double min,
    double max,
    const QString &populationSuffix) {
    const QVariantMap plot = plotDefinition(plotId);
    if (plot.isEmpty()) {
        setLastError(QStringLiteral("Unknown plot '%1'").arg(plotId));
        return false;
    }
    if (plot.value("kind").toString() != QStringLiteral("histogram")) {
        setLastError("Range gates require a histogram plot");
        return false;
    }

    const QString channel = plot.value("x_channel").toString();
    if (channel.trimmed().isEmpty()) {
        setLastError("Range gates require a named histogram channel");
        return false;
    }
    if (!std::isfinite(min) || !std::isfinite(max) || qFuzzyIsNull(max - min)) {
        setLastError("Range gate thresholds must be finite and distinct");
        return false;
    }

    const QString populationId = nextInteractivePopulationId(plotId) + populationSuffix;
    QJsonObject command;
    command.insert("kind", "range_gate");
    const QString sampleId = activeSampleId();
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);
    command.insert("population_id", populationId);
    if (selectedPopulationKey_ == "__all__") {
        command.insert("parent_population", QJsonValue());
    } else {
        command.insert("parent_population", selectedPopulationKey_);
    }
    command.insert("channel", channel);
    command.insert("min", qMin(min, max));
    command.insert("max", qMax(min, max));

    return commitInteractiveCommand(command, populationId);
}

bool DesktopController::commitInteractiveCommand(
    const QJsonObject &command,
    const QString &populationId) {
    const QString payload = QString::fromUtf8(
        QJsonDocument(command).toJson(QJsonDocument::Compact));
    if (!dispatchCommandJson(payload)) {
        return false;
    }

    selectedPopulationKey_ = populationId;
    rebuildDerivedState();
    emit selectedPopulationKeyChanged();
    emit snapshotChanged();
    return true;
}

bool DesktopController::applyRustPayload(const QString &payload, bool replaceSnapshotOnError) {
    if (payload.isEmpty()) {
        setLastError("Rust bridge returned an empty payload");
        return false;
    }

    QJsonParseError parseError;
    const QJsonDocument document = QJsonDocument::fromJson(payload.toUtf8(), &parseError);
    if (parseError.error != QJsonParseError::NoError || !document.isObject()) {
        setLastError(QStringLiteral("Failed to parse Rust payload: %1").arg(parseError.errorString()));
        return false;
    }

    const QVariantMap parsed = document.object().toVariantMap();
    const DesktopPayloadDecision decision = evaluateDesktopPayloadTransition(
        snapshot_,
        parsed,
        replaceSnapshotOnError);

    status_ = decision.status;
    setLastError(decision.errorMessage);
    if (decision.shouldReplaceSnapshot) {
        snapshot_ = parsed;
    }
    if (decision.shouldRebuildDerivedState) {
        rebuildDerivedState();
    }
    if (decision.shouldEmitSnapshotChanged) {
        emit snapshotChanged();
    }
    return decision.success;
}

void DesktopController::rebuildDerivedState() {
    sample_ = snapshot_.value("sample").toMap();
    samples_ = snapshot_.value("samples").toList();
    assayWorkflowReadiness_ = snapshot_.value("assay_workflow_readiness").toList();
    gateTemplateReadiness_ = snapshot_.value("gate_template_readiness").toMap();
    analysisActions_ = snapshot_.value("analysis_actions").toList();
    commandCount_ = snapshot_.value("command_count").toInt();
    canUndo_ = snapshot_.value("can_undo").toBool();
    canRedo_ = snapshot_.value("can_redo").toBool();
    commandLogHash_ = snapshot_.value("command_log_hash").toString();
    executionHash_ = snapshot_.value("execution_hash").toString();
    commands_ = snapshot_.value("commands").toList();
    populations_ = snapshot_.value("populations").toList();
    derivedMetric_ = snapshot_.value("derived_metric").toMap();

    QStringList populationKeys;
    for (const QVariant &value : populations_) {
        populationKeys.push_back(value.toMap().value("key").toString());
    }
    const QString nextSampleId = sample_.value("id").toString();
    if (nextSampleId != selectedSampleId_) {
        selectedSampleId_ = nextSampleId;
        emit selectedSampleIdChanged();
    }
    if (!populationKeys.contains(selectedPopulationKey_)) {
        selectedPopulationKey_ = populationKeys.contains("__all__") ? "__all__" : populationKeys.value(0);
        emit selectedPopulationKeyChanged();
    }
    selectedPopulationStats_ = snapshot_.value("population_stats")
                                   .toMap()
                                   .value(selectedPopulationKey_)
                                   .toMap();

    plots_.clear();
    for (const QVariant &value : snapshot_.value("plots").toList()) {
        QVariantMap plot = value.toMap();
        const QString kind = plot.value("kind").toString();
        if (kind == "histogram") {
            const QVariantMap populationBins = plot.value("population_bins").toMap();
            QVariantList highlightBins;
            if (selectedPopulationKey_ == "__all__") {
                highlightBins = plot.value("all_bins").toList();
            } else {
                highlightBins = populationBins.value(selectedPopulationKey_).toList();
            }
            int highlightCount = 0;
            for (const QVariant &binValue : highlightBins) {
                highlightCount += binValue.toMap().value("count").toInt();
            }
            plot.insert("highlight_bins", highlightBins);
            plot.insert("highlight_count", highlightCount);
        } else {
            const QVariantMap populationPoints = plot.value("population_points").toMap();
            const QVariantMap populationEventIndices =
                plot.value("population_event_indices").toMap();
            QVariantMap pointColumns = plot.value("point_columns").toMap();
            if (pointColumns.isEmpty()) {
                pointColumns = pointColumnsFromPointMaps(plot.value("all_points").toList());
            }
            QVariantMap highlightPointColumns;
            QVariantList highlightPoints;
            if (selectedPopulationKey_ == "__all__") {
                highlightPoints = plot.value("all_points").toList();
                highlightPointColumns = pointColumns;
            } else if (populationPoints.contains(selectedPopulationKey_)) {
                highlightPoints = populationPoints.value(selectedPopulationKey_).toList();
                highlightPointColumns = pointColumnsFromPointMaps(highlightPoints);
            } else {
                QSet<int> selectedEventIndices;
                for (const QVariant &indexValue :
                     populationEventIndices.value(selectedPopulationKey_).toList()) {
                    selectedEventIndices.insert(indexValue.toInt());
                }
                if (!pointColumns.isEmpty()) {
                    highlightPointColumns = filterPointColumns(pointColumns, selectedEventIndices);
                }
                if (highlightPointColumns.isEmpty()) {
                    for (const QVariant &pointValue : plot.value("all_points").toList()) {
                        const QVariantMap point = pointValue.toMap();
                        if (selectedEventIndices.contains(point.value("event_index").toInt())) {
                            highlightPoints.push_back(pointValue);
                        }
                    }
                    highlightPointColumns = pointColumnsFromPointMaps(highlightPoints);
                }
            }
            plot.insert("point_columns", pointColumns);
            plot.insert("highlight_point_columns", highlightPointColumns);
            plot.insert("highlight_points", highlightPoints);
            plot.insert("highlight_count", pointColumnCount(highlightPointColumns));
        }
        plots_.push_back(plot);
    }

    updateSelectedPopulationComparison();
}

void DesktopController::updateSelectedPopulationComparison() {
    const DesktopComparisonRefreshDecision decision =
        evaluateDesktopComparisonRefresh(
            snapshot_,
            selectedPopulationKey_,
            status_,
            selectedPopulationComparisonCacheKey_,
            pendingPopulationComparisonCacheKey_);

    if (decision.shouldClearComparison) {
        selectedPopulationComparison_.clear();
        selectedPopulationComparisonCacheKey_.clear();
        pendingPopulationComparisonCacheKey_.clear();
    }

    if (decision.shouldRequestRefresh) {
        queueSelectedPopulationComparisonRefresh(decision.cacheKey);
    }
}

void DesktopController::queueSelectedPopulationComparisonRefresh(const QString &cacheKey) {
    if (cacheKey.isEmpty()) {
        return;
    }

    pendingPopulationComparisonCacheKey_ = cacheKey;
    if (populationComparisonRefreshQueued_) {
        return;
    }

    populationComparisonRefreshQueued_ = true;
    QTimer::singleShot(0, this, [this]() {
        populationComparisonRefreshQueued_ = false;
        const QString cacheKey = pendingPopulationComparisonCacheKey_;
        if (!cacheKey.isEmpty()) {
            refreshSelectedPopulationComparison(cacheKey);
        }
    });
}

void DesktopController::refreshSelectedPopulationComparison(const QString &cacheKey) {
    if (cacheKey.isEmpty()
        || cacheKey != pendingPopulationComparisonCacheKey_
        || cacheKey != buildDesktopComparisonCacheKey(snapshot_, selectedPopulationKey_, status_)) {
        return;
    }

    const auto clearPendingIfCurrent = [this, &cacheKey]() {
        if (pendingPopulationComparisonCacheKey_ == cacheKey) {
            pendingPopulationComparisonCacheKey_.clear();
        }
    };

    if (session_ == nullptr || status_ != "ready") {
        clearPendingIfCurrent();
        return;
    }

    const QByteArray populationKeyUtf8 =
        (selectedPopulationKey_.isEmpty() ? QStringLiteral("__all__") : selectedPopulationKey_)
            .toUtf8();
    const QString payload = takeRustString(
        flowjoish_desktop_session_population_comparison_json(
            session_,
            populationKeyUtf8.constData()));
    if (payload.isEmpty()) {
        clearPendingIfCurrent();
        setLastError("Rust bridge returned an empty population comparison payload");
        return;
    }

    QJsonParseError parseError;
    const QJsonDocument document =
        QJsonDocument::fromJson(payload.toUtf8(), &parseError);
    if (parseError.error != QJsonParseError::NoError || !document.isObject()) {
        clearPendingIfCurrent();
        setLastError(
            QStringLiteral("Failed to parse population comparison payload: %1")
                .arg(parseError.errorString()));
        return;
    }

    const QVariantMap parsed = document.object().toVariantMap();
    if (parsed.value("status").toString() != "ready") {
        clearPendingIfCurrent();
        setLastError(parsed.value("message").toString());
        return;
    }

    if (cacheKey != pendingPopulationComparisonCacheKey_
        || cacheKey != buildDesktopComparisonCacheKey(snapshot_, selectedPopulationKey_, status_)) {
        return;
    }

    selectedPopulationComparison_ = parsed.value("population_comparison").toMap();
    selectedPopulationComparisonCacheKey_ = cacheKey;
    pendingPopulationComparisonCacheKey_.clear();
    emit snapshotChanged();
}

void DesktopController::setLastError(const QString &message) {
    if (message == lastError_) {
        return;
    }

    lastError_ = message;
    emit lastErrorChanged();
}

void DesktopController::setWorkspacePath(const QString &path) {
    if (path == workspacePath_) {
        return;
    }

    workspacePath_ = path;
    emit workspacePathChanged();
}

QStringList DesktopController::figureProvenanceLines() const {
    QString sampleName = sample_.value(QStringLiteral("display_name")).toString();
    if (sampleName.isEmpty()) {
        sampleName = sample_.value(QStringLiteral("id")).toString();
    }
    if (sampleName.isEmpty()) {
        sampleName = QStringLiteral("Demo Sample");
    }
    const QString population =
        selectedPopulationKey_.isEmpty() || selectedPopulationKey_ == QStringLiteral("__all__")
            ? QStringLiteral("All events")
            : selectedPopulationKey_;
    const QString workspace =
        workspacePath_.isEmpty() ? QStringLiteral("not saved") : workspacePath_;
    const QString generatedAt =
        QDateTime::currentDateTimeUtc().toString(QStringLiteral("yyyy-MM-dd'T'HH:mm:ss.zzz'Z'"));

    return {
        QStringLiteral("Sample: %1 | Population: %2 | Commands: %3")
            .arg(sampleName, population)
            .arg(commandCount_),
        QStringLiteral("Command log: %1 | Execution: %2")
            .arg(commandLogHash_.isEmpty() ? QStringLiteral("n/a") : commandLogHash_,
                 executionHash_.isEmpty() ? QStringLiteral("n/a") : executionHash_),
        QStringLiteral("Workspace: %1 | Generated UTC: %2")
            .arg(workspace, generatedAt),
    };
}

bool DesktopController::setDerivedMetric(const QJsonObject &metric) {
    if (session_ == nullptr) {
        setLastError("Desktop session is unavailable");
        return false;
    }

    const QByteArray payload =
        QJsonDocument(metric).toJson(QJsonDocument::Compact);
    return applyRustPayload(
        takeRustString(flowjoish_desktop_session_set_derived_metric_json(
            session_,
            payload.constData())),
        true);
}

QString DesktopController::buildPresetCommandJson(const QString &presetId) const {
    QJsonObject command;
    const QString sampleId = activeSampleId();
    command.insert(
        "sample_id",
        sampleId.isEmpty() ? QStringLiteral("desktop-demo") : sampleId);

    if (presetId == "lymphocytes") {
        const QString xChannel = findSampleChannel({"FSC-A", "FSC", "FSC-H"});
        const QString yChannel = findSampleChannel({"SSC-A", "SSC", "SSC-H"});
        if (xChannel.isEmpty() || yChannel.isEmpty()) {
            return QString();
        }

        command.insert("kind", "rectangle_gate");
        command.insert("population_id", "lymphocytes");
        command.insert("parent_population", QJsonValue());
        command.insert("x_channel", xChannel);
        command.insert("y_channel", yChannel);
        command.insert("x_min", 0.0);
        command.insert("x_max", 35.0);
        command.insert("y_min", 0.0);
        command.insert("y_max", 35.0);
    } else if (presetId == "cd3_cd4") {
        const QString xChannel = findSampleChannel({"CD3"});
        const QString yChannel = findSampleChannel({"CD4"});
        if (xChannel.isEmpty() || yChannel.isEmpty()) {
            return QString();
        }

        QJsonArray vertices;
        vertices.push_back(QJsonObject{{"x", 0.0}, {"y", 7.0}});
        vertices.push_back(QJsonObject{{"x", 6.0}, {"y", 7.0}});
        vertices.push_back(QJsonObject{{"x", 6.0}, {"y", 10.0}});
        vertices.push_back(QJsonObject{{"x", 0.0}, {"y", 10.0}});

        command.insert("kind", "polygon_gate");
        command.insert("population_id", "cd3_cd4");
        command.insert("parent_population", "lymphocytes");
        command.insert("x_channel", xChannel);
        command.insert("y_channel", yChannel);
        command.insert("vertices", vertices);
    } else {
        return QString();
    }

    return QString::fromUtf8(QJsonDocument(command).toJson(QJsonDocument::Compact));
}

bool DesktopController::presetIsAvailable(const QString &presetId) const {
    if (presetId == "lymphocytes") {
        return !findSampleChannel({"FSC-A", "FSC", "FSC-H"}).isEmpty()
            && !findSampleChannel({"SSC-A", "SSC", "SSC-H"}).isEmpty();
    }

    if (presetId == "cd3_cd4") {
        return hasPopulation("lymphocytes")
            && !findSampleChannel({"CD3"}).isEmpty()
            && !findSampleChannel({"CD4"}).isEmpty();
    }

    return false;
}

QVariantMap DesktopController::plotDefinition(const QString &plotId) const {
    for (const QVariant &value : snapshot_.value("plots").toList()) {
        const QVariantMap plot = value.toMap();
        if (plot.value("id").toString() == plotId) {
            return plot;
        }
    }
    return {};
}

QString DesktopController::nextInteractivePopulationId(const QString &plotId) const {
    QStringList segments;
    if (selectedPopulationKey_ != "__all__") {
        segments.push_back(sanitizePopulationSegment(selectedPopulationKey_));
    }
    segments.push_back(sanitizePopulationSegment(plotId));
    segments.push_back(QStringLiteral("gate"));
    segments.push_back(QString::number(commandCount_ + 1));
    return segments.join(QStringLiteral("_"));
}

QString DesktopController::activeSampleId() const {
    const QString sampleId = sample_.value("id").toString();
    if (!sampleId.isEmpty()) {
        return sampleId;
    }
    return snapshot_.value("sample").toMap().value("id").toString();
}

QString DesktopController::findSampleChannel(const QStringList &candidates) const {
    const QVariantList channels = sample_.value("channels").toList();
    for (const QString &candidate : candidates) {
        for (const QVariant &value : channels) {
            if (value.toString().compare(candidate, Qt::CaseInsensitive) == 0) {
                return value.toString();
            }
        }
    }
    return QString();
}

QString DesktopController::sanitizePopulationSegment(const QString &value) {
    QString result;
    result.reserve(value.size());
    bool previousWasUnderscore = false;
    for (const QChar &character : value) {
        const QChar lowered = character.toLower();
        if (lowered.isLetterOrNumber()) {
            result.push_back(lowered);
            previousWasUnderscore = false;
            continue;
        }

        if (!previousWasUnderscore && !result.isEmpty()) {
            result.push_back('_');
            previousWasUnderscore = true;
        }
    }

    while (result.endsWith('_')) {
        result.chop(1);
    }
    return result.isEmpty() ? QStringLiteral("gate") : result;
}
