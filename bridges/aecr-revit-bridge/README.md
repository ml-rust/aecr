# aecr-revit-bridge

Open-source C# Autodesk Revit add-in (Apache-2.0) that exchanges SI-meter JSON packets (`*.aecr-bridge.json`, `schema_version = 1`) strictly over the public Revit API (`Autodesk.Revit.DB` / `Autodesk.Revit.UI`).

## Requirements

- Windows x64 with .NET 8 SDK (`net8.0-windows`).
- Autodesk Revit 2025 or 2026 installed locally (provides `RevitAPI.dll` and `RevitAPIUI.dll`).

## Build

Pass the Revit installation directory in `RevitApiDir`:

```powershell
dotnet build -c Release -p:RevitApiDir="C:\Program Files\Autodesk\Revit 2025"
```

For Revit 2026:

```powershell
dotnet build -c Release -p:RevitApiDir="C:\Program Files\Autodesk\Revit 2026"
```

## Install

1. Copy `bin\x64\Release\net8.0-windows\AecrRevitBridge.dll` and `AecrRevitBridge.addin` to `%AppData%\Autodesk\Revit\Addins\2025\` (or `2026\`).
2. Start Revit and open a project document (`.rvt`).
3. Run **Add-Ins -> External Tools -> Export to AECR** or **Import from AECR**.

## Exchange Scope

- Exports `ProjectInfo`, `SharedCoordinates` (survey point, project base point, true north, EPSG), `Level`s, linear `Grid`s, `Wall`s, and `FamilyInstance` columns, beams, doors, windows, and furniture in SI meters (`0.3048 m/ft`).
- Logs non-lossless intent (curved grids, curved walls, in-place families, missing bounding boxes) in `unmapped_warnings`.
- Imports parameter and dimension updates inside a Revit `Transaction` matched by `UniqueId`, reporting missing IDs and unmapped parameters cleanly.
