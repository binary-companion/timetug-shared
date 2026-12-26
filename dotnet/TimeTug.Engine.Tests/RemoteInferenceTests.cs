using System.Text;
using Xunit;

namespace TimeTug.Engine.Tests;

/// <summary>Remote providers through the wrapper: the host is scripted and nothing is sent.</summary>
public class RemoteInferenceTests
{
    private static readonly string Verdict =
        """{"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"{\"choice\":\"same\"}"}]}]}""";

    private sealed class InferenceHost : QuietHost, IRemoteInferenceHost
    {
        public bool Hang { get; set; }
        public TaskCompletionSource<InferenceRequest> Sent { get; } = new(TaskCreationOptions.RunContinuationsAsynchronously);
        public TaskCompletionSource<bool> Cancelled { get; } = new(TaskCreationOptions.RunContinuationsAsynchronously);

        public async ValueTask<InferenceResponse> SendInferenceAsync(InferenceRequest request, CancellationToken cancellationToken)
        {
            Sent.TrySetResult(request);
            if (Hang)
            {
                try { await Task.Delay(Timeout.Infinite, cancellationToken).ConfigureAwait(false); }
                catch (OperationCanceledException)
                {
                    Cancelled.TrySetResult(true);
                    throw;
                }
            }
            return new InferenceResponse(200, Encoding.UTF8.GetBytes(Verdict));
        }
    }

    private static async Task<IEngine> Started(TemporaryDirectory directory, IEngineHost host)
    {
        var engine = EngineFactory.Create(new EngineOptions { DataDirectory = directory.Path, Testing = true, Host = host });
        await engine.SendAsync(new EngineCommand.Start());
        await engine.SendAsync(new EngineCommand.RegisterProvider("openai", "openai", 1, "https://api.openai.com/v1/responses", "a-model"));
        await engine.SendAsync(new EngineCommand.SetProviderConsent("openai", true));
        return engine;
    }

    private static async Task<T> Next<T>(IAsyncEnumerator<EngineEvent> events) where T : EngineEvent
    {
        while (await events.MoveNextAsync())
        {
            if (events.Current is T found) return found;
        }
        throw new InvalidOperationException("the events ended");
    }

    [Fact]
    public async Task ATestSendsThroughTheHostAndReportsTheOutcome()
    {
        using var directory = new TemporaryDirectory();
        var host = new InferenceHost();
        await using var engine = await Started(directory, host);
        var events = engine.Events.GetAsyncEnumerator();
        var ready = await Wait.WithTimeout(Next<EngineEvent.Ready>(events));
        Assert.True(ready.Info.Capabilities.RemoteInference);

        await engine.SendAsync(new EngineCommand.TestProvider("openai"));
        var tested = await Wait.WithTimeout(Next<EngineEvent.ProviderTested>(events));
        Assert.Equal(("openai", "succeeded"), (tested.ProviderID, tested.Outcome));
        var request = await Wait.WithTimeout(host.Sent.Task);
        Assert.Equal("openai", request.ProviderID);
        Assert.Equal("https://api.openai.com/v1/responses", request.Url);
        Assert.Contains("a-model", Encoding.UTF8.GetString(request.Body));
        Assert.DoesNotContain("authorization", request.Headers.Keys);
    }

    [Fact]
    public async Task WithdrawingConsentCancelsTheHostsExchange()
    {
        using var directory = new TemporaryDirectory();
        var host = new InferenceHost { Hang = true };
        await using var engine = await Started(directory, host);
        await engine.SendAsync(new EngineCommand.TestProvider("openai"));
        await Wait.WithTimeout(host.Sent.Task);
        await engine.SendAsync(new EngineCommand.SetProviderConsent("openai", false));
        Assert.True(await Wait.WithTimeout(host.Cancelled.Task));
    }
}
