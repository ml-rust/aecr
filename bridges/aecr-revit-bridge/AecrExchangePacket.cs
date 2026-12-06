// Copyright 2026 ml-rust contributors
// SPDX-License-Identifier: Apache-2.0

using System.Text.Json;
using System.Text.Json.Serialization;

namespace Aecr.RevitBridge;

/// <summary>
/// Versioned JSON exchange packet matching aecr's Supported Exchange Contract (schema_version = 1).
/// All lengths and coordinates use SI meters; angles use radians.
/// </summary>
public sealed class AecrExchangePacket
{
    /// <summary>
    /// Supported packet schema version.
    /// </summary>
    public const int CurrentSchemaVersion = 1;

    /// <summary>
    /// Exact international foot to SI meter conversion factor (0.3048 m/ft).
    /// </summary>
    public const double FeetToMeters = 0.3048;

    /// <summary>
    /// Exact SI meter to international foot conversion factor.
    /// </summary>
    public const double MetersToFeet = 1.0 / FeetToMeters;

    /// <summary>
    /// Packet schema version (must equal 1).
    /// </summary>
    [JsonPropertyName("schema_version")]
    public int SchemaVersion { get; set; } = CurrentSchemaVersion;

    /// <summary>
    /// Project identification and unit metadata.
    /// </summary>
    [JsonPropertyName("project")]
    public ProjectInfoDto Project { get; set; } = new();

    /// <summary>
    /// Project shared coordinate system (survey point, base point, true north, EPSG).
    /// </summary>
    [JsonPropertyName("shared_coordinates")]
    public SharedCoordinatesDto SharedCoordinates { get; set; } = new();

    /// <summary>
    /// Building storey datum levels.
    /// </summary>
    [JsonPropertyName("levels")]
    public List<LevelDto> Levels { get; set; } = new();

    /// <summary>
    /// 2D structural grid axes.
    /// </summary>
    [JsonPropertyName("grids")]
    public List<GridDto> Grids { get; set; } = new();

    /// <summary>
    /// Exported walls and family instances with bounding geometry and parameters.
    /// </summary>
    [JsonPropertyName("elements")]
    public List<ElementDto> Elements { get; set; } = new();

    /// <summary>
    /// Explicit warnings for any Revit authoring intent that cannot map losslessly.
    /// </summary>
    [JsonPropertyName("unmapped_warnings")]
    public List<UnmappedIntentWarning> UnmappedWarnings { get; set; } = new();

    /// <summary>
    /// Shared System.Text.Json serializer options matching aecr's snake_case JSON contract.
    /// </summary>
    public static JsonSerializerOptions JsonOptions { get; } = new()
    {
        WriteIndented = true,
        DefaultIgnoreCondition = JsonIgnoreCondition.Never,
        NumberHandling = JsonNumberHandling.Strict,
    };
}

/// <summary>
/// Project metadata header.
/// </summary>
public sealed class ProjectInfoDto
{
    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("number")]
    public string Number { get; set; } = string.Empty;

    [JsonPropertyName("units")]
    public string Units { get; set; } = "m";
}

/// <summary>
/// Shared coordinate system matching aecr_pig::SharedCoordinates.
/// </summary>
public sealed class SharedCoordinatesDto
{
    [JsonPropertyName("survey_origin_m")]
    public double[] SurveyOriginM { get; set; } = [0.0, 0.0, 0.0];

    [JsonPropertyName("project_base_origin_m")]
    public double[] ProjectBaseOriginM { get; set; } = [0.0, 0.0, 0.0];

    [JsonPropertyName("true_north_rad")]
    public double TrueNorthRad { get; set; }

    [JsonPropertyName("epsg_code")]
    public uint? EpsgCode { get; set; }
}

/// <summary>
/// Horizontal datum level in SI meters.
/// </summary>
public sealed class LevelDto
{
    [JsonPropertyName("unique_id")]
    public string UniqueId { get; set; } = string.Empty;

    [JsonPropertyName("name")]
    public string Name { get; set; } = string.Empty;

    [JsonPropertyName("elevation_m")]
    public double ElevationM { get; set; }
}

/// <summary>
/// 2D structural grid axis line segment in plan meters.
/// </summary>
public sealed class GridDto
{
    [JsonPropertyName("unique_id")]
    public string UniqueId { get; set; } = string.Empty;

    [JsonPropertyName("label")]
    public string Label { get; set; } = string.Empty;

    [JsonPropertyName("start_xy")]
    public double[] StartXY { get; set; } = [0.0, 0.0];

    [JsonPropertyName("end_xy")]
    public double[] EndXY { get; set; } = [0.0, 0.0];
}

/// <summary>
/// Exported wall or family instance element with SI bounding box, rotation, and parameters.
/// </summary>
public sealed class ElementDto
{
    [JsonPropertyName("unique_id")]
    public string UniqueId { get; set; } = string.Empty;

    [JsonPropertyName("category")]
    public string Category { get; set; } = string.Empty;

    [JsonPropertyName("family_name")]
    public string FamilyName { get; set; } = string.Empty;

    [JsonPropertyName("type_name")]
    public string TypeName { get; set; } = string.Empty;

    [JsonPropertyName("level_unique_id")]
    public string? LevelUniqueId { get; set; }

    [JsonPropertyName("origin_m")]
    public double[] OriginM { get; set; } = [0.0, 0.0, 0.0];

    [JsonPropertyName("size_m")]
    public double[] SizeM { get; set; } = [0.0, 0.0, 0.0];

    [JsonPropertyName("rotation_rad")]
    public double RotationRad { get; set; }

    [JsonPropertyName("parameters")]
    public SortedDictionary<string, string> Parameters { get; set; } = new(StringComparer.Ordinal);
}

/// <summary>
/// Explicit warning logged whenever Revit authoring intent cannot map losslessly.
/// </summary>
public sealed class UnmappedIntentWarning
{
    [JsonPropertyName("unique_id")]
    public string UniqueId { get; set; } = string.Empty;

    [JsonPropertyName("category")]
    public string Category { get; set; } = string.Empty;

    [JsonPropertyName("reason")]
    public string Reason { get; set; } = string.Empty;
}
