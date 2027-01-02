using System.Text.Json;
using System.Text.Json.Serialization;

namespace TimeTug.Engine;

/// <summary>What the user answered about one kind of report.</summary>
[JsonConverter(typeof(CamelCaseEnumConverter<TelemetryConsent>))]
public enum TelemetryConsent
{
    /// <summary>The user has not answered. Nothing is sent.</summary>
    NotAsked,
    /// <summary>Nothing is sent, and waiting reports are deleted.</summary>
    Denied,
    /// <summary>Reports are sent.</summary>
    Granted,
}

/// <summary>Where the running build came from.</summary>
[JsonConverter(typeof(CamelCaseEnumConverter<TelemetryChannel>))]
public enum TelemetryChannel
{
    /// <summary>Downloaded from the website.</summary>
    Direct,
    /// <summary>A beta build.</summary>
    Beta,
    /// <summary>Apple's App Store.</summary>
    AppStore,
    /// <summary>The Microsoft Store.</summary>
    MicrosoftStore,
    /// <summary>A developer's build. It never sends anything.</summary>
    Development,
}

/// <summary>Turns telemetry on. Facts are kept in <see cref="Directory"/> from the start; they are sent only with the
/// user's consent. A version or an address that is not valid turns telemetry off, with a diagnostic.</summary>
public sealed record TelemetryOptions
{
    /// <summary>The telemetry folder, used for nothing else. Pass the same one to <see cref="CrashFile"/>.
    /// Created if missing.</summary>
    public required string Directory { get; init; }

    /// <summary>The app's version, such as <c>2.3.0</c>.</summary>
    public required string AppVersion { get; init; }

    /// <summary>The system's version in numbers only, such as <c>10.0.26100</c>.</summary>
    public required string OsVersion { get; init; }

    /// <summary>Where the build came from.</summary>
    public required TelemetryChannel Channel { get; init; }

    /// <summary>The user's answer about weekly summaries, which the app keeps and passes at every launch.</summary>
    public required TelemetryConsent SummariesConsent { get; init; }

    /// <summary>The user's answer about crash reports, kept in the same way.</summary>
    public required TelemetryConsent CrashConsent { get; init; }

    /// <summary>For test builds: an <c>https</c> address without a path that gets the reports instead.</summary>
    public string? EndpointOverride { get; init; }
}

/// <summary>Enum members as the wire writes them: <c>notAsked</c>. Numbers are refused.</summary>
internal sealed class CamelCaseEnumConverter<T> : JsonStringEnumConverter<T> where T : struct, System.Enum
{
    public CamelCaseEnumConverter() : base(JsonNamingPolicy.CamelCase, allowIntegerValues: false) { }
}
