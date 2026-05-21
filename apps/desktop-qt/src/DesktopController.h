#pragma once

#include <QObject>
#include <QString>
#include <QStringList>
#include <QVariantList>
#include <QVariantMap>

class QJsonArray;
class QJsonObject;

class DesktopController : public QObject {
    Q_OBJECT
    Q_PROPERTY(QString status READ status NOTIFY snapshotChanged)
    Q_PROPERTY(int commandCount READ commandCount NOTIFY snapshotChanged)
    Q_PROPERTY(bool canUndo READ canUndo NOTIFY snapshotChanged)
    Q_PROPERTY(bool canRedo READ canRedo NOTIFY snapshotChanged)
    Q_PROPERTY(QString commandLogHash READ commandLogHash NOTIFY snapshotChanged)
    Q_PROPERTY(QString executionHash READ executionHash NOTIFY snapshotChanged)
    Q_PROPERTY(QString workspacePath READ workspacePath NOTIFY workspacePathChanged)
    Q_PROPERTY(QVariantMap sample READ sample NOTIFY snapshotChanged)
    Q_PROPERTY(QVariantList samples READ samples NOTIFY snapshotChanged)
    Q_PROPERTY(QVariantList assayWorkflowReadiness READ assayWorkflowReadiness NOTIFY snapshotChanged)
    Q_PROPERTY(QVariantMap gateTemplateReadiness READ gateTemplateReadiness NOTIFY snapshotChanged)
    Q_PROPERTY(QVariantList analysisActions READ analysisActions NOTIFY snapshotChanged)
    Q_PROPERTY(QVariantList populations READ populations NOTIFY snapshotChanged)
    Q_PROPERTY(QVariantList commands READ commands NOTIFY snapshotChanged)
    Q_PROPERTY(QVariantList plots READ plots NOTIFY snapshotChanged)
    Q_PROPERTY(QVariantMap derivedMetric READ derivedMetric NOTIFY snapshotChanged)
    Q_PROPERTY(QVariantMap selectedPopulationStats READ selectedPopulationStats NOTIFY snapshotChanged)
    Q_PROPERTY(QVariantMap selectedPopulationComparison READ selectedPopulationComparison NOTIFY snapshotChanged)
    Q_PROPERTY(QString selectedSampleId READ selectedSampleId WRITE setSelectedSampleId NOTIFY selectedSampleIdChanged)
    Q_PROPERTY(QString selectedPopulationKey READ selectedPopulationKey WRITE setSelectedPopulationKey NOTIFY selectedPopulationKeyChanged)
    Q_PROPERTY(QString lastError READ lastError NOTIFY lastErrorChanged)

public:
    explicit DesktopController(QObject *parent = nullptr);
    ~DesktopController() override;

    QString status() const;
    int commandCount() const;
    bool canUndo() const;
    bool canRedo() const;
    QString commandLogHash() const;
    QString executionHash() const;
    QString workspacePath() const;
    QVariantMap sample() const;
    QVariantList samples() const;
    QVariantList assayWorkflowReadiness() const;
    QVariantMap gateTemplateReadiness() const;
    QVariantList analysisActions() const;
    QVariantList populations() const;
    QVariantList commands() const;
    QVariantList plots() const;
    QVariantMap derivedMetric() const;
    QVariantMap selectedPopulationStats() const;
    QVariantMap selectedPopulationComparison() const;
    QString selectedSampleId() const;
    QString selectedPopulationKey() const;
    QString lastError() const;

    void setSelectedSampleId(const QString &sampleId);
    void setSelectedPopulationKey(const QString &populationKey);

    Q_INVOKABLE bool dispatchCommandJson(const QString &commandJson);
    Q_INVOKABLE void applyPresetCommand(const QString &presetId);
    Q_INVOKABLE bool canApplyPreset(const QString &presetId) const;
    Q_INVOKABLE void importFcsFiles();
    Q_INVOKABLE bool loadSampleFiles(const QStringList &paths);
    Q_INVOKABLE void importFcsFolder();
    Q_INVOKABLE bool loadSampleFolder(const QString &folderPath);
    Q_INVOKABLE void saveWorkspaceAs();
    Q_INVOKABLE bool saveWorkspaceToFile(const QString &path);
    Q_INVOKABLE void saveWorkspaceBundleAs();
    Q_INVOKABLE bool saveWorkspaceBundleToPath(const QString &path);
    Q_INVOKABLE void exportStatsCsv();
    Q_INVOKABLE bool exportStatsCsvToFile(const QString &path);
    Q_INVOKABLE void applyActiveTemplateToOtherSamples();
    Q_INVOKABLE void saveActiveGateTemplateAs();
    Q_INVOKABLE bool saveActiveGateTemplateToFile(const QString &path);
    Q_INVOKABLE void loadGateTemplate();
    Q_INVOKABLE bool loadGateTemplateFile(const QString &path);
    Q_INVOKABLE void exportBatchStatsCsv();
    Q_INVOKABLE bool exportBatchStatsCsvToFile(const QString &path);
    Q_INVOKABLE void exportSelectedPopulationComparisonCsv();
    Q_INVOKABLE bool exportSelectedPopulationComparisonCsvToFile(const QString &path);
    Q_INVOKABLE void exportSelectedPopulationGroupSummaryCsv();
    Q_INVOKABLE bool exportSelectedPopulationGroupSummaryCsvToFile(const QString &path);
    Q_INVOKABLE void exportSelectedPopulationDerivedMetricCsv();
    Q_INVOKABLE bool exportSelectedPopulationDerivedMetricCsvToFile(const QString &path);
    Q_INVOKABLE void loadWorkspace();
    Q_INVOKABLE bool loadWorkspaceFile(const QString &path);
    Q_INVOKABLE void loadWorkspaceBundle();
    Q_INVOKABLE bool loadWorkspaceBundlePath(const QString &path);
    Q_INVOKABLE bool setActiveSampleGroupLabel(const QString &groupLabel);
    Q_INVOKABLE bool setActiveSampleMetadata(
        const QString &treatment,
        const QString &timepoint,
        const QString &donor,
        const QString &replicate,
        const QString &plate,
        const QString &well,
        const QString &controlRole,
        const QString &operatorName,
        const QString &cytometer,
        const QString &panel);
    Q_INVOKABLE bool setDerivedMetricPositiveFraction(const QString &channel, double threshold);
    Q_INVOKABLE bool setDerivedMetricMedianSignal(const QString &channel);
    Q_INVOKABLE bool setDerivedMetricGeometricMeanSignal(const QString &channel);
    Q_INVOKABLE bool setDerivedMetricStainIndex(
        const QString &channel,
        const QString &negativePopulationKey);
    Q_INVOKABLE bool setDerivedMetricMeanRatio(
        const QString &numeratorChannel,
        const QString &denominatorChannel);
    Q_INVOKABLE void setCompensationEnabled(bool enabled);
    Q_INVOKABLE void setCompensationOverrideFromText(const QString &matrixText);
    Q_INVOKABLE void clearCompensationOverride();
    Q_INVOKABLE void setChannelTransform(const QString &channel, const QString &kind);
    Q_INVOKABLE QString chooseFigureExportPath(const QString &suggestedName);
    Q_INVOKABLE QString chooseFigurePdfExportPath(const QString &suggestedName);
    Q_INVOKABLE QString chooseFigureReportPdfExportPath(const QString &suggestedName);
    Q_INVOKABLE QString temporaryFigureCapturePath(const QString &suggestedName);
    Q_INVOKABLE bool exportFigurePdfFromImage(
        const QString &imagePath,
        const QString &pdfPath,
        const QString &title);
    Q_INVOKABLE bool exportFigureReportPdfFromImages(
        const QVariantList &imagePaths,
        const QString &pdfPath,
        const QString &title);
    Q_INVOKABLE void discardTemporaryFigureCaptures(const QVariantList &imagePaths);
    Q_INVOKABLE void reportFigureExportFailure(const QString &message);
    Q_INVOKABLE void resetPlotView(const QString &plotId);
    Q_INVOKABLE void focusPlotOnSelectedPopulation(const QString &plotId);
    Q_INVOKABLE void scalePlotView(const QString &plotId, double factor);
    Q_INVOKABLE void panPlotView(const QString &plotId, double xDelta, double yDelta);
    Q_INVOKABLE void setPlotViewRange(
        const QString &plotId,
        double xMin,
        double xMax,
        double yMin,
        double yMax);
    Q_INVOKABLE void resetSession();
    Q_INVOKABLE void undo();
    Q_INVOKABLE void redo();
    Q_INVOKABLE bool hasPopulation(const QString &populationKey) const;
    Q_INVOKABLE bool createRectangleGateForPlot(
        const QString &plotId,
        double xMin,
        double xMax,
        double yMin,
        double yMax);
    Q_INVOKABLE bool createPolygonGateForPlot(
        const QString &plotId,
        const QVariantList &vertices);
    Q_INVOKABLE bool createQuadrantGatesForPlot(const QString &plotId);
    Q_INVOKABLE bool createHistogramRangeGateForPlot(
        const QString &plotId,
        double min,
        double max);
    Q_INVOKABLE bool updateRectangleGate(
        const QString &populationId,
        double xMin,
        double xMax,
        double yMin,
        double yMax);
    Q_INVOKABLE bool updateRangeGate(const QString &populationId, double min, double max);
    Q_INVOKABLE bool updatePolygonGate(
        const QString &populationId,
        const QVariantList &vertices);
    Q_INVOKABLE bool updatePolygonGateFromText(
        const QString &populationId,
        const QString &verticesText);
    Q_INVOKABLE bool createHistogramLowGateForPlot(const QString &plotId);
    Q_INVOKABLE bool createHistogramHighGateForPlot(const QString &plotId);

signals:
    void snapshotChanged();
    void workspacePathChanged();
    void selectedSampleIdChanged();
    void selectedPopulationKeyChanged();
    void lastErrorChanged();

private:
    bool applyRustPayload(const QString &payload, bool replaceSnapshotOnError = false);
    void rebuildDerivedState();
    void updateSelectedPopulationComparison();
    void queueSelectedPopulationComparisonRefresh(const QString &cacheKey);
    void refreshSelectedPopulationComparison(const QString &cacheKey);
    void setLastError(const QString &message);
    void setWorkspacePath(const QString &path);
    bool setDerivedMetric(const QJsonObject &metric);
    QStringList figureProvenanceLines() const;
    QString buildPresetCommandJson(const QString &presetId) const;
    bool presetIsAvailable(const QString &presetId) const;
    bool commitInteractiveCommand(const QJsonObject &command, const QString &populationId);
    QVariantMap plotDefinition(const QString &plotId) const;
    QString nextInteractivePopulationId(const QString &plotId) const;
    QString activeSampleId() const;
    QString findSampleChannel(const QStringList &candidates) const;
    bool commitHistogramRangeGateForPlot(
        const QString &plotId,
        double min,
        double max,
        const QString &populationSuffix);
    bool createHistogramHalfRangeGateForPlot(
        const QString &plotId,
        bool high);
    bool dispatchPolygonGateUpdate(const QString &populationId, const QJsonArray &vertices);
    static QString sanitizePopulationSegment(const QString &value);

    void *session_ = nullptr;
    QVariantMap snapshot_;
    QVariantMap sample_;
    QVariantList samples_;
    QVariantList assayWorkflowReadiness_;
    QVariantMap gateTemplateReadiness_;
    QVariantList analysisActions_;
    QVariantList populations_;
    QVariantList commands_;
    QVariantList plots_;
    QVariantMap derivedMetric_;
    QVariantMap selectedPopulationStats_;
    QVariantMap selectedPopulationComparison_;
    QString selectedPopulationComparisonCacheKey_;
    QString pendingPopulationComparisonCacheKey_;
    bool populationComparisonRefreshQueued_ = false;
    QString status_ = "booting";
    int commandCount_ = 0;
    bool canUndo_ = false;
    bool canRedo_ = false;
    QString commandLogHash_;
    QString executionHash_;
    QString workspacePath_;
    QString selectedSampleId_;
    QString selectedPopulationKey_ = "__all__";
    QString lastError_;
};
