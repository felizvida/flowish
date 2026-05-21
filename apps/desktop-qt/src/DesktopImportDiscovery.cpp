#include "DesktopImportDiscovery.h"

#include <QDir>
#include <QDirIterator>
#include <QFileInfo>
#include <QtGlobal>
#include <algorithm>

namespace {

bool pathHasFcsSuffix(const QString &path) {
    return QFileInfo(path).suffix().compare(QStringLiteral("fcs"), Qt::CaseInsensitive) == 0;
}

bool stablePathLessThan(const QString &left, const QString &right) {
    const int insensitive = QString::compare(left, right, Qt::CaseInsensitive);
    if (insensitive != 0) {
        return insensitive < 0;
    }
    return QString::compare(left, right, Qt::CaseSensitive) < 0;
}

}  // namespace

QStringList discoverFcsFilesInFolder(const QString &folderPath) {
    const QString trimmedPath = folderPath.trimmed();
    if (trimmedPath.isEmpty()) {
        return {};
    }

    const QFileInfo rootInfo(trimmedPath);
    if (!rootInfo.exists() || !rootInfo.isDir()) {
        return {};
    }

    QStringList paths;
    QDirIterator iterator(
        rootInfo.absoluteFilePath(),
        QDir::Files | QDir::Readable,
        QDirIterator::Subdirectories);
    while (iterator.hasNext()) {
        const QString path = iterator.next();
        if (pathHasFcsSuffix(path)) {
            paths.push_back(QFileInfo(path).absoluteFilePath());
        }
    }

    std::sort(paths.begin(), paths.end(), stablePathLessThan);
    paths.removeDuplicates();
    return paths;
}
