using System.Runtime.InteropServices;
using System.Text.Json.Nodes;
using Xunit;

namespace TimeTug.Engine.Tests;

/// <summary>Telemetry through the wrapper, and the file a crash leaves. Nothing is sent.</summary>
public class TelemetryTests
{
    private static readonly CrashAppInfo App = new("2.3.0", "10.0.26100", TelemetryChannel.MicrosoftStore);
    private static readonly DateTimeOffset Now = DateTimeOffset.FromUnixTimeMilliseconds(1_791_000_000_000);

    private static EngineOptions Options(TemporaryDirectory directory, string version = "2.3.0") => new()
    {
        DataDirectory = directory.Path,
        Testing = true,
        Host = new QuietHost(),
        Telemetry = new TelemetryOptions
        {
            Directory = Path.Combine(directory.Path, "telemetry"),
            AppVersion = version,
            OsVersion = "10.0.26100",
            Channel = TelemetryChannel.Direct,
            SummariesConsent = TelemetryConsent.NotAsked,
            CrashConsent = TelemetryConsent.Granted,
        },
    };

    private static async Task<T> Next<T>(IAsyncEnumerator<EngineEvent> events) where T : EngineEvent
    {
        while (await events.MoveNextAsync())
        {
            if (events.Current is T found) return found;
        }
        throw new InvalidOperationException("the events ended");
    }

    [Fact]
    public async Task TheUserCanSeeExportAndDeleteTelemetry()
    {
        using var directory = new TemporaryDirectory();
        await using var engine = EngineFactory.Create(Options(directory));
        var events = engine.Events.GetAsyncEnumerator();
        await engine.SendAsync(new EngineCommand.Start());
        Assert.True((await Wait.WithTimeout(Next<EngineEvent.Ready>(events))).Info.Capabilities.Telemetry);

        await engine.SendAsync(new EngineCommand.RecordUiAction("ui_menu_opened"));
        await engine.SendAsync(new EngineCommand.PreviewTelemetry(), "preview");
        var preview = await Wait.WithTimeout(Next<EngineEvent.TelemetryPreview>(events));
        Assert.Equal(("preview", null), (preview.CommandId, preview.Error));
        Assert.Contains("ui_menu_opened", preview.CurrentWeekSoFar);
        Assert.Empty(preview.Waiting);

        var file = Path.Combine(directory.Path, "export.json");
        await engine.SendAsync(new EngineCommand.ExportTelemetry(file), "export");
        Assert.Equal(new EngineEvent.TelemetryResult(null) { CommandId = "export" },
                     await Wait.WithTimeout(Next<EngineEvent.TelemetryResult>(events)));
        Assert.Contains("ui_menu_opened", File.ReadAllText(file));

        await engine.SendAsync(new EngineCommand.SetTelemetryConsent(TelemetryConsent.Granted, TelemetryConsent.Denied), "consent");
        Assert.Null((await Wait.WithTimeout(Next<EngineEvent.TelemetryResult>(events))).Error);
        await engine.SendAsync(new EngineCommand.DeleteTelemetry(), "delete");
        Assert.Null((await Wait.WithTimeout(Next<EngineEvent.TelemetryResult>(events))).Error);
        await engine.SendAsync(new EngineCommand.NetworkAvailable());
        await engine.SendAsync(new EngineCommand.NoteCleanExit(), "exit");
        Assert.Equal("exit", (await Wait.WithTimeout(Next<EngineEvent.TelemetryResult>(events))).CommandId);
    }

    [Fact]
    public async Task AVersionThatIsNotValidOnlyTurnsTelemetryOff()
    {
        using var directory = new TemporaryDirectory();
        await using var engine = EngineFactory.Create(Options(directory, "not a version"));
        var events = engine.Events.GetAsyncEnumerator();
        await engine.SendAsync(new EngineCommand.Start());
        Assert.False((await Wait.WithTimeout(Next<EngineEvent.Ready>(events))).Info.Capabilities.Telemetry);
        await engine.SendAsync(new EngineCommand.DeleteTelemetry());
        Assert.Equal("unavailable", (await Wait.WithTimeout(Next<EngineEvent.TelemetryResult>(events))).Error);
    }

    [Fact]
    public async Task TheNextEngineTakesInTheCrashFile()
    {
        using var directory = new TemporaryDirectory();
        var options = Options(directory);
        var telemetry = options.Telemetry!.Directory;
        Assert.True(CrashFile.Write(telemetry, App, Thrown("Lunch with Dana"), DateTimeOffset.UtcNow));
        var name = Path.GetFileName(Assert.Single(Directory.GetFiles(telemetry)));
        Assert.Matches("^crash-[0-9a-f]{32}[.]json$", name);

        await using var engine = EngineFactory.Create(options);
        var events = engine.Events.GetAsyncEnumerator();
        await engine.SendAsync(new EngineCommand.Start());
        await engine.SendAsync(new EngineCommand.PreviewTelemetry());
        var preview = await Wait.WithTimeout(Next<EngineEvent.TelemetryPreview>(events));
        var report = Assert.Single(preview.Waiting);
        Assert.Contains("System.InvalidOperationException", report);
        Assert.Contains("TimeTug.Engine.Tests.TelemetryTests.Thrown", report);
        Assert.DoesNotContain("Dana", report);
        Assert.False(File.Exists(Path.Combine(telemetry, name)));
    }

    [Fact]
    public void TheCrashFileIsTheFixture()
    {
        var path = Path.Combine(Conformance.FixtureDirectory, "..", "crash-file", "dot-net-1.json");
        var fixture = JsonNode.Parse(File.ReadAllText(path))!;
        // The platform and the processor are those of the machine.
        fixture["crash"]!["app_at_crash"]!["platform"] =
            OperatingSystem.IsWindows() ? "windows" : OperatingSystem.IsMacOS() ? "macos" : "linux";
        fixture["crash"]!["app_at_crash"]!["arch"] =
            RuntimeInformation.ProcessArchitecture == Architecture.Arm64 ? "arm64" : "x64";
        var frames = new CrashFile.Frame[]
        {
            new("TimeTug.App.dll", "0f8fad5b-d9cb-469f-a165-70867728950e", 42, "TimeTug.App.MainWindow+<LoadAsync>d__7.MoveNext"),
            new("System.Private.CoreLib.dll", "7c9e6679-7425-40de-944b-e07fc1f90ae7", null, "System.Collections.Generic.List`1.get_Item"),
        };
        var written = CrashFile.Content(App, Now, "System.InvalidOperationException", -2146233079, frames)!;
        Assert.True(Json.Equal(fixture, JsonNode.Parse(written)), System.Text.Encoding.UTF8.GetString(written));
    }

    [Fact]
    public void TheCauseInsideWrappersIsRecorded()
    {
        using var directory = new TemporaryDirectory();
        var wrapped = new AggregateException(new System.Reflection.TargetInvocationException(Thrown("x")));
        Assert.True(CrashFile.Write(directory.Path, App, wrapped, Now));
        var crash = JsonNode.Parse(File.ReadAllText(Assert.Single(Directory.GetFiles(directory.Path))))!["crash"]!;
        Assert.Equal("System.InvalidOperationException", Json.String(crash["kind"]));
        Assert.NotEmpty(crash["frames"]!.AsArray());
    }

    [Fact]
    public void ACauseThatWasNeverThrownHasTheStackOfItsWrapper()
    {
        using var directory = new TemporaryDirectory();
        Exception wrapper;
        try { throw new AggregateException(new InvalidOperationException("x")); }
        catch (AggregateException exception) { wrapper = exception; }
        Assert.True(CrashFile.Write(directory.Path, App, wrapper, Now));
        var crash = JsonNode.Parse(File.ReadAllText(Assert.Single(Directory.GetFiles(directory.Path))))!["crash"]!;
        Assert.Equal("System.InvalidOperationException", Json.String(crash["kind"]));
        Assert.NotEmpty(crash["frames"]!.AsArray());
    }

    /// <summary>The only test that calls the public method: it writes once in a process.</summary>
    [Fact]
    public void OnlyTheFirstCrashIsWritten()
    {
        using var directory = new TemporaryDirectory();
        Assert.True(CrashFile.Write(directory.Path, App, Thrown("x")));
        Assert.False(CrashFile.Write(directory.Path, App, Thrown("x")));
        Assert.Single(Directory.GetFiles(directory.Path));
    }

    [Fact]
    public void AVersionThatIsNotValidWritesNothing()
    {
        using var directory = new TemporaryDirectory();
        Assert.False(CrashFile.Write(directory.Path, App with { Version = "not a version" }, Thrown("x"), Now));
        Assert.Empty(Directory.GetFiles(directory.Path));
    }

    private static Exception Thrown(string message)
    {
        try { throw new InvalidOperationException(message); }
        catch (InvalidOperationException exception) { return exception; }
    }
}
