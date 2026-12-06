// Copyright 2026 ml-rust contributors
// SPDX-License-Identifier: Apache-2.0

using System.Globalization;
using System.Text.Json;
using System.Windows.Forms;
using Autodesk.Revit.Attributes;
using Autodesk.Revit.DB;
using Autodesk.Revit.UI;

namespace Aecr.RevitBridge;

/// <summary>
/// Exports Revit project coordinates, levels, grids, walls, and supported family instances
/// to a versioned SI-meter *.aecr-bridge.json packet using only the public Revit API.
/// </summary>
[Transaction(TransactionMode.ReadOnly)]
public sealed class ExportToAecrCommand : IExternalCommand
{
    private static readonly BuiltInCategory[] SupportedFamilyCategories =
    [
        BuiltInCategory.OST_StructuralColumns,
        BuiltInCategory.OST_Columns,
        BuiltInCategory.OST_StructuralFraming,
        BuiltInCategory.OST_Doors,
        BuiltInCategory.OST_Windows,
        BuiltInCategory.OST_Furniture,
    ];

    public Result Execute(ExternalCommandData commandData, ref string message, ElementSet elements)
    {
        UIDocument? uiDoc = commandData.Application.ActiveUIDocument;
        if (uiDoc is null)
        {
            message = "Open a Revit project document before exporting to AECR.";
            return Result.Failed;
        }

        Document doc = uiDoc.Document;
        if (doc.IsFamilyDocument)
        {
            message = "AECR export requires a Revit project document (.rvt), not a family document (.rfa).";
            return Result.Failed;
        }

        using var dialog = new SaveFileDialog
        {
            Title = "Export AECR Bridge Packet",
            Filter = "AECR Bridge Packet (*.aecr-bridge.json)|*.aecr-bridge.json|JSON (*.json)|*.json",
            DefaultExt = "aecr-bridge.json",
            FileName = SanitizeFileName(doc.Title) + ".aecr-bridge.json",
        };

        if (dialog.ShowDialog() != DialogResult.OK || string.IsNullOrWhiteSpace(dialog.FileName))
        {
            return Result.Cancelled;
        }

        AecrExchangePacket packet = BuildPacket(doc);
        string json = JsonSerializer.Serialize(packet, AecrExchangePacket.JsonOptions);
        File.WriteAllText(dialog.FileName, json);

        TaskDialog.Show(
            "Export to AECR",
            $"Exported {packet.Levels.Count} levels, {packet.Grids.Count} grids, " +
            $"{packet.Elements.Count} elements, and {packet.UnmappedWarnings.Count} warnings to:\n{dialog.FileName}");

        return Result.Succeeded;
    }

    private static AecrExchangePacket BuildPacket(Document doc)
    {
        var packet = new AecrExchangePacket
        {
            SchemaVersion = AecrExchangePacket.CurrentSchemaVersion,
            Project = ExtractProjectInfo(doc),
            SharedCoordinates = ExtractSharedCoordinates(doc),
        };

        Dictionary<ElementId, string> levelUniqueIds = ExtractLevels(doc, packet);
        ExtractGrids(doc, packet);
        ExtractWalls(doc, levelUniqueIds, packet);
        ExtractFamilyInstances(doc, levelUniqueIds, packet);

        return packet;
    }

    private static ProjectInfoDto ExtractProjectInfo(Document doc)
    {
        ProjectInfo? info = doc.ProjectInformation;
        return new ProjectInfoDto
        {
            Name = info?.Name ?? doc.Title,
            Number = info?.Number ?? string.Empty,
            Units = "m",
        };
    }

    private static SharedCoordinatesDto ExtractSharedCoordinates(Document doc)
    {
        BasePoint? survey = BasePoint.GetSurveyPoint(doc);
        BasePoint? basePoint = BasePoint.GetProjectBasePoint(doc);
        ProjectPosition? pos = doc.ActiveProjectLocation?.GetProjectPosition(XYZ.Zero);

        XYZ surveyPos = survey?.SharedPosition ?? XYZ.Zero;
        XYZ basePos = basePoint?.Position ?? XYZ.Zero;

        return new SharedCoordinatesDto
        {
            SurveyOriginM = ToMeters(surveyPos),
            ProjectBaseOriginM = ToMeters(basePos),
            TrueNorthRad = pos?.Angle ?? 0.0,
            EpsgCode = TryReadEpsgCode(doc),
        };
    }

    private static uint? TryReadEpsgCode(Document doc)
    {
        string? geoCoordId = doc.SiteLocation?.GeoCoordinateSystemId;
        if (string.IsNullOrWhiteSpace(geoCoordId))
        {
            return null;
        }

        string trimmed = geoCoordId.Trim();
        if (trimmed.StartsWith("EPSG:", StringComparison.OrdinalIgnoreCase))
        {
            trimmed = trimmed["EPSG:".Length..];
        }

        return uint.TryParse(trimmed, NumberStyles.Integer, CultureInfo.InvariantCulture, out uint code)
            ? code
            : null;
    }

    private static Dictionary<ElementId, string> ExtractLevels(Document doc, AecrExchangePacket packet)
    {
        var map = new Dictionary<ElementId, string>();
        IEnumerable<Level> levels = new FilteredElementCollector(doc)
            .OfClass(typeof(Level))
            .WhereElementIsNotElementType()
            .Cast<Level>()
            .OrderBy(l => l.Elevation)
            .ThenBy(l => l.UniqueId, StringComparer.Ordinal);

        foreach (Level level in levels)
        {
            map[level.Id] = level.UniqueId;
            packet.Levels.Add(new LevelDto
            {
                UniqueId = level.UniqueId,
                Name = level.Name,
                ElevationM = level.Elevation * AecrExchangePacket.FeetToMeters,
            });
        }

        return map;
    }

    private static void ExtractGrids(Document doc, AecrExchangePacket packet)
    {
        IEnumerable<Grid> grids = new FilteredElementCollector(doc)
            .OfClass(typeof(Grid))
            .WhereElementIsNotElementType()
            .Cast<Grid>()
            .OrderBy(g => g.Name, StringComparer.Ordinal)
            .ThenBy(g => g.UniqueId, StringComparer.Ordinal);

        foreach (Grid grid in grids)
        {
            if (grid.Curve is Line line)
            {
                XYZ p0 = line.GetEndPoint(0);
                XYZ p1 = line.GetEndPoint(1);
                packet.Grids.Add(new GridDto
                {
                    UniqueId = grid.UniqueId,
                    Label = grid.Name,
                    StartXY = [p0.X * AecrExchangePacket.FeetToMeters, p0.Y * AecrExchangePacket.FeetToMeters],
                    EndXY = [p1.X * AecrExchangePacket.FeetToMeters, p1.Y * AecrExchangePacket.FeetToMeters],
                });
            }
            else
            {
                packet.UnmappedWarnings.Add(new UnmappedIntentWarning
                {
                    UniqueId = grid.UniqueId,
                    Category = "Grids",
                    Reason = $"Non-linear grid curve ({grid.Curve.GetType().Name}) cannot map losslessly to a 2D line segment.",
                });
            }
        }
    }

    private static void ExtractWalls(
        Document doc,
        Dictionary<ElementId, string> levelUniqueIds,
        AecrExchangePacket packet)
    {
        IEnumerable<Wall> walls = new FilteredElementCollector(doc)
            .OfClass(typeof(Wall))
            .WhereElementIsNotElementType()
            .Cast<Wall>()
            .OrderBy(w => w.UniqueId, StringComparer.Ordinal);

        foreach (Wall wall in walls)
        {
            BoundingBoxXYZ? bbox = wall.get_BoundingBox(null);
            if (bbox is null)
            {
                packet.UnmappedWarnings.Add(new UnmappedIntentWarning
                {
                    UniqueId = wall.UniqueId,
                    Category = "Walls",
                    Reason = "Wall has no model bounding box.",
                });
                continue;
            }

            double rotationRad = 0.0;
            if (wall.Location is LocationCurve locCurve)
            {
                if (locCurve.Curve is Line line)
                {
                    XYZ dir = line.Direction;
                    rotationRad = Math.Atan2(dir.Y, dir.X);
                }
                else
                {
                    packet.UnmappedWarnings.Add(new UnmappedIntentWarning
                    {
                        UniqueId = wall.UniqueId,
                        Category = "Walls",
                        Reason = $"Curved wall path ({locCurve.Curve.GetType().Name}) exported as bounding box approximation.",
                    });
                }
            }

            WallType? wallType = doc.GetElement(wall.GetTypeId()) as WallType;
            levelUniqueIds.TryGetValue(wall.LevelId, out string? levelUid);

            packet.Elements.Add(new ElementDto
            {
                UniqueId = wall.UniqueId,
                Category = wall.Category?.Name ?? "Walls",
                FamilyName = wallType?.FamilyName ?? "Basic Wall",
                TypeName = wallType?.Name ?? wall.Name,
                LevelUniqueId = levelUid,
                OriginM = ToMeters(bbox.Min),
                SizeM = ToPositiveSizeMeters(bbox.Min, bbox.Max),
                RotationRad = rotationRad,
                Parameters = ExtractParameters(wall),
            });
        }
    }

    private static void ExtractFamilyInstances(
        Document doc,
        Dictionary<ElementId, string> levelUniqueIds,
        AecrExchangePacket packet)
    {
        var categoryFilter = new ElementMulticategoryFilter(SupportedFamilyCategories);
        IEnumerable<FamilyInstance> instances = new FilteredElementCollector(doc)
            .OfClass(typeof(FamilyInstance))
            .WherePasses(categoryFilter)
            .WhereElementIsNotElementType()
            .Cast<FamilyInstance>()
            .OrderBy(fi => fi.UniqueId, StringComparer.Ordinal);

        foreach (FamilyInstance fi in instances)
        {
            string categoryName = fi.Category?.Name ?? "FamilyInstance";
            BoundingBoxXYZ? bbox = fi.get_BoundingBox(null);
            if (bbox is null)
            {
                packet.UnmappedWarnings.Add(new UnmappedIntentWarning
                {
                    UniqueId = fi.UniqueId,
                    Category = categoryName,
                    Reason = "FamilyInstance has no model bounding box.",
                });
                continue;
            }

            if (fi.Symbol?.Family?.IsInPlace == true)
            {
                packet.UnmappedWarnings.Add(new UnmappedIntentWarning
                {
                    UniqueId = fi.UniqueId,
                    Category = categoryName,
                    Reason = "In-place family geometry exported as bounding box approximation.",
                });
            }

            double rotationRad = ExtractRotation(fi);
            levelUniqueIds.TryGetValue(fi.LevelId, out string? levelUid);

            packet.Elements.Add(new ElementDto
            {
                UniqueId = fi.UniqueId,
                Category = categoryName,
                FamilyName = fi.Symbol?.FamilyName ?? string.Empty,
                TypeName = fi.Symbol?.Name ?? fi.Name,
                LevelUniqueId = levelUid,
                OriginM = ToMeters(bbox.Min),
                SizeM = ToPositiveSizeMeters(bbox.Min, bbox.Max),
                RotationRad = rotationRad,
                Parameters = ExtractParameters(fi),
            });
        }
    }

    private static double ExtractRotation(FamilyInstance fi)
    {
        if (fi.Location is LocationPoint locPoint)
        {
            return locPoint.Rotation;
        }

        if (fi.Location is LocationCurve locCurve && locCurve.Curve is Line line)
        {
            XYZ dir = line.Direction;
            return Math.Atan2(dir.Y, dir.X);
        }

        return 0.0;
    }

    private static SortedDictionary<string, string> ExtractParameters(Element element)
    {
        var result = new SortedDictionary<string, string>(StringComparer.Ordinal);
        foreach (Parameter param in element.Parameters)
        {
            if (param?.Definition is null || !param.HasValue)
            {
                continue;
            }

            string name = param.Definition.Name;
            if (string.IsNullOrWhiteSpace(name) || result.ContainsKey(name))
            {
                continue;
            }

            string? value = param.StorageType switch
            {
                StorageType.String => param.AsString(),
                StorageType.Double => param.AsDouble().ToString("R", CultureInfo.InvariantCulture),
                StorageType.Integer => param.AsInteger().ToString(CultureInfo.InvariantCulture),
                StorageType.ElementId => param.AsValueString(),
                _ => null,
            };

            if (!string.IsNullOrEmpty(value))
            {
                result[name] = value;
            }
        }

        return result;
    }

    private static double[] ToMeters(XYZ p) =>
    [
        p.X * AecrExchangePacket.FeetToMeters,
        p.Y * AecrExchangePacket.FeetToMeters,
        p.Z * AecrExchangePacket.FeetToMeters,
    ];

    private static double[] ToPositiveSizeMeters(XYZ min, XYZ max) =>
    [
        Math.Max((max.X - min.X) * AecrExchangePacket.FeetToMeters, 1e-4),
        Math.Max((max.Y - min.Y) * AecrExchangePacket.FeetToMeters, 1e-4),
        Math.Max((max.Z - min.Z) * AecrExchangePacket.FeetToMeters, 1e-4),
    ];

    private static string SanitizeFileName(string raw)
    {
        char[] invalid = Path.GetInvalidFileNameChars();
        string cleaned = new(raw.Select(c => invalid.Contains(c) ? '_' : c).ToArray());
        return string.IsNullOrWhiteSpace(cleaned) ? "project" : cleaned;
    }
}
