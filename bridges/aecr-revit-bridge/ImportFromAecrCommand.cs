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
/// Reads an *.aecr-bridge.json packet inside a Revit Transaction, matches levels and elements
/// by UniqueId, updates writable parameters and dimensions, and reports missing or unmapped IDs.
/// </summary>
[Transaction(TransactionMode.Manual)]
public sealed class ImportFromAecrCommand : IExternalCommand
{
    private const double LengthToleranceM = 1e-6;

    public Result Execute(ExternalCommandData commandData, ref string message, ElementSet elements)
    {
        UIDocument? uiDoc = commandData.Application.ActiveUIDocument;
        if (uiDoc is null)
        {
            message = "Open a Revit project document before importing from AECR.";
            return Result.Failed;
        }

        Document doc = uiDoc.Document;
        if (doc.IsFamilyDocument)
        {
            message = "AECR import requires a Revit project document (.rvt), not a family document (.rfa).";
            return Result.Failed;
        }

        using var dialog = new OpenFileDialog
        {
            Title = "Import AECR Bridge Packet",
            Filter = "AECR Bridge Packet (*.aecr-bridge.json)|*.aecr-bridge.json|JSON (*.json)|*.json",
            CheckFileExists = true,
        };

        if (dialog.ShowDialog() != DialogResult.OK || string.IsNullOrWhiteSpace(dialog.FileName))
        {
            return Result.Cancelled;
        }

        AecrExchangePacket? packet;
        try
        {
            string json = File.ReadAllText(dialog.FileName);
            packet = JsonSerializer.Deserialize<AecrExchangePacket>(json, AecrExchangePacket.JsonOptions);
        }
        catch (Exception ex)
        {
            message = $"Failed to read AECR bridge packet: {ex.Message}";
            return Result.Failed;
        }

        if (packet is null)
        {
            message = "AECR bridge packet deserialized to null.";
            return Result.Failed;
        }

        if (packet.SchemaVersion != AecrExchangePacket.CurrentSchemaVersion)
        {
            message = $"Unsupported AECR bridge schema_version {packet.SchemaVersion} (expected {AecrExchangePacket.CurrentSchemaVersion}).";
            return Result.Failed;
        }

        int updatedLevels = 0;
        int updatedElements = 0;
        int updatedParams = 0;
        var missingIds = new List<string>();
        var unmappedReports = new List<string>();

        using var tx = new Transaction(doc, "Import from AECR");
        tx.Start();

        foreach (LevelDto levelDto in packet.Levels)
        {
            if (doc.GetElement(levelDto.UniqueId) is not Level level)
            {
                missingIds.Add($"Level:{levelDto.UniqueId}");
                continue;
            }

            double currentElevM = level.Elevation * AecrExchangePacket.FeetToMeters;
            if (Math.Abs(currentElevM - levelDto.ElevationM) > LengthToleranceM)
            {
                level.Elevation = levelDto.ElevationM * AecrExchangePacket.MetersToFeet;
                updatedLevels++;
            }
        }

        foreach (ElementDto elemDto in packet.Elements)
        {
            Element? elem = doc.GetElement(elemDto.UniqueId);
            if (elem is null)
            {
                missingIds.Add($"{elemDto.Category}:{elemDto.UniqueId}");
                continue;
            }

            bool elementModified = false;

            if (elem is Wall wall && elemDto.SizeM.Length == 3 && elemDto.SizeM[2] > 0.0)
            {
                Parameter? heightParam = wall.get_Parameter(BuiltInParameter.WALL_USER_HEIGHT_PARAM);
                if (heightParam is not null && !heightParam.IsReadOnly)
                {
                    double currentHeightM = heightParam.AsDouble() * AecrExchangePacket.FeetToMeters;
                    if (Math.Abs(currentHeightM - elemDto.SizeM[2]) > LengthToleranceM)
                    {
                        heightParam.Set(elemDto.SizeM[2] * AecrExchangePacket.MetersToFeet);
                        elementModified = true;
                        updatedParams++;
                    }
                }
            }

            foreach (KeyValuePair<string, string> kv in elemDto.Parameters)
            {
                Parameter? param = elem.LookupParameter(kv.Key);
                if (param is null)
                {
                    unmappedReports.Add($"{elemDto.UniqueId}: parameter '{kv.Key}' not found");
                    continue;
                }

                if (param.IsReadOnly)
                {
                    continue;
                }

                if (TryUpdateParameter(param, kv.Value))
                {
                    elementModified = true;
                    updatedParams++;
                }
            }

            if (elementModified)
            {
                updatedElements++;
            }
        }

        tx.Commit();

        string summary =
            $"Updated {updatedLevels} levels and {updatedElements} elements ({updatedParams} parameters).\n" +
            $"Missing UniqueIds: {missingIds.Count}\n" +
            $"Unmapped parameter notices: {unmappedReports.Count}\n" +
            $"Packet unmapped intent warnings: {packet.UnmappedWarnings.Count}";

        if (missingIds.Count > 0)
        {
            summary += "\n\nFirst missing IDs:\n" + string.Join("\n", missingIds.Take(10));
        }

        TaskDialog.Show("Import from AECR", summary);
        return Result.Succeeded;
    }

    private static bool TryUpdateParameter(Parameter param, string rawValue)
    {
        switch (param.StorageType)
        {
            case StorageType.String:
                if (string.Equals(param.AsString(), rawValue, StringComparison.Ordinal))
                {
                    return false;
                }
                return param.Set(rawValue);

            case StorageType.Double:
                if (!double.TryParse(rawValue, NumberStyles.Float, CultureInfo.InvariantCulture, out double dVal)
                    || !double.IsFinite(dVal))
                {
                    return false;
                }
                if (Math.Abs(param.AsDouble() - dVal) <= 1e-9)
                {
                    return false;
                }
                return param.Set(dVal);

            case StorageType.Integer:
                if (!int.TryParse(rawValue, NumberStyles.Integer, CultureInfo.InvariantCulture, out int iVal))
                {
                    return false;
                }
                if (param.AsInteger() == iVal)
                {
                    return false;
                }
                return param.Set(iVal);

            default:
                return false;
        }
    }
}
