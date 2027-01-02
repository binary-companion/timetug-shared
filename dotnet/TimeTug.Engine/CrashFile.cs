using System;
using System.Buffers;
using System.Collections.Generic;
using System.Diagnostics;
using System.Diagnostics.CodeAnalysis;
using System.IO;
using System.Linq;
using System.Reflection;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Threading;

namespace TimeTug.Engine;

/// <summary>The build that crashed: the same values as in <see cref="TelemetryOptions"/>.</summary>
/// <param name="Version">The app's version, such as <c>2.3.0</c>.</param>
/// <param name="OsVersion">The system's version in numbers only, such as <c>10.0.26100</c>.</param>
/// <param name="Channel">Where the build came from.</param>
public sealed record CrashAppInfo(string Version, string OsVersion, TelemetryChannel Channel);

/// <summary>Leaves a file about an unhandled .NET exception, which the next engine started with
/// <see cref="EngineOptions.Telemetry"/> picks up. It needs no engine.</summary>
public static class CrashFile
{
    private const int MaxFrames = 128;
    private const int MaxName = 256;
    private const int MaxModule = 128;

    private static int s_written;

    /// <summary>Call it from the unhandled-exception handlers. Only the first call of a process writes, because one crash
    /// can reach several handlers. It writes the type of the exception, its number (<see cref="Exception.HResult"/>) and
    /// the methods on its stack, never its message. It returns when the file is on the disk, and never throws.</summary>
    /// <param name="directory">The telemetry folder: <see cref="TelemetryOptions.Directory"/>.</param>
    /// <param name="app">The running build.</param>
    /// <param name="exception">The exception nobody handled.</param>
    /// <remarks>In an app compiled ahead of time (Native AOT) the methods may be missing: the type is always there.</remarks>
    /// <returns>True when this call wrote the file.</returns>
    public static bool Write(string directory, CrashAppInfo app, Exception exception)
    {
        if (Interlocked.Exchange(ref s_written, 1) != 0) return false;
        try
        {
            return Write(directory, app, exception, DateTimeOffset.UtcNow);
        }
        catch (Exception)
        {
            return false; // the process is ending: there is nobody left to tell
        }
    }

    internal static bool Write(string directory, CrashAppInfo app, Exception exception, DateTimeOffset now)
    {
        if (string.IsNullOrWhiteSpace(directory)) return false;
        var cause = Cause(exception);
        var frames = Frames(cause);
        // A cause that was handed over without being thrown has no stack of its own.
        for (var outer = exception; frames.Count == 0 && outer != cause; outer = outer.InnerException!) frames = Frames(outer);
        var content = Content(app, now, TypeName(cause.GetType()), cause.HResult, frames);
        if (content is null) return false;
        Directory.CreateDirectory(directory);
        var name = $"crash-{Convert.ToHexString(RandomNumberGenerator.GetBytes(16)).ToLowerInvariant()}.json";
        var path = Path.Combine(directory, name);
        var temporary = path + ".tmp";
        using (var file = new FileStream(temporary, FileMode.CreateNew, FileAccess.Write))
        {
            file.Write(content);
            file.Flush(flushToDisk: true);
        }
        File.Move(temporary, path);
        return true;
    }

    /// <summary>One method on the stack. <see cref="Offset"/> is the position in the method's IL code.</summary>
    internal readonly record struct Frame(string Module, string BuildId, int? Offset, string Function);

    /// <summary>The file, or null when <paramref name="app"/> is not valid. Raise the version for every change: the reader is
    /// <c>collect_crash_files</c> of <c>telemetry-crash</c>, which refuses members it does not know.</summary>
    internal static byte[]? Content(CrashAppInfo app, DateTimeOffset now, string kind, int code, IEnumerable<Frame> frames)
    {
        var os = app.OsVersion.Split('.');
        if (!IsVersion(app.Version) || os.Length > 4 || !os.All(IsNumber)) return null;
        var buffer = new ArrayBufferWriter<byte>();
        using (var writer = new Utf8JsonWriter(buffer))
        {
            writer.WriteStartObject();
            writer.WriteNumber("version", 1);
            writer.WriteString("source", "dot_net");
            writer.WriteStartObject("crash");
            writer.WriteStartObject("app_at_crash");
            writer.WriteString("platform", Platform());
            writer.WriteString("version", app.Version);
            writer.WriteString("os", string.Join('.', os.Take(2)));
            writer.WriteString("arch", RuntimeInformation.ProcessArchitecture == Architecture.Arm64 ? "arm64" : "x64");
            writer.WriteString("channel", Channel(app.Channel));
            writer.WriteEndObject();
            writer.WriteNumber("earliest", now.ToUnixTimeMilliseconds());
            writer.WriteNumber("latest", now.ToUnixTimeMilliseconds());
            writer.WriteString("kind", kind);
            writer.WriteNumber("code", code);
            writer.WriteStartArray("frames");
            foreach (var frame in frames.Take(MaxFrames))
            {
                writer.WriteStartObject();
                writer.WriteString("module", frame.Module);
                writer.WriteString("build_id", frame.BuildId);
                if (frame.Offset is { } offset) writer.WriteNumber("offset", offset);
                writer.WriteString("function", frame.Function);
                writer.WriteEndObject();
            }
            writer.WriteEndArray();
            writer.WriteEndObject();
            writer.WriteEndObject();
        }
        return buffer.WrittenSpan.ToArray();
    }

    /// <summary>The exception that says what went wrong, without the wrappers of tasks and reflection.</summary>
    private static Exception Cause(Exception exception)
    {
        while (exception is AggregateException or TargetInvocationException && exception.InnerException is { } inner)
        {
            exception = inner;
        }
        return exception;
    }

    [UnconditionalSuppressMessage("Trimming", "IL2026", Justification = "A method that was trimmed away is left out.")]
    private static List<Frame> Frames(Exception exception)
    {
        var frames = new List<Frame>();
        foreach (var frame in new StackTrace(exception, fNeedFileInfo: false).GetFrames())
        {
            if (frame.GetMethod() is not { } method) continue;
            var assembly = Clean(method.Module.Assembly.GetName().Name ?? "", MaxModule - 4, "_.+-");
            if (assembly.Length == 0) continue;
            var function = method.DeclaringType is { } type ? $"{TypeName(type)}.{method.Name}" : method.Name;
            var offset = frame.GetILOffset();
            frames.Add(new Frame($"{assembly}.dll", method.Module.ModuleVersionId.ToString("D"),
                                 offset >= 0 ? offset : null, Identifier(function)));
        }
        return frames;
    }

    /// <summary>The name with its namespace and outer types. <see cref="Type.FullName"/> would add assemblies to generic
    /// types.</summary>
    private static string TypeName(Type type)
    {
        var name = type.Name;
        for (var outer = type.DeclaringType; outer is not null; outer = outer.DeclaringType) name = $"{outer.Name}+{name}";
        return Identifier(type.Namespace is { } space ? $"{space}.{name}" : name);
    }

    private static string Identifier(string name) => Clean(name, MaxName, "_$.<>:`,|[]{}&*+=-~?");

    /// <summary>Only what the report format allows; any other character becomes <c>_</c>.</summary>
    private static string Clean(string text, int length, string punctuation)
    {
        var clean = new StringBuilder();
        foreach (var c in text.Take(length))
        {
            clean.Append(char.IsAsciiLetterOrDigit(c) || punctuation.Contains(c) ? c : '_');
        }
        return clean.ToString();
    }

    private static bool IsVersion(string text) =>
        text.Length is > 0 and <= 64 && char.IsAsciiDigit(text[0])
        && text.All(c => char.IsAsciiLetterOrDigit(c) || c is '.' or '-' or '+');

    private static bool IsNumber(string text) => text.Length is > 0 and <= 5 && text.All(char.IsAsciiDigit);

    private static string Platform() =>
        OperatingSystem.IsWindows() ? "windows" : OperatingSystem.IsMacOS() ? "macos" : "linux";

    private static string Channel(TelemetryChannel channel) => channel switch
    {
        TelemetryChannel.Direct => "direct",
        TelemetryChannel.Beta => "beta",
        TelemetryChannel.AppStore => "app_store",
        TelemetryChannel.MicrosoftStore => "microsoft_store",
        _ => "development",
    };
}
