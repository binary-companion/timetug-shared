using System.Collections.Generic;
using System.Threading;
using System.Threading.Tasks;

namespace TimeTug.Engine;

/// <summary>
/// Implement this beside <see cref="IEngineHost"/> to let the engine judge duplicates with a remote AI provider the
/// user chose (<see cref="EngineCommand.RegisterProvider"/>). The host does the HTTPS and attaches the credential, so
/// no key ever enters the engine.
/// </summary>
public interface IRemoteInferenceHost
{
    /// <summary>Sends one <c>POST</c>. Attach the provider's credential, send it only to the request's host (follow no
    /// redirect elsewhere) and never log the body, which holds event titles. Abandon the exchange when
    /// <paramref name="cancellationToken"/> is cancelled. Throw <see cref="System.Net.Http.HttpRequestException"/> when the
    /// destination cannot be reached.</summary>
    ValueTask<InferenceResponse> SendInferenceAsync(InferenceRequest request, CancellationToken cancellationToken);
}

/// <summary>One exchange with a remote provider. <see cref="Headers"/> never holds a credential.</summary>
public sealed record InferenceRequest(string ProviderID, string Url, IReadOnlyDictionary<string, string> Headers, byte[] Body);

/// <summary>What the provider answered.</summary>
public sealed record InferenceResponse(int Status, byte[] Body);
